// MCP file transfer over the thread bridge, end to end through the stateless
// MCP protocol handler (handleModernMcpRequest, the same function the /mcp
// route calls for protocol 2026-07-28) with synthetic files only.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { appendThreadMessage, createThread } from "../packages/core/src/threads.js";
import { createUser } from "../packages/core/src/users.js";
import { materializeSandboxArtifact } from "../packages/core/src/thread-sandbox-artifacts.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { BRIDGE_FILE_MAX_BYTES } from "../packages/core/src/thread-bridge-files.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";

const VERSION = "2026-07-28";
const principal = { kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] };
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

async function fixture(t, { grant = {}, extraEnv = {} } = {}) {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-bridge-files-"));
  const env = { ORKESTR_HOME: home, ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite", ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_AUTO_RUN_THREAD_INPUT: "0", ...extraEnv };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{
    id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true,
    expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", ...grant,
  }]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "thread-a", ownerUserId: "owner-a", name: "Project" }, env);
  await createThread({ id: "thread-b", ownerUserId: "owner-a", name: "Other" }, env);
  t.after(async () => { await closeThreadMessageRegistryCache(); await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); });
  return { env, home };
}

let ids = 0;
async function call(env, name, args, who = principal) {
  const body = { jsonrpc: "2.0", id: ++ids, method: "tools/call", params: { name, arguments: args, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
  const headers = { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": name };
  const response = await handleModernMcpRequest({ body, headers, principal: who, env });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  const result = response.body.result;
  if (result.isError) return { error: JSON.parse(result.content[0].text).error, result };
  return { value: result.structuredContent, result };
}

// The thread's agent returns a generated file in its answer (an artifact in
// the thread's own uploads, attached to an assistant message).
async function agentReturns(env, threadId, name, bytes) {
  const stored = await materializeSandboxArtifact({ thread: { id: threadId }, filename: name, buffer: bytes, env });
  return appendThreadMessage(threadId, { role: "assistant", source: "codex-rollout", text: `Here is ${name}.`, attachments: [{ path: stored.path, filename: name, mimetype: "text/csv" }] }, env);
}

test("the file tools are listed on the protocol path with their schemas", async (t) => {
  const { env } = await fixture(t);
  const body = { jsonrpc: "2.0", id: 1, method: "tools/list", params: { _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
  const response = await handleModernMcpRequest({ body, headers: { "mcp-protocol-version": VERSION, "mcp-method": "tools/list" }, principal, env });
  const tools = Object.fromEntries(response.body.result.tools.map((tool) => [tool.name, tool]));
  for (const name of ["send_file", "list_thread_files", "read_thread_file"]) assert.ok(tools[name], name);
  assert.deepEqual(tools.send_file.inputSchema.required.sort(), ["content_base64", "file_name", "text", "thread_id"]);
  assert.equal(tools.read_thread_file.annotations.readOnlyHint, true);
  assert.equal(tools.send_file.annotations.readOnlyHint, false);
});

test("an assistant sends a file, the thread returns one, and both come back byte for byte", async (t) => {
  const { env, home } = await fixture(t);
  const sent = Buffer.from("name,amount\nalpha,1\nbeta,2\n", "utf8");
  const upload = await call(env, "send_file", {
    thread_id: "thread-a", text: "Please total this.", file_name: "input.csv", media_type: "text/csv",
    content_base64: sent.toString("base64"), sha256: sha256(sent), request_id: "files-1", deliver_to_whatsapp: false,
  });
  assert.equal(upload.error, undefined, upload.error);
  assert.equal(upload.value.duplicate, false);
  assert.equal(upload.value.file.name, "input.csv");
  assert.equal(upload.value.file.sha256, sha256(sent));
  assert.equal(upload.value.file.size, sent.length);
  assert.equal(upload.value.file.role, "user");
  // A retry with the same request_id returns the same message and file.
  const again = await call(env, "send_file", { thread_id: "thread-a", text: "Please total this.", file_name: "input.csv", media_type: "text/csv", content_base64: sent.toString("base64"), request_id: "files-1" });
  assert.equal(again.value.duplicate, true);
  assert.equal(again.value.file.file_id, upload.value.file.file_id);
  // Stored inside the thread's own uploads, never named by a path in answers.
  assert.doesNotMatch(JSON.stringify(upload.result), new RegExp(home.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));

  // The agent answers with a generated file (bytes that are not valid UTF-8 too).
  const generated = Buffer.concat([Buffer.from("total,3\n"), Buffer.from([0xff, 0x00, 0xfe])]);
  await agentReturns(env, "thread-a", "result.csv", generated);

  const listed = await call(env, "list_thread_files", { thread_id: "thread-a" });
  assert.deepEqual(listed.value.files.map((file) => [file.name, file.role, file.size, file.sha256, file.readable]), [
    ["result.csv", "assistant", generated.length, sha256(generated), true],
    ["input.csv", "user", sent.length, sha256(sent), true],
  ]);
  assert.doesNotMatch(JSON.stringify(listed.result), /uploads|artifacts|\/tmp\//);

  for (const [file, bytes, type] of [[listed.value.files[0], generated, "text/csv"], [listed.value.files[1], sent, "text/csv"]]) {
    const read = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.file_id });
    const got = Buffer.from(read.value.content_base64, "base64");
    assert.ok(got.equals(bytes), file.name);
    assert.equal(read.value.sha256, sha256(got));
    assert.equal(read.value.media_type, type);
    assert.equal(read.value.name, file.name);
    // Also an embedded MCP resource with the same bytes; the uri is no link.
    const resource = read.result.content.find((entry) => entry.type === "resource").resource;
    assert.ok(Buffer.from(resource.blob, "base64").equals(bytes));
    assert.match(resource.uri, /^orkestr-thread-file:thread-a\//);
  }
});

test("files of another thread, missing files and threads outside the grant are refused", async (t) => {
  const { env } = await fixture(t, { grant: { observe: ["thread-a"], message: ["thread-a"] } });
  const bytes = Buffer.from("secret plan of thread a");
  const upload = await call(env, "send_file", { thread_id: "thread-a", text: "file", file_name: "plan.txt", media_type: "text/plain", content_base64: bytes.toString("base64") });
  const fileId = upload.value.file.file_id;
  // The id of thread a's file is not found through thread b, and thread b is
  // outside this grant anyway.
  const crossed = await call(env, "read_thread_file", { thread_id: "thread-b", file_id: fileId });
  assert.ok(crossed.error, "cross-thread read refused");
  assert.equal((await call(env, "list_thread_files", { thread_id: "thread-b" })).error !== undefined, true);
  assert.equal((await call(env, "send_file", { thread_id: "thread-b", text: "x", file_name: "a.txt", content_base64: "YQ==" })).error !== undefined, true);
  // Missing and path-like ids are just not found.
  for (const id of ["att_00000000000000000000000000000000", "../../etc/passwd", "/tmp/x"]) {
    const missing = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: id });
    assert.equal(missing.error, "bridge_file_not_found", id);
  }
  // Without the message scope nothing can be sent; reading needs only read.
  const reader = { ...principal, scopes: ["threads:read"] };
  assert.equal((await call(env, "send_file", { thread_id: "thread-a", text: "x", file_name: "a.txt", content_base64: "YQ==" }, reader)).error, "insufficient_scope");
  assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: fileId }, reader)).error, undefined);
});

