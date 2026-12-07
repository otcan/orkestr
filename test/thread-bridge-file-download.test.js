// The documented download client (examples/mcp-file-download) against the
// real MCP protocol handler: full 10 MiB round trip, resume after an
// interruption, a source that changes, cleanup on refusal, and the command
// line over HTTP. Synthetic files only; client files in their own temp dir.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { appendThreadMessage, createThread, listThreadMessages } from "../packages/core/src/threads.js";
import { createUser } from "../packages/core/src/users.js";
import { materializeSandboxArtifact } from "../packages/core/src/thread-sandbox-artifacts.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";
import { downloadThreadFile, DownloadError } from "../examples/mcp-file-download/download-thread-file.mjs";

const run = promisify(execFile);
const VERSION = "2026-07-28";
const MiB = 1024 * 1024;
const CLIENT = fileURLToPath(new URL("../examples/mcp-file-download/download-thread-file.mjs", import.meta.url));
const principal = { kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] };
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

async function fixture(t) {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-download-server-"));
  const client = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-download-client-"));
  const env = { ORKESTR_HOME: home, ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite", ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_AUTO_RUN_THREAD_INPUT: "0" };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{
    id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true,
    expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", files: "all",
  }]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "thread-a", ownerUserId: "owner-a", name: "Project" }, env);
  t.after(async () => {
    await closeThreadMessageRegistryCache();
    for (const dir of [home, client]) await fs.rm(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
  });
  return { env, home, client };
}

