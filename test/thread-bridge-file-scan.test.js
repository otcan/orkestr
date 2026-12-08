// The optional clamd scan of files sent over the thread bridge (send_file and
// finish_file_upload), against a synthetic clamd that speaks the INSTREAM
// protocol on a unix socket. No real ClamAV, no real malware: the fake
// "finds" a fixed synthetic marker.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { createThread, listThreadMessages, updateThread } from "../packages/core/src/threads.js";
import { dataPaths } from "../packages/storage/src/paths.js";
import { createUser } from "../packages/core/src/users.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { resetBridgeUploadRateLimitsForTest } from "../packages/core/src/thread-bridge-uploads.js";
import { listEvents } from "../packages/storage/src/store.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";

const VERSION = "2026-07-28";
const MARKER = "SYNTHETIC-SCAN-MATCH";
const principal = { kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] };
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

// A clamd stand-in: zINSTREAM, <len><bytes>..., <0>; answers "stream: OK" or
// "stream: Synthetic.Marker FOUND" (NUL-terminated).
async function fakeClamd(t, dir, { hold = false } = {}) {
  const socketPath = path.join(dir, "clamd.sock");
  const scans = [];
  // With `hold`, the answer waits until release(); `started` resolves when a
  // whole stream has arrived (the scan has begun).
  let release = () => {};
  const held = new Promise((resolve) => { release = resolve; });
  let started = () => {};
  const scanning = new Promise((resolve) => { started = resolve; });
  const server = net.createServer((socket) => {
    let buffer = Buffer.alloc(0);
    let commandSeen = false;
    const body = [];
    socket.on("data", (data) => {
      buffer = Buffer.concat([buffer, data]);
      if (!commandSeen) {
        const end = buffer.indexOf(0);
        if (end < 0) return;
        assert.equal(buffer.subarray(0, end).toString(), "zINSTREAM");
        buffer = buffer.subarray(end + 1);
        commandSeen = true;
      }
      while (buffer.length >= 4) {
        const length = buffer.readUInt32BE(0);
        if (length === 0) {
          const bytes = Buffer.concat(body);
          scans.push(bytes.length);
          started();
          const answer = bytes.includes(MARKER) ? "stream: Synthetic.Marker FOUND\0" : "stream: OK\0";
          if (hold) held.then(() => socket.end(answer)); else socket.end(answer);
          return;
        }
        if (buffer.length < 4 + length) return;
        body.push(buffer.subarray(4, 4 + length));
        buffer = buffer.subarray(4 + length);
      }
    });
  });
  await new Promise((resolve) => server.listen(socketPath, resolve));
  t.after(() => new Promise((resolve) => server.close(resolve)));
  return { socketPath, scans, release, scanning };
}

async function fixture(t, extraEnv = {}) {
  resetBridgeUploadRateLimitsForTest();
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-bridge-scan-"));
  const env = { ORKESTR_HOME: home, ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite", ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_AUTO_RUN_THREAD_INPUT: "0", ...extraEnv };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{ id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr",
    authMethod: "orkestr-oauth", enabled: true, expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", files: "all" }]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "thread-a", ownerUserId: "owner-a", name: "Project" }, env);
  t.after(async () => { await closeThreadMessageRegistryCache(); await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); });
  return { env, home };
}

