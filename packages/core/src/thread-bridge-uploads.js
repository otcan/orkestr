// Chunked file uploads over the thread bridge (MCP): files up to 10 MiB sent
// to a thread's agent with a message, in chunks of at most 48 KiB (one chunk
// per call fits the MCP request body limit). The counterpart of ranged
// read_thread_file; send_file keeps its single-call 48 KiB limit unchanged.
//
//   begin_file_upload   {thread_id, file_name, media_type, size, sha256}
//                       -> {upload_id, chunk_size, chunks, expires_at}
//   put_file_chunk      {thread_id, upload_id, index, content_base64, sha256?}
//                       -> {received, chunks, complete, duplicate}
//   finish_file_upload  {thread_id, upload_id, text, deliver_to_whatsapp?}
//                       -> like send_file: {messageId, duplicate, file}
//
// Permissions: the same as send_file, checked on every call: the grant's
// `message` scope and its explicit `files` permission for this thread, and the
// owner's attachment encryption policy read strictly
// (attachmentEncryptionPolicyStrict: a missing registry means no policy; an
// unreadable or malformed one means it applies). When encryption applies, no
// plaintext is staged or published and an existing staged upload is removed.
// Threads delegated to a remote runtime (Orkestr V2) are accepted only when
// their backend takes attachment uploads (attachmentUpload), like send_file:
// otherwise bridge_file_delegated_text_only (or bridge_file_delegated_unavailable
// when the backend is not configured), before anything is staged. The upload
// is bound to that target (backend and remote thread): if the thread's binding
// or the backend's upload capability changes before finish, the upload is
// removed (bridge_upload_target_changed). After finish the stored message is
// forwarded by the existing delegated input path (whatsapp-remote-local-input:
// the file through the adapter's attachments route with a checked receipt,
// then one input keyed by the message id); finish itself never contacts the
// remote runtime, so a repeated finish cannot deliver a second input.
//
// Staging: <home>/bridge-uploads/<upload_id>/ (0700) with data.part and
// meta.json (0600). The id is server-generated (upl_ + 128 random bits) and
// bound to the grant, the agent and the thread: any other grant, agent or
// thread gets bridge_upload_not_found. Chunk i must be exactly chunk_size bytes
// (the last one the remainder), canonical base64, and is written at its own
// offset; sending the same chunk again is a no-op (duplicate: true), a
// different chunk for an index already received is bridge_upload_chunk_conflict.
// Uploads expire after ORKESTR_BRIDGE_UPLOAD_TTL_MS (default 1 h) and are
// removed by the next upload call; open uploads are limited per grant (count
// and declared bytes) and in total, reserved at begin
// (bridge_upload_quota_exceeded).
//
// finish_file_upload hashes data.part from disk (streaming) and compares size
// and sha256 with begin; a mismatch removes the upload. Only then does it go
// through sendBridgeMessage, the path send_file uses: its idempotency check
// (request id derived from the upload id) and rate limit run first, then, right
// before the message is stored, grant and encryption are checked once more and
// the verified file is linked into the thread's artifacts
// (installSandboxArtifactFile: content-addressed, 0600, no copy in memory).
// The upload is then marked finished; a repeated finish with the same text
// returns the same message (duplicate: true) and dispatches nothing; another
// text is bridge_request_conflict. Unfinished data is never attached to a
// message or listed by list_thread_files.
//
// Limits of these guarantees: mutations are serialized per server process (an
// in-process queue); several server processes sharing one home are not
// coordinated. The checks are not atomic with the owner's changes: a grant or
// policy change after the last check before the message is stored applies to
// the next call. Expired uploads are removed lazily, by the next upload call
// (any connection), not at the moment they expire. A revoked grant's staged uploads are removed when that grant
// next calls for them, and otherwise when they expire; every call re-checks
// the grant, so they cannot be used in between.
import { createHash, randomBytes } from "node:crypto";
import { constants as fsConstants } from "node:fs";
import fs from "node:fs/promises";
import path from "node:path";
import { dataPaths } from "../../storage/src/paths.js";
import { authorization, target } from "./thread-bridge.js";
import { attachmentEncryptionPolicyStrict } from "./attachment-encryption-registry.js";
import { BRIDGE_FILE_MAX_BYTES, bridgeFileName, bridgeFilesInScope, bridgeMediaType, decodeBridgeBase64 } from "./thread-bridge-files.js";
import { sendBridgeMessage } from "./thread-bridge-messaging.js";
import { getThreadMessage } from "./threads.js";
import { installSandboxArtifactFile } from "./thread-sandbox-artifacts.js";
import { remoteWhatsAppRuntimeBinding } from "./thread-remote-runtime-binding.js";
import { backendForBinding } from "./remote-runtime-http.js";

