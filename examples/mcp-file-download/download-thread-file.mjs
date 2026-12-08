#!/usr/bin/env node
// Download one file of an Orkestr thread over the thread bridge's MCP tools
// (read_thread_file in ranges), resumable, and verified before it appears.
//
// As a library:
//
//   import { downloadThreadFile } from "./download-thread-file.mjs";
//   const result = await downloadThreadFile({
//     callTool,                 // async (name, args) => ({ value }) or ({ error: "<code>" })
//     threadId, fileId,         // from list_thread_files
//     destination: "report.pdf",
//   });
//   // { path, size, sha256, calls, resumedFrom }
//
// `callTool` returns the tool's structuredContent as { value }, or the tool's
// error code as { error } (a definitive answer from the server). It throws
// for anything else (network, HTTP status, JSON-RPC error): that counts as an
// interruption and the download can be resumed.
//
// From the command line (the server's MCP endpoint and an access token for a
// connection whose grant includes file access):
//
//   ORKESTR_MCP_TOKEN=... node download-thread-file.mjs \
//     --url https://orkestr.example/mcp --thread <thread_id> --file <file_id> --out report.pdf
//
// How it works:
// - The first range (offset 0) pins the file's size and whole-file sha256.
//   Every later range is requested with expected_sha256 set to that pin, and
//   every answer must repeat the same size and sha256, start at the requested
//   offset and carry exactly `length` bytes (at most the requested length).
// - Bytes go to `<destination>.part` (created 0600, never through a symlink);
//   the pins are kept next to it in `<destination>.part.json`, written before
//   the first byte. Run the same download again to resume: it continues from
//   the end of the .part file with the same pins.
// - When the last range arrives, the .part file is synced, hashed again from
//   disk and compared with the pinned size and sha256. Only then is it moved to
//   the destination in one step (link: an existing destination is never
//   replaced unless overwrite is set, then rename), and the pin file removed.
// - An interruption keeps .part and .part.json for a resume
//   (download_interrupted). A definitive server answer (the file changed:
//   download_source_changed; or a refusal such as
//   attachment_encryption_required, bridge_files_not_granted,
//   bridge_file_not_found), an answer that breaks these rules
//   (download_protocol_error), or a failed final check
//   (download_verification_failed) removes both, so no partial or unverified
//   file is left and the destination is never touched.
// - One download per destination at a time; a .part file without its pin
//   file, or pins for another file, is refused and left alone
//   (download_state_mismatch).
import { createHash } from "node:crypto";
import { constants as fsConstants } from "node:fs";
import fs from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

export const MAX_RANGE_BYTES = 48 * 1024;
// The server's limit for ranged reads; a larger declared size is refused.
export const MAX_FILE_BYTES = 10 * 1024 * 1024;
// One HTTP answer: a 48 KiB range is 64 KiB of base64, carried twice (text
// and structuredContent) plus, for a whole small file, an embedded resource.
export const MAX_RESPONSE_BYTES = 512 * 1024;
const SHA256 = /^[0-9a-f]{64}$/;
const BASE64 = /^[A-Za-z0-9+/]*={0,2}$/;

export class DownloadError extends Error {
  constructor(code, detail = {}) {
    super(code);
    this.code = code;
    Object.assign(this, detail);
  }
}

async function exists(filePath) {
  return Boolean(await fs.lstat(filePath).catch(() => null));
}

async function removeState(partPath, statePath) {
  await fs.rm(partPath, { force: true });
  await fs.rm(statePath, { force: true });
}

async function writeState(statePath, state) {
  const temporary = `${statePath}.${process.pid}.tmp`;
  await fs.writeFile(temporary, JSON.stringify(state), { mode: 0o600, flag: "wx" });
  await fs.rename(temporary, statePath);
}

async function readState(statePath) {
  const text = await fs.readFile(statePath, "utf8").catch((error) => (error.code === "ENOENT" ? null : Promise.reject(error)));
  if (text === null) return null;
  let state;
  try { state = JSON.parse(text); } catch { throw new DownloadError("download_state_mismatch"); }
  if (state?.version !== 1 || !Number.isSafeInteger(state.size) || state.size < 1 || state.size > MAX_FILE_BYTES || !SHA256.test(String(state.sha256))) throw new DownloadError("download_state_mismatch");
  return state;
}

