// Strict encryption-policy reading for the bridge's file tools, and ranged
// downloads (read_thread_file with offset/length) of stored files up to
// 10 MiB, end to end through the stateless MCP protocol handler with
// synthetic files only.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { appendThreadMessage, createThread, listThreadMessages } from "../packages/core/src/threads.js";
import { createUser } from "../packages/core/src/users.js";
import { materializeSandboxArtifact } from "../packages/core/src/thread-sandbox-artifacts.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { attachmentEncryptionPolicyStrict } from "../packages/core/src/attachment-encryption-registry.js";
import { BRIDGE_FILE_RANGE_MAX_LENGTH, BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES, readBridgeFile } from "../packages/core/src/thread-bridge-files.js";
import { dataPaths } from "../packages/storage/src/paths.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";
import { writeFileSync } from "node:fs";

const VERSION = "2026-07-28";
const FLAG = "ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED";
const principal = { kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] };
const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const grantRecord = (extra = {}) => ({
  id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true,
  expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all", files: "all", ...extra,
});
// The owner turning encryption on, as the registry module writes it.
const ownerPolicy = (ownerUserId, enabled) => JSON.stringify({ version: 1, revision: 1, keys: [],
  policies: [{ ownerUserId, enabled, required: false, revision: 1, updatedAt: "2026-12-07T00:00:00.000Z" }] });

async function fixture(t, { grant = {} } = {}) {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-bridge-ranged-"));
  const env = { ORKESTR_HOME: home, ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite", ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_AUTO_RUN_THREAD_INPUT: "0" };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([grantRecord(grant)]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "thread-a", ownerUserId: "owner-a", name: "Project" }, env);
  await createThread({ id: "thread-b", ownerUserId: "owner-a", name: "Other" }, env);
  t.after(async () => { await closeThreadMessageRegistryCache(); await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); });
  return { env, home };
}

let ids = 0;
async function call(env, name, args) {
  const body = { jsonrpc: "2.0", id: ++ids, method: "tools/call", params: { name, arguments: args, _meta: { "io.modelcontextprotocol/protocolVersion": VERSION, "io.modelcontextprotocol/clientCapabilities": {} } } };
  const headers = { "mcp-protocol-version": VERSION, "mcp-method": "tools/call", "mcp-name": name };
  const response = await handleModernMcpRequest({ body, headers, principal, env });
  assert.equal(response.status, 200, JSON.stringify(response.body));
  const result = response.body.result;
  if (result.isError) return { error: JSON.parse(result.content[0].text).error, result };
  return { value: result.structuredContent, result };
}

// A file the thread's agent returned (stored in the thread's own uploads).
async function agentReturns(env, threadId, name, bytes, mimetype = "application/pdf") {
  const stored = await materializeSandboxArtifact({ thread: { id: threadId }, filename: name, buffer: bytes, env });
  const message = await appendThreadMessage(threadId, { role: "assistant", source: "codex-rollout", text: `Here is ${name}.`, attachments: [{ path: stored.path, filename: name, mimetype }] }, env);
  const attachment = (await listThreadMessages(threadId, env)).find((entry) => entry.id === message.id).attachments[0];
  return { id: attachment.id, path: attachment.path };
}

// Deterministic synthetic PDF-shaped bytes (header, binary body, trailer).
function syntheticPdf(size) {
  const head = Buffer.from("%PDF-1.7\n%\xe2\xe3\xcf\xd3\n1 0 obj << /Type /Catalog >> endobj\n", "latin1");
  const tail = Buffer.from("\ntrailer << /Root 1 0 R >>\n%%EOF\n");
  const body = Buffer.alloc(size - head.length - tail.length);
  for (let block = 0, offset = 0; offset < body.length; block += 1) {
    const digest = createHash("sha256").update(`orkestr-synthetic-pdf-${block}`).digest();
    offset += digest.copy(body, offset);
  }
  return Buffer.concat([head, body, tail]);
}

