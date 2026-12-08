// Uploads the files of one delegated inbound message to a remote runtime that
// advertises `attachmentUpload`. Only files V1 already accepted for this thread
// are read; local paths never leave this process. Any file that cannot be
// forwarded fails the whole forward visibly instead of silently dropping it.
//
// The adapter's protocol is one bounded JSON request per file (contentBase64),
// so each file is held in memory while it is sent. To keep that bounded:
// every file's path policy and size are checked first, from its metadata, and
// the batch is refused (whatsapp_remote_attachment_too_large) before any byte
// is read when the sizes add up to more than REMOTE_ATTACHMENT_MAX_BYTES. Then
// the files are sent one at a time: each is read with
// readSandboxArtifactSource bounded to the size seen in the preflight (no
// symlink; a file that grew or changed is refused), hashed, encoded and
// posted, so at most one file's bytes, its base64 text and its request body
// are held at once. The adapter's receipt must name an upload id, the same
// sha256 and, when it reports one (the delegated adapter does), the same size.
import crypto from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { classifyThreadAttachmentPath, isRemoteThreadAttachmentDescriptor } from "../../core/src/thread-attachments.js";
import { readSandboxArtifactSource } from "../../core/src/thread-sandbox-artifacts.js";

export const REMOTE_ATTACHMENT_MAX_FILES = 8;
export const REMOTE_ATTACHMENT_MAX_BYTES = 16 * 1024 * 1024;
const mediaTypePattern = /^[A-Za-z0-9!#$&^_.+-]+\/[A-Za-z0-9!#$&^_.+-]+$/;

function pickString(...values) {
  for (const value of values) {
    const text = String(value || "").trim();
    if (text) return text;
  }
  return "";
}

function refuse(code) {
  const error = new Error(code);
  error.statusCode = 422;
  return error;
}

export function remoteAttachmentFilename(value = "") {
  let name = path.basename(String(value || "")).replace(/[\u0000-\u001f\u007f/\\:]/g, "_").trim();
  if (!name || name === "." || name === "..") name = "attachment";
  while (Buffer.byteLength(name) > 255) name = name.slice(0, -1);
  return name;
}

export function remoteAttachmentMediaType(value = "") {
  const type = pickString(value).split(";")[0].trim();
  return type.length <= 127 && mediaTypePattern.test(type) ? type : "application/octet-stream";
}

// `expected` (thread-bridge files): [{ size, sha256 }] per local attachment,
// in order; a file whose size or sha256 differs is refused before it is sent
// (whatsapp_remote_attachment_changed). `onUploaded` counts accepted uploads.
export async function uploadRemoteInputAttachments({ thread, message, post, env = process.env, expected = null, onUploaded = () => {} } = {}) {
  const attachments = (Array.isArray(message?.attachments) ? message.attachments : [])
    .filter((attachment) => !isRemoteThreadAttachmentDescriptor(attachment));
  if (!attachments.length) return [];
  if (attachments.length > REMOTE_ATTACHMENT_MAX_FILES) throw refuse("whatsapp_remote_attachment_count");
  if (expected && expected.length !== attachments.length) throw refuse("whatsapp_remote_attachment_changed");
  // Preflight from metadata only: policy, regular file, and the total size.
  const planned = [];
  let total = 0;
  for (const attachment of attachments) {
    if (attachment?.encrypted === true) throw refuse("whatsapp_remote_attachment_encrypted");
    const filePath = pickString(attachment.path, attachment.saved_path, attachment.filePath, attachment.localPath);
    if (!filePath) throw refuse("whatsapp_remote_attachment_unavailable");
    const realPath = await fs.realpath(filePath).catch(() => "");
    const policy = realPath ? classifyThreadAttachmentPath(realPath, { thread, env }) : { ok: false };
    if (!policy.ok) throw refuse("whatsapp_remote_attachment_unavailable");
    const stats = await fs.stat(realPath).catch(() => null);
    if (!stats?.isFile()) throw refuse("whatsapp_remote_attachment_unavailable");
    if (expected && stats.size !== expected[planned.length].size) throw refuse("whatsapp_remote_attachment_changed");
    total += stats.size;
    if (total > REMOTE_ATTACHMENT_MAX_BYTES) throw refuse("whatsapp_remote_attachment_too_large");
    planned.push({ attachment, realPath, size: stats.size, expected: expected ? expected[planned.length] : null });
  }
  // One file at a time, each read bounded to its preflight size.
  const references = [];
  for (const { attachment, realPath, size, expected: want } of planned) {
    const source = await readSandboxArtifactSource(realPath, size);
    if (!source.ok || source.buffer.length !== size) throw refuse("whatsapp_remote_attachment_unavailable");
    const digest = crypto.createHash("sha256").update(source.buffer).digest("hex");
    if (want && digest !== want.sha256) throw refuse("whatsapp_remote_attachment_changed");
    const body = {
      publicMessageId: message.id,
      filename: remoteAttachmentFilename(pickString(attachment.filename, attachment.name, path.basename(realPath))),
      mediaType: remoteAttachmentMediaType(pickString(attachment.mimetype, attachment.type)),
      size,
      sha256: digest,
      contentBase64: source.buffer.toString("base64"),
    };
    const payload = await post(body);
    const upload = payload?.upload || {};
    const uploadId = typeof upload.uploadId === "string" ? upload.uploadId : "";
    if (!uploadId || uploadId.length > 256 || upload.sha256 !== body.sha256 || (upload.size !== undefined && upload.size !== size)) {
      throw refuse("whatsapp_remote_attachment_receipt");
    }
    references.push({ uploadId, sha256: body.sha256 });
    onUploaded(references.length);
  }
  return references;
}
