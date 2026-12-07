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