// Download a file in ranges exactly as a client would.
async function download(env, threadId, fileId, length) {
  const parts = [];
  let offset = 0;
  let digest = "";
  let calls = 0;
  for (;;) {
    const args = { thread_id: threadId, file_id: fileId, offset, ...(length ? { length } : {}), ...(digest ? { expected_sha256: digest } : {}) };
    const answer = await call(env, "read_thread_file", args);
    assert.equal(answer.error, undefined, `range at ${offset}: ${answer.error}`);
    calls += 1;
    const bytes = Buffer.from(answer.value.content_base64, "base64");
    assert.equal(answer.value.offset, offset);
    assert.equal(answer.value.length, bytes.length);
    assert.ok(bytes.length >= 1 && bytes.length <= BRIDGE_FILE_RANGE_MAX_LENGTH);
    if (digest) assert.equal(answer.value.sha256, digest, "the same whole-file digest on every range");
    digest = answer.value.sha256;
    // A partial range is never offered as the whole file.
    assert.equal(answer.result.content.some((entry) => entry.type === "resource"), offset === 0 && answer.value.eof);
    parts.push(bytes);
    offset += bytes.length;
    assert.equal(answer.value.eof, offset === answer.value.size);
    if (answer.value.eof) return { bytes: Buffer.concat(parts), sha256: digest, calls, size: answer.value.size };
  }
}

// An env whose global encryption flag counts its readings; `onRead(n)` runs
// synchronously before the n-th reading returns (the strict policy reader
// reads the flag first, then the registry file).
function countingEnv(base, onRead = () => {}) {
  const state = { reads: 0 };
  const env = new Proxy(base, {
    get(target, key) {
      if (key === FLAG) {
        state.reads += 1;
        onRead(state.reads, target);
      }
      return target[key];
    },
  });
  return { env, state };
}

test("the strict policy reader: only a missing registry means no policy; any malformed one applies", async (t) => {
  const { env } = await fixture(t);
  const registry = dataPaths(env).attachmentEncryption;
  assert.deepEqual(await attachmentEncryptionPolicyStrict("owner-a", env), { ok: true, enabled: false, reason: "" });
  const cases = [
    ["not JSON", "{not json", false],
    ["empty file", "", false],
    ["JSON array", "[]", false],
    ["JSON string", JSON.stringify("policies"), false],
    ["null", "null", false],
    ["no policies", JSON.stringify({ version: 1, keys: [] }), false],
    ["policies not an array", JSON.stringify({ policies: { "owner-a": { enabled: false } } }), false],
    ["keys not an array", JSON.stringify({ policies: [], keys: {} }), false],
    ["policy entry null", JSON.stringify({ policies: [null] }), false],
    ["policy without owner", JSON.stringify({ policies: [{ enabled: false }] }), false],
    ["enabled as a string", JSON.stringify({ policies: [{ ownerUserId: "owner-a", enabled: "false" }] }), false],
    ["required as a number", JSON.stringify({ policies: [{ ownerUserId: "owner-b", enabled: false, required: 0 }] }), false],
    ["owner's policy on", ownerPolicy("owner-a", true), false],
    ["owner's policy off", ownerPolicy("owner-a", false), true],
    ["another owner's policy on", ownerPolicy("owner-b", true), true],
    ["empty registry as written", JSON.stringify({ version: 1, revision: 0, policies: [], keys: [] }), true],
  ];
  for (const [label, text, readable] of cases) {
    await fs.writeFile(registry, text);
    const policy = await attachmentEncryptionPolicyStrict("owner-a", env);
    assert.equal(policy.enabled, !readable, label);
  }
  // An unreadable registry (a directory in its place) applies too.
  await fs.rm(registry);
  await fs.mkdir(registry);
  assert.deepEqual(await attachmentEncryptionPolicyStrict("owner-a", env), { ok: false, enabled: true, reason: "registry_unreadable" });
});