export const BRIDGE_UPLOAD_MAX_BYTES = 10 * 1024 * 1024;
export const BRIDGE_UPLOAD_CHUNK_BYTES = BRIDGE_FILE_MAX_BYTES;

const UPLOAD_ID = /^upl_[0-9a-f]{32}$/;
const SHA256 = /^[0-9a-f]{64}$/;
const fail = (code, statusCode = 400) => { throw Object.assign(new Error(code), { statusCode }); };
const queues = new Map();

function intSetting(env, name, fallback, min, max) {
  const value = Number(env[name]);
  return Number.isSafeInteger(value) && value >= min && value <= max ? value : fallback;
}

export function bridgeUploadLimits(env = process.env) {
  return {
    ttlMs: intSetting(env, "ORKESTR_BRIDGE_UPLOAD_TTL_MS", 60 * 60 * 1000, 100, 24 * 60 * 60 * 1000),
    perGrantUploads: intSetting(env, "ORKESTR_BRIDGE_UPLOAD_MAX_PER_GRANT", 3, 1, 100),
    perGrantBytes: intSetting(env, "ORKESTR_BRIDGE_UPLOAD_MAX_BYTES_PER_GRANT", 20 * 1024 * 1024, 1, 1024 * 1024 * 1024),
    totalUploads: intSetting(env, "ORKESTR_BRIDGE_UPLOAD_MAX_TOTAL", 16, 1, 1000),
    totalBytes: intSetting(env, "ORKESTR_BRIDGE_UPLOAD_MAX_BYTES_TOTAL", 64 * 1024 * 1024, 1, 8 * 1024 * 1024 * 1024),
  };
}

function root(env) {
  return path.join(dataPaths(env).home, "bridge-uploads");
}

// One mutation at a time per staging root (this process).
function exclusive(env, operation) {
  const key = root(env);
  const previous = queues.get(key) || Promise.resolve();
  const current = previous.then(operation, operation);
  const settled = current.catch(() => {});
  queues.set(key, settled);
  return current.finally(() => { if (queues.get(key) === settled) queues.delete(key); });
}

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

async function ensureRoot(env) {
  const dir = root(env);
  await fs.mkdir(dir, { recursive: true, mode: 0o700 });
  if (await fs.realpath(dir) !== path.resolve(dir)) fail("bridge_upload_unavailable", 503);
  await fs.chmod(dir, 0o700);
  return dir;
}

async function readMeta(dir) {
  const text = await fs.readFile(path.join(dir, "meta.json"), "utf8").catch(() => null);
  if (text === null) return null;
  try {
    const meta = JSON.parse(text);
    return meta && meta.version === 1 && UPLOAD_ID.test(String(meta.id)) ? meta : null;
  } catch {
    return null;
  }
}

async function writeMeta(dir, meta) {
  const temporary = path.join(dir, `.meta.${randomBytes(6).toString("hex")}.tmp`);
  await fs.writeFile(temporary, JSON.stringify(meta), { mode: 0o600, flag: "wx" });
  await fs.rename(temporary, path.join(dir, "meta.json"));
}

async function removeUpload(env, id) {
  if (UPLOAD_ID.test(String(id))) await fs.rm(path.join(root(env), id), { recursive: true, force: true }).catch(() => {});
}

