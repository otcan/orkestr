// Files over the thread bridge (MCP). A connected assistant can send one small
// file into a thread it may message (the file is attached to its message, so
// the thread's agent receives it with the request), and can list and read the
// files of a thread it may read: its own uploads and the files the thread's
// agent returned in its answers.
//
// File access is a separate, explicit grant permission: `files` ("all" or a
// list of thread ids) next to observe/reply/message. Grants without it (all
// grants made before this feature) keep exactly their message access and get
// bridge_files_not_granted for every file tool. The OAuth consent page offers
// it as an opt-in that is off unless the owner ticks it.
//
// Everything reuses the thread's existing attachment store and rules:
// - sent files are written with materializeSandboxArtifact (content-addressed,
//   0600, inside the thread's own uploads/<thread>/artifacts directory) only
//   after the request passed every check (input, grant, idempotency, rate
//   limit), and are linked through the ordinary thread input path;
// - a file is found only among the visible messages of the thread named in the
//   call, through resolveStoredThreadAttachment (path policy on the stored path
//   and its real path), so another thread's file id is simply not found and no
//   filesystem path is ever accepted from or returned to the assistant;
// - contents are read only through readSandboxArtifactSource (no symlink,
//   bounded to the limit, refused if the file changes while read);
// - when the owner's attachment encryption policy applies (or the file is an
//   encrypted publication), plaintext is never read for the assistant: the
//   list shows such files without a content checksum, and reading them gives
//   attachment_encryption_required. The policy is read strictly
//   (attachmentEncryptionPolicyStrict: only a missing registry means "no
//   policy"; an unreadable or malformed one means it applies) before reading
//   and again right before every answer; a list whose final check fails
//   returns no checksum at all. This is not atomic: a change after that final
//   check is seen by the next call;
// - read_thread_file reads a whole file of at most 48 KiB, or, with offset /
//   length, one range of at most 48 KiB of a file of at most 10 MiB
//   (readFileRange: no symlink, the size checked before reading, memory
//   bounded to one chunk plus the range). Every ranged answer carries the
//   whole file's sha256; the caller passes it back as expected_sha256 so a file
//   that changed between ranges is refused (bridge_file_changed) rather than
//   mixed. The digest is computed in a bounded streaming pass and remembered
//   in a small in-memory cache keyed by the file's identity (device, inode,
//   size, mtime, ctime), so later ranges read only their own bytes; the list
//   never hashes files over 48 KiB;
// - for a thread delegated to a remote runtime (Orkestr V2), a file is sent
//   only when that backend uploads attachments (attachmentUpload); otherwise
//   the remote agent would get just a host path, so the call is refused;
// - grants are checked with the bridge's own authorization() and target()
//   before and again after reading.
import { createHash } from "node:crypto";
import { constants as fsConstants } from "node:fs";
import fs from "node:fs/promises";
import path from "node:path";
import { bridgeMessageVisible } from "../../storage/src/thread-bridge-journal.js";
import { authorization, target } from "./thread-bridge.js";
import { getThreadMessage, listThreadMessages } from "./threads.js";
import { classifyThreadAttachmentPath, resolveStoredThreadAttachment } from "./thread-attachments.js";
import { materializeSandboxArtifact, readSandboxArtifactSource } from "./thread-sandbox-artifacts.js";
import { attachmentEncryptionPolicyStrict } from "./attachment-encryption-registry.js";
import { sendBridgeMessage } from "./thread-bridge-messaging.js";
import { remoteWhatsAppRuntimeBinding } from "./thread-remote-runtime-binding.js";
import { backendForBinding } from "./remote-runtime-http.js";
import { scanBridgeFile } from "./thread-bridge-file-scan.js";

// One file per call, at most 48 KiB: its base64 (64 KiB) fits the MCP request
// body limit (MCP_MAX_REQUEST_BODY_BYTES, 100 KiB) with the rest of the call.
export const BRIDGE_FILE_MAX_BYTES = 48 * 1024;
export const BRIDGE_FILE_MAX_BASE64 = 4 * Math.ceil(BRIDGE_FILE_MAX_BYTES / 3);
// Ranged reads (read_thread_file with offset/length): files up to 10 MiB, at
// most 48 KiB of content per answer.
export const BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES = 10 * 1024 * 1024;
export const BRIDGE_FILE_RANGE_MAX_LENGTH = BRIDGE_FILE_MAX_BYTES;
// Files listed per call (newest first).
export const BRIDGE_FILE_LIST_LIMIT = 100;

