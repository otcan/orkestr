#!/usr/bin/env node
// Chunked upload to a DELEGATED thread, end to end with synthetic data only,
// against the real delegated adapter (the WhatsApp transition adapter in
// v2/compat/v1_runtime, Python standard library, from a checkout you name).
//
//   node examples/mcp-file-upload/e2e-delegated-adapter.mjs --adapter-root <checkout of v2/rust-rewrite> [--size-bytes 2097152]
//
// It starts, all on 127.0.0.1 with fresh temporary directories:
// - the adapter's HTTP server with one binding that accepts attachments
//   (Registry without workers: no Rust Core, no WhatsApp, nothing is run);
// - a throwaway Orkestr V1 server with a thread delegated to that binding.
// Then it connects like an assistant (OAuth registration, consent with file
// access, PKCE, message scope), uploads a synthetic PDF with the command-line
// client over /mcp, lets the existing delegated input path forward it, and
// reads the adapter's own ledger (SQLite) to check: one staged upload with
// exactly the file's bytes and checksum, one input referencing it. Then it
// repeats finish and re-runs the forward (as after a lost answer) and checks
// the adapter still holds one input. Prints one JSON receipt (no token);
// exit 0 only when every check passed. Temporary directories are removed.
import { execFile, spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");
const UPLOADER = path.join(here, "upload-thread-file.mjs");
const REDIRECT = "https://chatgpt.com/connector_platform_oauth_redirect";
const sha256 = (bytes) => crypto.createHash("sha256").update(bytes).digest("hex");

function option(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  return index > 0 ? process.argv[index + 1] : fallback;
}

// The adapter, started the way its own tests start it, printing its port.
const LAUNCHER = `
import json, sys, tempfile, threading, uuid
from pathlib import Path
from v2.compat.v1_runtime.registry import Registry
from v2.compat.v1_runtime.server import Server
temp = tempfile.TemporaryDirectory()
base = Path(temp.name)
bindings, ledgers = base / "bindings", base / "ledgers"
for d in (bindings, ledgers): d.mkdir(mode=0o700)
remote = str(uuid.uuid4())
doc = dict(conversation_id=str(uuid.uuid4()), remote_thread_id=remote, public_thread_id="delegated", chat_id="group-1",
           account_id="account", allowed_principals=["owner"], excluded_public_ids=[], automatic_accept_roles=["fast", "deep"],
           outbound_role="deep", enabled=True, revoked=False, progress_updates=False, attachments=True, max_outstanding_inputs=32)
p = bindings / (remote + ".json"); p.write_text(json.dumps(doc)); p.chmod(0o600)
token = uuid.uuid4().hex + uuid.uuid4().hex
config = dict(listen_port=0, token=token, expected_owner=str(uuid.uuid4()), bindings_dir=str(bindings), ledger_dir=str(ledgers))
registry = Registry(config, lambda conversation: None, workers=False)
registry.reload()
server = Server(config, registry)
threading.Thread(target=server.serve_forever, daemon=True).start()
print(json.dumps(dict(port=server.server_port, token=token, remote=remote, ledgers=str(ledgers))), flush=True)
sys.stdin.read()
server.shutdown(); server.server_close(); temp.cleanup()
`;

function startAdapter(adapterRoot) {
  return new Promise((resolve, reject) => {
    const child = spawn("python3", ["-B", "-c", LAUNCHER], { cwd: adapterRoot, env: { PATH: process.env.PATH, PYTHONPATH: adapterRoot, PYTHONDONTWRITEBYTECODE: "1" }, stdio: ["pipe", "pipe", "pipe"] });
    let out = "";
    let err = "";
    child.stdout.on("data", (chunk) => {
      out += chunk;
      const line = out.split("\n")[0];
      if (out.includes("\n")) {
        try { resolve({ child, ...JSON.parse(line) }); } catch (error) { reject(error); }
      }
    });
    child.stderr.on("data", (chunk) => { err += chunk; });
    child.on("exit", (code) => reject(new Error(`adapter exited ${code}: ${err.slice(-300)}`)));
  });
}

// The adapter's ledger: staged uploads and inputs of the binding.
function ledgerRows(ledgerDir) {
  return fs.readdir(ledgerDir).then((names) => {
    const files = names.filter((name) => !name.endsWith("-wal") && !name.endsWith("-shm") && !name.endsWith("-journal"));
    const uploads = [];
    const inputs = [];
    for (const name of files) {
      const db = new DatabaseSync(path.join(ledgerDir, name), { readOnly: true });
      try {
        uploads.push(...db.prepare("SELECT upload_id, public_id, sha256, filename, media_type, size, bytes FROM uploads").all());
        inputs.push(...db.prepare("SELECT public_id, remote_id, data FROM inputs").all());
      } finally {
        db.close();
      }
    }
    return { uploads, inputs };
  });
}

async function main() {
  const adapterRoot = path.resolve(option("adapter-root", ""));
  const size = Number(option("size-bytes", String(2 * 1024 * 1024)));
  if (!option("adapter-root", "")) throw new Error("--adapter-root <checkout containing v2/compat/v1_runtime> is required");
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-e2e-delegated-home-"));
  const client = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-e2e-delegated-client-"));
  const checks = [];
  const check = (name, ok, detail = {}) => { checks.push({ name, ok: Boolean(ok), ...detail }); if (!ok) throw new Error(`check failed: ${name}`); };
  // A git checkout, or an extracted tree with the commit in ADAPTER_COMMIT.
  const adapterCommit = (await run("git", ["-C", adapterRoot, "rev-parse", "HEAD"]).then((out) => out.stdout,
    () => fs.readFile(path.join(adapterRoot, "ADAPTER_COMMIT"), "utf8").catch(() => "unknown"))).trim();
  const receipt = { commit: (await run("git", ["-C", root, "rev-parse", "HEAD"]).catch(() => ({ stdout: "unknown" }))).stdout.trim(), adapterCommit, node: process.version, sizeBytes: size };
  let adapter = null;
  let server = null;
  let closeCache = async () => {};
  try {
    adapter = await startAdapter(adapterRoot);
    Object.assign(process.env, {
      ORKESTR_HOME: home, ORKESTR_ADMIN_USER_ID: "admin", ORKESTR_AUTH_REQUIRED: "0", ORKESTR_HOST_BOUNDARIES: "0",
      ORKESTR_AUTO_RUN_THREAD_INPUT: "0", ORKESTR_RECOVER_RUNNING_ON_START: "0", ORKESTR_WHATSAPP_AUTOSTART: "0", WHATSAPP_LOCAL_AUTOSTART: "0",
      ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite",
      ORKESTR_REMOTE_THREAD_BACKENDS_JSON: JSON.stringify({ pilot: { baseUrl: `http://127.0.0.1:${adapter.port}`, token: adapter.token, attachmentUpload: true } }),
    });
    const { startServer } = await import(path.join(root, "apps/server/src/server.js"));
    const { createThread, getThread, listThreadMessages } = await import(path.join(root, "packages/core/src/threads.js"));
    const { createUser } = await import(path.join(root, "packages/core/src/users.js"));
    const { routeHeldLocalInputs } = await import(path.join(root, "packages/core/src/remote-runtime-held-inputs.js"));
    const { forwardLocalInputToRemote } = await import(path.join(root, "packages/connectors/src/whatsapp-remote-local-input.js"));
    const { remoteWhatsAppRuntimeBinding } = await import(path.join(root, "packages/core/src/thread-remote-runtime-binding.js"));
    ({ closeThreadMessageRegistryCache: closeCache } = await import(path.join(root, "packages/storage/src/thread-message-registry.js")));
    const { httpToolCaller } = await import(path.join(root, "examples/mcp-file-download/download-thread-file.mjs"));
    server = await startServer({ port: 0, host: "127.0.0.1" });
    const base = `http://127.0.0.1:${server.address().port}`;
    process.env.ORKESTR_MCP_PUBLIC_URL = base;
    await createUser({ id: "admin" }, process.env).catch(() => null);
    await createThread({ id: "delegated", ownerUserId: "admin", name: "E2E delegated", binding: {
      connector: "whatsapp", chatId: "group-1", responderAccountId: "account", remoteBackend: "pilot", remoteThreadId: adapter.remote,
      remoteRuntimeEnabled: true, mirrorToWhatsApp: false,
    } }, process.env);
    check("thread delegated to the adapter", Boolean(remoteWhatsAppRuntimeBinding(await getThread("delegated", process.env), process.env)));

    // Connect like an assistant.
    const registration = await (await fetch(`${base}/mcp-oauth/register`, { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ client_name: "E2E delegated", redirect_uris: [REDIRECT], token_endpoint_auth_method: "none" }) })).json();
    const verifier = crypto.randomBytes(32).toString("base64url");
    const query = new URLSearchParams({ response_type: "code", client_id: registration.client_id, redirect_uri: REDIRECT,
      code_challenge: crypto.createHash("sha256").update(verifier).digest("base64url"), code_challenge_method: "S256", state: "e2e",
      resource: `${base}/mcp`, scope: "threads:read threads:comment threads:message" });
    const page = await (await fetch(`${base}/mcp-oauth/authorize?${query}`)).text();
    const consentId = /name="consent_id" value="([^"]+)"/.exec(page)?.[1];
    const decision = await fetch(`${base}/mcp-oauth/authorize`, { method: "POST", redirect: "manual",
      headers: { "content-type": "application/x-www-form-urlencoded", origin: "null", "sec-fetch-site": "same-origin" },
      body: new URLSearchParams({ consent_id: consentId, decision: "approve", files: "1" }) });
    const code = new URL(decision.headers.get("location") || "https://invalid.example/").searchParams.get("code");
    const token = (await (await fetch(`${base}/mcp-oauth/token`, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ grant_type: "authorization_code", code, redirect_uri: REDIRECT, client_id: registration.client_id, code_verifier: verifier, resource: `${base}/mcp` }) })).json()).access_token;
    check("connected with file access", Boolean(consentId && code && token));

    // Upload with the command-line client over /mcp.
    const head = Buffer.from("%PDF-1.7\n");
    const body = Buffer.alloc(size - head.length);
    for (let block = 0, offset = 0; offset < body.length; block += 1) offset += crypto.createHash("sha256").update(`delegated-${block}`).digest().copy(body, offset);
    const pdf = Buffer.concat([head, body]);
    const input = path.join(client, "brief.pdf");
    await fs.writeFile(input, pdf);
    const started = Date.now();
    const result = await run(process.execPath, [UPLOADER, "--url", `${base}/mcp`, "--thread", "delegated", "--in", input, "--text", "Please read the attached brief.",
      "--media-type", "application/pdf", "--allow-loopback-http", "yes"], { env: { PATH: process.env.PATH, ORKESTR_MCP_TOKEN: token } }).catch((error) => error);
    if (String(result.stdout || "").includes(token)) throw new Error("token printed");
    const uploaded = JSON.parse(String(result.stdout || "").trim() || "{}");
    check("upload finished over /mcp", uploaded.ok === true && uploaded.sha256 === sha256(pdf) && uploaded.size === size, { calls: uploaded.calls, ms: Date.now() - started, error: uploaded.error });
    receipt.upload = { calls: uploaded.calls, ms: Date.now() - started, sha256: uploaded.sha256 };

    // The existing delegated input path forwards it to the adapter.
    let message;
    for (let attempt = 0; attempt < 100; attempt += 1) {
      message = (await listThreadMessages("delegated", process.env)).find((entry) => entry.id === uploaded.message_id);
      if (message?.remoteMessageId || message?.state === "failed") break;
      await routeHeldLocalInputs(await getThread("delegated", process.env), process.env, { forward: forwardLocalInputToRemote });
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    check("forwarded to the adapter", Boolean(message?.remoteMessageId), { state: message?.state, error: message?.error, held: message?.remoteForwardHeld });

    // The adapter's ledger: the exact bytes, one input naming them.
    let rows = await ledgerRows(adapter.ledgers);
    const staged = rows.uploads.filter((row) => row.public_id === message.id);
    check("adapter staged the exact bytes", staged.length === 1 && staged[0].sha256 === sha256(pdf) && Number(staged[0].size) === size &&
      staged[0].filename === "brief.pdf" && staged[0].media_type === "application/pdf" && staged[0].bytes && sha256(Buffer.from(staged[0].bytes)) === sha256(pdf));
    const inputs = rows.inputs.filter((row) => row.public_id === message.id);
    const data = inputs[0] ? JSON.parse(inputs[0].data) : {};
    check("adapter holds one input with the attachment", inputs.length === 1 && inputs[0].remote_id === message.remoteMessageId &&
      Array.isArray(data.attachments) && data.attachments.length === 1 && data.attachments[0].upload_id === staged[0].upload_id && data.attachments[0].sha256 === sha256(pdf));

    // A repeated finish and a repeated forward (as after a lost answer) add nothing.
    const caller = httpToolCaller({ url: `${base}/mcp`, token, allowLoopbackHttp: true });
    const again = await caller("finish_file_upload", { thread_id: "delegated", upload_id: uploaded.upload_id, text: "Please read the attached brief." });
    const replay = await forwardLocalInputToRemote({ thread: await getThread("delegated", process.env), message: { ...message, state: "queued" }, remote: remoteWhatsAppRuntimeBinding(await getThread("delegated", process.env), process.env) }, process.env);
    rows = await ledgerRows(adapter.ledgers);
    check("repeated finish and forward add no input", again.value?.duplicate === true && again.value?.messageId === message.id &&
      rows.inputs.filter((row) => row.public_id === message.id).length === 1 && rows.uploads.filter((row) => row.public_id === message.id).length === 1 &&
      (await listThreadMessages("delegated", process.env)).filter((entry) => entry.role === "user").length === 1, { replay: replay?.forwarded ? "forwarded(duplicate)" : Object.keys(replay || {})[0] });
    receipt.ok = true;
  } catch (error) {
    receipt.ok = false;
    receipt.failure = String(error.message || error).slice(0, 300);
  } finally {
    receipt.checks = checks;
    if (server) await new Promise((resolve) => server.close(resolve));
    await closeCache().catch(() => {});
    if (adapter) { adapter.child.removeAllListeners("exit"); adapter.child.stdin.end(); }
    await fs.rm(home, { recursive: true, force: true, maxRetries: 5 });
    await fs.rm(client, { recursive: true, force: true, maxRetries: 5 });
  }
  process.stdout.write(`${JSON.stringify(receipt)}\n`);
  process.exit(receipt.ok ? 0 : 1);
}

await main();