// Remove expired uploads (and unreadable leftovers); return the live ones.
async function sweep(env) {
  const dir = await ensureRoot(env);
  const live = [];
  const now = Date.now();
  for (const entry of await fs.readdir(dir, { withFileTypes: true })) {
    if (!UPLOAD_ID.test(entry.name) || !entry.isDirectory()) continue;
    const meta = await readMeta(path.join(dir, entry.name));
    if (!meta || meta.id !== entry.name || !(Date.parse(meta.expiresAt) > now)) {
      await removeUpload(env, entry.name);
      continue;
    }
    live.push(meta);
  }
  return live;
}

async function encryptionApplies(thread, env) {
  const policy = await attachmentEncryptionPolicyStrict(thread.ownerUserId, env).catch(() => ({ enabled: true }));
  return policy.enabled !== false;
}

// Grant (message + files for this thread) and encryption, read fresh.
async function access(threadId, principal, env) {
  const grant = await authorization(principal, env);
  const thread = await target(threadId, grant, "message", env);
  if (!bridgeFilesInScope(grant.files, thread.id)) fail("bridge_files_not_granted", 403);
  return { grant, thread, encrypted: await encryptionApplies(thread, env) };
}

// Where a finished upload is delivered: null for a local thread, else the
// remote backend and thread, which must accept attachment uploads.
function deliveryTarget(thread, env) {
  const remote = remoteWhatsAppRuntimeBinding(thread, env);
  if (!remote) return null;
  let backend = null;
  try { backend = backendForBinding(remote.binding || thread.binding || {}, env); } catch { fail("bridge_file_delegated_unavailable", 409); }
  if (backend?.attachmentUpload !== true) fail("bridge_file_delegated_text_only", 409);
  return { backendId: String(remote.backendId || ""), remoteThreadId: String(remote.remoteThreadId || "") };
}

// The upload's target is still the thread's target (or the upload goes).
async function assertSameTarget(meta, thread, env) {
  let current;
  try { current = deliveryTarget(thread, env); } catch { current = { changed: true }; }
  const expected = meta.target || null;
  const same = expected === null ? current === null
    : current !== null && current.backendId === expected.backendId && current.remoteThreadId === expected.remoteThreadId;
  if (!same) {
    await removeUpload(env, meta.id);
    fail("bridge_upload_target_changed", 409);
  }
}

// Tests: hold the upload queue until the returned function is called.
export function holdBridgeUploadQueueForTest(env = process.env) {
  let release;
  const held = new Promise((resolve) => { release = resolve; });
  exclusive(env, () => held);
  return release;
}

function bound(meta, grant, principal, thread) {
  return meta && meta.grantId === grant.id && meta.agentId === principal.agentId && meta.threadId === thread.id;
}

function chunkLength(meta, index) {
  return index < meta.chunks - 1 ? meta.chunkSize : meta.size - meta.chunkSize * (meta.chunks - 1);
}

// The live upload for this call, or bridge_upload_not_found. With
// `dropOnRefusal`, a refused grant or encryption removes the caller's own
// upload (its grant id is the principal's), so no plaintext stays staged.
async function openUpload(threadId, uploadId, principal, env) {
  if (typeof uploadId !== "string" || !UPLOAD_ID.test(uploadId)) fail("bridge_upload_not_found", 404);
  let checked;
  try {
    checked = await access(threadId, principal, env);
  } catch (error) {
    // The grant lost file access, or this upload's own thread: the staged
    // plaintext of this grant's upload goes too. (A call naming another
    // thread removes nothing.)
    const meta = await readMeta(path.join(root(env), uploadId));
    const lost = ["bridge_grant_revoked", "bridge_files_not_granted"].includes(error?.message) ||
      (error?.message === "bridge_thread_not_found" && meta?.threadId === threadId);
    if (lost && meta && meta.grantId === principal?.grantId && meta.agentId === principal?.agentId) await removeUpload(env, uploadId);
    throw error;
  }
  const { grant, thread, encrypted } = checked;
  await sweep(env);
  const dir = path.join(root(env), uploadId);
  const meta = await readMeta(dir);
  if (!bound(meta, grant, principal, thread)) fail("bridge_upload_not_found", 404);
  if (encrypted) {
    await removeUpload(env, uploadId);
    fail("attachment_encryption_required", 409);
  }
  await assertSameTarget(meta, thread, env);
  return { grant, thread, dir, meta };
}