async function sha256OfFile(filePath) {
  const hash = createHash("sha256");
  const handle = await fs.open(filePath, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW || 0));
  try {
    const chunk = Buffer.alloc(64 * 1024);
    let size = 0;
    for (;;) {
      const { bytesRead } = await handle.read(chunk, 0, chunk.length, null);
      if (!bytesRead) break;
      hash.update(chunk.subarray(0, bytesRead));
      size += bytesRead;
    }
    return { size, sha256: hash.digest("hex") };
  } finally {
    await handle.close();
  }
}

// The bytes of one answer, or null when anything about it is off: numbers
// must be safe integers in range (size at most 10 MiB, the range inside it and
// no longer than asked), eof a boolean that matches, sha256 64 hex digits, and
// content canonical padded base64 whose length fits the range before it is
// decoded.
function rangeBytes(value, offset, length) {
  if (!value || typeof value !== "object") return null;
  const { size, length: got, eof, sha256, content_base64: text } = value;
  if (!Number.isSafeInteger(size) || size < 1 || size > MAX_FILE_BYTES) return null;
  if (value.offset !== offset || !Number.isSafeInteger(got) || got < 1 || got > length || offset + got > size) return null;
  if (typeof eof !== "boolean" || eof !== (offset + got === size)) return null;
  if (typeof sha256 !== "string" || !SHA256.test(sha256)) return null;
  if (typeof text !== "string" || text.length !== 4 * Math.ceil(got / 3) || !BASE64.test(text)) return null;
  const bytes = Buffer.from(text, "base64");
  if (bytes.length !== got || bytes.toString("base64") !== text) return null;
  return bytes;
}

export async function downloadThreadFile({
  callTool, threadId, fileId, destination, length = MAX_RANGE_BYTES,
  expectedSha256 = "", expectedSize = 0, overwrite = false, onProgress = () => {},
} = {}) {
  if (typeof callTool !== "function" || !threadId || !fileId || !destination) throw new TypeError("callTool, threadId, fileId and destination are required");
  if (!Number.isSafeInteger(length) || length < 1 || length > MAX_RANGE_BYTES) throw new RangeError(`length must be 1..${MAX_RANGE_BYTES}`);
  if (expectedSha256 && !SHA256.test(expectedSha256)) throw new TypeError("expectedSha256 must be 64 lower-case hex digits");
  const target = path.resolve(destination);
  const partPath = `${target}.part`;
  const statePath = `${target}.part.json`;
  if (!overwrite && await exists(target)) throw new DownloadError("download_destination_exists");

  // Resume or start.
  let state = await readState(statePath);
  let offset = 0;
  let resumedFrom = 0;
  const partStats = await fs.lstat(partPath).catch(() => null);
  if (state) {
    if (state.threadId !== threadId || state.fileId !== fileId ||
        (expectedSha256 && expectedSha256 !== state.sha256) || (expectedSize && expectedSize !== state.size)) throw new DownloadError("download_state_mismatch");
    if (partStats && (!partStats.isFile() || partStats.size > state.size)) throw new DownloadError("download_state_mismatch");
    offset = partStats ? partStats.size : 0;
    resumedFrom = offset;
  } else if (partStats) {
    throw new DownloadError("download_state_mismatch");
  }

  let calls = 0;
  let handle = null;
  // A definitive failure: nothing partial or unverified stays behind.
  const abandon = async (code, detail = {}) => {
    await handle?.close().catch(() => {});
    handle = null;
    await removeState(partPath, statePath);
    return new DownloadError(code, detail);
  };
  try {
    if (state) handle = await fs.open(partPath, fsConstants.O_WRONLY | fsConstants.O_CREAT | (fsConstants.O_NOFOLLOW || 0), 0o600);
    for (;;) {
      if (state && offset >= state.size) break;
      const pinned = state?.sha256 || expectedSha256;
      let answer;
      try {
        answer = await callTool("read_thread_file", { thread_id: threadId, file_id: fileId, offset, length, ...(pinned ? { expected_sha256: pinned } : {}) });
        calls += 1;
      } catch (error) {
        throw new DownloadError("download_interrupted", { offset, cause: error });
      }
      if (answer?.error) {
        throw await abandon(answer.error === "bridge_file_changed" ? "download_source_changed" : answer.error, { offset });
      }
      const value = answer?.value;
      const bytes = rangeBytes(value, offset, length);
      if (!bytes) throw await abandon("download_protocol_error", { offset });
      const size = value.size;
      if (!state) {
        // First range: pin size and checksum before the first byte is kept.
        if ((expectedSha256 && value.sha256 !== expectedSha256) || (expectedSize && size !== expectedSize)) throw await abandon("download_source_changed", { offset });
        state = { version: 1, threadId, fileId, size, sha256: value.sha256, name: String(value.name || ""), mediaType: String(value.media_type || "") };
        await writeState(statePath, state);
        handle = await fs.open(partPath, fsConstants.O_WRONLY | fsConstants.O_CREAT | fsConstants.O_EXCL | (fsConstants.O_NOFOLLOW || 0), 0o600);
      } else if (size !== state.size || value.sha256 !== state.sha256) {
        throw await abandon("download_source_changed", { offset });
      }
      await handle.write(bytes, 0, bytes.length, offset);
      offset += bytes.length;
      onProgress({ offset, size: state.size, calls });
    }
    await handle.sync();
    await handle.close();
    handle = null;
  } catch (error) {
    await handle?.close().catch(() => {});
    throw error;
  }

  // Verify what is on disk, then move it into place in one step.
  const check = await sha256OfFile(partPath);
  if (check.size !== state.size || check.sha256 !== state.sha256) throw await abandon("download_verification_failed");
  if (overwrite) {
    await fs.rename(partPath, target);
  } else {
    try {
      await fs.link(partPath, target);
    } catch (error) {
      if (error.code === "EEXIST") throw new DownloadError("download_destination_exists");
      throw error;
    }
    await fs.rm(partPath);
  }
  const directory = await fs.open(path.dirname(target), fsConstants.O_RDONLY).catch(() => null);
  await directory?.sync().catch(() => {});
  await directory?.close();
  await fs.rm(statePath, { force: true });
  return { path: target, size: state.size, sha256: state.sha256, name: state.name, mediaType: state.mediaType, calls, resumedFrom };
}