let ids = 0;
async function call(env, name, args) {
  const body = { jsonrpc: "2.0", id: ++ids, method: "tools/call", params: { name, arguments: args, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
  const result = (await handleModernMcpRequest({ body, headers: { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": name }, principal, env })).body.result;
  return result.isError ? { error: JSON.parse(result.content[0].text).error } : { value: result.structuredContent };
}

const artifacts = async (home) => fs.readdir(path.join(home, "uploads", "thread-a", "artifacts")).catch(() => []);
const staged = async (home) => fs.readdir(path.join(home, "bridge-uploads")).catch(() => []);
const send = (env, bytes, name = "a.txt") => call(env, "send_file", { thread_id: "thread-a", text: "file", file_name: name, content_base64: bytes.toString("base64") });

async function upload(env, bytes) {
  const started = await call(env, "begin_file_upload", { thread_id: "thread-a", file_name: "big.bin", size: bytes.length, sha256: sha256(bytes) });
  for (let index = 0; index < started.value.chunks; index += 1) {
    await call(env, "put_file_chunk", { thread_id: "thread-a", upload_id: started.value.upload_id, index, content_base64: bytes.subarray(index * 49152, (index + 1) * 49152).toString("base64") });
  }
  return call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: started.value.upload_id, text: "here" });
}

test("off by default: no scanner is contacted", async (t) => {
  const { env, home } = await fixture(t);
  assert.equal((await send(env, Buffer.from(`clean ${MARKER}`))).error, undefined);
  assert.equal((await artifacts(home)).length, 1);
});

test("with clamd on, clean files go through, a match is refused and nothing is stored or sent", async (t) => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-clamd-"));
  t.after(() => fs.rm(dir, { recursive: true, force: true }));
  const clamd = await fakeClamd(t, dir);
  const { env, home } = await fixture(t, { ORKESTR_BRIDGE_FILE_SCAN: "clamd", ORKESTR_CLAMD_SOCKET: clamd.socketPath });
  assert.equal((await send(env, Buffer.from("a clean note"))).error, undefined);
  assert.equal((await send(env, Buffer.from(`prefix ${MARKER} suffix`), "bad.txt")).error, "bridge_file_rejected_by_scan");
  assert.equal((await artifacts(home)).length, 1, "only the clean file");
  // A chunked upload: the whole file is streamed to clamd at finish.
  const clean = Buffer.alloc(150_000, 1);
  assert.equal((await upload(env, clean)).error, undefined);
  const infected = Buffer.concat([Buffer.alloc(120_000, 2), Buffer.from(MARKER), Buffer.alloc(30_000, 3)]);
  assert.equal((await upload(env, infected)).error, "bridge_file_rejected_by_scan");
  // The rejected upload is removed; only the clean upload's finished record remains (no staged data).
  const left = await staged(home);
  assert.equal(left.length, 1);
  assert.deepEqual(await fs.readdir(path.join(home, "bridge-uploads", left[0])), ["meta.json"]);
  assert.equal((await artifacts(home)).length, 2, "clean upload kept, infected one not");
  assert.equal((await listThreadMessages("thread-a", env)).filter((message) => message.role === "user").length, 2);
  assert.ok(clamd.scans.includes(infected.length) && clamd.scans.includes(clean.length));
  const events = (await listEvents(env, 200)).filter((event) => event.type === "thread_bridge_file_scan_rejected");
  assert.equal(events.length, 2);
  assert.equal(events[0].signature, "Synthetic.Marker");
});

test("with clamd on but unreachable, files are refused (fail closed)", async (t) => {
  const { env, home } = await fixture(t, { ORKESTR_BRIDGE_FILE_SCAN: "clamd", ORKESTR_CLAMD_SOCKET: path.join(os.tmpdir(), "no-such-clamd.sock") });
  assert.equal((await send(env, Buffer.from("a clean note"))).error, "bridge_file_scan_unavailable");
  assert.deepEqual(await artifacts(home), []);
});

const grantFile = (extra = {}) => JSON.stringify([{ id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  enabled: true, expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", files: "all", ...extra }]);

test("send_file re-checks access, encryption and target after a scan that took a while, before storing", async (t) => {
  for (const [label, change, error] of [
    ["file access withdrawn during the scan", (env, home) => fs.writeFile(path.join(home, "thread-bridge-grants.json"), grantFile({ files: undefined })), "bridge_files_not_granted"],
    ["owner turns encryption on during the scan", (env) => fs.writeFile(dataPaths(env).attachmentEncryption,
      JSON.stringify({ version: 1, keys: [], policies: [{ ownerUserId: "owner-a", enabled: true, required: false }] })), "attachment_encryption_required"],
    ["thread delegated to a remote runtime during the scan", (env) => updateThread("thread-a", { binding: {
      connector: "whatsapp", chatId: "example-chat@g.us", responderAccountId: "example-account", remoteBackend: "example-backend",
      remoteThreadId: "example-remote-thread", remoteRuntimeEnabled: true, mirrorToWhatsApp: false } }, env), "bridge_file_target_changed"],
  ]) {
    const dir = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-clamd-held-"));
    t.after(() => fs.rm(dir, { recursive: true, force: true }));
    const clamd = await fakeClamd(t, dir, { hold: true });
    const { env, home } = await fixture(t, { ORKESTR_BRIDGE_FILE_SCAN: "clamd", ORKESTR_CLAMD_SOCKET: clamd.socketPath,
      ORKESTR_REMOTE_THREAD_BACKENDS_JSON: JSON.stringify({ "example-backend": { baseUrl: "http://adapter.example.test", token: "public-test-token", attachmentUpload: true } }) });
    const pending = send(env, Buffer.from(`a clean note (${label})`));
    await clamd.scanning;
    await change(env, home);
    clamd.release();
    assert.equal((await pending).error, error, label);
    assert.deepEqual(await artifacts(home), [], `${label}: no file stored`);
    assert.equal((await listThreadMessages("thread-a", env)).length, 0, `${label}: no message`);
  }
});

test("with a held scan and nothing changed, send_file succeeds and a retry returns the same message", async (t) => {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-clamd-held-"));
  t.after(() => fs.rm(dir, { recursive: true, force: true }));
  const clamd = await fakeClamd(t, dir, { hold: true });
  const { env, home } = await fixture(t, { ORKESTR_BRIDGE_FILE_SCAN: "clamd", ORKESTR_CLAMD_SOCKET: clamd.socketPath });
  const args = { thread_id: "thread-a", text: "file", file_name: "a.txt", content_base64: Buffer.from("same bytes").toString("base64"), request_id: "held-1" };
  const pending = call(env, "send_file", args);
  await clamd.scanning;
  clamd.release();
  const first = await pending;
  assert.equal(first.error, undefined, first.error);
  const again = await call(env, "send_file", args);
  assert.deepEqual([again.value.duplicate, again.value.messageId], [true, first.value.messageId]);
  assert.equal((await artifacts(home)).length, 1);
  assert.equal((await listThreadMessages("thread-a", env)).filter((message) => message.role === "user").length, 1);
});
