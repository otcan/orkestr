// Files a delegated thread's remote runtime (Orkestr V2) returns in a reply,
// kept on the V1 side so the thread bridge can serve them (MCP
// list_thread_files / read_thread_file, ranged up to 10 MiB). The adapter
// serves a reply file only until its delivery is acknowledged, so this runs
// when the reply is imported, before the acknowledgement; whatever is not kept
// then is not available later, and the reason is recorded on the message.
//
// When a file is kept (all must hold):
// - the thread bridge is enabled and an active grant gives file access to this
//   thread (observe + files, threadFileAccessGranted): the owner opted in;
// - the owner's attachment encryption policy does not apply, read strictly
//   (attachmentEncryptionPolicyStrict; on any doubt it applies);
// - the thread is still bound to the same backend and remote thread;
// - the reply declares a plain name and a size of at most 10 MiB; a file over
//   48 KiB must also declare its sha256 (digest_missing otherwise), smaller
//   ones are checked against it when given;
// - the import's budget allows it: at most 8 files and 24 MiB declared per
//   import, and 120 s in total (import_budget / import_deadline).
// These are checked before the download, again before the copy is installed
// in the thread's artifacts, and once more before the copies are linked to the
// message.
//
// How it is fetched: only from the configured backend's own download endpoint
// for this thread and attachment id (a URL in the reply is never used), the
// backend's token only to that origin, redirects refused. The body is streamed
// to a private temporary file (<home>/bridge-reply-staging, 0700/0600), never
// held whole in memory: a Content-Length over the declared size is refused
// before reading, a longer body is cut off (too_large), a shorter one is
// refused (truncated), and the sha256 is computed while writing. The verified
// file is then installed with installSandboxArtifactFile (copy into the
// thread's own uploads/<thread>/artifacts, content-addressed, 0600; an
// identical file already there is reused, a different one is never read
// beyond the declared size nor replaced: artifact_conflict). The temporary
// file is always removed.
//
// A copy this import created is removed again when the last check fails, but
// only if no message of the thread refers to that path (another message may
// already use an identical, content-addressed file). Imports are serialized
// per thread within this process; other writers to the same artifacts
// directory (send_file, chunked uploads) are not coordinated with this, so the
// reference check is the guard. Not atomic: a change after the last check can
// still leave a linked copy, but the bridge checks the grant and the
// encryption policy again on every list and read, so such a copy is not
// served.
//
// The copy is recorded on the message as `bridgeReplyFiles[<attachment id>]`
// (path, sha256, size), so the remote descriptor itself stays unchanged for
// every other consumer; a file that is not kept is recorded as
// `bridgeReplyFilesNotKept[<attachment id>]` and as a
// `thread_bridge_reply_file_not_kept` event with a fixed reason (never a URL,
// token or content). The import and its acknowledgement go on either way.
// Linking is idempotent: a file already recorded is not fetched again.
import crypto from "node:crypto";
import { constants as fsConstants } from "node:fs";
import fs from "node:fs/promises";
import path from "node:path";
import { dataPaths } from "../../storage/src/paths.js";
import { appendEvent } from "../../storage/src/store.js";
import { isRemoteThreadAttachmentDescriptor } from "../../core/src/thread-attachments.js";
import { installSandboxArtifactFile } from "../../core/src/thread-sandbox-artifacts.js";
import { getThread, getThreadMessage, listThreadMessages, updateThreadMessage } from "../../core/src/threads.js";
import { BRIDGE_FILE_MAX_BYTES, BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES } from "../../core/src/thread-bridge-files.js";
import { threadFileAccessGranted } from "../../core/src/thread-bridge.js";
import { attachmentEncryptionPolicyStrict } from "../../core/src/attachment-encryption-registry.js";
import { remoteWhatsAppRuntimeBinding } from "../../core/src/thread-remote-runtime-binding.js";
import { backendForBinding, remoteEndpointUrl, remoteHeaders } from "../../core/src/remote-runtime-http.js";

// Reply files are kept up to the bridge's ranged-read limit.
export const BRIDGE_REPLY_FILE_MAX_BYTES = BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES;
const SHA256 = /^[0-9a-f]{64}$/;
const FILENAME = /^[A-Za-z0-9][A-Za-z0-9_. -]{0,179}$/;
const queues = new Map();

