// Small files a delegated thread's remote runtime (Orkestr V2) returns in a
// reply, kept on the V1 side so the thread bridge can serve them (MCP
// read_thread_file). The adapter serves a reply file only until its delivery
// is acknowledged, so this runs when the reply is imported, before the
// acknowledgement. Only while the thread bridge is enabled; only files the
// reply declares at or under the bridge limit; the fetch itself is bounded by
// that limit and the digest the adapter declared is checked.
//
// The copy is recorded on the message as `bridgeReplyFiles[<attachment id>]`,
// so the remote descriptor itself stays unchanged (downloadable: false, no
// path) for every other consumer (WhatsApp relay, outbound staging) and only
// the bridge reads the copy.
import crypto from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { isRemoteThreadAttachmentDescriptor } from "../../core/src/thread-attachments.js";
import { materializeSandboxArtifact } from "../../core/src/thread-sandbox-artifacts.js";
import { updateThreadMessage } from "../../core/src/threads.js";
import { BRIDGE_FILE_MAX_BYTES } from "../../core/src/thread-bridge-files.js";
import { materializeRemoteWhatsAppAttachments } from "./whatsapp-remote-artifacts.js";

const SHA256 = /^[0-9a-f]{64}$/;
const FILENAME = /^[^/\\\0\r\n]{1,180}$/;

function wanted(attachment) {
  const size = Number(attachment?.size || 0);
  return Boolean(attachment?.id) && attachment.encrypted !== true &&
    isRemoteThreadAttachmentDescriptor(attachment) && size > 0 && size <= BRIDGE_FILE_MAX_BYTES;
}

async function keepOne({ thread, message, attachment, env, fetchImpl }) {
  const declared = String(attachment.sha256 || "");
  const filename = path.basename(String(attachment.filename || attachment.name || ""));
  if ((declared && !SHA256.test(declared)) || !FILENAME.test(filename) || filename.startsWith(".")) return null;
  const fetched = await materializeRemoteWhatsAppAttachments({ thread, message, attachments: [attachment],
    env: { ...env, ORKESTR_WHATSAPP_REMOTE_ATTACHMENT_MAX_BYTES: String(BRIDGE_FILE_MAX_BYTES) }, fetchImpl });
  const [staged] = fetched.attachments;
  if (!staged?.path || fetched.skipped.length) return null;
  try {
    const buffer = await fs.readFile(staged.path);
    const sha256 = crypto.createHash("sha256").update(buffer).digest("hex");
    if (!buffer.length || buffer.length > BRIDGE_FILE_MAX_BYTES || (declared && sha256 !== declared)) return null;
    const stored = await materializeSandboxArtifact({ thread, filename, buffer, sha256, env });
    return { id: String(attachment.id), path: stored.path, sha256, size: buffer.length };
  } finally {
    await fs.rm(staged.path, { force: true }).catch(() => {});
  }
}

export async function keepBridgeReplyFiles({ thread, message, env = process.env, fetchImpl = fetch } = {}) {
  if (env.ORKESTR_THREAD_BRIDGE_ENABLED !== "1" || String(message?.role || "") !== "assistant") return [];
  const attachments = Array.isArray(message.attachments) ? message.attachments : [];
  const existing = message.bridgeReplyFiles && typeof message.bridgeReplyFiles === "object" ? message.bridgeReplyFiles : {};
  const kept = [];
  for (const attachment of attachments.filter((entry) => wanted(entry) && !existing[entry.id])) {
    const copy = await keepOne({ thread, message, attachment, env, fetchImpl }).catch(() => null);
    if (copy) kept.push(copy);
  }
  if (!kept.length) return [];
  await updateThreadMessage(thread.id, message.id, {
    bridgeReplyFiles: { ...existing, ...Object.fromEntries(kept.map((copy) => [copy.id, { path: copy.path, sha256: copy.sha256, size: copy.size }])) },
  }, env);
  return kept;
}