export async function beginBridgeUpload(threadId, input = {}, principal, env = process.env) {
  const name = bridgeFileName(input.name);
  const mediaType = bridgeMediaType(input.mediaType);
  const size = input.size;
  if (!Number.isSafeInteger(size) || size < 1) fail("bridge_upload_invalid");
  if (size > BRIDGE_UPLOAD_MAX_BYTES) fail("bridge_file_too_large", 413);
  if (typeof input.sha256 !== "string" || !SHA256.test(input.sha256)) fail("bridge_upload_invalid");
  // A quick check before waiting for the queue, and the real one inside it,
  // right before anything is staged.
  const early = await access(threadId, principal, env);
  deliveryTarget(early.thread, env);
  if (early.encrypted) fail("attachment_encryption_required", 409);
  return exclusive(env, async () => {
    const { grant, thread, encrypted } = await access(threadId, principal, env);
    const target = deliveryTarget(thread, env);
    if (encrypted) fail("attachment_encryption_required", 409);
    const limits = bridgeUploadLimits(env);
    const open = (await sweep(env)).filter((meta) => meta.state === "open");
    const mine = open.filter((meta) => meta.grantId === grant.id);
    const sum = (list) => list.reduce((total, meta) => total + meta.size, 0);
    if (mine.length + 1 > limits.perGrantUploads || sum(mine) + size > limits.perGrantBytes ||
        open.length + 1 > limits.totalUploads || sum(open) + size > limits.totalBytes) fail("bridge_upload_quota_exceeded", 429);
    const id = `upl_${randomBytes(16).toString("hex")}`;
    const dir = path.join(await ensureRoot(env), id);
    await fs.mkdir(dir, { mode: 0o700 });
    await fs.writeFile(path.join(dir, "data.part"), Buffer.alloc(0), { mode: 0o600, flag: "wx" });
    const now = Date.now();
    const meta = {
      version: 1, id, state: "open", grantId: grant.id, agentId: principal.agentId, ownerUserId: grant.ownerUserId, threadId: thread.id,
      target, name, mediaType, size, sha256: input.sha256, chunkSize: BRIDGE_UPLOAD_CHUNK_BYTES, chunks: Math.ceil(size / BRIDGE_UPLOAD_CHUNK_BYTES),
      received: {}, createdAt: new Date(now).toISOString(), expiresAt: new Date(now + limits.ttlMs).toISOString(),
    };
    await writeMeta(dir, meta);
    return { threadId: thread.id, upload_id: id, chunk_size: meta.chunkSize, chunks: meta.chunks, size, sha256: meta.sha256, expires_at: meta.expiresAt };
  });
}

export async function putBridgeUploadChunk(threadId, input = {}, principal, env = process.env) {
  const index = input.index;
  if (!Number.isSafeInteger(index) || index < 0) fail("bridge_upload_chunk_invalid");
  const bytes = decodeBridgeBase64(input.contentBase64);
  if (input.sha256 !== undefined && (typeof input.sha256 !== "string" || !SHA256.test(input.sha256))) fail("bridge_upload_chunk_invalid");
  const digest = sha256(bytes);
  if (input.sha256 !== undefined && input.sha256 !== digest) fail("bridge_file_checksum_mismatch");
  return exclusive(env, async () => {
    const { dir, meta } = await openUpload(threadId, input.uploadId, principal, env);
    if (meta.state !== "open") fail("bridge_upload_finished", 409);
    if (index >= meta.chunks || bytes.length !== chunkLength(meta, index)) fail("bridge_upload_chunk_invalid");
    const answer = (duplicate) => ({ threadId: meta.threadId, upload_id: meta.id, index, received: Object.keys(meta.received).length,
      chunks: meta.chunks, complete: Object.keys(meta.received).length === meta.chunks, duplicate });
    const previous = Object.prototype.hasOwnProperty.call(meta.received, String(index)) ? meta.received[String(index)] : null;
    if (previous) {
      if (previous !== digest) fail("bridge_upload_chunk_conflict", 409);
      return answer(true);
    }
    const handle = await fs.open(path.join(dir, "data.part"), fsConstants.O_WRONLY | (fsConstants.O_NOFOLLOW || 0));
    try {
      if (!(await handle.stat()).isFile()) fail("bridge_upload_unavailable", 503);
      await handle.write(bytes, 0, bytes.length, index * meta.chunkSize);
      await handle.sync();
    } finally {
      await handle.close();
    }
    meta.received[String(index)] = digest;
    await writeMeta(dir, meta);
    return answer(false);
  });
}