const fail = (code, statusCode = 400) => { throw Object.assign(new Error(code), { statusCode }); };
const NAME = /^[A-Za-z0-9][A-Za-z0-9_. -]{0,127}$/;
const MEDIA_TYPE = /^[a-z0-9][a-z0-9!#$&^_.+-]{0,63}\/[a-z0-9][a-z0-9!#$&^_.+-]{0,63}$/;
const SECRET_LOOKING = /(^|[._-])(env|pem|key|p12|pfx|kdbx|keystore|id_rsa|id_ed25519|credentials?|secrets?|tokens?|passwords?)($|[._-])/i;
const REQUEST_ID = /^[a-zA-Z0-9_.-]{1,128}$/;

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

// Strict base64: the standard alphabet, padded, and canonical (re-encoding
// gives the same text), so no ambiguous or truncated input is accepted.
function decodeBase64(text) {
  if (typeof text !== "string" || text.length === 0 || text.length > BRIDGE_FILE_MAX_BASE64 + 4) fail("bridge_file_too_large", 413);
  if (text.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(text)) fail("bridge_file_invalid");
  const bytes = Buffer.from(text, "base64");
  if (bytes.toString("base64") !== text) fail("bridge_file_invalid");
  return bytes;
}

function fileName(value) {
  const name = typeof value === "string" ? value.trim() : "";
  if (!NAME.test(name) || name.endsWith(".") || SECRET_LOOKING.test(name)) fail("bridge_file_name_invalid");
  return name;
}

function mediaType(value) {
  if (value === undefined || value === null || value === "") return "application/octet-stream";
  const type = String(value).trim().toLowerCase();
  if (!MEDIA_TYPE.test(type)) fail("bridge_file_media_type_invalid");
  return type;
}

function inScope(scope, threadId) {
  return scope === "all" || (Array.isArray(scope) && scope.includes(threadId));
}

// The grant must name file access for this thread, besides `scope`.
async function fileTarget(threadId, principal, scope, env) {
  const grant = await authorization(principal, env);
  const thread = await target(threadId, grant, scope, env);
  if (!inScope(grant.files, thread.id)) fail("bridge_files_not_granted", 403);
  return thread;
}

function metadata(message, attachment) {
  return {
    file_id: String(attachment.id),
    message_id: String(message.id),
    role: String(message.role || ""),
    name: String(attachment.filename || attachment.name || ""),
    media_type: String(attachment.mimetype || "application/octet-stream"),
  };
}

// The owner's policy, read strictly: true unless it surely does not apply.
async function ownerEncryption(thread, env) {
  const policy = await attachmentEncryptionPolicyStrict(thread.ownerUserId, env).catch(() => ({ enabled: true }));
  return policy.enabled !== false;
}

async function encryptionRequired(thread, attachment, env) {
  return attachment?.encrypted === true || await ownerEncryption(thread, env);
}

// The path the message stored (not its resolved real path): reading it with
// readSandboxArtifactSource refuses a file that was swapped for a link.
function storedPath(attachment, resolvedPath) {
  for (const key of ["path", "saved_path", "filePath", "localPath"]) {
    if (typeof attachment?.[key] === "string" && attachment[key]) return path.resolve(attachment[key]);
  }
  return resolvedPath;
}

// Where this thread keeps the file's bytes, or null. A file the thread's remote
// runtime (Orkestr V2) returned is a remote descriptor; the bridge reads only
// the small copy kept when the reply was imported (`bridgeReplyFiles`, see
// packages/connectors/src/thread-bridge-remote-files.js), under the same path
// policy, and checks it against the digest recorded then.
async function localFile(thread, message, attachment, env) {
  if (attachment?.downloadable === false) {
    const copies = message?.bridgeReplyFiles && typeof message.bridgeReplyFiles === "object" ? message.bridgeReplyFiles : {};
    const copy = Object.prototype.hasOwnProperty.call(copies, attachment.id) ? copies[attachment.id] : null;
    if (!copy || typeof copy.path !== "string" || !copy.path) return null;
    const filePath = path.resolve(copy.path);
    if (!classifyThreadAttachmentPath(filePath, { thread, env }).ok) return null;
    return { path: filePath, sha256: typeof copy.sha256 === "string" ? copy.sha256 : "" };
  }
  const resolved = await resolveStoredThreadAttachment({ thread, messages: [message], attachmentId: attachment.id, env });
  return resolved.allowed ? { path: storedPath(attachment, resolved.path), sha256: "" } : null;
}

// The stored file's bytes, bounded; never follows a symlink.
async function boundedBytes(filePath) {
  const source = await readSandboxArtifactSource(filePath, BRIDGE_FILE_MAX_BYTES);
  if (source.ok) return { bytes: source.buffer };
  return { reason: source.reason === "attachment_too_large" ? "too_large" : "unavailable", size: source.size };
}

// The same delivery target (local, or the same backend and remote thread).
function sameDeliveryTarget(before, after, env) {
  const a = remoteWhatsAppRuntimeBinding(before, env);
  const b = remoteWhatsAppRuntimeBinding(after, env);
  if (!a || !b) return !a && !b;
  return a.backendId === b.backendId && a.remoteThreadId === b.remoteThreadId;
}

// For a delegated thread the remote runtime must take the file's bytes.
function assertDeliverable(thread, env) {
  const remote = remoteWhatsAppRuntimeBinding(thread, env);
  if (!remote) return;
  let backend = null;
  try { backend = backendForBinding(remote.binding || thread.binding || {}, env); } catch { fail("bridge_file_delegated_unavailable", 409); }
  if (backend?.attachmentUpload !== true) fail("bridge_file_delegated_text_only", 409);
}

// Send one file with a message to the thread's agent (needs the "message" and
// "files" grant). The same request_id returns the original message and file
// when the request is identical, and bridge_request_conflict otherwise.
export async function sendBridgeFile(threadId, input = {}, principal, env = process.env, options = {}) {
  // Everything about the request is checked before anything is stored.
  const name = fileName(input.name);
  const type = mediaType(input.mediaType);
  const bytes = decodeBase64(input.contentBase64);
  if (bytes.length > BRIDGE_FILE_MAX_BYTES) fail("bridge_file_too_large", 413);
  const digest = sha256(bytes);
  if (input.sha256 !== undefined && input.sha256 !== digest) fail("bridge_file_checksum_mismatch");
  const text = typeof input.text === "string" ? input.text.trim() : "";
  if (!text || text.length > 16000) fail("bridge_message_invalid");
  if (!REQUEST_ID.test(String(input.requestId || ""))) fail("bridge_message_invalid");
  const thread = await fileTarget(threadId, principal, "message", env);
  assertDeliverable(thread, env);
  // Like uploads and reads: no plaintext is stored while the owner's
  // attachment encryption applies (read strictly; a corrupt registry applies).
  if (await ownerEncryption(thread, env)) fail("attachment_encryption_required", 409);
  await scanBridgeFile({ buffer: bytes, threadId: thread.id, grantId: principal?.grantId, env });
  let stored = null;
  const sent = await sendBridgeMessage(threadId, { text, requestId: input.requestId, deliverToWhatsApp: input.deliverToWhatsApp }, principal, env, {
    ...options,
    // Called only after the duplicate check and the rate limit passed, right
    // before the message is stored: the scan above may have taken a while, so
    // file and message access, the owner's encryption policy (strict) and the
    // thread's target are read fresh, and the file goes to the thread as it
    // is now. (Checks, not a transaction: a change after this is seen by the
    // next call.)
    prepareAttachments: async () => {
      const current = await fileTarget(threadId, principal, "message", env);
      if (current.id !== thread.id || current.ownerUserId !== thread.ownerUserId) fail("bridge_file_target_changed", 409);
      if (!sameDeliveryTarget(thread, current, env)) fail("bridge_file_target_changed", 409);
      assertDeliverable(current, env);
      if (await ownerEncryption(current, env)) fail("attachment_encryption_required", 409);
      stored = await materializeSandboxArtifact({ thread: current, filename: name, buffer: bytes, sha256: digest, env });
      return [{ path: stored.path, name, filename: name, mimetype: type, size: bytes.length, sha256: digest }];
    },
    // The input was not stored: remove a file this request wrote.
    discardAttachments: async () => {
      if (stored && !stored.reused) await fs.rm(stored.path, { force: true }).catch(() => {});
    },
  });
  const message = await getThreadMessage(threadId, sent.messageId, env);
  const attachments = Array.isArray(message?.attachments) ? message.attachments : [];
  if (sent.duplicate) {
    // A retry must be the same request: same text, same file.
    const same = String(message?.text || "").trim() === text && await Promise.all(attachments.map(async (entry) => {
      if ((entry.filename || entry.name) !== name || entry.mimetype !== type) return false;
      const resolved = await resolveStoredThreadAttachment({ thread, messages: [message], attachmentId: entry.id, env });
      const read = resolved.allowed ? await boundedBytes(storedPath(entry, resolved.path)) : {};
      return read.bytes ? sha256(read.bytes) === digest : false;
    })).then((matches) => matches.length === 1 && matches[0]);
    if (!same) fail("bridge_request_conflict", 409);
  }
  const attachment = attachments.find((entry) => (entry.filename || entry.name) === name) || attachments[0];
  if (!attachment?.id) fail("bridge_file_not_attached", 500);
  return { ...sent, file: { ...metadata(message, attachment), media_type: type, size: bytes.length, sha256: digest } };
}

async function visibleMessages(threadId, env) {
  return (await listThreadMessages(threadId, env)).filter(bridgeMessageVisible);
}

// Files of one thread the assistant may read, newest first. Contents are read
// (bounded) only for files the assistant may read; files kept from it by the
// owner's encryption, or larger than the limit, are listed without a content
// checksum and with readable=false and a reason.
export async function listBridgeFiles(threadId, principal, env = process.env) {
  const thread = await fileTarget(threadId, principal, "observe", env);
  const messages = await visibleMessages(threadId, env);
  // One strict policy reading for the listing, and one more before answering.
  const encryptedBefore = await ownerEncryption(thread, env);
  const files = [];
  for (const message of [...messages].reverse()) {
    for (const attachment of Array.isArray(message.attachments) ? message.attachments : []) {
      if (files.length >= BRIDGE_FILE_LIST_LIMIT) break;
      if (!attachment?.id) continue;
      const file = await localFile(thread, message, attachment, env);
      if (!file) {
        // A reply file of a delegated thread that was not kept when the reply
        // was imported: listed with the reason; it will not become readable.
        const notKept = message.bridgeReplyFilesNotKept && typeof message.bridgeReplyFilesNotKept === "object" &&
          Object.prototype.hasOwnProperty.call(message.bridgeReplyFilesNotKept, attachment.id) ? String(message.bridgeReplyFilesNotKept[attachment.id]) : "";
        if (attachment.downloadable === false && /^[a-z_]{1,40}$/.test(notKept)) {
          files.push({ ...metadata(message, attachment), size: Number.isSafeInteger(attachment.size) ? attachment.size : null, sha256: null, readable: false, reason: "not_kept", not_kept_reason: notKept });
        }
        continue;
      }
      const base = metadata(message, attachment);
      const filePath = file.path;
      const stats = await fs.lstat(filePath).catch(() => null);
      if (!stats?.isFile()) continue;
      if (encryptedBefore || attachment.encrypted === true) {
        files.push({ ...base, size: stats.size, sha256: null, readable: false, reason: "encryption_required" });
        continue;
      }
      if (stats.size > BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES) {
        files.push({ ...base, size: stats.size, sha256: null, readable: false, reason: "too_large" });
        continue;
      }
      if (stats.size > BRIDGE_FILE_MAX_BYTES) {
        // Readable in ranges; its checksum comes with the first range read
        // (not computed here, so a listing never hashes large files).
        files.push({ ...base, size: stats.size, sha256: null, readable: true, ranged: true });
        continue;
      }
      const read = await boundedBytes(filePath);
      const digest = read.bytes ? sha256(read.bytes) : "";
      files.push(read.bytes && (!file.sha256 || file.sha256 === digest)
        ? { ...base, size: read.bytes.length, sha256: digest, readable: true }
        : { ...base, size: read.size || stats.size, sha256: null, readable: false, reason: read.reason || "unavailable" });
    }
  }
  // Grant and policy again before answering: if encryption now applies (or
  // its registry cannot be read strictly), no checksum leaves and nothing is
  // offered as readable.
  const current = await fileTarget(threadId, principal, "observe", env);
  const answer = await ownerEncryption(current, env)
    ? files.map(({ ranged, ...file }) => ({ ...file, sha256: null, readable: false, reason: "encryption_required" }))
    : files;
  return { threadId, files: answer, maxBytes: BRIDGE_FILE_MAX_BYTES, rangeMaxBytes: BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES };
}

// Remembered whole-file digests for ranged reads, keyed by path and checked
// against the open file's identity; small and in memory only.
const RANGE_DIGESTS_MAX = 32;
const rangeDigests = new Map();

function identity(stats) {
  return `${stats.dev}:${stats.ino}:${stats.size}:${stats.mtimeNs}:${stats.ctimeNs}`;
}

function rememberDigest(filePath, key, digest) {
  rangeDigests.delete(filePath);
  rangeDigests.set(filePath, { key, digest });
  while (rangeDigests.size > RANGE_DIGESTS_MAX) rangeDigests.delete(rangeDigests.keys().next().value);
}

// One range of a stored file and the whole file's sha256, or a reason. The
// stored path itself (no symlink: realpath must equal it, opened O_NOFOLLOW);
// a file over `maxSource` is refused from its size before any byte is read;
// at most one 64 KiB chunk plus the range is in memory; a file that changes
// while read (identity before and after differs) is refused.
async function readFileRange(filePath, offset, length, maxSource) {
  const expectedPath = path.resolve(String(filePath || ""));
  if (await fs.realpath(expectedPath).catch(() => "") !== expectedPath) return { reason: "unavailable" };
  let handle = null;
  try {
    handle = await fs.open(expectedPath, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW || 0));
    const before = await handle.stat({ bigint: true });
    if (!before.isFile()) return { reason: "unavailable" };
    const size = Number(before.size);
    if (size > maxSource) return { reason: "too_large", size };
    if (offset >= size) return { reason: "range_invalid", size };
    const key = identity(before);
    const end = Math.min(size, offset + length);
    const out = Buffer.alloc(end - offset);
    const cached = rangeDigests.get(expectedPath);
    let digest = cached?.key === key ? cached.digest : "";
    if (digest) {
      // Known file: read just the range.
      let filled = 0;
      while (filled < out.length) {
        const { bytesRead } = await handle.read(out, filled, out.length - filled, offset + filled);
        if (!bytesRead) return { reason: "changed" };
        filled += bytesRead;
      }
    } else {
      // One streaming pass: hash everything, keep only the range.
      const hash = createHash("sha256");
      const chunk = Buffer.alloc(64 * 1024);
      let position = 0;
      while (position < size) {
        const { bytesRead } = await handle.read(chunk, 0, Math.min(chunk.length, size - position), position);
        if (!bytesRead) return { reason: "changed" };
        const piece = chunk.subarray(0, bytesRead);
        hash.update(piece);
        const from = Math.max(position, offset);
        const to = Math.min(position + bytesRead, end);
        if (from < to) piece.copy(out, from - offset, from - position, to - position);
        position += bytesRead;
      }
      digest = hash.digest("hex");
    }
    if (identity(await handle.stat({ bigint: true })) !== key) return { reason: "changed" };
    if (cached?.key !== key) rememberDigest(expectedPath, key, digest);
    return { bytes: out, size, sha256: digest };
  } catch {
    return { reason: "unavailable" };
  } finally {
    await handle?.close().catch(() => {});
  }
}

