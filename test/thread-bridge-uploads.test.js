// Chunked uploads over the thread bridge (begin_file_upload, put_file_chunk,
// finish_file_upload) through the stateless MCP protocol handler, with
// synthetic files only.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { writeFileSync } from "node:fs";
import { createThread, listThreadMessages } from "../packages/core/src/threads.js";
import { createUser } from "../packages/core/src/users.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { dataPaths } from "../packages/storage/src/paths.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";
import { beginBridgeUpload, resetBridgeUploadRateLimitsForTest, sweepBridgeUploads } from "../packages/core/src/thread-bridge-uploads.js";
import { downloadThreadFile } from "../examples/mcp-file-download/download-thread-file.mjs";

const VERSION = "2026-07-28";
const CHUNK = 48 * 1024;
const MiB = 1024 * 1024;
const FLAG = "ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED";
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const who = (agent) => ({ kind: "delegated-agent", ownerUserId: "owner-a", agentId: agent, grantId: `grant-${agent}`, issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] });
const grantRecord = (agent, extra = {}) => ({ id: `grant-${agent}`, ownerUserId: "owner-a", agentId: agent, issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true,
  expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", files: "all", ...extra });
const ownerPolicy = (enabled) => JSON.stringify({ version: 1, revision: 1, keys: [],
  policies: [{ ownerUserId: "owner-a", enabled, required: false, revision: 1, updatedAt: "2026-12-08T00:00:00.000Z" }] });

async function fixture(t, { agents = ["a"], extraEnv = {}, threads = {} } = {}) {
  resetBridgeUploadRateLimitsForTest();
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-bridge-uploads-"));
  const env = { ORKESTR_HOME: home, ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite", ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_AUTO_RUN_THREAD_INPUT: "0", ...extraEnv };
  await writeGrants(home, agents.map((agent) => grantRecord(agent)));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "thread-a", ownerUserId: "owner-a", name: "Project", ...(threads["thread-a"] || {}) }, env);
  await createThread({ id: "thread-b", ownerUserId: "owner-a", name: "Other", ...(threads["thread-b"] || {}) }, env);
  t.after(async () => { await closeThreadMessageRegistryCache(); await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); });
  return { env, home };
}

const writeGrants = (home, grants) => fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify(grants));