// Size and sha256 of data.part, read from disk in 64 KiB pieces.
async function digestOnDisk(filePath, size) {
  let handle = null;
  try {
    handle = await fs.open(filePath, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW || 0));
    const stats = await handle.stat();
    if (!stats.isFile() || stats.size !== size) return "";
    const hash = createHash("sha256");
    const chunk = Buffer.alloc(64 * 1024);
    let read = 0;
    while (read < size) {
      const { bytesRead } = await handle.read(chunk, 0, Math.min(chunk.length, size - read), read);
      if (!bytesRead) return "";
      hash.update(chunk.subarray(0, bytesRead));
      read += bytesRead;
    }
    return hash.digest("hex");
  } catch {
    return "";
  } finally {
    await handle?.close().catch(() => {});
  }
}

export async function finishBridgeUpload(threadId, input = {}, principal, env = process.env, options = {}) {
  const text = typeof input.text === "string" ? input.text.trim() : "";
  if (!text || text.length > 16000) fail("bridge_message_invalid");
  return exclusive(env, async () => {
    const { dir, meta, thread } = await openUpload(threadId, input.uploadId, principal, env);
    const textDigest = sha256(Buffer.from(text));
    if (meta.state === "finished") {
      if (meta.textDigest !== textDigest) fail("bridge_request_conflict", 409);
      return { ...meta.result, duplicate: true };
    }
    if (Object.keys(meta.received).length !== meta.chunks) fail("bridge_upload_incomplete", 409);
    const dataPath = path.join(dir, "data.part");
    if (await digestOnDisk(dataPath, meta.size) !== meta.sha256) {
      await removeUpload(env, meta.id);
      fail("bridge_file_checksum_mismatch");
    }
    let installed = null;
    const sent = await sendBridgeMessage(thread.id, { text, requestId: `upload.${meta.id}`, deliverToWhatsApp: input.deliverToWhatsApp }, principal, env, {
      ...options,
      // Runs after the idempotency check and the rate limit, right before the
      // message is stored: the grant and the encryption policy once more.
      prepareAttachments: async () => {
        const current = await access(thread.id, principal, env);
        if (current.encrypted) {
          await removeUpload(env, meta.id);
          fail("attachment_encryption_required", 409);
        }
        await assertSameTarget(meta, current.thread, env);
        installed = await installSandboxArtifactFile({ thread, filename: meta.name, sourcePath: dataPath, sha256: meta.sha256, size: meta.size, env });
        return [{ path: installed.path, name: meta.name, filename: meta.name, mimetype: meta.mediaType, size: meta.size, sha256: meta.sha256 }];
      },
      discardAttachments: async () => {
        if (installed && !installed.reused) await fs.rm(installed.path, { force: true }).catch(() => {});
      },
    });
    const message = await getThreadMessage(thread.id, sent.messageId, env);
    const attachments = Array.isArray(message?.attachments) ? message.attachments : [];
    const attachment = attachments.find((entry) => (entry.filename || entry.name) === meta.name) || attachments[0];
    if (!attachment?.id) fail("bridge_file_not_attached", 500);
    const result = {
      ...sent,
      upload_id: meta.id,
      file: { file_id: String(attachment.id), message_id: String(message.id), role: String(message.role || "user"), name: meta.name, media_type: meta.mediaType, size: meta.size, sha256: meta.sha256 },
    };
    meta.state = "finished";
    meta.textDigest = textDigest;
    meta.result = { ...result, duplicate: false };
    meta.received = {};
    await writeMeta(dir, meta);
    await fs.rm(dataPath, { force: true });
    return result;
  });
}