test("a file in another thread of the same grant is still not reachable by its id", async (t) => {
  const { env } = await fixture(t);
  const upload = await call(env, "send_file", { thread_id: "thread-a", text: "file", file_name: "a.txt", content_base64: Buffer.from("only a").toString("base64") });
  const crossed = await call(env, "read_thread_file", { thread_id: "thread-b", file_id: upload.value.file.file_id });
  assert.equal(crossed.error, "bridge_file_not_found");
  assert.deepEqual((await call(env, "list_thread_files", { thread_id: "thread-b" })).value.files, []);
});

test("malformed, oversized and secret-looking uploads are refused before anything is stored", async (t) => {
  const { env, home } = await fixture(t);
  const ok = Buffer.from("ok").toString("base64");
  const cases = [
    [{ content_base64: "abc" }, "bridge_file_invalid"],
    [{ content_base64: "YQ" }, "bridge_file_invalid"],
    [{ content_base64: "Y Q==" }, "bridge_file_invalid"],
    [{ content_base64: "YR==" }, "bridge_file_invalid"],
    [{ file_name: "../escape.txt" }, "bridge_file_name_invalid"],
    [{ file_name: "dir/file.txt" }, "bridge_file_name_invalid"],
    [{ file_name: ".env" }, "bridge_file_name_invalid"],
    [{ file_name: "id_rsa" }, "bridge_file_name_invalid"],
    [{ file_name: "prod.pem" }, "bridge_file_name_invalid"],
    [{ media_type: "text plain" }, "bridge_file_media_type_invalid"],
    [{ sha256: "0".repeat(64) }, "bridge_file_checksum_mismatch"],
    [{ content_base64: Buffer.alloc(BRIDGE_FILE_MAX_BYTES + 1, 97).toString("base64") }, "bridge_file_too_large"],
  ];
  for (const [change, expected] of cases) {
    const outcome = await call(env, "send_file", { thread_id: "thread-a", text: "x", file_name: "a.txt", content_base64: ok, ...change });
    assert.equal(outcome.error, expected, JSON.stringify(change).slice(0, 80));
  }
  // Too long for the schema at all.
  const tooLong = await call(env, "send_file", { thread_id: "thread-a", text: "x", file_name: "a.txt", content_base64: "A".repeat(200_000) });
  assert.equal(tooLong.error, "invalid_arguments");
  // Nothing was stored for the refused uploads.
  const artifacts = await fs.readdir(path.join(home, "uploads", "thread-a", "artifacts")).catch(() => []);
  assert.deepEqual(artifacts, []);
  // The largest allowed file goes through and comes back equal.
  const largest = Buffer.alloc(BRIDGE_FILE_MAX_BYTES, 98);
  const upload = await call(env, "send_file", { thread_id: "thread-a", text: "x", file_name: "large.bin", content_base64: largest.toString("base64") });
  const read = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: upload.value.file.file_id });
  assert.ok(Buffer.from(read.value.content_base64, "base64").equals(largest));
});

test("with the owner's attachment encryption required, no plaintext is returned", async (t) => {
  const { env } = await fixture(t);
  const upload = await call(env, "send_file", { thread_id: "thread-a", text: "file", file_name: "a.txt", content_base64: Buffer.from("plain").toString("base64") });
  env.ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED = "1";
  const read = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: upload.value.file.file_id });
  assert.equal(read.error, "attachment_encryption_required");
  const listed = await call(env, "list_thread_files", { thread_id: "thread-a" });
  assert.equal(listed.value.files[0].readable, false);
});