let ids = 0;
async function call(env, name, args, principal = who("a")) {
  const body = { jsonrpc: "2.0", id: ++ids, method: "tools/call", params: { name, arguments: args, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
  const response = await handleModernMcpRequest({ body, headers: { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": name }, principal, env });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  const result = response.body.result;
  if (result.isError) return { error: JSON.parse(result.content[0].text).error, result };
  return { value: result.structuredContent, result };
}

function synthetic(size, seed = "upload") {
  const out = Buffer.alloc(size);
  for (let block = 0, offset = 0; offset < size; block += 1) offset += createHash("sha256").update(`${seed}-${block}`).digest().copy(out, offset);
  return out;
}

const chunkOf = (bytes, index) => bytes.subarray(index * CHUNK, Math.min(bytes.length, (index + 1) * CHUNK));
const staged = async (home) => (await fs.readdir(path.join(home, "bridge-uploads")).catch(() => [])).sort();
const userMessages = async (env, threadId = "thread-a") => (await listThreadMessages(threadId, env)).filter((message) => message.role === "user");

async function begin(env, bytes, { name = "input.pdf", threadId = "thread-a", principal, sha = sha256(bytes), media = "application/pdf" } = {}) {
  return call(env, "begin_file_upload", { thread_id: threadId, file_name: name, media_type: media, size: bytes.length, sha256: sha }, principal);
}

async function putChunks(env, uploadId, bytes, indexes, { threadId = "thread-a", principal } = {}) {
  const answers = [];
  for (const index of indexes) {
    answers.push(await call(env, "put_file_chunk", { thread_id: threadId, upload_id: uploadId, index, content_base64: chunkOf(bytes, index).toString("base64") }, principal));
  }
  return answers;
}

const all = (bytes) => [...Array(Math.ceil(bytes.length / CHUNK)).keys()];

test("a 2 MiB file is uploaded in 48 KiB chunks and reaches the thread byte for byte", async (t) => {
  const { env, home } = await fixture(t);
  const pdf = Buffer.concat([Buffer.from("%PDF-1.7\n"), synthetic(2 * MiB - 9)]);
  const started = await begin(env, pdf);
  assert.equal(started.error, undefined, started.error);
  assert.deepEqual([started.value.chunk_size, started.value.chunks, started.value.size, started.value.sha256], [CHUNK, 43, pdf.length, sha256(pdf)]);
  assert.match(started.value.upload_id, /^upl_[0-9a-f]{32}$/);
  const id = started.value.upload_id;
  // Staged privately, never named by a path.
  const dir = path.join(home, "bridge-uploads", id);
  assert.equal((await fs.stat(dir)).mode & 0o777, 0o700);
  assert.equal((await fs.stat(path.join(dir, "data.part"))).mode & 0o777, 0o600);
  assert.doesNotMatch(JSON.stringify(started.result), /bridge-uploads|\/tmp\//);
  // Chunks in reverse order; nothing is listed or sent before finish.
  const answers = await putChunks(env, id, pdf, all(pdf).reverse());
  assert.ok(answers.every((answer) => answer.error === undefined && answer.value.duplicate === false));
  assert.deepEqual([answers.at(-1).value.received, answers.at(-1).value.complete, answers.at(-2).value.complete], [43, true, false]);
  assert.deepEqual((await call(env, "list_thread_files", { thread_id: "thread-a" })).value.files, []);
  assert.equal((await userMessages(env)).length, 0);

  const finished = await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "Please summarise the attached report.", deliver_to_whatsapp: false });
  assert.equal(finished.error, undefined, finished.error);
  assert.equal(finished.value.duplicate, false);
  assert.deepEqual([finished.value.file.name, finished.value.file.size, finished.value.file.sha256, finished.value.file.role, finished.value.file.media_type],
    ["input.pdf", pdf.length, sha256(pdf), "user", "application/pdf"]);
  // Delivered through the ordinary thread input path: one queued user message
  // with the file attached from the thread's own artifacts.
  const [message] = await userMessages(env);
  assert.equal(message.id, finished.value.messageId);
  assert.equal(message.text, "Please summarise the attached report.");
  assert.equal(message.attachments.length, 1);
  const attached = message.attachments[0];
  assert.match(attached.path, new RegExp(`uploads/thread-a/artifacts/${sha256(pdf)}-input\\.pdf$`));
  assert.ok((await fs.readFile(attached.path)).equals(pdf));
  assert.equal((await fs.stat(attached.path)).mode & 0o777, 0o600);
  // The staged copy is gone; only the finished record stays until it expires.
  assert.deepEqual(await fs.readdir(dir), ["meta.json"]);
  // And it comes back byte for byte through ranged reads.
  const back = path.join(home, "roundtrip.pdf");
  const caller = async (name, args) => call(env, name, args);
  const got = await downloadThreadFile({ callTool: async (name, args) => { const answer = await caller(name, args); return answer.error ? { error: answer.error } : { value: answer.value }; },
    threadId: "thread-a", fileId: finished.value.file.file_id, destination: back });
  assert.equal(got.sha256, sha256(pdf));
  assert.ok((await fs.readFile(back)).equals(pdf));
});

test("an interrupted upload is completed by sending chunks again, and finish dispatches once", async (t) => {
  const { env } = await fixture(t);
  const bytes = synthetic(300_000);
  const id = (await begin(env, bytes, { name: "data.bin", media: "application/octet-stream" })).value.upload_id;
  await putChunks(env, id, bytes, [0, 1, 2]);
  // Interrupted: finishing now is refused and sends nothing.
  const early = await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "Here it is." });
  assert.equal(early.error, "bridge_upload_incomplete");
  assert.equal((await userMessages(env)).length, 0);
  // The client starts over: received chunks are no-ops.
  const again = await putChunks(env, id, bytes, all(bytes));
  assert.deepEqual(again.map((answer) => answer.value.duplicate), [true, true, true, false, false, false, false]);
  // Two finishes at once: one message.
  const [first, second] = await Promise.all([1, 2].map(() => call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "Here it is." })));
  assert.equal(first.value.messageId, second.value.messageId);
  assert.deepEqual([first.value.duplicate, second.value.duplicate].sort(), [false, true]);
  const third = await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "Here it is." });
  assert.deepEqual([third.value.messageId, third.value.duplicate], [first.value.messageId, true]);
  assert.equal((await userMessages(env)).length, 1, "dispatched exactly once");
  // Another text for the same upload, or more chunks, are refused.
  assert.equal((await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "Something else." })).error, "bridge_request_conflict");
  assert.equal((await putChunks(env, id, bytes, [0]))[0].error, "bridge_upload_finished");
});

