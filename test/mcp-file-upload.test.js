// The upload client (examples/mcp-file-upload): the synthetic end-to-end
// exercise at a CI-friendly size (real server, OAuth consent with file access,
// /mcp), and client-side refusals. Synthetic files only.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { createThread, listThreadMessages } from "../packages/core/src/threads.js";
import { createUser } from "../packages/core/src/users.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";
import { uploadThreadFile, UploadError } from "../examples/mcp-file-upload/upload-thread-file.mjs";

const run = promisify(execFile);
const SCRIPT = fileURLToPath(new URL("../examples/mcp-file-upload/e2e-upload-synthetic.mjs", import.meta.url));
const VERSION = "2026-07-28";
const principal = { kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] };

test("the synthetic end-to-end upload exercise passes every check", async (t) => {
  const { stdout } = await run(process.execPath, [SCRIPT, "--size-bytes", "300000"], { env: { PATH: process.env.PATH }, timeout: 180_000 });
  const receipt = JSON.parse(stdout.trim().split("\n").pop());
  t.diagnostic(`upload calls ${receipt.upload?.calls}, ${receipt.upload?.ms} ms`);
  assert.equal(receipt.ok, true, JSON.stringify(receipt));
  assert.deepEqual(receipt.checks.filter((entry) => !entry.ok), []);
  assert.equal(receipt.checks.length, 11);
});

