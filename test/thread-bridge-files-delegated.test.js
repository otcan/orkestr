// MCP file transfer with a thread delegated to a remote runtime (Orkestr V2),
// through the real forwarding and import code against a synthetic adapter
// (no network, no real V2): the assistant's file reaches the adapter as bytes,
// the reply's file is kept before the delivery acknowledgement, and the
// assistant reads it back through the MCP protocol handler.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { forwardLocalInputToRemote, resetLocalInputKindsCacheForTest } from "../packages/connectors/src/whatsapp-remote-local-input.js";
import { syncRemoteWhatsAppThreadMessages } from "../packages/connectors/src/whatsapp-remote-runtime.js";
import { routeHeldLocalInputs } from "../packages/core/src/remote-runtime-held-inputs.js";
import { resetThreadInputDeliveryTimersForTest } from "../packages/core/src/runtime-leases.js";
import { createThread, getThread, listThreadMessages } from "../packages/core/src/threads.js";
import { createUser } from "../packages/core/src/users.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { BRIDGE_FILE_MAX_BYTES } from "../packages/core/src/thread-bridge-files.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";
import { listEvents } from "../packages/storage/src/store.js";
import { dataPaths } from "../packages/storage/src/paths.js";
import { downloadThreadFile } from "../examples/mcp-file-download/download-thread-file.mjs";
import { discardReplyCopyForTest, keepBridgeReplyFiles } from "../packages/connectors/src/thread-bridge-remote-files.js";
import { appendThreadMessage } from "../packages/core/src/threads.js";
import { installSandboxArtifactFile } from "../packages/core/src/thread-sandbox-artifacts.js";

const VERSION = "2026-07-28";
const principal = { kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] };
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const binding = {
  connector: "whatsapp", chatId: "example-chat@g.us", responderAccountId: "example-account",
  remoteBackend: "example-backend", remoteThreadId: "example-remote-thread", remoteRuntimeEnabled: true, mirrorToWhatsApp: false,
};

// The V2 adapter's routes the V1 side uses: health, attachment staging,
// input, listing, mirror acknowledgements and reply-file download (served
// only until the reply's delivery is acknowledged, like the real adapter).
function fakeAdapter() {
  const state = { uploads: new Map(), inputs: new Map(), replies: [], files: new Map(), serve: new Map(), acked: false, downloads: [], hosts: [] };
  state.fetch = async (url, options = {}) => {
    const parsed = new URL(String(url));
    state.hosts.push({ host: parsed.host, authorization: options.headers?.authorization || "" });
    if (parsed.host !== "adapter.example.test") return new Response("elsewhere", { status: 200 });
    assert.equal(options.headers?.authorization, "Bearer public-test-token");
    const route = parsed.pathname;
    if (route.endsWith("/health")) return Response.json({ ok: true, state: "enabled", inputKinds: ["whatsapp_inbound", "v1_local"] });
    if (route.endsWith("/attachments") && options.method === "POST") {
      const body = JSON.parse(options.body);
      const bytes = Buffer.from(body.contentBase64, "base64");
      assert.equal(sha256(bytes), body.sha256, "the bytes arrive intact");
      const uploadId = `upload-${state.uploads.size + 1}`;
      state.uploads.set(uploadId, { ...body, bytes });
      return Response.json({ ok: true, upload: { uploadId, sha256: body.sha256 } });
    }
    if (route.endsWith("/input")) {
      const body = JSON.parse(options.body);
      const row = state.inputs.get(body.publicMessageId) || { id: `remote-${state.inputs.size + 1}`, body };
      state.inputs.set(body.publicMessageId, row);
      return Response.json({ ok: true, message: { id: row.id, role: "user", state: "delivered", deliveryState: "delivered" } }, { status: 202 });
    }
    if (route.endsWith("/messages")) {
      const messages = [];
      for (const [publicId, row] of state.inputs) {
        messages.push({ id: row.id, role: "user", text: row.body.text, publicMessageId: publicId, publicThreadId: row.body.publicThreadId,
          source: row.body.source, connector: "orkestr-v1", origin: "v1_local", state: "delivered", deliveryState: "delivered" });
        messages.push(...state.replies.filter((reply) => reply.parentMessageId === row.id));
      }
      return Response.json({ ok: true, messages, mirrorAck: { version: 1, ackedThrough: 0, outstandingInputs: state.inputs.size } });
    }
    if (route.endsWith("/mirror-acks")) {
      state.acked = true;
      return Response.json({ ok: true, sequence: 1, ackedThrough: 1, settled: true });
    }
    const download = /\/attachments\/([^/]+)\/download$/.exec(route);
    if (download) {
      state.downloads.push(download[1]);
      const id = decodeURIComponent(download[1]);
      if (state.serve.has(id) && !state.acked) return state.serve.get(id)(options);
      const bytes = state.files.get(id);
      if (!bytes || state.acked) return new Response("not found", { status: 404 });
      return new Response(bytes, { status: 200, headers: { "content-type": "application/octet-stream", "content-length": String(bytes.length) } });
    }
    throw new Error(`unexpected ${route}`);
  };
  state.reply = (inputRemoteId, text, files) => {
    for (const file of files) state.files.set(file.id, file.bytes);
    state.replies.push({ id: `reply-${state.replies.length + 1}`, role: "assistant", state: "completed", phase: "final_answer", kind: "final",
      source: "rust-v2-pilot", parentMessageId: inputRemoteId, text, exportSequence: state.replies.length + 1,
      attachments: files.map((file) => ({ id: file.id, filename: file.filename, mimetype: file.mimetype, size: file.size ?? file.bytes.length,
        ...(file.sha256 === null ? {} : { sha256: file.sha256 ?? sha256(file.bytes) }),
        ...(file.downloadUrl ? { downloadUrl: file.downloadUrl } : {}) })) });
  };
  return state;
}