test("conflicting, mis-sized and malformed chunks are refused", async (t) => {
  const { env } = await fixture(t);
  const bytes = synthetic(100_000);
  const id = (await begin(env, bytes)).value.upload_id;
  const put = (args) => call(env, "put_file_chunk", { thread_id: "thread-a", upload_id: id, ...args });
  assert.equal((await put({ index: 0, content_base64: chunkOf(bytes, 0).toString("base64") })).value.received, 1);
  const other = Buffer.from(chunkOf(bytes, 0));
  other[10] ^= 1;
  for (const [args, error] of [
    [{ index: 0, content_base64: other.toString("base64") }, "bridge_upload_chunk_conflict"],
    [{ index: 1, content_base64: chunkOf(bytes, 1).subarray(1).toString("base64") }, "bridge_upload_chunk_invalid"],
    [{ index: 2, content_base64: Buffer.concat([chunkOf(bytes, 2), Buffer.from("x")]).toString("base64") }, "bridge_upload_chunk_invalid"],
    [{ index: 3, content_base64: "QUFB" }, "bridge_upload_chunk_invalid"],
    [{ index: 1, content_base64: chunkOf(bytes, 1).toString("base64"), sha256: sha256(Buffer.from("not it")) }, "bridge_file_checksum_mismatch"],
    [{ index: 2, content_base64: "QR==" }, "bridge_file_invalid"],
    [{ index: 2, content_base64: "QUJD RA==" }, "bridge_file_invalid"],
    [{ index: -1, content_base64: "QUFB" }, "invalid_arguments"],
    [{ index: 1.5, content_base64: "QUFB" }, "invalid_arguments"],
    [{ index: 213, content_base64: "QUFB" }, "bridge_upload_chunk_invalid"],
  ]) {
    assert.equal((await put(args)).error, error, JSON.stringify(args).slice(0, 80));
  }
  assert.equal((await call(env, "put_file_chunk", { thread_id: "thread-a", upload_id: "upl_" + "0".repeat(32), index: 0, content_base64: "QUFB" })).error, "bridge_upload_not_found");
  assert.equal((await call(env, "put_file_chunk", { thread_id: "thread-a", upload_id: "../../etc", index: 0, content_base64: "QUFB" })).error, "invalid_arguments");
  // The rejected chunks changed nothing: the upload still completes correctly.
  await putChunks(env, id, bytes, [1, 2]);
  assert.equal((await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "ok" })).value.file.sha256, sha256(bytes));
});

test("a file whose bytes do not match the declared checksum is discarded at finish", async (t) => {
  const { env, home } = await fixture(t);
  const bytes = synthetic(120_000);
  const id = (await begin(env, bytes, { sha: sha256(Buffer.from("something else")) })).value.upload_id;
  await putChunks(env, id, bytes, all(bytes));
  assert.equal((await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "x" })).error, "bridge_file_checksum_mismatch");
  assert.deepEqual(await staged(home), []);
  assert.equal((await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "x" })).error, "bridge_upload_not_found");
  assert.equal((await userMessages(env)).length, 0);
  assert.deepEqual(await fs.readdir(path.join(home, "uploads", "thread-a", "artifacts")).catch(() => []), []);
});

