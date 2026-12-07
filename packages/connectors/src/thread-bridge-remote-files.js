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
// The copy is recorded on the message as `bridgeReplyFiles[<attachment id>]`,
// so the remote descriptor itself stays unchanged (downloadable: false, no
// path) for every other consumer (WhatsApp relay, outbound staging) and only
// the bridge reads the copy. A file that is not kept is recorded as a
// `thread_bridge_reply_file_not_kept` event with a fixed reason (never a URL,
// token or content); the import and its acknowledgement go on.
import crypto from "node:crypto";
import path from "node:path";
import { appendEvent } from "../../storage/src/store.js";
import { isRemoteThreadAttachmentDescriptor } from "../../core/src/thread-attachments.js";
import { materializeSandboxArtifact } from "../../core/src/thread-sandbox-artifacts.js";
import { updateThreadMessage } from "../../core/src/threads.js";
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

async function keepOne({ thread, remote, backend, attachment, env, fetchImpl }) {
  const declared = String(attachment.sha256 || "");
  const filename = path.basename(String(attachment.filename || attachment.name || ""));
  if ((declared && !SHA256.test(declared)) || !FILENAME.test(filename)) throw notKept("descriptor_invalid");
  const buffer = await fetchReplyFile({ backend, remote, attachment, fetchImpl });
  if (!buffer.length) throw notKept("empty");
  const sha256 = crypto.createHash("sha256").update(buffer).digest("hex");
  if (declared && sha256 !== declared) throw notKept("digest_mismatch");
  const stored = await materializeSandboxArtifact({ thread, filename, buffer, sha256, env });
  return { id: String(attachment.id), path: stored.path, sha256, size: buffer.length };
}

// Whether this thread's files may be kept for the bridge at all.
async function retentionAllowed(thread, env) {
  if (!await threadFileAccessGranted(thread, env).catch(() => false)) return false;
  const policy = await attachmentEncryptionPolicy(thread.ownerUserId, env).catch(() => ({ enabled: true }));
  return policy.enabled !== true;
}

export async function keepBridgeReplyFiles({ thread, message, env = process.env, fetchImpl = fetch } = {}) {
  if (env.ORKESTR_THREAD_BRIDGE_ENABLED !== "1" || String(message?.role || "") !== "assistant") return [];
  const attachments = Array.isArray(message.attachments) ? message.attachments : [];
  const existing = message.bridgeReplyFiles && typeof message.bridgeReplyFiles === "object" ? message.bridgeReplyFiles : {};
  const candidates = attachments.filter((entry) => wanted(entry) && !existing[entry.id]);
  if (!candidates.length || !await retentionAllowed(thread, env)) return [];
  const remote = remoteWhatsAppRuntimeBinding(thread, env);
  if (!remote) return [];
  let backend;
  try { backend = backendForBinding(remote.binding, env); } catch { return []; }
  const kept = [];
  for (const attachment of candidates) {
    try {
      kept.push(await keepOne({ thread, remote, backend, attachment, env, fetchImpl }));
    } catch (error) {
      await appendEvent({
        type: "thread_bridge_reply_file_not_kept",
        threadId: thread.id,
        messageId: message.id,
        attachmentId: String(attachment.id),
        reason: error?.reason || "failed",
      }, env).catch(() => {});
    }
  }
  if (!kept.length) return [];
  await updateThreadMessage(thread.id, message.id, {
    bridgeReplyFiles: { ...existing, ...Object.fromEntries(kept.map((copy) => [copy.id, { path: copy.path, sha256: copy.sha256, size: copy.size }])) },
  }, env);
  return kept;
}
