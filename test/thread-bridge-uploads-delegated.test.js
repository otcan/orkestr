// Chunked uploads to a thread delegated to a remote runtime (Orkestr V2):
// begin/put/finish through the MCP protocol handler, then the existing
// delegated input path (routeHeldLocalInputs -> forwardLocalInputToRemote ->
// uploadRemoteInputAttachments) against a synthetic adapter that follows the
// delegated adapter's contract (v2/compat/v1_runtime on v2/rust-rewrite):
// one JSON upload per file answered with {uploadId, sha256, size}, upload ids
// derived from (message, sha256, name, type), inputs keyed by the public
// message id with a repeated identical input answered as a duplicate, and
// input attachment references checked against the staged uploads.
// Synthetic files only; no network, no real V2.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { forwardLocalInputToRemote, resetLocalInputKindsCacheForTest } from "../packages/connectors/src/whatsapp-remote-local-input.js";
import { REMOTE_ATTACHMENT_MAX_BYTES, uploadRemoteInputAttachments } from "../packages/connectors/src/whatsapp-remote-attachment-upload.js";
import { routeHeldLocalInputs } from "../packages/core/src/remote-runtime-held-inputs.js";
import { resetThreadInputDeliveryTimersForTest } from "../packages/core/src/runtime-leases.js";
import { createThread, enqueueThreadInput, getThread, listThreadMessages, updateThread } from "../packages/core/src/threads.js";
import { listEvents } from "../packages/storage/src/store.js";
import { createUser } from "../packages/core/src/users.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { BRIDGE_UPLOAD_MAX_BYTES, beginBridgeUpload, holdBridgeUploadQueueForTest, resetBridgeUploadRateLimitsForTest } from "../packages/core/src/thread-bridge-uploads.js";
import { dataPaths } from "../packages/storage/src/paths.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";