function intSetting(env, name, fallback, min, max) {
  const value = Number(env[name]);
  return Number.isSafeInteger(value) && value >= min && value <= max ? value : fallback;
}

export function bridgeReplyImportLimits(env = process.env) {
  return {
    maxFiles: intSetting(env, "ORKESTR_BRIDGE_REPLY_IMPORT_MAX_FILES", 8, 1, 32),
    maxBytes: intSetting(env, "ORKESTR_BRIDGE_REPLY_IMPORT_MAX_BYTES", 24 * 1024 * 1024, 1, 256 * 1024 * 1024),
    maxMs: intSetting(env, "ORKESTR_BRIDGE_REPLY_IMPORT_MAX_MS", 120_000, 100, 30 * 60_000),
  };
}

function notKept(reason) {
  return Object.assign(new Error(reason), { reason });
}

// One import per thread at a time (this process).
function exclusive(threadId, operation) {
  const previous = queues.get(threadId) || Promise.resolve();
  const current = previous.then(operation, operation);
  const settled = current.catch(() => {});
  queues.set(threadId, settled);
  return current.finally(() => { if (queues.get(threadId) === settled) queues.delete(threadId); });
}

async function stagingDir(env) {
  const dir = path.join(dataPaths(env).home, "bridge-reply-staging");
  await fs.mkdir(dir, { recursive: true, mode: 0o700 });
  if (await fs.realpath(dir) !== path.resolve(dir)) throw notKept("staging_unavailable");
  await fs.chmod(dir, 0o700);
  return dir;
}

// Write all of `bytes` at `position` (a write may be short).
async function writeAll(handle, bytes, position) {
  let done = 0;
  while (done < bytes.length) {
    const { bytesWritten } = await handle.write(bytes, done, bytes.length - done, position + done);
    if (!bytesWritten) throw notKept("write_failed");
    done += bytesWritten;
  }
}

// Stream the body into `filePath` (created 0600), at most `size` bytes, and
// return its sha256; refuse a longer (too_large) or shorter (truncated) body.
// The next read is always requested before the previous chunk's write has
// finished: a body left paused when the server closes the connection after
// it (the delegated adapter's HTTP server does) trips an assertion in Node's
// HTTP client and stops the process. What is read ahead of the disk is
// bounded by `size`.
async function streamToFile(response, filePath, size) {
  const declared = Number(response.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > size) {
    await response.body?.cancel().catch(() => {});
    throw notKept("too_large");
  }
  if (!response.body) throw notKept("fetch_failed");
  const handle = await fs.open(filePath, fsConstants.O_WRONLY | fsConstants.O_CREAT | fsConstants.O_EXCL | (fsConstants.O_NOFOLLOW || 0), 0o600);
  const reader = response.body.getReader();
  const hash = crypto.createHash("sha256");
  let received = 0;
  let writes = Promise.resolve();
  let writeError = null;
  try {
    for (;;) {
      let chunk;
      try {
        chunk = await reader.read();
      } catch (error) {
        throw notKept(error?.name === "TimeoutError" || error?.name === "AbortError" ? "timeout" : "fetch_failed");
      }
      if (chunk.done) break;
      const bytes = Buffer.from(chunk.value);
      const position = received;
      received += bytes.length;
      if (received > size) {
        await reader.cancel().catch(() => {});
        throw notKept("too_large");
      }
      hash.update(bytes);
      writes = writes.then(() => writeAll(handle, bytes, position)).catch((error) => { writeError = writeError || error; });
      if (writeError) {
        await reader.cancel().catch(() => {});
        throw notKept("write_failed");
      }
    }
    await writes;
    if (writeError) throw notKept("write_failed");
    if (received !== size) throw notKept("truncated");
    await handle.sync();
  } finally {
    await writes.catch(() => {});
    await handle.close();
  }
  return hash.digest("hex");
}

