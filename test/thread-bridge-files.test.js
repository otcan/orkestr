import assert from "node:assert/strict";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { createThread, listThreadMessages } from "../packages/core/src/threads.js";
import { createUser } from "../packages/core/src/users.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";
import { callThreadBridgeTool, createThreadBridgeMcpServer, threadBridgeToolDefinitions } from "../packages/core/src/thread-bridge-mcp.js";
import { handleModernMcpRequest } from "../packages/core/src/mcp-modern-protocol.js";
import { runConnectorFiles } from "../packages/core/src/thread-bridge-files.js";

const FILE_TOOLS = ["send_file_to_thread", "list_thread_files", "get_thread_file"];
const principal = {
  kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a",
  issuer: "orkestr", authMethod: "orkestr-oauth", scopes: ["threads:read", "threads:comment", "threads:message"],
};
const grant = {
  id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  enabled: true, expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all",
};
const SHA = "0123456789abcdef".repeat(4);

// A fake `ocf`: behaviour depends on the arguments; every call is logged next
// to the script so tests can read the exact argv.
const FAKE_CLI = `
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[1:]
stdin_line = sys.stdin.readline().strip() if "--url-stdin" in args else None
with open(os.path.join(here, "calls.jsonl"), "a") as log:
    log.write(json.dumps({"args": args, "stdin": stdin_line}) + "\\n")
def out(code, obj):
    sys.stdout.write(json.dumps(obj)); sys.exit(code)
cmd = args[0]
def opt(name):
    return args[args.index(name) + 1] if name in args else None
if cmd == "ingest":
    name = opt("--name")
    if name == "exit1.txt": out(1, {"ok": False, "error": "internal_error", "detail": "boom"})
    if name == "exit2.txt": out(2, {"ok": False, "error": "type_not_allowed", "detail": "application/x-executable is not allowed"})
    if name == "garbage.txt": sys.stdout.write("not json"); sys.exit(0)
    if name == "slow.txt": time.sleep(30)
    if name == "wait.txt": time.sleep(1.5)
    if name == "fork.txt":
        import subprocess
        child = subprocess.Popen(["sleep", "60"])
        open(os.path.join(here, "child.pid"), "w").write(str(child.pid))
        time.sleep(60)
    chat = "/work/ws/inbox/f1-" + name
    if name == "vault.txt": chat = "/srv/orkestr-vault/connector-files/in/c/f1/blob"
    if name == "ctl.txt": chat = "/work/ws/inbox/a\\nb"
    if name == "nochat.txt": chat = None
    out(0, {"ok": True, "id": "f1", "conv": "c", "path": "/srv/orkestr-vault/connector-files/in/c/f1/blob", "chat_path": chat, "name": name, "mime": "text/plain", "size": 2048, "sha256": "${SHA}", "zip_members": None, "av": "clean"})
if cmd == "list":
    out(0, {"ok": True, "conv": "c", "files": [
        {"id": "txt1", "name": "a.txt", "mime": "text/plain", "size": 5, "sha256": "${SHA}", "pii": [], "inline": True, "path": "/srv/leak", "conv": "c"},
        {"id": "img1", "name": "b.png", "mime": "image/png", "size": 5, "sha256": "${SHA}", "pii": [], "inline": False}]})
if cmd == "read":
    pii = "--confirm-pii" in args
    out(0, {"ok": True, "name": "a.txt", "mime": "text/plain", "text": "hello", "offset": int(opt("--offset") or 0), "next_offset": None, "total_chars": 5, "path": "/srv/leak"})
if cmd == "link":
    if "--confirm-pii" not in args: out(2, {"ok": False, "error": "pii_confirmation_required", "detail": "iban"})
    out(0, {"ok": True, "url": "https://files.example/d/tok", "expires_at": "2099-01-01T00:00:00Z", "path": "/srv/leak"})
out(1, {"ok": False, "error": "unknown_command"})
`;

