#!/usr/bin/env node
// Send one file (up to 10 MiB) with a message to an Orkestr thread's agent
// over the thread bridge's MCP tools: begin_file_upload, put_file_chunk (48 KiB
// chunks), finish_file_upload. The server checks every chunk, hashes the whole
// file before it is attached, and dispatches the message once.
//
// As a library:
//
//   import { uploadThreadFile } from "./upload-thread-file.mjs";
//   const result = await uploadThreadFile({ callTool, threadId, filePath: "report.pdf", text: "Please review." });
//   // { uploadId, messageId, fileId, size, sha256, calls, duplicate }
//
// `callTool(name, args)` returns { value } or { error: "<code>" } and throws on
// transport failures (see ../mcp-file-download/download-thread-file.mjs,
// httpToolCaller: https only, no redirects, bounded answers).
//
// From the command line:
//
//   ORKESTR_MCP_TOKEN=... node upload-thread-file.mjs --url https://orkestr.example/mcp \
//     --thread <thread_id> --in report.pdf --text "Please review the attached report."
//
// An interruption (network, HTTP) fails with upload_interrupted and prints the
// upload_id; run the same command with --upload-id <id> to continue: chunks
// the server already has are accepted again as no-ops, and finish sends the
// message once. If the server had already finished the upload (only its
// answer was lost), the resume skips the chunks and gets that finish's
// original receipt: the same message, no second dispatch. The file is read in 48 KiB pieces (never whole into memory);
// its sha256 is computed first and the server refuses the upload if the bytes
// it received do not match (for example when the file changed meanwhile).
import { createHash } from "node:crypto";
import { constants as fsConstants } from "node:fs";
import fs from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { httpToolCaller } from "../mcp-file-download/download-thread-file.mjs";

export const MAX_UPLOAD_BYTES = 10 * 1024 * 1024;
const UPLOAD_ID = /^upl_[0-9a-f]{32}$/;

export class UploadError extends Error {
  constructor(code, detail = {}) {
    super(code);
    this.code = code;
    Object.assign(this, detail);
  }
}

async function openRegularFile(filePath) {
  const handle = await fs.open(filePath, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW || 0)).catch(() => null);
  if (!handle) throw new UploadError("upload_source_unreadable");
  const stats = await handle.stat();
  if (!stats.isFile()) {
    await handle.close();
    throw new UploadError("upload_source_unreadable");
  }
  if (stats.size < 1 || stats.size > MAX_UPLOAD_BYTES) {
    await handle.close();
    throw new UploadError("upload_source_size");
  }
  return { handle, size: stats.size };
}

async function digest(handle, size) {
  const hash = createHash("sha256");
  const chunk = Buffer.alloc(64 * 1024);
  for (let position = 0; position < size;) {
    const { bytesRead } = await handle.read(chunk, 0, Math.min(chunk.length, size - position), position);
    if (!bytesRead) throw new UploadError("upload_source_changed");
    hash.update(chunk.subarray(0, bytesRead));
    position += bytesRead;
  }
  return hash.digest("hex");
}