const SHA256_HEX = /^[0-9a-f]{64}$/;

// { offset, length, expectedSha256 } of a ranged read, validated; null for a
// whole-file read (none of them given).
function rangeRequest(range) {
  if (!range || (range.offset === undefined && range.length === undefined && range.expectedSha256 === undefined)) return null;
  const offset = range.offset === undefined ? 0 : range.offset;
  const length = range.length === undefined ? BRIDGE_FILE_RANGE_MAX_LENGTH : range.length;
  if (!Number.isSafeInteger(offset) || offset < 0 || offset >= BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES) fail("bridge_file_range_invalid", 416);
  if (!Number.isSafeInteger(length) || length < 1 || length > BRIDGE_FILE_RANGE_MAX_LENGTH) fail("bridge_file_range_invalid", 416);
  const expectedSha256 = range.expectedSha256 === undefined ? "" : range.expectedSha256;
  if (typeof expectedSha256 !== "string" || (expectedSha256 && !SHA256_HEX.test(expectedSha256))) fail("bridge_file_range_invalid", 416);
  return { offset, length, expectedSha256 };
}

// The exact bytes of one file of this thread (base64), with its name, media
// type, size and sha256. Another thread's file id is not found here.
// Without `range` the whole file (at most 48 KiB), as before. With
// range { offset, length, expectedSha256 } one range of at most 48 KiB of a
// file of at most 10 MiB, with offset, length, eof and the whole file's sha256;
// an expectedSha256 that no longer matches gives bridge_file_changed.
export async function readBridgeFile(threadId, fileId, principal, env = process.env, range = null) {
  const wanted = rangeRequest(range);
  const thread = await fileTarget(threadId, principal, "observe", env);
  if (typeof fileId !== "string" || !/^[a-zA-Z0-9_.:-]{1,160}$/.test(fileId)) fail("bridge_file_not_found", 404);
  let message = null;
  let original = null;
  for (const candidate of await visibleMessages(threadId, env)) {
    const found = (Array.isArray(candidate.attachments) ? candidate.attachments : []).find((entry) => entry?.id === fileId);
    if (found) { message = candidate; original = found; }
  }
  const file = original ? await localFile(thread, message, original, env) : null;
  if (!file) fail("bridge_file_not_found", 404);
  if (await encryptionRequired(thread, original, env)) fail("attachment_encryption_required", 409);
  let answer;
  if (!wanted) {
    const read = await boundedBytes(file.path);
    if (read.reason === "too_large") fail("bridge_file_too_large", 413);
    if (!read.bytes) fail("bridge_file_not_found", 404);
    const digest = sha256(read.bytes);
    if (file.sha256 && file.sha256 !== digest) fail("bridge_file_not_found", 404);
    answer = { size: read.bytes.length, sha256: digest, offset: 0, length: read.bytes.length, eof: true, content_base64: read.bytes.toString("base64") };
  } else {
    const read = await readFileRange(file.path, wanted.offset, wanted.length, BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES);
    if (read.reason === "too_large") fail("bridge_file_too_large", 413);
    if (read.reason === "range_invalid") fail("bridge_file_range_invalid", 416);
    if (read.reason === "changed") fail("bridge_file_changed", 409);
    if (!read.bytes) fail("bridge_file_not_found", 404);
    if (file.sha256 && file.sha256 !== read.sha256) fail("bridge_file_not_found", 404);
    if (wanted.expectedSha256 && wanted.expectedSha256 !== read.sha256) fail("bridge_file_changed", 409);
    answer = { size: read.size, sha256: read.sha256, offset: wanted.offset, length: read.bytes.length,
      eof: wanted.offset + read.bytes.length === read.size, content_base64: read.bytes.toString("base64") };
  }
  // The owner may have turned encryption on, or the grant may have changed,
  // while the file was read.
  const current = await fileTarget(threadId, principal, "observe", env);
  if (await encryptionRequired(current, original, env)) fail("attachment_encryption_required", 409);
  return { threadId, ...metadata(message, original), ...answer };
}

// The same strict checks for chunked uploads (thread-bridge-uploads.js).
export { decodeBase64 as decodeBridgeBase64, fileName as bridgeFileName, inScope as bridgeFilesInScope, mediaType as bridgeMediaType };