async function fixture(t, { withCli = true, grantOverride = {} } = {}) {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-bridge-files-"));
  const cliDir = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-fake-ocf-"));
  const cli = path.join(cliDir, "ocf");
  if (withCli) await fs.writeFile(cli, FAKE_CLI);
  const env = {
    ORKESTR_HOME: home, ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite",
    ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_AUTO_RUN_THREAD_INPUT: "0",
    ORKESTR_THREAD_BRIDGE_MESSAGES_PER_HOUR: "unlimited", ORKESTR_CONNECTOR_FILES_CLI: cli,
  };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{ ...grant, ...grantOverride }]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "thread-a", ownerUserId: "owner-a", name: "Synthetic thread" }, env);
  t.after(async () => {
    await closeThreadMessageRegistryCache();
    await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
    await fs.rm(cliDir, { recursive: true, force: true });
  });
  const records = async () => (await fs.readFile(path.join(cliDir, "calls.jsonl"), "utf8").catch(() => "")).split("\n").filter(Boolean).map((line) => JSON.parse(line));
  const calls = async () => (await records()).map((record) => record.args);
  return { env, calls, records, cliDir };
}

const parse = (result) => JSON.parse(result.content[0].text);
const file = (name, extra = {}) => ({ download_url: "https://files.oaiusercontent.com/x", file_id: "file_1", file_name: name, mime_type: "text/plain", ...extra });

test("file tools are listed only when the CLI exists, with fileParams _meta on both protocol paths", async (t) => {
  const { env } = await fixture(t);
  const none = await fixture(t, { withCli: false });
  // Modern in-repo handler.
  const modern = async (e) => (await handleModernMcpRequest({
    body: { jsonrpc: "2.0", id: 1, method: "tools/list", params: { _meta: { "io.modelcontextprotocol/protocolVersion": "2026-07-28" } } },
    headers: { "mcp-protocol-version": "2026-07-28", "mcp-method": "tools/list" }, principal, env: e,
  })).body.result.tools;
  const withTools = await modern(env);
  for (const name of FILE_TOOLS) assert.ok(withTools.some((tool) => tool.name === name), name);
  assert.deepEqual(withTools.find((tool) => tool.name === "send_file_to_thread")._meta, { "openai/fileParams": ["file"] });
  assert.equal(withTools.find((tool) => tool.name === "list_thread_files")._meta, undefined);
  assert.equal((await modern(none.env)).some((tool) => FILE_TOOLS.includes(tool.name)), false);
  assert.equal(threadBridgeToolDefinitions(none.env).some((tool) => FILE_TOOLS.includes(tool.name)), false);
  // Legacy SDK path.
  const legacy = async (e) => {
    const server = createThreadBridgeMcpServer({ principal, env: e });
    const client = new Client({ name: "synthetic", version: "1.0.0" });
    const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
    t.after(async () => { await client.close(); await server.close(); });
    await server.connect(serverTransport);
    await client.connect(clientTransport);
    return (await client.listTools()).tools;
  };
  const legacyTools = await legacy(env);
  assert.deepEqual(legacyTools.find((tool) => tool.name === "send_file_to_thread")._meta, { "openai/fileParams": ["file"] });
  assert.equal(FILE_TOOLS.every((name) => legacyTools.some((tool) => tool.name === name)), true);
  assert.equal((await legacy(none.env)).some((tool) => FILE_TOOLS.includes(tool.name)), false);
  // A hidden tool is unknown, not forbidden.
  assert.equal(await callThreadBridgeTool("list_thread_files", { thread_id: "thread-a" }, principal, none.env), null);
});

test("send_file_to_thread ingests, sends one labelled bridge message and is idempotent per request_id", async (t) => {
  const { env, calls, records } = await fixture(t);
  const args = { thread_id: "thread-a", file: file("report.txt"), note: "Please summarize.", request_id: "req-1" };
  const first = parse(await callThreadBridgeTool("send_file_to_thread", args, principal, env));
  assert.equal(first.duplicate, false);
  assert.equal(first.file.id, "f1");
  const [ingest] = await calls();
  assert.deepEqual(ingest, ["ingest", "--thread", "thread-a", "--actor", "assistant:grant-a", "--url-stdin", "--name", "report.txt", "--mime", "text/plain"]);
  const [record] = await records();
  assert.equal(record.stdin, "https://files.oaiusercontent.com/x");
  assert.equal(JSON.stringify(record.args).includes("oaiusercontent"), false, "the URL never appears on argv");
  const messages = (await listThreadMessages("thread-a", env)).filter((message) => message.source === "thread_bridge_message");
  assert.equal(messages.length, 1);
  assert.match(messages[0].text, /^Connected assistant sent file report\.txt \(2\.0 KiB, sha256 0123456789ab\)\nPlease summarize\.\nFile: \/work\/ws\/inbox\/f1-report\.txt$/);
  assert.equal(messages[0].text.includes("orkestr-vault"), false);
  assert.equal(messages[0].commandProcessing, "disabled");
  assert.equal(messages[0].clientMessageId, "bridge-message:agent-a:f.req-1");
  assert.equal(JSON.stringify(first).includes("orkestr-vault"), false);
  assert.equal("path" in first.file, false);
  const retry = parse(await callThreadBridgeTool("send_file_to_thread", args, principal, env));
  assert.equal(retry.duplicate, true);
  assert.equal(retry.messageId, first.messageId);
  assert.equal((await calls()).length, 1, "a retry does not ingest again");
});