async function fixture(t, { files = "all", extraEnv = {} } = {}) {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "bridge-files-delegated-"));
  const env = {
    HOME: home, ORKESTR_HOME: home, PATH: process.env.PATH, ORKESTR_CLAUDE_CODE_ENABLED: "0", ORKESTR_AUTO_RUN_THREAD_INPUT: "0",
    ORKESTR_CODEX_BIN: path.join(home, "missing-codex"), ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite",
    ORKESTR_THREAD_BRIDGE_ENABLED: "1",
    ORKESTR_REMOTE_THREAD_BACKENDS_JSON: JSON.stringify({ "example-backend": { baseUrl: "http://adapter.example.test", token: "public-test-token", attachmentUpload: true } }),
    ...extraEnv,
  };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{
    id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true,
    expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", ...(files ? { files } : {}),
  }]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "delegated", ownerUserId: "owner-a", name: "Delegated project", binding }, env);
  resetLocalInputKindsCacheForTest();
  t.after(async () => {
    resetThreadInputDeliveryTimersForTest();
    resetLocalInputKindsCacheForTest();
    await closeThreadMessageRegistryCache();
    await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
  });
  return env;
}

let ids = 0;
async function call(env, name, args) {
  const body = { jsonrpc: "2.0", id: ++ids, method: "tools/call", params: { name, arguments: args, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
  const response = await handleModernMcpRequest({ body, headers: { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": name }, principal, env });
  const result = response.body.result;
  return result.isError ? { error: JSON.parse(result.content[0].text).error } : { value: result.structuredContent };
}

test("a file goes to the delegated V2 thread as bytes and its reply file comes back through MCP", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  // Background input delivery uses the global fetch: point it at the adapter.
  const originalFetch = globalThis.fetch;
  globalThis.fetch = adapter.fetch;
  t.after(() => { globalThis.fetch = originalFetch; });
  const input = Buffer.from("item,qty\nwidget,3\n");
  const sent = await call(env, "send_file", { thread_id: "delegated", text: "Total the attached list.", file_name: "list.csv", media_type: "text/csv",
    content_base64: input.toString("base64"), request_id: "delegated-1", deliver_to_whatsapp: false });
  assert.equal(sent.error, undefined, sent.error);

  // The real V1 -> remote forwarding of held input (the background delivery
  // may already be doing it; then this waits for it).
  const forwarded = async () => (await listThreadMessages("delegated", env)).find((m) => m.id === sent.value.messageId)?.remoteMessageId;
  for (let attempt = 0; attempt < 50 && !(await forwarded()); attempt++) {
    await routeHeldLocalInputs(await getThread("delegated", env), env, { fetchImpl: adapter.fetch, forward: forwardLocalInputToRemote });
    if (!(await forwarded())) await new Promise((resolve) => setTimeout(resolve, 100));
  }
  assert.equal(adapter.inputs.size, 1, "the input reached the remote runtime");
  assert.ok(await forwarded(), "and the local message knows its remote id");
  const [upload] = adapter.uploads.values();
  assert.ok(upload.bytes.equals(input), "the remote runtime received the exact bytes");
  assert.equal(upload.filename, "list.csv");
  const [row] = adapter.inputs.values();
  assert.deepEqual(row.body.attachments, [{ uploadId: "upload-1", sha256: sha256(input) }]);
  assert.doesNotMatch(row.body.text, /uploads\/|artifacts/, "no V1 host path in the remote input");

  // The remote agent answers with a generated file and one over the single-call limit (kept for ranged reads).
  const result = Buffer.concat([Buffer.from("item,total\nwidget,3\n"), Buffer.from([0xff, 0x00])]);
  const large = Buffer.alloc(BRIDGE_FILE_MAX_BYTES + 1, 1);
  adapter.reply(row.id, "Done, see the file.", [
    { id: "remote-file-1", filename: "result.csv", mimetype: "text/csv", bytes: result },
    { id: "remote-file-2", filename: "large.bin", mimetype: "application/octet-stream", bytes: large },
  ]);
  // The real import: reply appended, both files kept, delivery acknowledged.
  const synced = await syncRemoteWhatsAppThreadMessages(env, adapter.fetch);
  const states = (await listThreadMessages("delegated", env)).map((m) => [m.role, m.state, m.remoteMessageId || "", (m.attachments || []).length]);
  assert.equal(adapter.acked, true, JSON.stringify({ synced, states, downloads: adapter.downloads }));
  assert.deepEqual(adapter.downloads, ["remote-file-1", "remote-file-2"], "both files were fetched, before the acknowledgement");
  const reply = (await listThreadMessages("delegated", env)).find((message) => message.role === "assistant");
  const kept = reply.attachments.find((attachment) => attachment.filename === "result.csv");
  assert.equal(kept.downloadable, false, "the descriptor stays remote for other consumers");
  assert.equal(reply.bridgeReplyFiles[kept.id].sha256, sha256(result));
  const largeKept = reply.attachments.find((attachment) => attachment.filename === "large.bin");
  assert.equal(reply.bridgeReplyFiles[largeKept.id].size, large.length, "the large file was kept too");

  // Through MCP: the reply file is listed and read back byte for byte, after
  // the adapter has stopped serving it.
  const listed = await call(env, "list_thread_files", { thread_id: "delegated" });
  assert.deepEqual(listed.value.files.map((file) => [file.name, file.role, file.readable, file.ranged]),
    [["result.csv", "assistant", true, undefined], ["large.bin", "assistant", true, true], ["list.csv", "user", true, undefined]]);
  const read = await call(env, "read_thread_file", { thread_id: "delegated", file_id: listed.value.files[0].file_id });
  assert.ok(Buffer.from(read.value.content_base64, "base64").equals(result));
  assert.equal(read.value.sha256, sha256(result));
  assert.equal(read.value.media_type, "text/csv");

  // A kept copy that no longer matches its recorded digest is not served.
  await fs.writeFile(reply.bridgeReplyFiles[kept.id].path, Buffer.from("tampered"));
  assert.equal((await call(env, "read_thread_file", { thread_id: "delegated", file_id: listed.value.files[0].file_id })).error, "bridge_file_not_found");
});

test("without the thread bridge enabled, reply files are not fetched for it", async (t) => {
  const env = await fixture(t);
  env.ORKESTR_THREAD_BRIDGE_ENABLED = "0";
  const adapter = fakeAdapter();
  const { appendThreadMessage } = await import("../packages/core/src/threads.js");
  const local = await appendThreadMessage("delegated", { role: "user", state: "queued", source: "ui", text: "Example input" }, env);
  await routeHeldLocalInputs(await getThread("delegated", env), env, { fetchImpl: adapter.fetch, forward: forwardLocalInputToRemote });
  const [row] = adapter.inputs.values();
  adapter.reply(row.id, "Answer.", [{ id: "remote-file-1", filename: "a.txt", mimetype: "text/plain", bytes: Buffer.from("a") }]);
  await syncRemoteWhatsAppThreadMessages(env, adapter.fetch);
  assert.deepEqual(adapter.downloads, []);
  assert.ok(local.id);
});

// One input forwarded to the adapter (the real held-input path) and one reply
// with `files` imported by the real sync; returns the stored reply.
async function replyWith(t, env, adapter, files, options = {}) {
  const originalFetch = globalThis.fetch;
  globalThis.fetch = adapter.fetch;
  t.after(() => { globalThis.fetch = originalFetch; });
  const { appendThreadMessage } = await import("../packages/core/src/threads.js");
  const local = await appendThreadMessage("delegated", { role: "user", state: "queued", source: "ui", text: "Example input" }, env);
  const forwarded = async () => (await listThreadMessages("delegated", env)).find((m) => m.id === local.id)?.remoteMessageId;
  for (let attempt = 0; attempt < 50 && !(await forwarded()); attempt++) {
    await routeHeldLocalInputs(await getThread("delegated", env), env, { fetchImpl: adapter.fetch, forward: forwardLocalInputToRemote });
    if (!(await forwarded())) await new Promise((resolve) => setTimeout(resolve, 100));
  }
  const [row] = adapter.inputs.values();
  adapter.reply(row.id, "Answer.", files);
  await (options.duringSync ? options.duringSync(syncRemoteWhatsAppThreadMessages(env, adapter.fetch)) : syncRemoteWhatsAppThreadMessages(env, adapter.fetch));
  assert.equal(adapter.acked, true, "the reply is acknowledged whatever happened to its files");
  return (await listThreadMessages("delegated", env)).find((message) => message.role === "assistant");
}
const notKept = async (env) => (await listEvents(env, 500)).filter((event) => event.type === "thread_bridge_reply_file_not_kept").map((event) => event.reason);

test("a reply body longer than the limit is cut off while streaming, with or without Content-Length", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const big = Buffer.alloc(BRIDGE_FILE_MAX_BYTES * 4, 2);
  let streamed = 0;
  // Declared small, no Content-Length, served in chunks far past the limit.
  adapter.serve.set("lies", () => new Response(new ReadableStream({
    pull(controller) {
      if (streamed >= big.length) return controller.close();
      const chunk = big.subarray(streamed, streamed + 16 * 1024);
      streamed += chunk.length;
      controller.enqueue(chunk);
    },
  }), { status: 200 }));
  // A Content-Length beyond the limit is refused before reading.
  adapter.serve.set("long", () => new Response(big, { status: 200, headers: { "content-length": String(big.length) } }));
  const reply = await replyWith(t, env, adapter, [
    { id: "lies", filename: "lies.bin", mimetype: "application/octet-stream", bytes: Buffer.from("x"), size: 10 },
    { id: "long", filename: "long.bin", mimetype: "application/octet-stream", bytes: Buffer.from("y"), size: 10 },
  ]);
  assert.equal(reply.bridgeReplyFiles, undefined);
  assert.ok(streamed < big.length, `stopped reading after ${streamed} of ${big.length} bytes`);
  assert.deepEqual((await notKept(env)).sort(), ["too_large", "too_large"]);
});

test("a download URL in the reply is never used and redirects are refused", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const good = Buffer.from("same origin only\n");
  adapter.serve.set("moved", () => new Response(null, { status: 302, headers: { location: "http://evil.example.test/steal" } }));
  const reply = await replyWith(t, env, adapter, [
    { id: "pointed", filename: "pointed.txt", mimetype: "text/plain", bytes: good, downloadUrl: "http://evil.example.test/steal" },
    { id: "moved", filename: "moved.txt", mimetype: "text/plain", bytes: Buffer.from("z") },
  ]);
  assert.deepEqual(adapter.hosts.filter((entry) => entry.host !== "adapter.example.test"), [], "no request, and no token, left the backend origin");
  const copies = Object.values(reply.bridgeReplyFiles);
  assert.equal(copies.length, 1);
  assert.equal(copies[0].sha256, sha256(good));
  assert.ok((await fs.readFile(copies[0].path)).equals(good));
  assert.deepEqual(await notKept(env), ["redirect"]);
  const listed = await call(env, "list_thread_files", { thread_id: "delegated" });
  const read = await call(env, "read_thread_file", { thread_id: "delegated", file_id: listed.value.files.find((file) => file.name === "pointed.txt").file_id });
  assert.ok(Buffer.from(read.value.content_base64, "base64").equals(good));
});

test("without a file grant, or with the owner's encryption required, nothing is fetched or kept", async (t) => {
  for (const options of [{ files: null }, { files: ["another-thread"] }, { extraEnv: { ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED: "1" } }]) {
    const env = await fixture(t, options);
    const adapter = fakeAdapter();
    const reply = await replyWith(t, env, adapter, [{ id: "f", filename: "f.txt", mimetype: "text/plain", bytes: Buffer.from("plain") }]);
    assert.deepEqual(adapter.downloads, [], JSON.stringify(options));
    assert.equal(reply.bridgeReplyFiles, undefined, JSON.stringify(options));
  }
});

// A download that waits until the test lets it finish.
function delayed(adapter, id, bytes) {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  let started;
  const requested = new Promise((resolve) => { started = resolve; });
  adapter.serve.set(id, async () => {
    started();
    await gate;
    return new Response(bytes, { status: 200 });
  });
  return { release, requested };
}
const artifactsOf = async (env) => fs.readdir(path.join(env.ORKESTR_HOME, "uploads", "delegated", "artifacts")).catch(() => []);

test("consent withdrawn or encryption turned on during the download leaves no copy and no link", async (t) => {
  const grantsFile = (env) => path.join(env.ORKESTR_HOME, "thread-bridge-grants.json");
  for (const [label, change] of [
    ["file consent withdrawn", async (env) => {
      const grants = JSON.parse(await fs.readFile(grantsFile(env), "utf8"));
      await fs.writeFile(grantsFile(env), JSON.stringify(grants.map(({ files, ...grant }) => grant)));
    }],
    ["encryption turned on", async (env) => { env.ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED = "1"; }],
  ]) {
    const env = await fixture(t);
    const adapter = fakeAdapter();
    const bytes = Buffer.from(`reply for ${label}\n`);
    const slow = delayed(adapter, "slow", bytes);
    const before = await artifactsOf(env);
    const reply = await replyWith(t, env, adapter, [{ id: "slow", filename: "slow.txt", mimetype: "text/plain", bytes }], {
      duringSync: async (sync) => {
        await slow.requested;
        await change(env);
        slow.release();
        await sync;
      },
    });
    assert.equal(reply.bridgeReplyFiles, undefined, label);
    assert.deepEqual(await artifactsOf(env), before, `${label}: no new plaintext copy`);
    assert.deepEqual(await notKept(env), ["not_allowed_now"], label);
  }
});

test("an unreadable encryption registry counts as encryption that may apply", async (t) => {
  const env = await fixture(t);
  await fs.writeFile(dataPaths(env).attachmentEncryption, "{not json");
  const adapter = fakeAdapter();
  const reply = await replyWith(t, env, adapter, [{ id: "f", filename: "f.txt", mimetype: "text/plain", bytes: Buffer.from("x") }]);
  assert.deepEqual(adapter.downloads, []);
  assert.equal(reply.bridgeReplyFiles, undefined);
});

test("a reply file kept earlier is not served once the encryption registry is corrupted or malformed", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const bytes = Buffer.from("kept while the registry was fine\n");
  const reply = await replyWith(t, env, adapter, [{ id: "k", filename: "kept.txt", mimetype: "text/plain", bytes }]);
  const fileId = reply.attachments.find((entry) => entry.filename === "kept.txt").id;
  assert.ok(reply.bridgeReplyFiles?.[fileId], "kept");
  assert.ok(Buffer.from((await call(env, "read_thread_file", { thread_id: "delegated", file_id: fileId })).value.content_base64, "base64").equals(bytes));
  for (const corrupt of ["{not json", "[]", JSON.stringify({ policies: { owner: "x" } }), JSON.stringify({ policies: [{ ownerUserId: "owner-a", enabled: "no" }] })]) {
    await fs.writeFile(dataPaths(env).attachmentEncryption, corrupt);
    assert.equal((await call(env, "read_thread_file", { thread_id: "delegated", file_id: fileId })).error, "attachment_encryption_required", corrupt);
    assert.equal((await call(env, "read_thread_file", { thread_id: "delegated", file_id: fileId, offset: 0 })).error, "attachment_encryption_required", corrupt);
    const listed = (await call(env, "list_thread_files", { thread_id: "delegated" })).value.files.find((file) => file.file_id === fileId);
    assert.deepEqual([listed.sha256, listed.readable, listed.reason], [null, false, "encryption_required"], corrupt);
  }
});

test("a different or oversized file already at the destination is neither read whole nor replaced", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const bytes = Buffer.from("the real reply\n");
  const dir = path.join(env.ORKESTR_HOME, "uploads", "delegated", "artifacts");
  await fs.mkdir(dir, { recursive: true, mode: 0o700 });
  const squatter = path.join(dir, `${sha256(bytes)}-reply.txt`);
  const oversized = Buffer.alloc(BRIDGE_FILE_MAX_BYTES * 3, 9);
  await fs.writeFile(squatter, oversized, { mode: 0o600 });
  const reply = await replyWith(t, env, adapter, [{ id: "r", filename: "reply.txt", mimetype: "text/plain", bytes }]);
  assert.equal(reply.bridgeReplyFiles, undefined);
  assert.deepEqual(await notKept(env), ["artifact_conflict"]);
  assert.ok((await fs.readFile(squatter)).equals(oversized), "the existing file is untouched");
});