// MCP over HTTP (protocol 2026-07-28, one stateless request per call).
// Tool errors are answers; everything else throws (and can be resumed).
// - The URL must be https. Plain http is accepted only for a loopback host
//   (127.0.0.0/8, ::1, localhost) and only with allowLoopbackHttp, for local
//   development and tests; the bearer token never goes over cleartext to
//   another host. A URL with a user name or password is refused.
// - Redirects are never followed (the token is not sent anywhere else).
// - The answer is read as a stream and cut off past MAX_RESPONSE_BYTES (a
//   larger Content-Length is refused before reading). It must be JSON or an
//   event stream, and the JSON-RPC answer must carry this request's id.
// Errors name a fixed reason, never the token or the answer's content.
export function checkedEndpoint(url, { allowLoopbackHttp = false } = {}) {
  let parsed;
  try { parsed = new URL(url); } catch { throw new DownloadError("endpoint_invalid"); }
  if (parsed.username || parsed.password) throw new DownloadError("endpoint_invalid");
  if (parsed.protocol === "https:") return parsed;
  const host = parsed.hostname.replace(/^\[|\]$/g, "");
  const loopback = host === "localhost" || host === "::1" || /^127(\.\d{1,3}){3}$/.test(host);
  if (parsed.protocol === "http:" && loopback && allowLoopbackHttp) return parsed;
  throw new DownloadError("endpoint_not_https");
}

async function boundedText(response, max) {
  const declared = Number(response.headers.get("content-length"));
  if (Number.isFinite(declared) && declared > max) {
    await response.body?.cancel().catch(() => {});
    throw new Error("response_too_large");
  }
  if (!response.body) return "";
  const reader = response.body.getReader();
  const chunks = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > max) {
      await reader.cancel().catch(() => {});
      throw new Error("response_too_large");
    }
    chunks.push(Buffer.from(value));
  }
  return Buffer.concat(chunks, size).toString("utf8");
}