test("begin checks name, type, size and checksum before anything is staged", async (t) => {
  const { env, home } = await fixture(t);
  const good = { thread_id: "thread-a", file_name: "a.pdf", media_type: "application/pdf", size: 10, sha256: "0".repeat(64) };
  for (const [change, error] of [
    [{ file_name: "../a.pdf" }, "bridge_file_name_invalid"],
    [{ file_name: "server.pem" }, "bridge_file_name_invalid"],
    [{ file_name: ".env" }, "bridge_file_name_invalid"],
    [{ media_type: "not a type" }, "bridge_file_media_type_invalid"],
    [{ size: 0 }, "invalid_arguments"],
    [{ size: 10 * MiB + 1 }, "invalid_arguments"],
    [{ size: 1.5 }, "invalid_arguments"],
    [{ sha256: "ABC" }, "invalid_arguments"],
  ]) {
    assert.equal((await call(env, "begin_file_upload", { ...good, ...change })).error, error, JSON.stringify(change));
  }
  await assert.rejects(beginBridgeUpload("thread-a", { name: "a.pdf", size: 10 * MiB + 1, sha256: "0".repeat(64) }, who("a"), env), /bridge_file_too_large/);
  await assert.rejects(beginBridgeUpload("thread-a", { name: "a.pdf", size: "10", sha256: "0".repeat(64) }, who("a"), env), /bridge_upload_invalid/);
  assert.deepEqual(await staged(home), []);
});

test("an upload belongs to its grant and thread", async (t) => {
  const { env } = await fixture(t, { agents: ["a", "b"] });
  const bytes = synthetic(60_000);
  const id = (await begin(env, bytes)).value.upload_id;
  // Another thread the same grant may use, or another grant of the same owner: not found.
  assert.equal((await putChunks(env, id, bytes, [0], { threadId: "thread-b" }))[0].error, "bridge_upload_not_found");
  assert.equal((await putChunks(env, id, bytes, [0], { principal: who("b") }))[0].error, "bridge_upload_not_found");
  assert.equal((await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "x" }, who("b"))).error, "bridge_upload_not_found");
  // Neither attempt removed or changed it.
  await putChunks(env, id, bytes, all(bytes));
  const done = await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "x" });
  assert.equal(done.value.file.sha256, sha256(bytes));
  assert.equal((await userMessages(env, "thread-b")).length, 0);
});

test("losing file access, message access or the grant ends the upload and removes its data", async (t) => {
  const { env, home } = await fixture(t);
  const bytes = synthetic(100_000);
  for (const change of [{ files: undefined }, { files: ["thread-b"] }, { message: ["thread-b"] }, { enabled: false }]) {
    await writeGrants(home, [grantRecord("a")]);
    const id = (await begin(env, bytes)).value.upload_id;
    await putChunks(env, id, bytes, [0]);
    await writeGrants(home, [grantRecord("a", change)]);
    assert.ok((await putChunks(env, id, bytes, [1]))[0].error, JSON.stringify(change));
    assert.deepEqual(await staged(home), [], `${JSON.stringify(change)}: staged data removed`);
  }
  // Revoked between the last chunk and finish: nothing is sent.
  await writeGrants(home, [grantRecord("a")]);
  const id = (await begin(env, bytes)).value.upload_id;
  await putChunks(env, id, bytes, all(bytes));
  await writeGrants(home, [grantRecord("a", { files: undefined })]);
  assert.equal((await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "x" })).error, "bridge_files_not_granted");
  assert.equal((await userMessages(env)).length, 0);
  assert.deepEqual(await staged(home), []);
});

// An env whose global encryption flag counts its readings (the strict policy
// reader reads it once per check); `onRead(n)` runs before the n-th returns.
function countingEnv(base, onRead) {
  let reads = 0;
  return new Proxy(base, { get(target, key) { if (key === FLAG) onRead(++reads, target); return target[key]; } });
}