const VERSION = "2026-07-28";
const CHUNK = 48 * 1024;
const MiB = 1024 * 1024;
const principal = { kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] };
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const binding = {
  connector: "whatsapp", chatId: "example-chat@g.us", responderAccountId: "example-account",
  remoteBackend: "example-backend", remoteThreadId: "example-remote-thread", remoteRuntimeEnabled: true, mirrorToWhatsApp: false,
};
const backends = (attachmentUpload = true) => JSON.stringify({ "example-backend": { baseUrl: "http://adapter.example.test", token: "public-test-token", attachmentUpload } });
const grant = (extra = {}) => ({ id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true,
  expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", files: "all", ...extra });

// The delegated adapter's contract, with fault switches.
function contractAdapter() {
  const state = { uploads: new Map(), inputs: new Map(), posts: { attachments: 0, input: 0 }, faults: {} };
  state.fetch = async (url, options = {}) => {
    const parsed = new URL(String(url));
    if (parsed.host !== "adapter.example.test") throw new Error("unexpected host");
    assert.equal(options.headers?.authorization, "Bearer public-test-token");
    const route = parsed.pathname;
    if (route.endsWith("/health")) {
      if (state.faults.health) return Response.json({ ok: false, error: "down" }, { status: 503 });
      return Response.json({ ok: true, state: "enabled", inputKinds: ["whatsapp_inbound", "v1_local"] });
    }
    if (route.endsWith("/attachments") && options.method === "POST") {
      state.posts.attachments += 1;
      const fault = state.faults.upload;
      if (fault === "unavailable") return Response.json({ ok: false, error: "busy" }, { status: 503 });
      const body = JSON.parse(options.body);
      assert.deepEqual(Object.keys(body).sort(), ["contentBase64", "filename", "mediaType", "publicMessageId", "sha256", "size"]);
      const bytes = Buffer.from(body.contentBase64, "base64");
      if (body.size !== bytes.length || sha256(bytes) !== body.sha256) return Response.json({ ok: false, error: "upload_integrity" }, { status: 422 });
      const uploadId = `up-${sha256(Buffer.from([body.publicMessageId, body.sha256, body.filename, body.mediaType].join("\n"))).slice(0, 24)}`;
      const duplicate = state.uploads.has(uploadId);
      if (!duplicate) state.uploads.set(uploadId, { ...body, bytes });
      if (state.afterUpload) await state.afterUpload();
      const receipt = { uploadId, sha256: body.sha256, size: bytes.length };
      if (fault === "wrong_sha") receipt.sha256 = "0".repeat(64);
      if (fault === "wrong_size") receipt.size = bytes.length + 1;
      if (fault === "no_id") delete receipt.uploadId;
      return Response.json({ ok: true, duplicate, upload: receipt }, { status: duplicate ? 200 : 201 });
    }
    if (route.endsWith("/input")) {
      state.posts.input += 1;
      const body = JSON.parse(options.body);
      const digest = sha256(Buffer.from(JSON.stringify([body.publicThreadId, body.publicMessageId, body.text, body.externalId, body.attachments || []])));
      for (const reference of body.attachments || []) {
        const staged = state.uploads.get(reference.uploadId);
        if (!staged || staged.sha256 !== reference.sha256 || staged.publicMessageId !== body.publicMessageId) return Response.json({ ok: false, error: "attachment_upload_missing" }, { status: 409 });
      }
      const existing = state.inputs.get(body.publicMessageId);
      if (existing && existing.digest !== digest) return Response.json({ ok: false, error: "input_conflict" }, { status: 409 });
      const row = existing || { id: `remote-${state.inputs.size + 1}`, body, digest };
      state.inputs.set(body.publicMessageId, row);
      if (state.faults.loseInputAnswer > 0) {
        state.faults.loseInputAnswer -= 1;
        throw new TypeError("fetch failed");
      }
      return Response.json({ ok: true, duplicate: Boolean(existing), message: { id: row.id, role: "user", state: "delivered", deliveryState: "delivered" } }, { status: existing ? 200 : 202 });
    }
    throw new Error(`unexpected ${route}`);
  };
  return state;
}

async function fixture(t, { attachmentUpload = true } = {}) {
  resetBridgeUploadRateLimitsForTest();
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "bridge-uploads-delegated-"));
  const env = {
    HOME: home, ORKESTR_HOME: home, PATH: process.env.PATH, ORKESTR_CLAUDE_CODE_ENABLED: "0", ORKESTR_AUTO_RUN_THREAD_INPUT: "0",
    ORKESTR_CODEX_BIN: path.join(home, "missing-codex"), ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite",
    ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_REMOTE_THREAD_BACKENDS_JSON: backends(attachmentUpload),
  };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([grant()]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "delegated", ownerUserId: "owner-a", name: "Delegated project", binding }, env);
  await createThread({ id: "local", ownerUserId: "owner-a", name: "Local project" }, env);
  resetLocalInputKindsCacheForTest();
  const adapter = contractAdapter();
  // Background input delivery uses the global fetch: point it at the adapter.
  const originalFetch = globalThis.fetch;
  globalThis.fetch = adapter.fetch;
  t.after(async () => {
    globalThis.fetch = originalFetch;
    resetThreadInputDeliveryTimersForTest();
    resetLocalInputKindsCacheForTest();
    await closeThreadMessageRegistryCache();
    await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
  });
  return { env, home, adapter };
}