// The JSON-RPC answer with this id from an event stream (data lines of one
// event are joined with newlines).
function fromEventStream(text, id) {
  for (const event of text.split(/\r?\n\r?\n/)) {
    const data = event.split(/\r?\n/).filter((line) => line.startsWith("data:")).map((line) => line.slice(5).replace(/^ /, "")).join("\n");
    if (!data) continue;
    let message;
    try { message = JSON.parse(data); } catch { continue; }
    if (message?.id === id) return message;
  }
  throw new Error("response_invalid");
}

export function httpToolCaller({ url, token, fetchImpl = fetch, protocolVersion = "2026-07-28", timeoutMs = 60_000, allowLoopbackHttp = false, maxResponseBytes = MAX_RESPONSE_BYTES }) {
  const endpoint = checkedEndpoint(url, { allowLoopbackHttp });
  if (typeof token !== "string" || !token || /[\r\n]/.test(token)) throw new DownloadError("token_invalid");
  let id = 0;
  return async (name, args) => {
    id += 1;
    const response = await fetchImpl(endpoint, {
      method: "POST",
      redirect: "manual",
      headers: {
        "content-type": "application/json",
        accept: "application/json, text/event-stream",
        authorization: `Bearer ${token}`,
        "mcp-protocol-version": protocolVersion,
        "mcp-method": "tools/call",
        "mcp-name": name,
      },
      body: JSON.stringify({ jsonrpc: "2.0", id, method: "tools/call", params: { name, arguments: args,
        _meta: { "io.modelcontextprotocol/protocolVersion": protocolVersion, "io.modelcontextprotocol/clientCapabilities": {} } } }),
      signal: AbortSignal.timeout(timeoutMs),
    });
    if (response.type === "opaqueredirect" || (response.status >= 300 && response.status < 400)) {
      await response.body?.cancel().catch(() => {});
      throw new Error("redirect_refused");
    }
    if (!response.ok) {
      await response.body?.cancel().catch(() => {});
      throw new Error(`http_${response.status}`);
    }
    const type = (response.headers.get("content-type") || "").toLowerCase();
    const stream = type.startsWith("text/event-stream");
    if (!stream && !type.startsWith("application/json")) {
      await response.body?.cancel().catch(() => {});
      throw new Error("response_invalid");
    }
    const text = await boundedText(response, maxResponseBytes);
    let json;
    try { json = stream ? fromEventStream(text, id) : JSON.parse(text); } catch { throw new Error("response_invalid"); }
    if (!json || json.id !== id) throw new Error("response_invalid");
    if (json.error || !json.result) throw new Error("jsonrpc_error");
    if (json.result.isError) {
      let code = "tool_error";
      try { code = JSON.parse(json.result.content[0].text).error || code; } catch {}
      return { error: /^[a-z0-9_]{1,64}$/.test(String(code)) ? code : "tool_error" };
    }
    return { value: json.result.structuredContent };
  };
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
  if (!args.url || !args.thread || !args.file || !args.out || !token) {
    process.stderr.write("usage: ORKESTR_MCP_TOKEN=... download-thread-file.mjs --url <https mcp url> --thread <thread_id> --file <file_id> --out <path> [--length <bytes>] [--sha256 <hex>] [--overwrite yes] [--allow-loopback-http yes]\n");
    process.exit(2);
  }
  const started = Date.now();
  try {
    const result = await downloadThreadFile({
      callTool: httpToolCaller({ url: args.url, token, allowLoopbackHttp: args["allow-loopback-http"] === "yes" }),
      threadId: args.thread, fileId: args.file, destination: args.out,
      length: args.length ? Number(args.length) : MAX_RANGE_BYTES,
      expectedSha256: args.sha256 || "", overwrite: args.overwrite === "yes",
    });
    process.stdout.write(`${JSON.stringify({ ok: true, path: result.path, size: result.size, sha256: result.sha256, calls: result.calls, resumedFrom: result.resumedFrom, ms: Date.now() - started })}\n`);
  } catch (error) {
    // A fixed reason for an interruption (redirect_refused, http_401, ...),
    // never a message that could carry content.
    const reason = String(error.cause?.message || "");
    process.stdout.write(`${JSON.stringify({ ok: false, error: error.code || "download_failed", offset: error.offset, ...(/^[a-z0-9_]{1,40}$/.test(reason) ? { reason } : {}) })}\n`);
    process.exit(1);
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] || "").href) await main();
