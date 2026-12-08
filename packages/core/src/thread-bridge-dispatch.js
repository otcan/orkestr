// The dispatch boundary for files an assistant sent over the thread bridge
// (send_file, finish_file_upload) to a thread delegated to a remote runtime
// (Orkestr V2). Such an input is stored first and forwarded later by the
// delegated input path (packages/connectors/src/whatsapp-remote-local-input.js);
// between the two, the owner may withdraw access, turn attachment encryption
// on, change the thread's delegation, or the stored file may change.
//
// So the forwarder checks a bridge file input against what it was authorized
// for when it was stored (message.bridgeDispatch, written by
// sendBridgeMessage, never taken from the assistant's input): before any file
// is uploaded, and again after the uploads and before the input is posted.
// Each check reads fresh:
// - the grant (authorization for the stored grant/agent/issuer/method), its
//   `message` scope and explicit `files` permission for the thread;
// - the owner's attachment encryption policy, strictly (a missing registry is
//   "no policy"; an unreadable or malformed one means it applies);
// - the thread's current remote target, which must be the stored one, with a
//   backend that takes attachment uploads (no fallback that would name a host
//   path in the text instead).
// The forwarder also compares each file's size and sha256 with the stored ones
// before uploading it (uploadRemoteInputAttachments `expected`).
//
// A failed check refuses the input definitively (no retry, nothing else
// sent); it never deletes the stored file. Limits: these are checks, not a
// transaction with the remote runtime: a change after the last check is not
// seen, and files the adapter already accepted before a refusal stay staged
// there (the refusal event reports how many). A refusal after an earlier
// attempt whose answer was lost cannot withdraw an input the adapter may
// already have accepted from that attempt.
import { attachmentEncryptionPolicyStrict } from "./attachment-encryption-registry.js";
import { authorization, target } from "./thread-bridge.js";
import { bridgeFilesInScope } from "./thread-bridge-files.js";
import { BRIDGE_MESSAGE_SOURCE } from "./thread-bridge-messaging.js";
import { remoteWhatsAppRuntimeBinding } from "./thread-remote-runtime-binding.js";
import { backendForBinding } from "./remote-runtime-http.js";
import { isRemoteThreadAttachmentDescriptor } from "./thread-attachments.js";

const SHA256 = /^[0-9a-f]{64}$/;

function localAttachments(message) {
  return (Array.isArray(message?.attachments) ? message.attachments : []).filter((entry) => !isRemoteThreadAttachmentDescriptor(entry));
}

// A bridge-sent input that carries files: the checks below apply to it.
export function isBridgeFileInput(message) {
  return String(message?.source || "") === BRIDGE_MESSAGE_SOURCE && localAttachments(message).length > 0;
}

// { ok: true, expected: [{ size, sha256 }] in the order of the message's
// local attachments } or { ok: false, reason } (a fixed code).
export async function checkBridgeFileDispatch(thread, message, env = process.env) {
  const dispatch = message?.bridgeDispatch;
  const attachments = localAttachments(message);
  if (!dispatch || dispatch.version !== 1 || !Array.isArray(dispatch.files) || dispatch.files.length !== attachments.length ||
      dispatch.threadId !== thread?.id || !dispatch.grantId || !dispatch.agentId) return { ok: false, reason: "bridge_file_dispatch_unverified" };
  const expected = [];
  for (let index = 0; index < attachments.length; index += 1) {
    const file = dispatch.files[index];
    const name = String(attachments[index].filename || attachments[index].name || "");
    if (!SHA256.test(String(file?.sha256)) || !Number.isSafeInteger(file?.size) || file.size < 1 || file.name !== name) {
      return { ok: false, reason: "bridge_file_dispatch_unverified" };
    }
    expected.push({ size: file.size, sha256: file.sha256 });
  }
  const principal = { kind: "delegated-agent", ownerUserId: dispatch.ownerUserId, agentId: dispatch.agentId, grantId: dispatch.grantId,
    issuer: dispatch.issuer, authMethod: dispatch.authMethod };
  try {
    const grant = await authorization(principal, env);
    const current = await target(thread.id, grant, "message", env);
    if (!bridgeFilesInScope(grant.files, current.id)) return { ok: false, reason: "bridge_files_not_granted" };
    const policy = await attachmentEncryptionPolicyStrict(current.ownerUserId, env).catch(() => ({ enabled: true }));
    if (policy.enabled !== false) return { ok: false, reason: "attachment_encryption_required" };
    const remote = remoteWhatsAppRuntimeBinding(current, env);
    const stored = dispatch.target;
    if (!remote || !stored || remote.backendId !== stored.backendId || remote.remoteThreadId !== stored.remoteThreadId) return { ok: false, reason: "bridge_file_target_changed" };
    let backend = null;
    try { backend = backendForBinding(remote.binding || current.binding || {}, env); } catch { backend = null; }
    if (backend?.attachmentUpload !== true) return { ok: false, reason: "bridge_file_target_changed" };
  } catch (error) {
    const code = String(error?.message || "");
    return { ok: false, reason: /^[a-z0-9_]{1,64}$/.test(code) ? code : "bridge_file_access_revoked" };
  }
  return { ok: true, expected };
}