let ids = 0;
async function call(env, name, args) {
  const body = { jsonrpc: "2.0", id: ++ids, method: "tools/call", params: { name, arguments: args, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
  const result = (await handleModernMcpRequest({ body, headers: { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": name }, principal, env })).body.result;
  return result.isError ? { error: JSON.parse(result.content[0].text).error } : { value: result.structuredContent };
}

function synthetic(size, seed = "delegated-upload") {
  const out = Buffer.alloc(size);
  for (let block = 0, offset = 0; offset < size; block += 1) offset += createHash("sha256").update(`${seed}-${block}`).digest().copy(out, offset);
  return out;
}

// begin + every chunk + finish over MCP; returns finish's answer.
async function upload(env, bytes, { threadId = "delegated", name = "brief.pdf", text = "Please read the attached brief." } = {}) {
  const started = await call(env, "begin_file_upload", { thread_id: threadId, file_name: name, media_type: "application/pdf", size: bytes.length, sha256: sha256(bytes) });
  assert.equal(started.error, undefined, started.error);
  for (let index = 0; index < started.value.chunks; index += 1) {
    const put = await call(env, "put_file_chunk", { thread_id: threadId, upload_id: started.value.upload_id, index, content_base64: bytes.subarray(index * CHUNK, (index + 1) * CHUNK).toString("base64") });
    assert.equal(put.error, undefined, put.error);
  }
  return { started, finished: await call(env, "finish_file_upload", { thread_id: threadId, upload_id: started.value.upload_id, text }) };
}

// Run the existing forwarding until the message is forwarded, failed or held.
async function forward(env, adapter, messageId, until = (message) => message?.remoteMessageId || message?.state === "failed") {
  let message;
  for (let attempt = 0; attempt < 50; attempt += 1) {
    message = (await listThreadMessages("delegated", env)).find((entry) => entry.id === messageId);
    if (until(message)) return message;
    await routeHeldLocalInputs(await getThread("delegated", env), env, { fetchImpl: adapter.fetch, forward: forwardLocalInputToRemote });
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  return (await listThreadMessages("delegated", env)).find((entry) => entry.id === messageId);
}

const staged = async (home) => (await fs.readdir(path.join(home, "bridge-uploads")).catch(() => [])).sort();

test("a 2 MiB file reaches the delegated thread's runtime byte for byte as one input, and a repeated finish adds nothing", async (t) => {
  const { env, adapter } = await fixture(t);
  const pdf = Buffer.concat([Buffer.from("%PDF-1.7\n"), synthetic(2 * MiB - 9)]);
  const { finished } = await upload(env, pdf);
  assert.equal(finished.error, undefined, finished.error);
  assert.equal(finished.value.duplicate, false);
  const message = await forward(env, adapter, finished.value.messageId);
  assert.ok(message.remoteMessageId, JSON.stringify({ state: message.state, held: message.remoteForwardHeld, error: message.error }));
  // Exactly one staged upload with the exact bytes, and one input naming it.
  assert.equal(adapter.uploads.size, 1);
  const [[uploadId, received]] = [...adapter.uploads];
  assert.ok(received.bytes.equals(pdf));
  assert.deepEqual([received.filename, received.mediaType, received.size, received.sha256, received.publicMessageId], ["brief.pdf", "application/pdf", pdf.length, sha256(pdf), message.id]);
  assert.equal(adapter.inputs.size, 1);
  const [row] = adapter.inputs.values();
  assert.deepEqual(row.body.attachments, [{ uploadId, sha256: sha256(pdf) }]);
  assert.doesNotMatch(row.body.text, /uploads\/|artifacts|bridge-uploads/, "no V1 host path in the remote input");
  // A repeated finish returns the same message; forwarding again sends nothing new.
  const again = await call(env, "finish_file_upload", { thread_id: "delegated", upload_id: finished.value.upload_id, text: "Please read the attached brief." });
  assert.deepEqual([again.value.messageId, again.value.duplicate], [finished.value.messageId, true]);
  await routeHeldLocalInputs(await getThread("delegated", env), env, { fetchImpl: adapter.fetch, forward: forwardLocalInputToRemote });
  assert.equal(adapter.inputs.size, 1);
  assert.equal((await listThreadMessages("delegated", env)).filter((entry) => entry.role === "user").length, 1);
});

test("a receipt that does not match the file stops the forward: no input is delivered", async (t) => {
  for (const fault of ["wrong_sha", "wrong_size", "no_id"]) {
    const { env, adapter } = await fixture(t);
    adapter.faults.upload = fault;
    const { finished } = await upload(env, synthetic(150_000, fault));
    const message = await forward(env, adapter, finished.value.messageId);
    assert.equal(message.state, "failed", fault);
    assert.equal(message.error, "remote_runtime_refused:whatsapp_remote_attachment_receipt", fault);
    assert.equal(adapter.inputs.size, 0, `${fault}: no input`);
    assert.equal(adapter.posts.input, 0, `${fault}: the input was never posted`);
  }
});

test("an adapter error holds the forward; the retry delivers one input", async (t) => {
  const { env, adapter } = await fixture(t);
  adapter.faults.upload = "unavailable";
  const bytes = synthetic(200_000);
  const { finished } = await upload(env, bytes);
  const held = await forward(env, adapter, finished.value.messageId, (message) => message?.remoteForwardHeld);
  assert.ok(held.remoteForwardHeld, "held, not failed");
  assert.notEqual(held.state, "failed");
  assert.equal(adapter.inputs.size, 0);
  delete adapter.faults.upload;
  const message = await forward(env, adapter, finished.value.messageId);
  assert.ok(message.remoteMessageId);
  assert.equal(adapter.inputs.size, 1);
  assert.ok([...adapter.uploads.values()][0].bytes.equals(bytes));
});

test("an input accepted by the adapter whose answer was lost is not delivered twice", async (t) => {
  const { env, adapter } = await fixture(t);
  adapter.faults.loseInputAnswer = 1;
  const bytes = synthetic(180_000);
  const { finished } = await upload(env, bytes);
  const message = await forward(env, adapter, finished.value.messageId);
  assert.ok(message.remoteMessageId);
  assert.ok(adapter.posts.input >= 2, "the input was posted again after the lost answer");
  assert.equal(adapter.inputs.size, 1, "the adapter holds one input");
  assert.equal(adapter.uploads.size, 1, "the re-sent file maps to the same staged upload");
});

test("a backend without attachment uploads is refused at begin, like send_file", async (t) => {
  const { env, home } = await fixture(t, { attachmentUpload: false });
  const answer = await call(env, "begin_file_upload", { thread_id: "delegated", file_name: "a.pdf", size: 100_000, sha256: "0".repeat(64) });
  assert.equal(answer.error, "bridge_file_delegated_text_only");
  assert.deepEqual(await staged(home), []);
});

test("a changed target (binding or upload capability) removes the upload", async (t) => {
  const { env, home } = await fixture(t);
  const bytes = synthetic(100_000);
  for (const [label, change, revert] of [
    ["another remote thread", () => updateThread("delegated", { binding: { ...binding, remoteThreadId: "another-remote-thread" } }, env), () => updateThread("delegated", { binding }, env)],
    ["upload capability off", () => { env.ORKESTR_REMOTE_THREAD_BACKENDS_JSON = backends(false); }, () => { env.ORKESTR_REMOTE_THREAD_BACKENDS_JSON = backends(true); }],
  ]) {
    const started = await call(env, "begin_file_upload", { thread_id: "delegated", file_name: "a.pdf", size: bytes.length, sha256: sha256(bytes) });
    await call(env, "put_file_chunk", { thread_id: "delegated", upload_id: started.value.upload_id, index: 0, content_base64: bytes.subarray(0, CHUNK).toString("base64") });
    await change();
    const refused = await call(env, "put_file_chunk", { thread_id: "delegated", upload_id: started.value.upload_id, index: 1, content_base64: bytes.subarray(CHUNK, 2 * CHUNK).toString("base64") });
    assert.equal(refused.error, "bridge_upload_target_changed", label);
    assert.deepEqual(await staged(home), [], label);
    await revert();
  }
});

test("begin re-checks access, policy and target inside the queue, right before staging", async (t) => {
  const { env, home } = await fixture(t);
  const registry = dataPaths(env).attachmentEncryption;
  const grants = path.join(home, "thread-bridge-grants.json");
  for (const [label, change, revert, error] of [
    ["file access withdrawn", () => fs.writeFile(grants, JSON.stringify([grant({ files: undefined })])), () => fs.writeFile(grants, JSON.stringify([grant()])), "bridge_files_not_granted"],
    ["owner encryption on", () => fs.writeFile(registry, JSON.stringify({ version: 1, keys: [], policies: [{ ownerUserId: "owner-a", enabled: true, required: false }] })), () => fs.rm(registry, { force: true }), "attachment_encryption_required"],
    ["corrupt registry", () => fs.writeFile(registry, "{not json"), () => fs.rm(registry, { force: true }), "attachment_encryption_required"],
    ["upload capability off", () => { env.ORKESTR_REMOTE_THREAD_BACKENDS_JSON = backends(false); }, () => { env.ORKESTR_REMOTE_THREAD_BACKENDS_JSON = backends(true); }, "bridge_file_delegated_text_only"],
  ]) {
    const release = holdBridgeUploadQueueForTest(env);
    const pending = call(env, "begin_file_upload", { thread_id: "delegated", file_name: "a.pdf", size: 100_000, sha256: "0".repeat(64) });
    // The early check passes; the call now waits for the queue.
    await new Promise((resolve) => setTimeout(resolve, 150));
    await change();
    release();
    assert.equal((await pending).error, error, label);
    assert.deepEqual(await staged(home), [], label);
    await revert();
  }
  // With nothing changed, the same call goes through.
  assert.equal((await call(env, "begin_file_upload", { thread_id: "delegated", file_name: "a.pdf", size: 100_000, sha256: "0".repeat(64) })).error, undefined);
});

test("the 10 MiB ceiling is unchanged for local and delegated threads, and within the adapter's cap", async (t) => {
  const { env } = await fixture(t);
  assert.ok(BRIDGE_UPLOAD_MAX_BYTES <= REMOTE_ATTACHMENT_MAX_BYTES);
  for (const threadId of ["local", "delegated"]) {
    assert.equal((await call(env, "begin_file_upload", { thread_id: threadId, file_name: "max.bin", size: 10 * MiB, sha256: "0".repeat(64) })).error, undefined, threadId);
    await assert.rejects(beginBridgeUpload(threadId, { name: "over.bin", size: 10 * MiB + 1, sha256: "0".repeat(64) }, principal, env), /bridge_file_too_large/, threadId);
    assert.equal((await call(env, "begin_file_upload", { thread_id: threadId, file_name: "over.bin", size: 10 * MiB + 1, sha256: "0".repeat(64) })).error, "invalid_arguments", threadId);
  }
});

test("the remote upload checks sizes before reading and reads each file bounded to its checked size", async (t) => {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "remote-upload-preflight-"));
  t.after(() => fs.rm(home, { recursive: true, force: true }));
  const env = { ORKESTR_HOME: home };
  const thread = { id: "delegated" };
  const dir = path.join(home, "uploads", "delegated", "artifacts");
  await fs.mkdir(dir, { recursive: true });
  const first = path.join(dir, "first.bin");
  const second = path.join(dir, "second.bin");
  // Together over the adapter's aggregate cap: refused before any read or post.
  await fs.writeFile(first, Buffer.alloc(9 * MiB, 1));
  await fs.writeFile(second, Buffer.alloc(8 * MiB, 2));
  await fs.chmod(second, 0o000);
  let posts = 0;
  const post = async (body) => { posts += 1; return { upload: { uploadId: `u${posts}`, sha256: body.sha256, size: body.size } }; };
  const message = { id: "m1", attachments: [{ path: first, filename: "first.bin" }, { path: second, filename: "second.bin" }] };
  await assert.rejects(uploadRemoteInputAttachments({ thread, message, post, env }), /whatsapp_remote_attachment_too_large/);
  assert.equal(posts, 0);
  // A file that grows after the size check is refused, not read past it.
  await fs.chmod(second, 0o600);
  await fs.writeFile(first, Buffer.alloc(1000, 1));
  await fs.writeFile(second, Buffer.alloc(1000, 2));
  const growing = async (body) => { if (body.filename === "first.bin") await fs.appendFile(second, Buffer.alloc(10, 3)); return post(body); };
  await assert.rejects(uploadRemoteInputAttachments({ thread, message, post: growing, env }), /whatsapp_remote_attachment_unavailable/);
  // Unchanged files go through, one request per file, with exact receipts.
  posts = 0;
  const references = await uploadRemoteInputAttachments({ thread, message: { id: "m2", attachments: [{ path: first, filename: "first.bin" }] }, post, env });
  assert.deepEqual(references, [{ uploadId: "u1", sha256: sha256(Buffer.alloc(1000, 1)) }]);
});

// Against the delegated adapter itself, when a checkout of v2/rust-rewrite is
// named (the adapter is not part of this branch): ORKESTR_DELEGATED_ADAPTER_ROOT.
test("against the real delegated adapter (optional)", { skip: !process.env.ORKESTR_DELEGATED_ADAPTER_ROOT && "ORKESTR_DELEGATED_ADAPTER_ROOT not set" }, async (t) => {
  const { execFile } = await import("node:child_process");
  const { promisify } = await import("node:util");
  const script = new URL("../examples/mcp-file-upload/e2e-delegated-adapter.mjs", import.meta.url).pathname;
  const { stdout } = await promisify(execFile)(process.execPath, [script, "--adapter-root", process.env.ORKESTR_DELEGATED_ADAPTER_ROOT, "--size-bytes", String(2 * MiB)],
    { env: { PATH: process.env.PATH }, timeout: 240_000 });
  const receipt = JSON.parse(stdout.trim().split("\n").pop());
  t.diagnostic(`adapter ${receipt.adapterCommit}: ${receipt.upload?.calls} calls`);
  assert.equal(receipt.ok, true, JSON.stringify(receipt));
  assert.equal(receipt.checks.length, 7);
});

// --- The dispatch boundary: a stored bridge file input is re-checked before it leaves V1.

const grantsPath = (env) => path.join(env.ORKESTR_HOME, "thread-bridge-grants.json");

test("a finished upload waiting to be forwarded is re-checked first: access, encryption and target changes send nothing", async (t) => {
  for (const [label, change, reason] of [
    ["file access withdrawn", (env) => fs.writeFile(grantsPath(env), JSON.stringify([grant({ files: undefined })])), "bridge_files_not_granted"],
    ["message grant narrowed", (env) => fs.writeFile(grantsPath(env), JSON.stringify([grant({ message: ["local"] })])), "bridge_thread_not_found"],
    ["grant disabled", (env) => fs.writeFile(grantsPath(env), JSON.stringify([grant({ enabled: false })])), "bridge_grant_revoked"],
    ["owner encryption on", (env) => fs.writeFile(dataPaths(env).attachmentEncryption, JSON.stringify({ version: 1, keys: [], policies: [{ ownerUserId: "owner-a", enabled: true, required: false }] })), "attachment_encryption_required"],
    ["corrupt registry", (env) => fs.writeFile(dataPaths(env).attachmentEncryption, "{not json"), "attachment_encryption_required"],
    ["remote thread changed", (env) => updateThread("delegated", { binding: { ...binding, remoteThreadId: "another-remote-thread" } }, env), "bridge_file_target_changed"],
    ["upload capability off", (env) => { env.ORKESTR_REMOTE_THREAD_BACKENDS_JSON = backends(false); }, "bridge_file_target_changed"],
  ]) {
    const { env, adapter } = await fixture(t);
    adapter.faults.health = true; // the input waits (held) after finish
    const { finished } = await upload(env, synthetic(120_000, label));
    assert.equal(finished.error, undefined, label);
    const held = await forward(env, adapter, finished.value.messageId, (message) => message?.remoteForwardHeld);
    assert.ok(held.remoteForwardHeld, `${label}: held`);
    await change(env);
    delete adapter.faults.health;
    const message = await forward(env, adapter, finished.value.messageId);
    assert.equal(message.state, "failed", label);
    assert.equal(message.error, `bridge_file_dispatch_refused:${reason}`, label);
    assert.equal(adapter.posts.attachments, 0, `${label}: no file sent`);
    assert.equal(adapter.posts.input, 0, `${label}: no input sent`);
    assert.doesNotMatch(JSON.stringify(adapter.inputs), /uploads\//, `${label}: no host path`);
    // The stored file is not deleted to undo the message.
    const [attached] = message.attachments;
    assert.ok((await fs.stat(attached.path)).isFile(), `${label}: stored file kept`);
  }
});

test("a stored file whose bytes changed (same size) is refused before it is sent", async (t) => {
  const { env, adapter } = await fixture(t);
  adapter.faults.health = true;
  const bytes = synthetic(130_000);
  const { finished } = await upload(env, bytes);
  await forward(env, adapter, finished.value.messageId, (message) => message?.remoteForwardHeld);
  const stored = (await listThreadMessages("delegated", env)).find((entry) => entry.id === finished.value.messageId).attachments[0].path;
  const tampered = Buffer.from(bytes);
  tampered[1000] ^= 0xff;
  await fs.writeFile(stored, tampered);
  delete adapter.faults.health;
  const message = await forward(env, adapter, finished.value.messageId);
  assert.equal(message.state, "failed");
  assert.equal(message.error, "remote_runtime_refused:whatsapp_remote_attachment_changed");
  assert.equal(adapter.posts.attachments, 0);
  assert.equal(adapter.posts.input, 0);
});

test("access revoked after the file was accepted and before the input: no input; the transmitted file is reported", async (t) => {
  const { env, adapter } = await fixture(t);
  adapter.faults.health = true;
  const { finished } = await upload(env, synthetic(140_000));
  await forward(env, adapter, finished.value.messageId, (message) => message?.remoteForwardHeld);
  adapter.afterUpload = () => fs.writeFile(grantsPath(env), JSON.stringify([grant({ files: undefined })]));
  delete adapter.faults.health;
  const message = await forward(env, adapter, finished.value.messageId);
  assert.equal(message.state, "failed");
  assert.equal(message.error, "bridge_file_dispatch_refused:bridge_files_not_granted");
  assert.equal(adapter.posts.attachments, 1, "the file had already been sent");
  assert.equal(adapter.uploads.size, 1, "and stays staged on the adapter (not undone)");
  assert.equal(adapter.posts.input, 0, "no input was posted");
  assert.equal(adapter.inputs.size, 0);
  const event = (await listEvents(env, 500)).find((entry) => entry.type === "remote_runtime_local_input_failed" && entry.messageId === message.id);
  assert.equal(event.attachmentsTransmitted, 1);
});

test("a bridge input with files but no verified dispatch record is refused (no path fallback)", async (t) => {
  const { env, adapter, home } = await fixture(t);
  const dir = path.join(home, "uploads", "delegated", "artifacts");
  await fs.mkdir(dir, { recursive: true });
  const file = path.join(dir, "unverified.txt");
  await fs.writeFile(file, "x");
  const message = await enqueueThreadInput("delegated", { source: "thread_bridge_message", text: "no record", ownerUserId: "owner-a",
    attachments: [{ path: file, filename: "unverified.txt", mimetype: "text/plain", size: 1 }] }, env);
  const settled = await forward(env, adapter, message.id);
  assert.equal(settled.error, "bridge_file_dispatch_refused:bridge_file_dispatch_unverified");
  assert.equal(adapter.posts.attachments + adapter.posts.input, 0);
});