test("list and read fail closed on a malformed or structurally invalid registry", async (t) => {
  const { env } = await fixture(t);
  const small = await agentReturns(env, "thread-a", "small.txt", Buffer.from("plain text"), "text/plain");
  const registry = dataPaths(env).attachmentEncryption;
  for (const text of ["{not json", "[]", JSON.stringify({ policies: "none" }), JSON.stringify({ policies: [{ ownerUserId: "owner-a", enabled: "no" }] })]) {
    await fs.writeFile(registry, text);
    const listed = await call(env, "list_thread_files", { thread_id: "thread-a" });
    assert.deepEqual(listed.value.files.map((file) => [file.sha256, file.readable, file.reason]), [[null, false, "encryption_required"]], text);
    assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: small.id })).error, "attachment_encryption_required", text);
    assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: small.id, offset: 0, length: 4 })).error, "attachment_encryption_required", text);
  }
  // A well-formed registry where only another owner encrypts: readable again.
  await fs.writeFile(registry, ownerPolicy("owner-b", true));
  assert.equal((await call(env, "list_thread_files", { thread_id: "thread-a" })).value.files[0].readable, true);
  assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: small.id })).error, undefined);
});

test("a policy change after the contents were read is caught by the final check of list and read", async (t) => {
  const { env: base } = await fixture(t);
  const small = await agentReturns(base, "thread-a", "small.txt", Buffer.from("plain text"), "text/plain");
  const large = await agentReturns(base, "thread-a", "large.pdf", syntheticPdf(200 * 1024));
  const registry = dataPaths(base).attachmentEncryption;
  const calls = [
    ["list", "list_thread_files", { thread_id: "thread-a" }],
    ["read", "read_thread_file", { thread_id: "thread-a", file_id: small.id }],
    ["ranged read", "read_thread_file", { thread_id: "thread-a", file_id: large.id, offset: 4096, length: 1024 }],
  ];
  for (const [label, name, args] of calls) {
    // Unchanged: the policy is read exactly twice, before the contents and
    // right before the answer, and the answer carries content.
    const quiet = countingEnv(base);
    const plain = await call(quiet.env, name, args);
    assert.equal(plain.error, undefined, label);
    assert.equal(quiet.state.reads, 2, `${label}: one policy reading before, one before answering`);
    for (const [how, change] of [
      // The owner turns encryption on for their own account (registry).
      ["owner registry", (n) => { if (n === 2) writeFileSync(registry, ownerPolicy("owner-a", true)); }],
      // The operator requires encryption for everyone (environment).
      ["environment flag", (n, target) => { if (n === 2) target[FLAG] = "1"; }],
    ]) {
      const changing = countingEnv({ ...base }, change);
      const answer = await call(changing.env, name, args);
      if (name === "list_thread_files") {
        assert.equal(answer.error, undefined, `${label} / ${how}`);
        for (const file of answer.value.files) {
          assert.deepEqual([file.sha256, file.readable, file.reason, file.ranged], [null, false, "encryption_required", undefined], `${label} / ${how}`);
        }
      } else {
        assert.equal(answer.error, "attachment_encryption_required", `${label} / ${how}`);
        assert.doesNotMatch(JSON.stringify(answer.result), /content_base64/);
      }
      await fs.rm(registry, { force: true });
    }
  }
});

test("a 2 MiB synthetic PDF downloads in 48 KiB ranges and assembles byte for byte", async (t) => {
  const { env, home } = await fixture(t);
  const pdf = syntheticPdf(2 * 1024 * 1024);
  const stored = await agentReturns(env, "thread-a", "report.pdf", pdf);
  const listed = await call(env, "list_thread_files", { thread_id: "thread-a" });
  assert.deepEqual(listed.value.files.map((file) => [file.name, file.size, file.sha256, file.readable, file.ranged, file.media_type]),
    [["report.pdf", pdf.length, null, true, true, "application/pdf"]]);
  // The whole-file read keeps its old limit.
  assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: stored.id })).error, "bridge_file_too_large");
  const got = await download(env, "thread-a", stored.id);
  assert.equal(got.size, pdf.length);
  assert.equal(got.calls, Math.ceil(pdf.length / BRIDGE_FILE_RANGE_MAX_LENGTH));
  assert.equal(sha256(got.bytes), sha256(pdf));
  assert.equal(got.sha256, sha256(pdf));
  assert.ok(got.bytes.equals(pdf));
  assert.ok(got.bytes.subarray(0, 5).equals(Buffer.from("%PDF-")));
  // Uneven range lengths assemble the same.
  assert.ok((await download(env, "thread-a", stored.id, 40_000)).bytes.equals(pdf));
  // No filesystem path in any answer.
  const one = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: stored.id, offset: 0, length: 16 });
  assert.doesNotMatch(JSON.stringify(one.result), new RegExp(home.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  assert.doesNotMatch(JSON.stringify(one.result), /uploads|artifacts/);
});

