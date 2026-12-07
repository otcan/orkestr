// Files over the thread bridge (MCP). A connected assistant can send one small
// file into a thread it may message (the file is attached to its message, so
// the thread's agent receives it with the request), and can list and read the
// files of a thread it may read: its own uploads and the files the thread's
// agent returned in its answers.
//
// Everything reuses the thread's existing attachment store and rules:
// - sent files are written with materializeSandboxArtifact (content-addressed,
//   0600, inside the thread's own uploads/<thread>/artifacts directory) and
//   linked through the ordinary thread input path (resolveThreadAttachments);
// - a file is found only among the visible messages of the thread named in the
//   call, through resolveStoredThreadAttachment (path policy on the stored path
//   and its real path), so another thread's file id is simply not found and no
//   filesystem path is ever accepted from or returned to the assistant;
// - when the owner's attachment encryption policy applies (or the file is an
//   encrypted publication), plaintext is never returned, like the download
//   endpoint (attachment_encryption_required);
// - grants are checked with the bridge's own authorization() and target()
//   before and again after reading.
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import { bridgeMessageVisible } from "../../storage/src/thread-bridge-journal.js";
import { authorization, target } from "./thread-bridge.js";
import { getThreadMessage, listThreadMessages } from "./threads.js";
import { resolveStoredThreadAttachment } from "./thread-attachments.js";
import { materializeSandboxArtifact } from "./thread-sandbox-artifacts.js";
import { attachmentEncryptionPolicy } from "./attachment-encryption-registry.js";
import { sendBridgeMessage } from "./thread-bridge-messaging.js";

// One file per call, at most 48 KiB: its base64 (64 KiB) fits the MCP request
// body limit (MCP_MAX_REQUEST_BODY_BYTES, 100 KiB) with the rest of the call.
export const BRIDGE_FILE_MAX_BYTES = 48 * 1024;
export const BRIDGE_FILE_MAX_BASE64 = 4 * Math.ceil(BRIDGE_FILE_MAX_BYTES / 3);
// Files listed per call (newest first).
export const BRIDGE_FILE_LIST_LIMIT = 100;

const fail = (code, statusCode = 400) => { throw Object.assign(new Error(code), { statusCode }); };
const NAME = /^[A-Za-z0-9][A-Za-z0-9_. -]{0,127}$/;
const MEDIA_TYPE = /^[a-z0-9][a-z0-9!#$&^_.+-]{0,63}\/[a-z0-9][a-z0-9!#$&^_.+-]{0,63}$/;
const SECRET_LOOKING = /(^|[._-])(env|pem|key|p12|pfx|kdbx|keystore|id_rsa|id_ed25519|credentials?|secrets?|tokens?|passwords?)($|[._-])/i;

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

function describe(message, attachment, bytes) {
  return {
    file_id: String(attachment.id),
    message_id: String(message.id),
    role: String(message.role || ""),
    name: String(attachment.filename || attachment.name || ""),
    media_type: String(attachment.mimetype || "application/octet-stream"),
    size: bytes.length,
    sha256: sha256(bytes),
  };
}

async function encryptionRequired(thread, attachment, env) {
  if (attachment?.encrypted === true) return true;
  const policy = await attachmentEncryptionPolicy(thread.ownerUserId, env).catch(() => ({ enabled: true }));
  return policy.enabled === true;
}

// Send one file with a message to the thread's agent (needs the "message"
// grant, like send_message). Retries with the same request_id return the
// original message and file.
export async function sendBridgeFile(threadId, input = {}, principal, env = process.env, options = {}) {
  const grant = await authorization(principal, env);
  const thread = await target(threadId, grant, "message", env);
  const name = fileName(input.name);
  const type = mediaType(input.mediaType);
  const bytes = decodeBase64(input.contentBase64);
  if (bytes.length > BRIDGE_FILE_MAX_BYTES) fail("bridge_file_too_large", 413);
  const digest = sha256(bytes);
  if (input.sha256 !== undefined && input.sha256 !== digest) fail("bridge_file_checksum_mismatch");
  const stored = await materializeSandboxArtifact({ thread, filename: name, buffer: bytes, sha256: digest, env });
  const sent = await sendBridgeMessage(threadId, {
    text: input.text,
    requestId: input.requestId,
    deliverToWhatsApp: input.deliverToWhatsApp,
    attachments: [{ path: stored.path, name, filename: name, mimetype: type, size: bytes.length }],
  }, principal, env, options);
  const message = await getThreadMessage(threadId, sent.messageId, env);
  const attachment = (message?.attachments || []).find((entry) => entry?.path === stored.path || entry?.saved_path === stored.path);
  if (!attachment?.id) fail("bridge_file_not_attached", 500);
  return { ...sent, file: { ...describe(message, attachment, bytes), media_type: type } };
}

async function visibleMessages(threadId, env) {
  return (await listThreadMessages(threadId, env)).filter(bridgeMessageVisible);
}

// Files of one thread the assistant may read, newest first. `readable` is
// false when the owner's encryption policy keeps the plaintext from it.
export async function listBridgeFiles(threadId, principal, env = process.env) {
  const grant = await authorization(principal, env);
  const thread = await target(threadId, grant, "observe", env);
  const messages = await visibleMessages(threadId, env);
  const files = [];
  for (const message of [...messages].reverse()) {
    for (const attachment of Array.isArray(message.attachments) ? message.attachments : []) {
      if (files.length >= BRIDGE_FILE_LIST_LIMIT) break;
      if (!attachment?.id || attachment.downloadable === false) continue;
      const resolved = await resolveStoredThreadAttachment({ thread, messages: [message], attachmentId: attachment.id, env });
      if (!resolved.allowed) continue;
      const bytes = await fs.readFile(resolved.path).catch(() => null);
      if (!bytes) continue;
      files.push({ ...describe(message, attachment, bytes), readable: !(await encryptionRequired(thread, attachment, env)) && bytes.length <= BRIDGE_FILE_MAX_BYTES });
    }
  }
  await target(threadId, await authorization(principal, env), "observe", env);
  return { threadId, files, maxBytes: BRIDGE_FILE_MAX_BYTES };
}

// The exact bytes of one file of this thread (base64), with its name, media
// type, size and sha256. Another thread's file id is not found here.
export async function readBridgeFile(threadId, fileId, principal, env = process.env) {
  const grant = await authorization(principal, env);
  const thread = await target(threadId, grant, "observe", env);
  if (typeof fileId !== "string" || !/^[a-zA-Z0-9_.:-]{1,160}$/.test(fileId)) fail("bridge_file_not_found", 404);
  const resolved = await resolveStoredThreadAttachment({ thread, messages: await visibleMessages(threadId, env), attachmentId: fileId, env });
  if (!resolved.found || !resolved.allowed || resolved.attachment?.downloadable === false) fail("bridge_file_not_found", 404);
  const original = (resolved.message?.attachments || []).find((entry) => entry?.id === fileId) || resolved.attachment;
  if (await encryptionRequired(thread, original, env)) fail("attachment_encryption_required", 409);
  const stats = await fs.stat(resolved.path).catch(() => null);
  if (!stats?.isFile()) fail("bridge_file_not_found", 404);
  if (stats.size > BRIDGE_FILE_MAX_BYTES) fail("bridge_file_too_large", 413);
  const bytes = await fs.readFile(resolved.path);
  if (bytes.length > BRIDGE_FILE_MAX_BYTES) fail("bridge_file_too_large", 413);
  await target(threadId, await authorization(principal, env), "observe", env);
  return { threadId, ...describe(resolved.message, original, bytes), content_base64: bytes.toString("base64") };
}