export async function uploadThreadFile({ callTool, threadId, filePath, text, name = "", mediaType = "", uploadId = "", deliverToWhatsApp = false, onProgress = () => {} } = {}) {
  if (typeof callTool !== "function" || !threadId || !filePath || typeof text !== "string" || !text.trim()) throw new TypeError("callTool, threadId, filePath and text are required");
  if (uploadId && !UPLOAD_ID.test(uploadId)) throw new TypeError("uploadId must look like upl_<32 hex>");
  const { handle, size } = await openRegularFile(filePath);
  let calls = 0;
  let current = uploadId;
  const invoke = async (tool, args) => {
    let answer;
    try {
      answer = await callTool(tool, args);
      calls += 1;
    } catch (error) {
      throw new UploadError("upload_interrupted", { uploadId: current, cause: error });
    }
    if (answer?.error) throw new UploadError(answer.error, { uploadId: current });
    return answer.value || {};
  };
  try {
    const sha256 = await digest(handle, size);
    let chunkSize;
    let chunks;
    if (!current) {
      const started = await invoke("begin_file_upload", { thread_id: threadId, file_name: name || path.basename(filePath), ...(mediaType ? { media_type: mediaType } : {}), size, sha256 });
      if (!UPLOAD_ID.test(String(started.upload_id)) || !Number.isSafeInteger(started.chunk_size) || started.chunk_size < 1 ||
          started.chunks !== Math.ceil(size / started.chunk_size)) throw new UploadError("upload_protocol_error");
      current = started.upload_id;
      chunkSize = started.chunk_size;
      chunks = started.chunks;
    } else {
      // Resume: the server's chunk size is fixed (48 KiB); chunks it already
      // has are accepted again as no-ops.
      chunkSize = 48 * 1024;
      chunks = Math.ceil(size / chunkSize);
    }
    const resuming = Boolean(uploadId);
    const buffer = Buffer.alloc(chunkSize);
    for (let index = 0; index < chunks; index += 1) {
      const length = Math.min(chunkSize, size - index * chunkSize);
      const { bytesRead } = await handle.read(buffer, 0, length, index * chunkSize);
      if (bytesRead !== length) throw new UploadError("upload_source_changed", { uploadId: current });
      const piece = buffer.subarray(0, length);
      let answer;
      try {
        answer = await invoke("put_file_chunk", { thread_id: threadId, upload_id: current, index, content_base64: piece.toString("base64"),
          sha256: createHash("sha256").update(piece).digest("hex") });
      } catch (error) {
        // Resuming an upload the server already finished (the answer to the
        // earlier finish was lost): no more chunks; the finish below is
        // idempotent and returns that original receipt, checked as usual.
        // Any other refusal stands, and a new upload is never started.
        if (resuming && error.code === "bridge_upload_finished") break;
        throw error;
      }
      await onProgress({ uploadId: current, index, chunks, received: answer.received });
    }
    const done = await invoke("finish_file_upload", { thread_id: threadId, upload_id: current, text, deliver_to_whatsapp: deliverToWhatsApp });
    if ((done.upload_id !== undefined && done.upload_id !== current) || done.file?.sha256 !== sha256 || done.file?.size !== size) {
      throw new UploadError("upload_protocol_error", { uploadId: current });
    }
    return { uploadId: current, messageId: done.messageId, fileId: done.file.file_id, size, sha256, calls, duplicate: done.duplicate === true };
  } finally {
    await handle.close().catch(() => {});
  }
}

function cliArguments(argv) {
  const out = {};
  for (let index = 0; index < argv.length; index += 2) {
    const key = argv[index];
    if (!key?.startsWith("--") || argv[index + 1] === undefined) throw new Error(`unexpected argument ${key}`);
    out[key.slice(2)] = argv[index + 1];
  }
  return out;
}

async function main() {
  const args = cliArguments(process.argv.slice(2));
  const token = process.env.ORKESTR_MCP_TOKEN || "";
  if (!args.url || !args.thread || !args.in || !args.text || !token) {
    process.stderr.write("usage: ORKESTR_MCP_TOKEN=... upload-thread-file.mjs --url <https mcp url> --thread <thread_id> --in <file> --text <message> [--name <file name>] [--media-type <type>] [--upload-id <id to resume>] [--allow-loopback-http yes]\n");
    process.exit(2);
  }
  const started = Date.now();
  let uploadId = args["upload-id"] || "";
  try {
    const result = await uploadThreadFile({
      callTool: httpToolCaller({ url: args.url, token, allowLoopbackHttp: args["allow-loopback-http"] === "yes" }),
      threadId: args.thread, filePath: args.in, text: args.text, name: args.name || "", mediaType: args["media-type"] || "", uploadId,
      onProgress: (progress) => { uploadId = progress.uploadId; },
    });
    process.stdout.write(`${JSON.stringify({ ok: true, upload_id: result.uploadId, message_id: result.messageId, file_id: result.fileId, size: result.size, sha256: result.sha256, calls: result.calls, duplicate: result.duplicate, ms: Date.now() - started })}\n`);
  } catch (error) {
    const reason = String(error.cause?.message || "");
    process.stdout.write(`${JSON.stringify({ ok: false, error: error.code || "upload_failed", ...(error.uploadId || uploadId ? { upload_id: error.uploadId || uploadId } : {}), ...(/^[a-z0-9_]{1,40}$/.test(reason) ? { reason } : {}) })}\n`);
    process.exit(1);
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] || "").href) await main();