test("send_file_to_thread without a download_url tells the assistant to use the V2 web UI", async (t) => {
  const { env, calls } = await fixture(t);
  for (const bad of [undefined, {}, { file_id: "file_1" }, { download_url: "  " }]) {
    const result = await callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", ...(bad ? { file: bad } : {}) }, principal, env);
    assert.equal(result.isError, true);
    assert.equal(parse(result).error, "file_upload_required");
    assert.match(parse(result).detail, /V2 web UI/);
  }
  const http = await callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", file: { download_url: "http://x/y" } }, principal, env);
  assert.equal(parse(http).error, "file_url_invalid");
  assert.equal((await calls()).length, 0);
});

test("file tools enforce scopes, per-thread grants and the files narrowing", async (t) => {
  const { env, calls } = await fixture(t);
  const readOnly = { ...principal, scopes: ["threads:read"] };
  assert.equal(parse(await callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", file: file("a.txt") }, readOnly, env)).error, "insufficient_scope");
  const noRead = { ...principal, scopes: ["threads:message"] };
  assert.equal(parse(await callThreadBridgeTool("list_thread_files", { thread_id: "thread-a" }, noRead, env)).error, "insufficient_scope");
  assert.equal(parse(await callThreadBridgeTool("get_thread_file", { thread_id: "thread-a", file_id: "txt1" }, noRead, env)).error, "insufficient_scope");
  assert.equal(parse(await callThreadBridgeTool("list_thread_files", { thread_id: "nope" }, principal, env)).error, "bridge_thread_not_found");
  const other = await fixture(t, { grantOverride: { message: ["other"], observe: ["other"] } });
  assert.equal(parse(await callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", file: file("a.txt") }, principal, other.env)).error, "bridge_thread_not_found");
  assert.equal(parse(await callThreadBridgeTool("list_thread_files", { thread_id: "thread-a" }, principal, other.env)).error, "bridge_thread_not_found");
  const narrow = await fixture(t, { grantOverride: { files: ["other"] } });
  for (const [tool, input] of [["send_file_to_thread", { file: file("a.txt") }], ["list_thread_files", {}], ["get_thread_file", { file_id: "txt1" }]]) {
    assert.equal(parse(await callThreadBridgeTool(tool, { thread_id: "thread-a", ...input }, principal, narrow.env)).error, "bridge_files_not_granted", tool);
  }
  const all = await fixture(t, { grantOverride: { files: "all" } });
  assert.equal((await callThreadBridgeTool("list_thread_files", { thread_id: "thread-a" }, principal, all.env)).isError, undefined);
  assert.equal((await calls()).length + (await narrow.calls()).length + (await other.calls()).length, 0);
});

test("CLI exit codes map to tool results: 0 ok, 2 refusal with code and detail, 1 and bad output are errors", async (t) => {
  const { env } = await fixture(t);
  const send = (name) => callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", file: file(name), request_id: `r-${name}` }, principal, env);
  const ok = await send("ok.txt");
  assert.equal(ok.isError, undefined);
  const refused = parse(await send("exit2.txt"));
  assert.deepEqual(refused, { error: "type_not_allowed", detail: "application/x-executable is not allowed" });
  const internal = await send("exit1.txt");
  assert.equal(internal.isError, true);
  assert.equal(parse(internal).error, "internal_error");
  assert.equal(parse(await send("garbage.txt")).error, "connector_files_bad_output");
  const nochat = await send("nochat.txt");
  assert.equal(parse(nochat).error, "connector_files_internal_error");
  const sent = (await listThreadMessages("thread-a", env)).filter((message) => message.source === "thread_bridge_message");
  assert.equal(sent.length, 1, "refused or failed ingests send nothing");
});

test("runConnectorFiles times out, caps output and never uses a shell", async (t) => {
  const { env } = await fixture(t);
  const started = Date.now();
  await assert.rejects(runConnectorFiles(["ingest", "--name", "slow.txt"], env, { timeoutMs: 300 }), { message: "connector_files_timeout" });
  assert.ok(Date.now() - started < 10_000);
  let captured;
  await runConnectorFiles(["list"], env, { execFileImpl: (command, argv, options, callback) => {
    captured = { command, argv, options };
    callback(null, JSON.stringify({ ok: true, files: [] }));
  } });
  assert.equal(captured.command, "/usr/bin/python3");
  assert.deepEqual(captured.argv.slice(0, 3), ["-I", "-S", "-B"]);
  assert.equal(captured.argv[3], env.ORKESTR_CONNECTOR_FILES_CLI);
  assert.equal(captured.options.shell, false);
  assert.equal(captured.options.maxBuffer, 1024 * 1024);
  assert.equal(captured.options.timeout, 105_000);
  await assert.rejects(runConnectorFiles(["list"], env, { execFileImpl: (_c, _a, _o, callback) => callback(Object.assign(new Error("x"), { code: "ERR_CHILD_PROCESS_STDIO_MAXBUFFER" }), "") }), { message: "connector_files_output_too_large" });
});

test("get_thread_file reads inline files and links others, and passes confirm_pii and offset through", async (t) => {
  const { env, calls } = await fixture(t);
  const get = (input) => callThreadBridgeTool("get_thread_file", { thread_id: "thread-a", ...input }, principal, env);
  const read = parse(await get({ file_id: "txt1", offset: 10, confirm_pii: true }));
  assert.equal(read.delivery, "read");
  assert.equal(read.text, "hello");
  assert.equal(read.offset, 10);
  const link = parse(await get({ file_id: "img1", confirm_pii: true }));
  assert.equal(link.delivery, "link");
  assert.equal(link.url, "https://files.example/d/tok");
  const forced = parse(await get({ file_id: "txt1", as_link: true, confirm_pii: true }));
  assert.equal(forced.delivery, "link");
  const refused = parse(await get({ file_id: "img1" }));
  assert.deepEqual(refused, { error: "pii_confirmation_required", detail: "iban" });
  assert.equal(parse(await get({ file_id: "missing" })).error, "file_not_found");
  assert.equal(parse(await get({ file_id: "--confirm-pii" })).error, "file_not_found");
  const argv = await calls();
  assert.deepEqual(argv.filter((a) => a[0] === "read")[0], ["read", "--thread", "thread-a", "--actor", "assistant:grant-a", "--id", "txt1", "--offset", "10", "--confirm-pii"]);
  assert.deepEqual(argv.filter((a) => a[0] === "link")[0], ["link", "--thread", "thread-a", "--actor", "assistant:grant-a", "--id", "img1", "--confirm-pii"]);
  assert.equal(argv.filter((a) => a[0] === "list").length, 4, "as_link skips the listing");
  const listed = parse(await callThreadBridgeTool("list_thread_files", { thread_id: "thread-a" }, principal, env));
  assert.equal(listed.files.length, 2);
  assert.deepEqual((await calls()).filter((a) => a[0] === "list").at(-1), ["list", "--thread", "thread-a", "--actor", "assistant:grant-a"]);
});

test("ingest uses a 135 s timeout and the others 105 s", async (t) => {
  const { env } = await fixture(t);
  const seen = [];
  const execFileImpl = (_c, _a, options, callback) => { seen.push(options.timeout); callback(null, JSON.stringify({ ok: true, id: "f1", chat_path: "/w/f", name: "a", size: 1, sha256: SHA, files: [] })); };
  const { sendFileToThread, listThreadFiles } = await import("../packages/core/src/thread-bridge-files.js");
  await sendFileToThread({ thread_id: "thread-a", file: file("a.txt"), request_id: "to1" }, principal, env, { execFileImpl, sendOptions: { deliver() {} } });
  await listThreadFiles({ thread_id: "thread-a" }, principal, env, { execFileImpl });
  assert.deepEqual(seen, [135_000, 105_000]);
});

test("the send budget is checked before ingest; a retry returns the duplicate without ingesting", async (t) => {
  const { env, calls } = await fixture(t);
  const limited = { ...env, ORKESTR_THREAD_BRIDGE_MESSAGES_PER_HOUR: "1" };
  const send = (id, name = "a.txt") => callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", file: file(name), request_id: id }, principal, limited);
  assert.equal((await send("b1")).isError, undefined);
  assert.equal((await calls()).length, 1);
  for (let attempt = 0; attempt < 2; attempt += 1) {
    const refused = parse(await send("b2"));
    assert.equal(refused.error, "bridge_message_rate_limited");
  }
  assert.equal((await calls()).length, 1, "no ingest while the budget is used up");
  const retry = parse(await send("b1"));
  assert.equal(retry.duplicate, true);
  assert.equal((await calls()).length, 1);
});

test("a file send does not collide with send_message request ids", async (t) => {
  const { env, calls } = await fixture(t);
  assert.equal((await callThreadBridgeTool("send_message", { thread_id: "thread-a", text: "hi", request_id: "same" }, principal, env)).isError, undefined);
  const sent = parse(await callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", file: file("a.txt"), request_id: "same" }, principal, env));
  assert.equal(sent.duplicate, false);
  assert.equal((await calls()).length, 1);
});

test("a timeout kills the whole process group, not only python", async (t) => {
  const { env, cliDir } = await fixture(t);
  await assert.rejects(runConnectorFiles(["ingest", "--url-stdin", "--name", "fork.txt"], env, { timeoutMs: 800, input: "https://x/y\n" }), { message: "connector_files_timeout" });
  const pid = Number((await fs.readFile(path.join(cliDir, "child.pid"), "utf8")).trim());
  assert.ok(pid > 1);
  await new Promise((resolve) => setTimeout(resolve, 300));
  const state = await fs.readFile(`/proc/${pid}/stat`, "utf8").then((text) => text.slice(text.lastIndexOf(")") + 2, text.lastIndexOf(")") + 3), () => "gone");
  assert.ok(state === "gone" || state === "Z", `child state ${state}`);
});

test("only one file call per agent and thread runs at a time", async (t) => {
  const { env, calls } = await fixture(t);
  const slow = callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", file: file("wait.txt"), request_id: "w1" }, principal, env);
  await new Promise((resolve) => setTimeout(resolve, 400));
  const busy = await callThreadBridgeTool("list_thread_files", { thread_id: "thread-a" }, principal, env);
  assert.equal(busy.isError, true);
  assert.equal(parse(busy).error, "connector_files_busy");
  assert.equal((await slow).isError, undefined);
  assert.equal((await callThreadBridgeTool("list_thread_files", { thread_id: "thread-a" }, principal, env)).isError, undefined);
  assert.equal((await calls()).filter((a) => a[0] === "list").length, 1);
});

test("unsafe chat_path values are refused and CLI output is whitelisted", async (t) => {
  const { env } = await fixture(t);
  for (const name of ["vault.txt", "ctl.txt", "nochat.txt"]) {
    const result = await callThreadBridgeTool("send_file_to_thread", { thread_id: "thread-a", file: file(name), request_id: `u-${name}` }, principal, env);
    assert.equal(parse(result).error, "connector_files_internal_error", name);
  }
  assert.equal((await listThreadMessages("thread-a", env)).filter((m) => m.source === "thread_bridge_message").length, 0);
  const listed = parse(await callThreadBridgeTool("list_thread_files", { thread_id: "thread-a" }, principal, env));
  assert.deepEqual(Object.keys(listed.files[0]).sort(), ["id", "inline", "mime", "name", "pii", "sha256", "size"]);
  const read = parse(await callThreadBridgeTool("get_thread_file", { thread_id: "thread-a", file_id: "txt1" }, principal, env));
  assert.equal("path" in read || "confirmed" in read, false);
  const link = parse(await callThreadBridgeTool("get_thread_file", { thread_id: "thread-a", file_id: "img1", confirm_pii: true }, principal, env));
  assert.deepEqual(Object.keys(link).sort(), ["delivery", "expires_at", "threadId", "url"]);
});

test("files:all does not widen a narrowed observe or message grant", async (t) => {
  const { env, calls } = await fixture(t, { grantOverride: { files: "all", observe: ["other"], message: ["other"] } });
  for (const [tool, input] of [["list_thread_files", {}], ["get_thread_file", { file_id: "txt1" }], ["send_file_to_thread", { file: file("a.txt") }]]) {
    assert.equal(parse(await callThreadBridgeTool(tool, { thread_id: "thread-a", ...input }, principal, env)).error, "bridge_thread_not_found", tool);
  }
  assert.equal((await calls()).length, 0);
});