test("encryption: refused at begin, at a chunk, at finish and right before sending; a corrupt registry counts as on", async (t) => {
  const { env, home } = await fixture(t);
  const registry = dataPaths(env).attachmentEncryption;
  const bytes = synthetic(100_000);
  // At begin (environment): nothing staged.
  assert.equal((await begin({ ...env, [FLAG]: "1" }, bytes)).error, "attachment_encryption_required");
  assert.deepEqual(await staged(home), []);
  // At a chunk (the owner's own policy) and at finish (corrupt registry): data removed.
  for (const [label, change, step] of [["owner policy at chunk", ownerPolicy(true), "chunk"], ["corrupt registry at finish", "{not json", "finish"], ["malformed registry at chunk", JSON.stringify({ policies: {} }), "chunk"]]) {
    const id = (await begin(env, bytes)).value.upload_id;
    await putChunks(env, id, bytes, step === "chunk" ? [0] : all(bytes));
    await fs.writeFile(registry, change);
    const refused = step === "chunk" ? (await putChunks(env, id, bytes, [1]))[0] : await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "x" });
    assert.equal(refused.error, "attachment_encryption_required", label);
    assert.deepEqual(await staged(home), [], label);
    await fs.rm(registry, { force: true });
  }
  // Turned on after finish's first check, before the message is stored.
  for (const [label, change] of [["owner registry", (n) => { if (n === 2) writeFileSync(registry, ownerPolicy(true)); }], ["environment", (n, target) => { if (n === 2) target[FLAG] = "1"; }]]) {
    const id = (await begin(env, bytes)).value.upload_id;
    await putChunks(env, id, bytes, all(bytes));
    const refused = await call(countingEnv({ ...env }, change), "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "x" });
    assert.equal(refused.error, "attachment_encryption_required", label);
    assert.deepEqual(await staged(home), [], label);
    assert.deepEqual(await fs.readdir(path.join(home, "uploads", "thread-a", "artifacts")).catch(() => []), [], `${label}: nothing linked`);
    await fs.rm(registry, { force: true });
  }
  assert.equal((await userMessages(env)).length, 0);
});

test("uploads expire and are removed", async (t) => {
  const { env, home } = await fixture(t, { extraEnv: { ORKESTR_BRIDGE_UPLOAD_TTL_MS: "200" } });
  const bytes = synthetic(60_000);
  const id = (await begin(env, bytes)).value.upload_id;
  await putChunks(env, id, bytes, [0]);
  await new Promise((resolve) => setTimeout(resolve, 300));
  assert.equal((await putChunks(env, id, bytes, [1]))[0].error, "bridge_upload_not_found");
  assert.deepEqual(await staged(home), []);
});

test("open uploads are limited per grant and in total", async (t) => {
  const { env } = await fixture(t, { agents: ["a", "b"], extraEnv: { ORKESTR_BRIDGE_UPLOAD_MAX_BYTES_PER_GRANT: String(5 * MiB), ORKESTR_BRIDGE_UPLOAD_MAX_BYTES_TOTAL: String(7 * MiB) } });
  const small = synthetic(1000);
  const ids = [];
  for (let i = 0; i < 3; i += 1) ids.push((await begin(env, small, { name: `s${i}.bin` })).value.upload_id);
  assert.equal((await begin(env, small, { name: "s3.bin" })).error, "bridge_upload_quota_exceeded", "three open uploads per grant");
  // Finishing one frees its place.
  await putChunks(env, ids[0], small, [0]);
  await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: ids[0], text: "x" });
  assert.equal((await begin(env, small, { name: "s4.bin" })).error, undefined);
  // Declared bytes: per grant, then in total across grants.
  const { env: env2 } = await fixture(t, { agents: ["a", "b"], extraEnv: { ORKESTR_BRIDGE_UPLOAD_MAX_BYTES_PER_GRANT: String(5 * MiB), ORKESTR_BRIDGE_UPLOAD_MAX_BYTES_TOTAL: String(7 * MiB) } });
  const big = { length: 4 * MiB };
  const fake = (name, principal) => call(env2, "begin_file_upload", { thread_id: "thread-a", file_name: name, size: big.length, sha256: "0".repeat(64) }, principal);
  assert.equal((await fake("a1.bin", who("a"))).error, undefined);
  assert.equal((await fake("a2.bin", who("a"))).error, "bridge_upload_quota_exceeded", "8 MiB > 5 MiB per grant");
  assert.equal((await fake("b1.bin", who("b"))).error, "bridge_upload_quota_exceeded", "8 MiB > 7 MiB in total");
});

test("threads run by a remote runtime without attachment uploads are refused before anything is staged", async (t) => {
  const binding = { connector: "whatsapp", chatId: "example-chat@g.us", responderAccountId: "example-account",
    remoteBackend: "example-backend", remoteThreadId: "example-remote-thread", remoteRuntimeEnabled: true, mirrorToWhatsApp: false };
  const { env, home } = await fixture(t, {
    threads: { "thread-b": { binding } },
    extraEnv: { ORKESTR_REMOTE_THREAD_BACKENDS_JSON: JSON.stringify({ "example-backend": { baseUrl: "http://adapter.example.test", token: "public-test-token", attachmentUpload: false } }) },
  });
  // (With attachment uploads the delegated route is used: thread-bridge-uploads-delegated.test.js.)
  assert.equal((await begin(env, synthetic(70_000), { threadId: "thread-b" })).error, "bridge_file_delegated_text_only");
  assert.deepEqual(await staged(home), []);
});