test("an identical file already at the destination is reused, and kept even when access ends mid-download", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const bytes = Buffer.from("shared bytes\n");
  const dir = path.join(env.ORKESTR_HOME, "uploads", "delegated", "artifacts");
  await fs.mkdir(dir, { recursive: true, mode: 0o700 });
  const existing = path.join(dir, `${sha256(bytes)}-shared.txt`);
  await fs.writeFile(existing, bytes, { mode: 0o600 });
  const slow = delayed(adapter, "shared", bytes);
  const reply = await replyWith(t, env, adapter, [{ id: "shared", filename: "shared.txt", mimetype: "text/plain", bytes }], {
    duringSync: async (sync) => {
      await slow.requested;
      env.ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED = "1";
      slow.release();
      await sync;
    },
  });
  assert.equal(reply.bridgeReplyFiles, undefined);
  assert.ok((await fs.readFile(existing)).equals(bytes), "another consumer's identical file is not removed");
});

// --- Large reply files (over the 48 KiB single-call limit, up to 10 MiB).

const MiB = 1024 * 1024;
function synthetic(size, seed) {
  const out = Buffer.alloc(size);
  for (let block = 0, offset = 0; offset < size; block += 1) offset += createHash("sha256").update(`${seed}-${block}`).digest().copy(out, offset);
  return out;
}
const staging = async (env) => fs.readdir(path.join(env.ORKESTR_HOME, "bridge-reply-staging")).catch(() => []);
const download = (env, fileId, destination) => downloadThreadFile({ callTool: (name, args) => call(env, name, args), threadId: "delegated", fileId, destination });

