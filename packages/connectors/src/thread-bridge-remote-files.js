// Small files a delegated thread's remote runtime (Orkestr V2) returns in a
// reply, kept on the V1 side so the thread bridge can serve them (MCP
// read_thread_file). The adapter serves a reply file only until its delivery
// is acknowledged, so this runs when the reply is imported, before the
// acknowledgement.
//
// When a file is kept (all must hold, checked before any fetch):
// - the thread bridge is enabled and an active grant gives file access to this
//   thread (observe + files, threadFileAccessGranted): the owner opted in;
// - the owner's attachment encryption policy does not apply (on doubt: not);
// - the reply declares the file at or under the bridge limit, with a plain
//   name and, if given, a sha256.
//
// How it is fetched: only from the configured backend's own download endpoint
// for this thread and attachment id (a URL in the reply is never used), the
// backend's token only to that origin, redirects refused, and the body read
// incrementally up to the limit (a larger Content-Length is refused before
// reading; a longer body is cancelled). The bytes go straight into the
// thread's own uploads/<thread>/artifacts (materializeSandboxArtifact), so no
// other consumer's staging file is touched. The declared digest is checked.
//
// The grant, the encryption policy (an unreadable registry counts as "may
// apply") and the thread's binding are read again after the download and
// before the copy is written, and once more before the copies are linked to
// the message; a copy this run created is removed when that fails (a file
// that was already there is never removed). This is not atomic: a change
// after the last check can still leave a linked copy, but the bridge checks
// the grant and the encryption policy again on every list and read, so such
// a copy is not served.
//
// The copy is recorded on the message as `bridgeReplyFiles[<attachment id>]`,
// so the remote descriptor itself stays unchanged (downloadable: false, no
// path) for every other consumer (WhatsApp relay, outbound staging) and only
// the bridge reads the copy. A file that is not kept is recorded as a
// `thread_bridge_reply_file_not_kept` event with a fixed reason (never a URL,
// token or content); the import and its acknowledgement go on.
import crypto from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { dataPaths } from "../../storage/src/paths.js";
import { appendEvent } from "../../storage/src/store.js";
import { isRemoteThreadAttachmentDescriptor } from "../../core/src/thread-attachments.js";
import { materializeSandboxArtifact } from "../../core/src/thread-sandbox-artifacts.js";
import { getThread, updateThreadMessage } from "../../core/src/threads.js";
import { BRIDGE_FILE_MAX_BYTES } from "../../core/src/thread-bridge-files.js";
import { threadFileAccessGranted } from "../../core/src/thread-bridge.js";
import { attachmentEncryptionPolicy } from "../../core/src/attachment-encryption-registry.js";
import { remoteWhatsAppRuntimeBinding } from "../../core/src/thread-remote-runtime-binding.js";
import { backendForBinding, remoteEndpointUrl, remoteHeaders } from "../../core/src/remote-runtime-http.js";

const SHA256 = /^[0-9a-f]{64}$/;
const FILENAME = /^[A-Za-z0-9][A-Za-z0-9_. -]{0,179}$/;

function notKept(reason) {
  return Object.assign(new Error(reason), { reason });
}

function wanted(attachment) {
  const size = Number(attachment?.size || 0);
  return Boolean(attachment?.id) && attachment.encrypted !== true &&
    isRemoteThreadAttachmentDescriptor(attachment) && size > 0 && size <= BRIDGE_FILE_MAX_BYTES;
}

// The body, at most `max` bytes, or a refusal; never buffers more than that.
async function boundedBody(response, max) {
  const declared = Number(response.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > max) {
    await response.body?.cancel().catch(() => {});
    throw notKept("too_large");
  }
  if (!response.body) throw notKept("fetch_failed");
  const reader = response.body.getReader();
  const chunks = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > max) {
      await reader.cancel().catch(() => {});
      throw notKept("too_large");
    }
    chunks.push(Buffer.from(value));
  }
  return Buffer.concat(chunks, size);
}

async function fetchReplyFile({ backend, remote, attachment, fetchImpl }) {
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
      signal: AbortSignal.timeout(backend.timeoutMs || 10_000),
    });
  } catch {
    throw notKept("fetch_failed");
  }
  if (response.type === "opaqueredirect" || (response.status >= 300 && response.status < 400)) {
    await response.body?.cancel().catch(() => {});
    throw notKept("redirect");
  }
  if (!response.ok) {
    await response.body?.cancel().catch(() => {});
    throw notKept("http_status");
  }
  return boundedBody(response, BRIDGE_FILE_MAX_BYTES);
}