test("range limits: 48 KiB per answer, 10 MiB per file, and invalid ranges are refused", async (t) => {
  const { env } = await fixture(t);
  const file = await agentReturns(env, "thread-a", "doc.pdf", syntheticPdf(100_000));
  const max = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, offset: 0, length: BRIDGE_FILE_RANGE_MAX_LENGTH });
  assert.equal(max.value.length, BRIDGE_FILE_RANGE_MAX_LENGTH);
  assert.equal(max.value.eof, false);
  const last = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, offset: 99_999 });
  assert.deepEqual([last.value.length, last.value.eof], [1, true]);
  for (const [args, error] of [
    [{ length: BRIDGE_FILE_RANGE_MAX_LENGTH + 1 }, "invalid_arguments"],
    [{ length: 0 }, "invalid_arguments"],
    [{ offset: -1 }, "invalid_arguments"],
    [{ offset: 1.5 }, "invalid_arguments"],
    [{ offset: "0" }, "invalid_arguments"],
    [{ offset: BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES }, "invalid_arguments"],
    [{ expected_sha256: "abc" }, "invalid_arguments"],
    [{ offset: 100_000 }, "bridge_file_range_invalid"],
    [{ offset: 5_000_000 }, "bridge_file_range_invalid"],
  ]) {
    const answer = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, ...args });
    assert.equal(answer.error, error, JSON.stringify(args));
  }
  // The core checks the range itself too (not only the MCP schema).
  for (const range of [{ length: BRIDGE_FILE_RANGE_MAX_LENGTH + 1 }, { offset: -1 }, { offset: 0.5 }, { length: "10" }, { expectedSha256: 5 }]) {
    await assert.rejects(readBridgeFile("thread-a", file.id, principal, env, range), /bridge_file_range_invalid/, JSON.stringify(range));
  }

  // Exactly 10 MiB is readable in ranges; one byte more is refused by its size.
  const limit = syntheticPdf(BRIDGE_FILE_RANGE_MAX_SOURCE_BYTES);
  const atLimit = await agentReturns(env, "thread-a", "limit.pdf", limit);
  const tail = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: atLimit.id, offset: limit.length - 10 });
  assert.equal(tail.value.sha256, sha256(limit));
  assert.ok(Buffer.from(tail.value.content_base64, "base64").equals(limit.subarray(limit.length - 10)));
  assert.equal(tail.value.eof, true);
  const over = await agentReturns(env, "thread-a", "over.pdf", Buffer.concat([limit, Buffer.from("x")]));
  assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: over.id, offset: 0 })).error, "bridge_file_too_large");
  const listed = (await call(env, "list_thread_files", { thread_id: "thread-a" })).value.files.find((entry) => entry.file_id === over.id);
  assert.deepEqual([listed.readable, listed.reason, listed.sha256], [false, "too_large", null]);
});

test("a file that changes between ranges is refused, never mixed", async (t) => {
  const { env, home } = await fixture(t);
  const original = syntheticPdf(150_000);
  const file = await agentReturns(env, "thread-a", "moving.pdf", original);
  const first = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, offset: 0 });
  const digest = first.value.sha256;
  assert.equal(digest, sha256(original));
  // Same size, different bytes, rewritten in place.
  const changed = Buffer.from(original);
  changed[120_000] ^= 0xff;
  await fs.writeFile(file.path, changed);
  const next = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, offset: BRIDGE_FILE_RANGE_MAX_LENGTH, expected_sha256: digest });
  assert.equal(next.error, "bridge_file_changed");
  // Without expected_sha256 the answer names the new digest, so a client sees it.
  const fresh = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, offset: BRIDGE_FILE_RANGE_MAX_LENGTH });
  assert.equal(fresh.value.sha256, sha256(changed));
  // Grown.
  await fs.appendFile(file.path, Buffer.from("more"));
  assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, offset: 0, expected_sha256: sha256(changed) })).error, "bridge_file_changed");
  // Swapped for a link to another allowed file.
  const other = path.join(home, "uploads", "thread-a", "other.pdf");
  await fs.writeFile(other, original);
  await fs.rm(file.path);
  await fs.symlink(other, file.path);
  assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, offset: 0 })).error, "bridge_file_not_found");
});

