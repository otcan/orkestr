// Optional malware scan of files a connected assistant sends into a thread
// over the thread bridge (send_file, finish_file_upload), with the host's
// ClamAV daemon (clamd, INSTREAM). Off unless the operator sets
// ORKESTR_BRIDGE_FILE_SCAN=clamd; the socket is ORKESTR_CLAMD_SOCKET (a unix
// socket path, default /var/run/clamav/clamd.ctl) or tcp:<host>:<port>.
//
// When on, a file is stored or sent only after clamd answered "OK" for its
// exact bytes: a match refuses it (bridge_file_rejected_by_scan, 422) and is
// recorded as an event with the signature name only; a scanner that cannot be
// reached, times out or answers anything else refuses it too
// (bridge_file_scan_unavailable, 503): on doubt, nothing goes through. The
// bytes are streamed in chunks (a file is read from disk, never whole). The
// owner-ticked file permission stays the main control; this is defence in
// depth and needs current signatures on the host (freshclam).
import { constants as fsConstants } from "node:fs";
import fs from "node:fs/promises";
import net from "node:net";
import { appendEvent } from "../../storage/src/store.js";

const CHUNK = 64 * 1024;
const fail = (code, statusCode) => { throw Object.assign(new Error(code), { statusCode }); };

export function bridgeFileScanEnabled(env = process.env) {
  return String(env.ORKESTR_BRIDGE_FILE_SCAN || "").trim().toLowerCase() === "clamd";
}

function connectOptions(env) {
  const target = String(env.ORKESTR_CLAMD_SOCKET || "/var/run/clamav/clamd.ctl").trim();
  const tcp = /^tcp:([^:]+):(\d{1,5})$/.exec(target);
  return tcp ? { host: tcp[1], port: Number(tcp[2]) } : { path: target };
}

// clamd's answer for one stream ("stream: OK", "stream: <name> FOUND", ...).
function clamdScan(chunks, env) {
  const timeoutMs = Math.max(1000, Math.min(Number(env.ORKESTR_CLAMD_TIMEOUT_MS) || 30_000, 300_000));
  return new Promise((resolve, reject) => {
    const socket = net.connect(connectOptions(env));
    let answer = "";
    let settled = false;
    const done = (error, value) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      if (error) reject(error); else resolve(value);
    };
    socket.setTimeout(timeoutMs, () => done(new Error("clamd_timeout")));
    socket.on("error", (error) => done(error));
    socket.on("data", (data) => {
      answer += data.toString("utf8");
      if (answer.length > 4096) done(new Error("clamd_answer_too_long"));
      if (answer.includes("\0")) done(null, answer.slice(0, answer.indexOf("\0")).trim());
    });
    socket.on("end", () => done(null, answer.replace(/\0+$/, "").trim()));
    socket.on("connect", async () => {
      try {
        socket.write("zINSTREAM\0");
        for await (const chunk of chunks()) {
          const length = Buffer.alloc(4);
          length.writeUInt32BE(chunk.length, 0);
          if (!socket.write(Buffer.concat([length, chunk]))) await new Promise((r) => socket.once("drain", r));
        }
        socket.write(Buffer.alloc(4));
      } catch (error) {
        done(error);
      }
    });
  });
}

async function* bufferChunks(buffer) {
  for (let offset = 0; offset < buffer.length; offset += CHUNK) yield buffer.subarray(offset, offset + CHUNK);
}

async function* fileChunks(filePath) {
  const handle = await fs.open(filePath, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW || 0));
  try {
    const chunk = Buffer.alloc(CHUNK);
    for (let position = 0; ;) {
      const { bytesRead } = await handle.read(chunk, 0, chunk.length, position);
      if (!bytesRead) return;
      position += bytesRead;
      yield Buffer.from(chunk.subarray(0, bytesRead));
    }
  } finally {
    await handle.close();
  }
}

// Scan `buffer` or the file at `filePath`; returns { scanned: false } when off,
// { scanned: true } when clean, and throws otherwise.
export async function scanBridgeFile({ buffer = null, filePath = "", threadId = "", grantId = "", env = process.env } = {}) {
  if (!bridgeFileScanEnabled(env)) return { scanned: false };
  let answer = "";
  try {
    answer = await clamdScan(() => (buffer ? bufferChunks(buffer) : fileChunks(filePath)), env);
  } catch {
    fail("bridge_file_scan_unavailable", 503);
  }
  if (/^stream: OK$/.test(answer)) return { scanned: true };
  const found = /^stream: (.{1,200}) FOUND$/.exec(answer);
  if (found) {
    await appendEvent({ type: "thread_bridge_file_scan_rejected", threadId: String(threadId), grantId: String(grantId),
      signature: found[1].replace(/[^\w.:-]/g, "_").slice(0, 120) }, env).catch(() => {});
    fail("bridge_file_rejected_by_scan", 422);
  }
  fail("bridge_file_scan_unavailable", 503);
}