// Remove a copy this run created (never one that was already there).
async function discard(copy) {
  if (copy && !copy.reused) await fs.rm(copy.path, { force: true }).catch(() => {});
}

async function keepOne({ thread, remote, backend, attachment, env, fetchImpl }) {
  const declared = String(attachment.sha256 || "");
  const filename = path.basename(String(attachment.filename || attachment.name || ""));
  if ((declared && !SHA256.test(declared)) || !FILENAME.test(filename)) throw notKept("descriptor_invalid");
  const buffer = await fetchReplyFile({ backend, remote, attachment, fetchImpl });
  if (!buffer.length) throw notKept("empty");
  const sha256 = crypto.createHash("sha256").update(buffer).digest("hex");
  if (declared && sha256 !== declared) throw notKept("digest_mismatch");
  // The owner may have withdrawn file access or turned encryption on while
  // the response was in flight: check again before writing anything.
  if (!await retentionAllowed(thread.id, remote, env)) throw notKept("not_allowed_now");
  let stored;
  try {
    // Never read more than the limit from a file already at the destination,
    // and never replace a different one there.
    stored = await materializeSandboxArtifact({ thread, filename, buffer, sha256, env, existingMaxBytes: BRIDGE_FILE_MAX_BYTES, refuseMismatch: true });
  } catch {
    throw notKept("artifact_conflict");
  }
  const copy = { id: String(attachment.id), path: stored.path, sha256, size: buffer.length, reused: stored.reused === true };
  if (!await retentionAllowed(thread.id, remote, env)) {
    await discard(copy);
    throw notKept("not_allowed_now");
  }
  return copy;
}

// The owner's encryption registry must be absent or readable: an unreadable
// or invalid one counts as "encryption may apply" here (attachmentEncryption
// policy itself would read it as empty).
async function encryptionRegistryReadable(env) {
  const text = await fs.readFile(dataPaths(env).attachmentEncryption, "utf8").catch((error) => (error?.code === "ENOENT" ? null : false));
  if (text === null) return true;
  if (text === false) return false;
  try {
    const value = JSON.parse(text);
    return Boolean(value) && typeof value === "object" && !Array.isArray(value);
  } catch {
    return false;
  }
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
  if (!await encryptionRegistryReadable(env)) return false;
  const policy = await attachmentEncryptionPolicy(thread.ownerUserId, env).catch(() => ({ enabled: true }));
  return policy.enabled !== true;
}

export async function keepBridgeReplyFiles({ thread, message, env = process.env, fetchImpl = fetch } = {}) {
  if (env.ORKESTR_THREAD_BRIDGE_ENABLED !== "1" || String(message?.role || "") !== "assistant") return [];
  const attachments = Array.isArray(message.attachments) ? message.attachments : [];
  const existing = message.bridgeReplyFiles && typeof message.bridgeReplyFiles === "object" ? message.bridgeReplyFiles : {};
  const candidates = attachments.filter((entry) => wanted(entry) && !existing[entry.id]);
  const remote = remoteWhatsAppRuntimeBinding(thread, env);
  if (!candidates.length || !remote || !await retentionAllowed(thread.id, remote, env)) return [];
  let backend;
  try { backend = backendForBinding(remote.binding, env); } catch { return []; }
  const kept = [];
  const record = (attachmentId, reason) => appendEvent({
    type: "thread_bridge_reply_file_not_kept",
    threadId: thread.id,
    messageId: message.id,
    attachmentId: String(attachmentId),
    reason,
  }, env).catch(() => {});
  for (const attachment of candidates) {
    try {
      kept.push(await keepOne({ thread, remote, backend, attachment, env, fetchImpl }));
    } catch (error) {
      await record(attachment.id, error?.reason || "failed");
    }
  }
  if (!kept.length) return [];
  // Last check before the copies are linked to the message. A change after
  // this point is caught when the file is read: the bridge checks the grant
  // and the encryption policy again on every list and read.
  if (!await retentionAllowed(thread.id, remote, env)) {
    for (const copy of kept) {
      await discard(copy);
      await record(copy.id, "not_allowed_now");
    }
    return [];
  }
  await updateThreadMessage(thread.id, message.id, {
    bridgeReplyFiles: { ...existing, ...Object.fromEntries(kept.map((copy) => [copy.id, { path: copy.path, sha256: copy.sha256, size: copy.size }])) },
  }, env);
  return kept;
}