test("finish obeys the message rate limit and keeps the upload for later", async (t) => {
  const { env } = await fixture(t, { agents: ["r"] });
  const bytes = synthetic(50_000);
  const id = (await begin(env, bytes, { principal: who("r") })).value.upload_id;
  await putChunks(env, id, bytes, all(bytes), { principal: who("r") });
  for (let i = 0; i < 30; i += 1) assert.equal((await call(env, "send_message", { thread_id: "thread-b", text: `m${i}`, request_id: `rate-${i}` }, who("r"))).error, undefined);
  assert.equal((await call(env, "finish_file_upload", { thread_id: "thread-a", upload_id: id, text: "x" }, who("r"))).error, "bridge_message_rate_limited");
  assert.equal((await userMessages(env)).length, 0);
  // Still there (not discarded by the refusal).
  assert.equal((await putChunks(env, id, bytes, [0], { principal: who("r") }))[0].value.duplicate, true);
});

test("send_file keeps its single-call 48 KiB limit", async (t) => {
  const { env } = await fixture(t);
  const sent = await call(env, "send_file", { thread_id: "thread-a", text: "x", file_name: "big.bin", content_base64: synthetic(CHUNK + 1).toString("base64") });
  assert.equal(sent.error, "bridge_file_too_large");
});

test("begin and chunk calls are rate limited per grant", async (t) => {
  const { env } = await fixture(t, { agents: ["a", "b"], extraEnv: { ORKESTR_BRIDGE_UPLOAD_BEGINS_PER_HOUR: "2", ORKESTR_BRIDGE_UPLOAD_CHUNKS_PER_MINUTE: "3" } });
  const bytes = synthetic(200_000);
  const first = (await begin(env, bytes, { name: "one.bin" })).value.upload_id;
  assert.equal((await begin(env, bytes, { name: "two.bin" })).error, undefined);
  assert.equal((await begin(env, bytes, { name: "three.bin" })).error, "bridge_upload_rate_limited");
  // Another grant has its own budget.
  assert.equal((await begin(env, bytes, { name: "b.bin", principal: who("b") })).error, undefined);
  const answers = await putChunks(env, first, bytes, [0, 1, 2, 3]);
  assert.deepEqual(answers.map((answer) => answer.error), [undefined, undefined, undefined, "bridge_upload_rate_limited"]);
});

test("abandoned staging is swept: expired, revoked grant, encryption now on; live uploads stay", async (t) => {
  const { env, home } = await fixture(t, { agents: ["a", "b", "c"], extraEnv: { ORKESTR_BRIDGE_UPLOAD_TTL_MS: "60000" } });
  const bytes = synthetic(60_000);
  const keep = (await begin(env, bytes, { name: "keep.bin" })).value.upload_id;
  const revoked = (await begin(env, bytes, { name: "revoked.bin", principal: who("b") })).value.upload_id;
  const expired = (await begin(env, bytes, { name: "expired.bin", principal: who("c") })).value.upload_id;
  // Expire one by its record, revoke grant b's file access.
  const metaPath = path.join(home, "bridge-uploads", expired, "meta.json");
  const meta = JSON.parse(await fs.readFile(metaPath, "utf8"));
  await fs.writeFile(metaPath, JSON.stringify({ ...meta, expiresAt: "2000-01-01T00:00:00.000Z" }));
  await writeGrants(home, [grantRecord("a"), grantRecord("b", { files: undefined }), grantRecord("c")]);
  const result = await sweepBridgeUploads(env);
  assert.deepEqual(await staged(home), [keep]);
  assert.equal(result.removed, 2);
  // The owner turns encryption on: the plaintext staging goes too.
  await fs.writeFile(dataPaths(env).attachmentEncryption, ownerPolicy(true));
  await sweepBridgeUploads(env);
  assert.deepEqual(await staged(home), []);
  assert.ok(revoked);
});