async function fetchReplyFile({ backend, remote, attachment, fetchImpl, filePath, size, signal }) {
  const id = String(attachment.remoteAttachmentId || "");
  if (!id || String(attachment.remoteThreadId || "") !== remote.remoteThreadId ||
      (attachment.remoteBackend && String(attachment.remoteBackend) !== remote.backendId)) throw notKept("backend_mismatch");
  const url = remoteEndpointUrl(backend, `threads/${encodeURIComponent(remote.remoteThreadId)}/attachments/${encodeURIComponent(id)}/download`);
  // The backend's token goes only to the backend's own origin.
  if (url.origin !== new URL(backend.baseUrl).origin) throw notKept("off_origin");
  let response;
  try {
    response = await fetchImpl(url, {
      method: "GET",
      redirect: "manual",
      headers: remoteHeaders(backend, { accept: "application/octet-stream" }),
      signal,
    });
  } catch (error) {
    throw notKept(error?.name === "TimeoutError" || error?.name === "AbortError" ? "timeout" : "fetch_failed");
  }
  if (response.type === "opaqueredirect" || (response.status >= 300 && response.status < 400)) {
    await response.body?.cancel().catch(() => {});
    throw notKept("redirect");
  }
  if (!response.ok) {
    await response.body?.cancel().catch(() => {});
    throw notKept("http_status");
  }
  return streamToFile(response, filePath, size);
}

// Whether this thread's files may be kept for the bridge right now, read
// fresh each time: the thread still exists and is still bound to the same
// remote runtime, an active grant gives file access to it, and the owner's
// attachment encryption does not apply (any doubt: no).
async function retentionAllowed(threadId, remote, env) {
  const thread = await getThread(threadId, env).catch(() => null);
  const current = thread ? remoteWhatsAppRuntimeBinding(thread, env) : null;
  if (!current || current.remoteThreadId !== remote.remoteThreadId || current.backendId !== remote.backendId) return false;
  if (!await threadFileAccessGranted(thread, env).catch(() => false)) return false;
  // Strict and fail-closed: only a missing registry means "no policy".
  const policy = await attachmentEncryptionPolicyStrict(thread.ownerUserId, env).catch(() => ({ enabled: true }));
  return policy.enabled === false;
}

// Remove a copy this import created, unless a message of the thread refers
// to it (an identical content-addressed file another message uses).
async function discard(threadId, copy, env) {
  if (!copy || copy.reused) return;
  const messages = await listThreadMessages(threadId, env).catch(() => null);
  if (!messages) return;
  const target = path.resolve(copy.path);
  const referenced = messages.some((message) =>
    (Array.isArray(message.attachments) ? message.attachments : []).some((entry) =>
      ["path", "saved_path", "filePath", "localPath"].some((key) => typeof entry?.[key] === "string" && path.resolve(entry[key]) === target)) ||
    Object.values(message.bridgeReplyFiles && typeof message.bridgeReplyFiles === "object" ? message.bridgeReplyFiles : {})
      .some((entry) => typeof entry?.path === "string" && path.resolve(entry.path) === target));
  if (!referenced) await fs.rm(copy.path, { force: true }).catch(() => {});
}

// Check the descriptor; returns the declared size and sha256 or throws.
function declared(attachment) {
  if (attachment.encrypted === true) throw notKept("encrypted");
  const size = attachment.size;
  if (!Number.isSafeInteger(size) || size < 1) throw notKept("descriptor_invalid");
  if (size > BRIDGE_REPLY_FILE_MAX_BYTES) throw notKept("too_large");
  const sha256 = String(attachment.sha256 || "");
  if (sha256 && !SHA256.test(sha256)) throw notKept("descriptor_invalid");
  if (!sha256 && size > BRIDGE_FILE_MAX_BYTES) throw notKept("digest_missing");
  const filename = path.basename(String(attachment.filename || attachment.name || ""));
  if (!FILENAME.test(filename)) throw notKept("descriptor_invalid");
  return { size, sha256, filename };
}

async function keepOne({ thread, remote, backend, attachment, env, fetchImpl, signal }) {
  const { size, sha256: expected, filename } = declared(attachment);
  if (!await retentionAllowed(thread.id, remote, env)) throw notKept("not_allowed_now");
  const temporary = path.join(await stagingDir(env), `${crypto.randomUUID()}.part`);
  try {
    const sha256 = await fetchReplyFile({ backend, remote, attachment, fetchImpl, filePath: temporary, size, signal });
    if (expected && sha256 !== expected) throw notKept("digest_mismatch");
    // Access or policy may have changed while the body was in flight.
    if (!await retentionAllowed(thread.id, remote, env)) throw notKept("not_allowed_now");
    let installed;
    try {
      installed = await installSandboxArtifactFile({ thread, filename, sourcePath: temporary, sha256, size, env });
    } catch {
      throw notKept("artifact_conflict");
    }
    return { id: String(attachment.id), path: installed.path, sha256, size, reused: installed.reused === true };
  } finally {
    await fs.rm(temporary, { force: true }).catch(() => {});
  }
}