test("ranges stay inside the thread and stop when the grant or the encryption policy changes", async (t) => {
  const { env, home } = await fixture(t, { grant: { observe: ["thread-a"], files: ["thread-a"] } });
  const pdf = syntheticPdf(120_000);
  const a = await agentReturns(env, "thread-a", "a.pdf", pdf);
  const b = await agentReturns(env, "thread-b", "b.pdf", pdf);
  // Thread b's file id through thread a is not found; thread b is outside the grant.
  assert.equal((await call(env, "read_thread_file", { thread_id: "thread-a", file_id: b.id, offset: 0 })).error, "bridge_file_not_found");
  assert.ok((await call(env, "read_thread_file", { thread_id: "thread-b", file_id: b.id, offset: 0 })).error);
  assert.ok((await call(env, "read_thread_file", { thread_id: "thread-b", file_id: a.id, offset: 0 })).error);

  const first = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: a.id, offset: 0 });
  const digest = first.value.sha256;
  const second = { thread_id: "thread-a", file_id: a.id, offset: BRIDGE_FILE_RANGE_MAX_LENGTH, expected_sha256: digest };
  // The owner turns encryption on between ranges (their registry entry)...
  await fs.writeFile(dataPaths(env).attachmentEncryption, ownerPolicy("owner-a", true));
  assert.equal((await call(env, "read_thread_file", second)).error, "attachment_encryption_required");
  await fs.writeFile(dataPaths(env).attachmentEncryption, ownerPolicy("owner-a", false));
  assert.equal((await call(env, "read_thread_file", second)).error, undefined);
  // ...or the operator requires it for everyone...
  env[FLAG] = "1";
  assert.equal((await call(env, "read_thread_file", second)).error, "attachment_encryption_required");
  delete env[FLAG];
  // ...or the owner withdraws file access, or the grant ends.
  const grants = path.join(home, "thread-bridge-grants.json");
  await fs.writeFile(grants, JSON.stringify([grantRecord({ observe: ["thread-a"], files: undefined })]));
  assert.equal((await call(env, "read_thread_file", second)).error, "bridge_files_not_granted");
  await fs.writeFile(grants, JSON.stringify([grantRecord({ observe: ["thread-a"], files: ["thread-a"], enabled: false })]));
  const revoked = await call(env, "read_thread_file", second);
  assert.ok(revoked.error, "a disabled grant reads nothing");
  assert.doesNotMatch(JSON.stringify(revoked.result), /content_base64/);
});

test("small files keep the whole-file protocol, and a small range of them works too", async (t) => {
  const { env } = await fixture(t);
  const text = Buffer.from("name,amount\nalpha,1\n");
  const file = await agentReturns(env, "thread-a", "small.csv", text, "text/csv");
  const listed = await call(env, "list_thread_files", { thread_id: "thread-a" });
  assert.deepEqual(listed.value.files.map((entry) => [entry.size, entry.sha256, entry.readable, entry.ranged]), [[text.length, sha256(text), true, undefined]]);
  const whole = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id });
  assert.ok(Buffer.from(whole.value.content_base64, "base64").equals(text));
  assert.deepEqual([whole.value.size, whole.value.sha256, whole.value.offset, whole.value.length, whole.value.eof], [text.length, sha256(text), 0, text.length, true]);
  const resource = whole.result.content.find((entry) => entry.type === "resource").resource;
  assert.ok(Buffer.from(resource.blob, "base64").equals(text));
  const slice = await call(env, "read_thread_file", { thread_id: "thread-a", file_id: file.id, offset: 5, length: 6 });
  assert.equal(Buffer.from(slice.value.content_base64, "base64").toString(), "amount");
  assert.deepEqual([slice.value.sha256, slice.value.eof], [sha256(text), false]);
  assert.equal(slice.result.content.some((entry) => entry.type === "resource"), false);
});