// A download whose body stops halfway until the test lets it go on.
function pausedBody(adapter, id, bytes) {
  let release;
  const gate = new Promise((resolve) => { release = resolve; });
  let halfway;
  const reached = new Promise((resolve) => { halfway = resolve; });
  adapter.serve.set(id, () => {
    let sent = 0;
    return new Response(new ReadableStream({
      async pull(controller) {
        if (sent >= bytes.length) return controller.close();
        if (sent >= bytes.length / 2) { halfway(); await gate; }
        const chunk = bytes.subarray(sent, sent + 256 * 1024);
        sent += chunk.length;
        controller.enqueue(chunk);
      },
    }), { status: 200, headers: { "content-length": String(bytes.length) } });
  });
  return { release, reached };
}

test("2 MiB and 10 MiB reply files are kept before the acknowledgement and read back in ranges after it", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const report = Buffer.concat([Buffer.from("%PDF-1.7\n"), synthetic(2 * MiB - 9, "report")]);
  const data = synthetic(10 * MiB, "data");
  const reply = await replyWith(t, env, adapter, [
    { id: "report", filename: "report.pdf", mimetype: "application/pdf", bytes: report },
    { id: "data", filename: "data.bin", mimetype: "application/octet-stream", bytes: data },
  ]);
  assert.equal(adapter.acked, true);
  assert.deepEqual(adapter.downloads.sort(), ["data", "report"], "fetched before the acknowledgement");
  assert.deepEqual(Object.values(reply.bridgeReplyFiles).map((copy) => copy.size).sort((a, b) => a - b), [report.length, data.length]);
  assert.deepEqual(await staging(env), [], "no temporary file left");
  // After the acknowledgement the adapter no longer serves them; the copies do.
  const listed = (await call(env, "list_thread_files", { thread_id: "delegated" })).value.files;
  assert.deepEqual(listed.filter((file) => file.role === "assistant").map((file) => [file.name, file.readable, file.ranged, file.size]).sort(),
    [["data.bin", true, true, data.length], ["report.pdf", true, true, report.length]]);
  for (const [name, bytes] of [["report.pdf", report], ["data.bin", data]]) {
    const file = listed.find((entry) => entry.name === name);
    const got = await download(env, file.file_id, path.join(env.ORKESTR_HOME, `back-${name}`));
    assert.equal(got.sha256, sha256(bytes), name);
    assert.ok((await fs.readFile(path.join(env.ORKESTR_HOME, `back-${name}`))).equals(bytes), name);
    assert.equal(got.calls, Math.ceil(bytes.length / (48 * 1024)), name);
  }
  // A repeated import fetches nothing again.
  const before = adapter.downloads.length;
  const stored = (await listThreadMessages("delegated", env)).find((message) => message.role === "assistant");
  assert.deepEqual(await keepBridgeReplyFiles({ thread: await getThread("delegated", env), message: stored, env, fetchImpl: adapter.fetch }), []);
  assert.equal(adapter.downloads.length, before);
});