// The client's callTool contract on top of the real protocol handler.
function handlerCaller(env, { before = () => {} } = {}) {
  let ids = 0;
  const caller = async (name, args) => {
    await before(caller.calls, args);
    caller.calls += 1;
    const body = { jsonrpc: "2.0", id: ++ids, method: "tools/call", params: { name, arguments: args, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
    const response = await handleModernMcpRequest({ body, headers: { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": name }, principal, env });
    const result = response.body.result;
    return result.isError ? { error: JSON.parse(result.content[0].text).error } : { value: result.structuredContent };
  };
  caller.calls = 0;
  return caller;
}

function syntheticPdf(size) {
  const head = Buffer.from("%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\n");
  const tail = Buffer.from("\ntrailer << /Root 1 0 R >>\n%%EOF\n");
  const body = Buffer.alloc(size - head.length - tail.length);
  for (let block = 0, offset = 0; offset < body.length; block += 1) offset += createHash("sha256").update(`download-${block}`).digest().copy(body, offset);
  return Buffer.concat([head, body, tail]);
}

async function agentReturns(env, name, bytes, mimetype = "application/pdf") {
  const stored = await materializeSandboxArtifact({ thread: { id: "thread-a" }, filename: name, buffer: bytes, env });
  const message = await appendThreadMessage("thread-a", { role: "assistant", source: "codex-rollout", text: `Here is ${name}.`, attachments: [{ path: stored.path, filename: name, mimetype }] }, env);
  const attachment = (await listThreadMessages("thread-a", env)).find((entry) => entry.id === message.id).attachments[0];
  return { id: attachment.id, path: attachment.path };
}

const leftovers = async (dir) => (await fs.readdir(dir)).filter((name) => name.includes(".part")).sort();

async function rejectsWith(promise, code) {
  await assert.rejects(promise, (error) => error instanceof DownloadError && error.code === code, code);
}

test("a 10 MiB file round-trips through the MCP handler in 48 KiB ranges and appears only verified", async (t) => {
  const { env, client } = await fixture(t);
  const pdf = syntheticPdf(10 * MiB);
  const file = await agentReturns(env, "big.pdf", pdf);
  const destination = path.join(client, "big.pdf");
  const seen = [];
  const caller = handlerCaller(env);
  const started = process.hrtime.bigint();
  const result = await downloadThreadFile({ callTool: caller, threadId: "thread-a", fileId: file.id, destination,
    onProgress: async (progress) => { if (seen.length < 3) seen.push(await fs.stat(destination).then(() => "present", () => "absent")); return progress; } });
  const ms = Number(process.hrtime.bigint() - started) / 1e6;
  t.diagnostic(`10 MiB: ${result.calls} calls, ${ms.toFixed(0)} ms`);
  assert.equal(result.calls, Math.ceil(pdf.length / (48 * 1024)));
  assert.equal(result.calls, 214);
  assert.deepEqual(seen, ["absent", "absent", "absent"], "the destination does not exist while downloading");
  assert.equal(result.sha256, sha256(pdf));
  assert.equal(result.size, pdf.length);
  assert.equal(result.resumedFrom, 0);
  assert.equal(result.mediaType, "application/pdf");
  const got = await fs.readFile(destination);
  assert.equal(sha256(got), sha256(pdf));
  assert.equal((await fs.stat(destination)).mode & 0o777, 0o600);
  assert.deepEqual(await leftovers(client), []);
  // An existing destination is not replaced unless asked.
  await rejectsWith(downloadThreadFile({ callTool: handlerCaller(env), threadId: "thread-a", fileId: file.id, destination }), "download_destination_exists");
});

test("an interrupted download resumes from the partial file with the pinned checksum", async (t) => {
  const { env, client } = await fixture(t);
  const pdf = syntheticPdf(2 * MiB);
  const file = await agentReturns(env, "resume.pdf", pdf);
  const destination = path.join(client, "resume.pdf");
  // The connection drops before the 11th call.
  const dropping = handlerCaller(env, { before: (calls) => { if (calls === 10) throw new Error("socket hang up"); } });
  await rejectsWith(downloadThreadFile({ callTool: dropping, threadId: "thread-a", fileId: file.id, destination }), "download_interrupted");
  assert.deepEqual(await leftovers(client), ["resume.pdf.part", "resume.pdf.part.json"]);
  assert.equal((await fs.stat(`${destination}.part`)).size, 10 * 48 * 1024);
  await assert.rejects(fs.stat(destination), "no destination before verification");
  const state = JSON.parse(await fs.readFile(`${destination}.part.json`, "utf8"));
  assert.deepEqual([state.size, state.sha256], [pdf.length, sha256(pdf)]);
  // Resuming asks for the remaining ranges only, each pinned to the checksum.
  const pins = [];
  const resuming = handlerCaller(env, { before: (calls, args) => { pins.push([args.offset, args.expected_sha256]); } });
  const result = await downloadThreadFile({ callTool: resuming, threadId: "thread-a", fileId: file.id, destination });
  assert.equal(result.resumedFrom, 10 * 48 * 1024);
  assert.equal(result.calls, Math.ceil(pdf.length / (48 * 1024)) - 10);
  assert.equal(pins[0][0], 10 * 48 * 1024);
  assert.ok(pins.every(([, pin]) => pin === sha256(pdf)));
  assert.equal(sha256(await fs.readFile(destination)), sha256(pdf));
  assert.deepEqual(await leftovers(client), []);
});

test("a source that changes during the download or before a resume fails cleanly", async (t) => {
  const { env, client } = await fixture(t);
  const pdf = syntheticPdf(MiB);
  const file = await agentReturns(env, "moving.pdf", pdf);
  const changed = Buffer.from(pdf);
  changed[700_000] ^= 0xff;
  // Changed between two ranges of one run.
  const destination = path.join(client, "moving.pdf");
  const changing = handlerCaller(env, { before: async (calls) => { if (calls === 5) await fs.writeFile(file.path, changed); } });
  await rejectsWith(downloadThreadFile({ callTool: changing, threadId: "thread-a", fileId: file.id, destination }), "download_source_changed");
  assert.deepEqual(await leftovers(client), [], "no partial file is kept");
  await assert.rejects(fs.stat(destination));

  // Changed while the download was interrupted.
  await fs.writeFile(file.path, pdf);
  const dropping = handlerCaller(env, { before: (calls) => { if (calls === 3) throw new Error("offline"); } });
  await rejectsWith(downloadThreadFile({ callTool: dropping, threadId: "thread-a", fileId: file.id, destination }), "download_interrupted");
  await fs.writeFile(file.path, changed);
  await rejectsWith(downloadThreadFile({ callTool: handlerCaller(env), threadId: "thread-a", fileId: file.id, destination }), "download_source_changed");
  assert.deepEqual(await leftovers(client), []);
  await assert.rejects(fs.stat(destination));

  // A checksum pinned up front that the file no longer has.
  await rejectsWith(downloadThreadFile({ callTool: handlerCaller(env), threadId: "thread-a", fileId: file.id, destination, expectedSha256: sha256(pdf) }), "download_source_changed");
  assert.deepEqual(await leftovers(client), []);
});

test("refusals, bad answers and foreign partial files leave nothing unverified behind", async (t) => {
  const { env, home, client } = await fixture(t);
  const pdf = syntheticPdf(300_000);
  const file = await agentReturns(env, "doc.pdf", pdf);
  // Encryption turned on mid-download: refused, partial plaintext removed.
  const destination = path.join(client, "doc.pdf");
  const encrypting = handlerCaller(env, { before: (calls) => { if (calls === 2) env.ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED = "1"; } });
  await rejectsWith(downloadThreadFile({ callTool: encrypting, threadId: "thread-a", fileId: file.id, destination }), "attachment_encryption_required");
  assert.deepEqual(await leftovers(client), []);
  delete env.ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED;
  // File access withdrawn mid-download.
  const revoking = handlerCaller(env, { before: async (calls) => {
    if (calls === 2) await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{ id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true, expiresAt: "2099-01-01T00:00:00Z", observe: "all" }]));
  } });
  await rejectsWith(downloadThreadFile({ callTool: revoking, threadId: "thread-a", fileId: file.id, destination }), "bridge_files_not_granted");
  assert.deepEqual(await leftovers(client), []);
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{ id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true, expiresAt: "2099-01-01T00:00:00Z", observe: "all", files: "all" }]));

  // An answer whose bytes do not match its checksum: caught by the final check.
  const real = handlerCaller(env);
  const tampering = async (name, args) => {
    const answer = await real(name, args);
    if (answer.value && args.offset === 49152) {
      const bytes = Buffer.from(answer.value.content_base64, "base64");
      bytes[0] ^= 1;
      answer.value.content_base64 = bytes.toString("base64");
    }
    return answer;
  };
  await rejectsWith(downloadThreadFile({ callTool: tampering, threadId: "thread-a", fileId: file.id, destination }), "download_verification_failed");
  assert.deepEqual(await leftovers(client), []);
  await assert.rejects(fs.stat(destination));
  // An answer for another offset: a protocol error.
  const shifting = async (name, args) => {
    const answer = await real(name, args);
    if (answer.value && args.offset > 0) answer.value.offset += 1;
    return answer;
  };
  await rejectsWith(downloadThreadFile({ callTool: shifting, threadId: "thread-a", fileId: file.id, destination }), "download_protocol_error");
  assert.deepEqual(await leftovers(client), []);

  // A .part file without its pins, or pins for another file: left alone.
  await fs.writeFile(`${destination}.part`, "not ours");
  await rejectsWith(downloadThreadFile({ callTool: real, threadId: "thread-a", fileId: file.id, destination }), "download_state_mismatch");
  assert.equal(await fs.readFile(`${destination}.part`, "utf8"), "not ours");
  await fs.writeFile(`${destination}.part.json`, JSON.stringify({ version: 1, threadId: "thread-a", fileId: "att_other", size: 8, sha256: "0".repeat(64) }));
  await rejectsWith(downloadThreadFile({ callTool: real, threadId: "thread-a", fileId: file.id, destination }), "download_state_mismatch");
  assert.deepEqual(await leftovers(client), ["doc.pdf.part", "doc.pdf.part.json"]);
});