export async function keepBridgeReplyFiles({ thread, message, env = process.env, fetchImpl = fetch } = {}) {
  if (env.ORKESTR_THREAD_BRIDGE_ENABLED !== "1" || String(message?.role || "") !== "assistant") return [];
  const attachments = Array.isArray(message.attachments) ? message.attachments : [];
  const existing = message.bridgeReplyFiles && typeof message.bridgeReplyFiles === "object" ? message.bridgeReplyFiles : {};
  const candidates = attachments.filter((entry) => entry?.id && isRemoteThreadAttachmentDescriptor(entry) && !existing[entry.id]);
  const remote = remoteWhatsAppRuntimeBinding(thread, env);
  if (!candidates.length || !remote || !await retentionAllowed(thread.id, remote, env)) return [];
  let backend;
  try { backend = backendForBinding(remote.binding, env); } catch { return []; }
  return exclusive(thread.id, async () => {
    // A queued import of the same reply may have kept files meanwhile: work
    // from the message as stored now, not the copy this call was given.
    const fresh = await getThreadMessage(thread.id, message.id, env).catch(() => null) || message;
    const existing = fresh.bridgeReplyFiles && typeof fresh.bridgeReplyFiles === "object" ? fresh.bridgeReplyFiles : {};
    const candidates = (Array.isArray(fresh.attachments) ? fresh.attachments : [])
      .filter((entry) => entry?.id && isRemoteThreadAttachmentDescriptor(entry) && !existing[entry.id]);
    if (!candidates.length) return [];
    const limits = bridgeReplyImportLimits(env);
    const deadline = AbortSignal.timeout(limits.maxMs);
    const kept = [];
    const refused = {};
    const record = async (attachmentId, reason) => {
      refused[String(attachmentId)] = reason;
      await appendEvent({ type: "thread_bridge_reply_file_not_kept", threadId: thread.id, messageId: message.id, attachmentId: String(attachmentId), reason }, env).catch(() => {});
    };
    let files = 0;
    let bytes = 0;
    for (const attachment of candidates) {
      if (deadline.aborted) { await record(attachment.id, "import_deadline"); continue; }
      const size = Number.isSafeInteger(attachment.size) ? attachment.size : 0;
      if (files + 1 > limits.maxFiles || bytes + size > limits.maxBytes) { await record(attachment.id, "import_budget"); continue; }
      files += 1;
      bytes += size;
      const timeout = Math.max(Number(backend.timeoutMs) || 10_000, 60_000);
      const signal = AbortSignal.any([deadline, AbortSignal.timeout(timeout)]);
      try {
        kept.push(await keepOne({ thread, remote, backend, attachment, env, fetchImpl, signal }));
      } catch (error) {
        await record(attachment.id, error?.reason || "failed");
      }
    }
    // Last check before the copies are linked to the message. A change after
    // this point is caught when the file is read: the bridge checks the grant
    // and the encryption policy again on every list and read.
    if (kept.length && !await retentionAllowed(thread.id, remote, env)) {
      for (const copy of kept) {
        await discard(thread.id, copy, env);
        await record(copy.id, "not_allowed_now");
      }
      kept.length = 0;
    }
    if (kept.length || Object.keys(refused).length) {
      const notKeptBefore = fresh.bridgeReplyFilesNotKept && typeof fresh.bridgeReplyFilesNotKept === "object" ? fresh.bridgeReplyFilesNotKept : {};
      const keptIds = new Set(kept.map((copy) => copy.id));
      const notKeptNow = Object.fromEntries(Object.entries({ ...notKeptBefore, ...refused }).filter(([id]) => !keptIds.has(id)));
      await updateThreadMessage(thread.id, message.id, {
        ...(kept.length ? { bridgeReplyFiles: { ...existing, ...Object.fromEntries(kept.map((copy) => [copy.id, { path: copy.path, sha256: copy.sha256, size: copy.size }])) } } : {}),
        ...(Object.keys(notKeptNow).length || Object.keys(notKeptBefore).length ? { bridgeReplyFilesNotKept: notKeptNow } : {}),
      }, env);
    }
    return kept;
  });
}

// Tests: the cleanup rule for a copy that could not be linked.
export const discardReplyCopyForTest = discard;