async function fixture(t) {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-upload-client-"));
  const env = { ORKESTR_HOME: home, ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite", ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_AUTO_RUN_THREAD_INPUT: "0" };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{ id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth",
    enabled: true, expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", files: "all" }]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "thread-a", ownerUserId: "owner-a", name: "Project" }, env);
  t.after(async () => { await closeThreadMessageRegistryCache(); await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); });
  let ids = 0;
  const callTool = async (name, args) => {
    const body = { jsonrpc: "2.0", id: ++ids, method: "tools/call", params: { name, arguments: args, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
    const result = (await handleModernMcpRequest({ body, headers: { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": name }, principal, env })).body.result;
    return result.isError ? { error: JSON.parse(result.content[0].text).error } : { value: result.structuredContent };
  };
  return { env, home, callTool };
}

test("a source file that changes during the upload is refused by the server, and nothing is sent", async (t) => {
  const { env, home, callTool } = await fixture(t);
  const file = path.join(home, "changing.bin");
  const bytes = Buffer.alloc(200_000, 7);
  await fs.writeFile(file, bytes);
  const changed = Buffer.from(bytes);
  changed[150_000] = 8;
  const result = uploadThreadFile({ callTool, threadId: "thread-a", filePath: file, text: "x",
    onProgress: async ({ index }) => { if (index === 0) await fs.writeFile(file, changed); } });
  await assert.rejects(result, (error) => error instanceof UploadError && error.code === "bridge_file_checksum_mismatch");
  assert.equal((await listThreadMessages("thread-a", env)).filter((message) => message.role === "user").length, 0);
  // A clean upload of the same file afterwards works, in one dispatch.
  const ok = await uploadThreadFile({ callTool, threadId: "thread-a", filePath: file, text: "x" });
  assert.equal(ok.sha256, createHash("sha256").update(changed).digest("hex"));
  assert.equal(ok.calls, 1 + Math.ceil(changed.length / (48 * 1024)) + 1);
});

test("the client refuses links, directories, empty and oversized files before any call", async (t) => {
  const { home } = await fixture(t);
  let calls = 0;
  const callTool = async () => { calls += 1; return { error: "unexpected" }; };
  const target = path.join(home, "real.bin");
  await fs.writeFile(target, "abc");
  await fs.symlink(target, path.join(home, "link.bin"));
  await fs.writeFile(path.join(home, "empty.bin"), "");
  await fs.writeFile(path.join(home, "big.bin"), Buffer.alloc(10 * 1024 * 1024 + 1));
  for (const [name, code] of [["link.bin", "upload_source_unreadable"], [".", "upload_source_unreadable"], ["empty.bin", "upload_source_size"], ["big.bin", "upload_source_size"], ["missing.bin", "upload_source_unreadable"]]) {
    await assert.rejects(uploadThreadFile({ callTool, threadId: "thread-a", filePath: path.join(home, name), text: "x" }), (error) => error.code === code, name);
  }
  assert.equal(calls, 0);
});

const userMessages = async (env) => (await listThreadMessages("thread-a", env)).filter((message) => message.role === "user");

test("a finish whose answer was lost is recovered by resuming the same upload, with one dispatch", async (t) => {
  const { env, home, callTool } = await fixture(t);
  const file = path.join(home, "report.bin");
  await fs.writeFile(file, Buffer.alloc(150_000, 5));
  // The server commits the finish; its answer never reaches the client.
  const losing = async (name, args) => {
    const answer = await callTool(name, args);
    if (name === "finish_file_upload") throw new Error("connection reset");
    return answer;
  };
  const lost = await uploadThreadFile({ callTool: losing, threadId: "thread-a", filePath: file, text: "Please review." }).catch((error) => error);
  assert.equal(lost.code, "upload_interrupted");
  assert.match(String(lost.uploadId), /^upl_[0-9a-f]{32}$/);
  const [sent] = await userMessages(env);
  assert.ok(sent, "the server had finished and dispatched once");
  // Resume with the same upload id: no new upload, the original receipt.
  const calls = [];
  const recording = async (name, args) => { calls.push(name); return callTool(name, args); };
  const resumed = await uploadThreadFile({ callTool: recording, threadId: "thread-a", filePath: file, text: "Please review.", uploadId: lost.uploadId });
  assert.equal(resumed.uploadId, lost.uploadId);
  assert.equal(resumed.messageId, sent.id);
  assert.equal(resumed.duplicate, true);
  assert.equal(resumed.fileId, sent.attachments[0].id);
  assert.deepEqual(calls, ["put_file_chunk", "finish_file_upload"], "stops at the first finished chunk, never begins a new upload");
  assert.equal((await userMessages(env)).length, 1, "exactly one dispatch");
});

test("resuming an unfinished upload sends the rest and finishes once", async (t) => {
  const { env, home, callTool } = await fixture(t);
  const file = path.join(home, "partial.bin");
  await fs.writeFile(file, Buffer.alloc(200_000, 6));
  let puts = 0;
  const dropping = async (name, args) => {
    if (name === "put_file_chunk" && ++puts > 2) throw new Error("offline");
    return callTool(name, args);
  };
  const cut = await uploadThreadFile({ callTool: dropping, threadId: "thread-a", filePath: file, text: "Here." }).catch((error) => error);
  assert.equal(cut.code, "upload_interrupted");
  assert.equal((await userMessages(env)).length, 0);
  const resumed = await uploadThreadFile({ callTool, threadId: "thread-a", filePath: file, text: "Here.", uploadId: cut.uploadId });
  assert.deepEqual([resumed.uploadId, resumed.duplicate], [cut.uploadId, false]);
  assert.equal((await userMessages(env)).length, 1);
});

test("a resume that does not match the finished upload, or another refusal, fails without a new upload", async (t) => {
  const { env, home, callTool } = await fixture(t);
  const file = path.join(home, "first.bin");
  await fs.writeFile(file, Buffer.alloc(120_000, 7));
  const first = await uploadThreadFile({ callTool, threadId: "thread-a", filePath: file, text: "First." });
  const calls = [];
  const recording = async (name, args) => { calls.push(name); return callTool(name, args); };
  // Other text for the finished upload: the server's conflict stands.
  await assert.rejects(uploadThreadFile({ callTool: recording, threadId: "thread-a", filePath: file, text: "Other text.", uploadId: first.uploadId }),
    (error) => error.code === "bridge_request_conflict");
  // Other bytes (same upload id): the receipt is not this file's.
  const other = path.join(home, "other.bin");
  await fs.writeFile(other, Buffer.alloc(120_000, 8));
  await assert.rejects(uploadThreadFile({ callTool: recording, threadId: "thread-a", filePath: other, text: "First.", uploadId: first.uploadId }),
    (error) => error.code === "upload_protocol_error");
  // An unknown upload id is refused as such.
  await assert.rejects(uploadThreadFile({ callTool: recording, threadId: "thread-a", filePath: file, text: "First.", uploadId: "upl_" + "0".repeat(32) }),
    (error) => error.code === "bridge_upload_not_found");
  assert.ok(!calls.includes("begin_file_upload"), "never starts a new upload");
  assert.equal((await userMessages(env)).length, 1, "still the one original message");
});