test("large reply files with a missing or wrong digest, a wrong size, a redirect or an oversize body are not kept, with the reason listed", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const bytes = synthetic(100_000, "bad");
  adapter.serve.set("truncated", () => new Response(bytes.subarray(0, 60_000), { status: 200 }));
  adapter.serve.set("oversize", () => new Response(Buffer.concat([bytes, bytes]), { status: 200 }));
  adapter.serve.set("redirect", () => new Response(null, { status: 302, headers: { location: "http://adapter.example.test/elsewhere" } }));
  const reply = await replyWith(t, env, adapter, [
    { id: "nodigest", filename: "nodigest.bin", mimetype: "application/octet-stream", bytes, sha256: null },
    { id: "wronghash", filename: "wronghash.bin", mimetype: "application/octet-stream", bytes, sha256: sha256(Buffer.from("other")) },
    { id: "truncated", filename: "truncated.bin", mimetype: "application/octet-stream", bytes },
    { id: "oversize", filename: "oversize.bin", mimetype: "application/octet-stream", bytes },
    { id: "redirect", filename: "redirect.bin", mimetype: "application/octet-stream", bytes },
    { id: "huge", filename: "huge.bin", mimetype: "application/octet-stream", bytes: Buffer.from("x"), size: 10 * MiB + 1 },
  ]);
  assert.equal(reply.bridgeReplyFiles, undefined);
  assert.ok(!adapter.downloads.includes("nodigest") && !adapter.downloads.includes("huge"), "refused before any download");
  const listed = (await call(env, "list_thread_files", { thread_id: "delegated" })).value.files.filter((file) => file.role === "assistant");
  assert.deepEqual(Object.fromEntries(listed.map((file) => [file.name, [file.readable, file.reason, file.not_kept_reason]])), {
    "nodigest.bin": [false, "not_kept", "digest_missing"],
    "wronghash.bin": [false, "not_kept", "digest_mismatch"],
    "truncated.bin": [false, "not_kept", "truncated"],
    "oversize.bin": [false, "not_kept", "too_large"],
    "redirect.bin": [false, "not_kept", "redirect"],
    "huge.bin": [false, "not_kept", "too_large"],
  });
  assert.deepEqual(await artifactsOf(env), []);
  assert.deepEqual(await staging(env), []);
});