test("small files: one call with the client, and the whole-file protocol is unchanged", async (t) => {
  const { env, client } = await fixture(t);
  const csv = Buffer.from("name,amount\nalpha,1\n");
  const file = await agentReturns(env, "small.csv", csv, "text/csv");
  const result = await downloadThreadFile({ callTool: handlerCaller(env), threadId: "thread-a", fileId: file.id, destination: path.join(client, "small.csv") });
  assert.deepEqual([result.calls, result.size, result.sha256, result.mediaType], [1, csv.length, sha256(csv), "text/csv"]);
  assert.ok((await fs.readFile(path.join(client, "small.csv"))).equals(csv));
  // The original call without offset/length: whole file plus embedded resource.
  const body = { jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "read_thread_file", arguments: { thread_id: "thread-a", file_id: file.id }, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
  const response = await handleModernMcpRequest({ body, headers: { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": "read_thread_file" }, principal, env });
  const value = response.body.result.structuredContent;
  assert.ok(Buffer.from(value.content_base64, "base64").equals(csv));
  assert.equal(value.sha256, sha256(csv));
  assert.ok(Buffer.from(response.body.result.content.find((entry) => entry.type === "resource").resource.blob, "base64").equals(csv));
});

test("the command line downloads over HTTP with a bearer token", async (t) => {
  const { env, client } = await fixture(t);
  const pdf = syntheticPdf(MiB + 123);
  const file = await agentReturns(env, "cli.pdf", pdf);
  const tokens = new Set();
  // A local stand-in for the /mcp route: the real protocol handler behind HTTP.
  const server = http.createServer(async (request, response) => {
    tokens.add(request.headers.authorization);
    const chunks = [];
    for await (const chunk of request) chunks.push(chunk);
    const answer = await handleModernMcpRequest({ body: JSON.parse(Buffer.concat(chunks).toString()), headers: request.headers, principal, env });
    response.writeHead(answer.status, { "content-type": "application/json" });
    response.end(JSON.stringify(answer.body));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const url = `http://127.0.0.1:${server.address().port}/mcp`;
  const out = path.join(client, "cli.pdf");
  const { stdout } = await run(process.execPath, [CLIENT, "--url", url, "--thread", "thread-a", "--file", file.id, "--out", out], { env: { PATH: process.env.PATH, ORKESTR_MCP_TOKEN: "synthetic-test-token" } });
  const line = JSON.parse(stdout.trim());
  t.diagnostic(`CLI 1 MiB: ${line.calls} calls, ${line.ms} ms`);
  assert.deepEqual([line.ok, line.size, line.sha256, line.calls], [true, pdf.length, sha256(pdf), Math.ceil(pdf.length / (48 * 1024))]);
  assert.equal(sha256(await fs.readFile(out)), sha256(pdf));
  assert.deepEqual([...tokens], ["Bearer synthetic-test-token"]);
  // A tool error is reported with its code and exit status 1.
  const failed = await run(process.execPath, [CLIENT, "--url", url, "--thread", "thread-a", "--file", "att_00000000000000000000000000000000", "--out", path.join(client, "none.pdf")],
    { env: { PATH: process.env.PATH, ORKESTR_MCP_TOKEN: "synthetic-test-token" } }).then(() => null, (error) => error);
  assert.equal(failed.code, 1);
  assert.equal(JSON.parse(failed.stdout.trim()).error, "bridge_file_not_found");
  assert.deepEqual(await leftovers(client), []);
});