test("consent withdrawn or encryption turned on in the middle of a large body keeps nothing", async (t) => {
  for (const [label, change] of [
    ["file consent withdrawn", (env) => fs.writeFile(path.join(env.ORKESTR_HOME, "thread-bridge-grants.json"), JSON.stringify([{
      id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true,
      expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all" }]))],
    ["encryption turned on", (env) => fs.writeFile(dataPaths(env).attachmentEncryption, JSON.stringify({ version: 1, keys: [], policies: [{ ownerUserId: "owner-a", enabled: true, required: false }] }))],
    ["registry corrupted", (env) => fs.writeFile(dataPaths(env).attachmentEncryption, "{not json")],
  ]) {
    const env = await fixture(t);
    const adapter = fakeAdapter();
    const bytes = synthetic(2 * MiB, label);
    const paused = pausedBody(adapter, "big", bytes);
    const reply = await replyWith(t, env, adapter, [{ id: "big", filename: "big.bin", mimetype: "application/octet-stream", bytes }], {
      duringSync: async (sync) => {
        await paused.reached;
        await change(env);
        paused.release();
        await sync;
      },
    });
    assert.equal(reply.bridgeReplyFiles, undefined, label);
    assert.deepEqual(await artifactsOf(env), [], `${label}: no plaintext copy`);
    assert.deepEqual(await staging(env), [], `${label}: temporary file removed`);
    assert.deepEqual(reply.bridgeReplyFilesNotKept, { [reply.attachments[0].id]: "not_allowed_now" }, label);
  }
});

test("per-import budget: files and declared bytes", async (t) => {
  const env = await fixture(t, { extraEnv: { ORKESTR_BRIDGE_REPLY_IMPORT_MAX_BYTES: String(3 * MiB) } });
  const adapter = fakeAdapter();
  const a = synthetic(2 * MiB, "a");
  const b = synthetic(2 * MiB, "b");
  const reply = await replyWith(t, env, adapter, [
    { id: "a", filename: "a.bin", mimetype: "application/octet-stream", bytes: a },
    { id: "b", filename: "b.bin", mimetype: "application/octet-stream", bytes: b },
  ]);
  assert.equal(Object.keys(reply.bridgeReplyFiles).length, 1);
  assert.deepEqual(Object.values(reply.bridgeReplyFilesNotKept), ["import_budget"]);
  assert.deepEqual(adapter.downloads, ["a"], "the file over budget is not fetched");
});

test("an existing identical or different artifact is never replaced; an unlinked new copy is removed only when no message uses it", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const bytes = synthetic(200_000, "shared");
  // The same file already sent into the thread by someone else.
  const thread = await getThread("delegated", env);
  const staged = path.join(env.ORKESTR_HOME, "source.bin");
  await fs.writeFile(staged, bytes);
  const existing = await installSandboxArtifactFile({ thread, filename: "shared.bin", sourcePath: staged, sha256: sha256(bytes), size: bytes.length, env });
  await appendThreadMessage("delegated", { role: "user", source: "ui", text: "here", attachments: [{ path: existing.path, filename: "shared.bin", mimetype: "application/octet-stream" }] }, env);
  const before = await fs.stat(existing.path);
  const reply = await replyWith(t, env, adapter, [{ id: "shared", filename: "shared.bin", mimetype: "application/octet-stream", bytes }]);
  const copy = Object.values(reply.bridgeReplyFiles)[0];
  assert.equal(copy.path, existing.path, "the identical file is reused");
  assert.equal((await fs.stat(existing.path)).ino, before.ino, "not replaced");
  // The cleanup rule: a referenced path is kept, an unreferenced new copy goes.
  await discardReplyCopyForTest("delegated", { path: existing.path, reused: false }, env);
  assert.ok((await fs.stat(existing.path)).isFile(), "referenced by messages: kept");
  const lonely = path.join(path.dirname(existing.path), `${"0".repeat(64)}-lonely.bin`);
  await fs.writeFile(lonely, "x");
  await discardReplyCopyForTest("delegated", { path: lonely, reused: false }, env);
  await assert.rejects(fs.stat(lonely));
  await fs.writeFile(lonely, "x");
  await discardReplyCopyForTest("delegated", { path: lonely, reused: true }, env);
  assert.ok((await fs.stat(lonely)).isFile(), "a reused file is never removed");
});

test("an import queued behind another with a stale copy of the reply fetches nothing again", async (t) => {
  const env = await fixture(t);
  const adapter = fakeAdapter();
  const bytes = synthetic(300_000, "stale");
  const reply = await replyWith(t, env, adapter, [{ id: "r", filename: "r.bin", mimetype: "application/octet-stream", bytes }]);
  assert.equal(Object.keys(reply.bridgeReplyFiles).length, 1);
  const before = adapter.downloads.length;
  // Two imports that both still hold the copy from before the file was kept.
  const stale = { ...reply, bridgeReplyFiles: undefined };
  const thread = await getThread("delegated", env);
  const results = await Promise.all([1, 2].map(() => keepBridgeReplyFiles({ thread, message: stale, env, fetchImpl: adapter.fetch })));
  assert.deepEqual(results, [[], []]);
  assert.equal(adapter.downloads.length, before, "no second download");
});
