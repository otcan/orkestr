#!/usr/bin/env node
// End-to-end exercise of MCP chunked uploads with synthetic data only.
// Starts a throwaway Orkestr server on 127.0.0.1 with a fresh temporary home,
// connects like an assistant (OAuth registration, consent with file access
// ticked, PKCE exchange, message scope), and over the real /mcp route:
// uploads a synthetic PDF of --size-bytes (default 2 MiB), interrupted after a
// few chunks and resumed with the command-line client; checks the thread got
// exactly one input message (queued for its agent) with the file attached from its own artifacts,
// byte for byte; downloads it back with the download client; repeats finish
// (no second message); checks another thread cannot use the upload, that the
// owner's encryption policy refuses a new upload, and that a revoked
// connection is refused. Prints one JSON receipt (never the token); exit 0
// only when every check passed. Temporary directories are removed.
//
// From a checkout:
//   npm ci --ignore-scripts && npm run build:server
//   node examples/mcp-file-upload/e2e-upload-synthetic.mjs [--size-bytes 2097152]
import { execFile } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");
const UPLOADER = path.join(here, "upload-thread-file.mjs");
const DOWNLOADER = path.join(root, "examples/mcp-file-download/download-thread-file.mjs");
const REDIRECT = "https://chatgpt.com/connector_platform_oauth_redirect";
const sha256 = (bytes) => crypto.createHash("sha256").update(bytes).digest("hex");

function option(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  return index > 0 ? process.argv[index + 1] : fallback;
}

function syntheticPdf(size) {
  const head = Buffer.from("%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\n");
  const tail = Buffer.from("\ntrailer << /Root 1 0 R >>\n%%EOF\n");
  const body = Buffer.alloc(size - head.length - tail.length);
  for (let block = 0, offset = 0; offset < body.length; block += 1) offset += crypto.createHash("sha256").update(`e2e-upload-${block}`).digest().copy(body, offset);
  return Buffer.concat([head, body, tail]);
}

async function main() {
  const size = Number(option("size-bytes", String(2 * 1024 * 1024)));
  if (!Number.isSafeInteger(size) || size < 4 * 48 * 1024 || size > 10 * 1024 * 1024) throw new Error("--size-bytes must be 196608..10485760");
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-e2e-upload-home-"));
  const client = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-e2e-upload-client-"));
  const checks = [];
  const check = (name, ok, detail = {}) => { checks.push({ name, ok: Boolean(ok), ...detail }); if (!ok) throw new Error(`check failed: ${name}`); };
  Object.assign(process.env, {
    ORKESTR_HOME: home, ORKESTR_ADMIN_USER_ID: "admin", ORKESTR_AUTH_REQUIRED: "0", ORKESTR_HOST_BOUNDARIES: "0",
    ORKESTR_AUTO_RUN_THREAD_INPUT: "0", ORKESTR_RECOVER_RUNNING_ON_START: "0", ORKESTR_WHATSAPP_AUTOSTART: "0", WHATSAPP_LOCAL_AUTOSTART: "0",
    ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite",
  });
  const receipt = { commit: (await run("git", ["-C", root, "rev-parse", "HEAD"]).catch(() => ({ stdout: "unknown" }))).stdout.trim(), node: process.version, sizeBytes: size };
  let server = null;
  let closeCache = async () => {};
  try {
    const { startServer } = await import(path.join(root, "apps/server/src/server.js"));
    const { createThread, listThreadMessages } = await import(path.join(root, "packages/core/src/threads.js"));
    const { createUser } = await import(path.join(root, "packages/core/src/users.js"));
    ({ closeThreadMessageRegistryCache: closeCache } = await import(path.join(root, "packages/storage/src/thread-message-registry.js")));
    const { httpToolCaller } = await import(DOWNLOADER);
    const { uploadThreadFile } = await import(UPLOADER);
    server = await startServer({ port: 0, host: "127.0.0.1" });
    const base = `http://127.0.0.1:${server.address().port}`;
    process.env.ORKESTR_MCP_PUBLIC_URL = base;
    await createUser({ id: "admin" }, process.env).catch(() => null);
    await createThread({ id: "e2e-thread", ownerUserId: "admin", name: "E2E upload" }, process.env);
    await createThread({ id: "e2e-other", ownerUserId: "admin", name: "E2E other" }, process.env);

    // Connect like an assistant, with file access and the message scope.
    const registration = await (await fetch(`${base}/mcp-oauth/register`, { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ client_name: "E2E upload", redirect_uris: [REDIRECT], token_endpoint_auth_method: "none" }) })).json();
    const verifier = crypto.randomBytes(32).toString("base64url");
    const query = new URLSearchParams({ response_type: "code", client_id: registration.client_id, redirect_uri: REDIRECT,
      code_challenge: crypto.createHash("sha256").update(verifier).digest("base64url"), code_challenge_method: "S256", state: "e2e",
      resource: `${base}/mcp`, scope: "threads:read threads:comment threads:message" });
    const page = await (await fetch(`${base}/mcp-oauth/authorize?${query}`)).text();
    const consentId = /name="consent_id" value="([^"]+)"/.exec(page)?.[1];
    check("consent page offers file access unticked", consentId && /name="files" value="1"/.test(page) && !/name="files"[^>]*checked/.test(page));
    const decision = await fetch(`${base}/mcp-oauth/authorize`, { method: "POST", redirect: "manual",
      headers: { "content-type": "application/x-www-form-urlencoded", origin: "null", "sec-fetch-site": "same-origin" },
      body: new URLSearchParams({ consent_id: consentId, decision: "approve", files: "1" }) });
    const code = new URL(decision.headers.get("location") || "https://invalid.example/").searchParams.get("code");
    const tokenResponse = await fetch(`${base}/mcp-oauth/token`, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ grant_type: "authorization_code", code, redirect_uri: REDIRECT, client_id: registration.client_id, code_verifier: verifier, resource: `${base}/mcp` }) });
    const tokens = await tokenResponse.json();
    const token = tokens.access_token;
    check("access token with message scope issued", tokenResponse.status === 200 && typeof token === "string" && String(tokens.scope || "").includes("threads:message"));
    const childEnv = { PATH: process.env.PATH, ORKESTR_MCP_TOKEN: token };
    const cli = async (script, args) => {
      const result = await run(process.execPath, [script, "--url", `${base}/mcp`, ...args], { env: childEnv }).catch((error) => error);
      if (String(result.stdout || "").includes(token) || String(result.stderr || "").includes(token)) throw new Error("token printed");
      return JSON.parse(String(result.stdout || "").trim() || "{}");
    };
    const caller = httpToolCaller({ url: `${base}/mcp`, token, allowLoopbackHttp: true });

    // A synthetic PDF on the client side.
    const pdf = syntheticPdf(size);
    const input = path.join(client, "report.pdf");
    await fs.writeFile(input, pdf);

    // Interrupted after begin + 5 chunks (library), resumed with the command line.
    let calls = 0;
    const dropping = async (name, args) => { if (++calls > 6) throw new Error("synthetic_disconnect"); return caller(name, args); };
    const interrupted = await uploadThreadFile({ callTool: dropping, threadId: "e2e-thread", filePath: input, text: "Please review the attached report.", mediaType: "application/pdf" }).catch((error) => error);
    check("interruption reported with the upload id", interrupted?.code === "upload_interrupted" && /^upl_[0-9a-f]{32}$/.test(String(interrupted.uploadId)));
    const nothingYet = (await listThreadMessages("e2e-thread", process.env)).filter((message) => message.role === "user").length === 0;
    check("nothing sent before finish", nothingYet);
    const started = Date.now();
    const resumed = await cli(UPLOADER, ["--thread", "e2e-thread", "--in", input, "--text", "Please review the attached report.", "--upload-id", interrupted.uploadId, "--allow-loopback-http", "yes"]);
    const ms = Date.now() - started;
    check("resumed upload finished", resumed.ok === true && resumed.upload_id === interrupted.uploadId && resumed.sha256 === sha256(pdf) && resumed.size === size,
      { calls: resumed.calls, ms });
    receipt.upload = { uploadId: resumed.upload_id, calls: resumed.calls, ms, sha256: resumed.sha256 };

    // Exactly one queued user message, with the file from the thread's own artifacts.
    const users = (await listThreadMessages("e2e-thread", process.env)).filter((message) => message.role === "user");
    const attached = users[0]?.attachments?.[0];
    const onDisk = attached?.path ? await fs.readFile(attached.path) : Buffer.alloc(0);
    check("one message with the file attached byte for byte", users.length === 1 && users[0].id === resumed.message_id && ["queued", "pending_delivery"].includes(users[0].state) &&
      users[0].attachments.length === 1 && attached.path.includes(`${path.sep}uploads${path.sep}e2e-thread${path.sep}artifacts${path.sep}`) && sha256(onDisk) === sha256(pdf),
      { state: users[0]?.state, attachmentSource: attached?.source });

    // Repeating finish sends nothing more.
    const again = await caller("finish_file_upload", { thread_id: "e2e-thread", upload_id: resumed.upload_id, text: "Please review the attached report." });
    const usersAfter = (await listThreadMessages("e2e-thread", process.env)).filter((message) => message.role === "user").length;
    check("repeated finish returns the same message", again.value?.duplicate === true && again.value?.messageId === resumed.message_id && usersAfter === 1);

    // Download it back with the download client.
    const back = await cli(DOWNLOADER, ["--thread", "e2e-thread", "--file", resumed.file_id, "--out", path.join(client, "back.pdf"), "--allow-loopback-http", "yes"]);
    check("downloaded back byte for byte", back.ok === true && back.sha256 === sha256(pdf) && sha256(await fs.readFile(path.join(client, "back.pdf"))) === sha256(pdf), { calls: back.calls });

    // Another thread cannot use an upload.
    const second = await caller("begin_file_upload", { thread_id: "e2e-thread", file_name: "x.bin", size: 10, sha256: sha256(Buffer.alloc(10)) });
    const crossed = await caller("put_file_chunk", { thread_id: "e2e-other", upload_id: second.value.upload_id, index: 0, content_base64: Buffer.alloc(10).toString("base64") });
    check("upload not usable from another thread", crossed.error === "bridge_upload_not_found");

    // The owner's encryption policy refuses new plaintext uploads.
    process.env.ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED = "1";
    const encrypted = await cli(UPLOADER, ["--thread", "e2e-thread", "--in", input, "--text", "x", "--allow-loopback-http", "yes"]);
    delete process.env.ORKESTR_ATTACHMENT_ENCRYPTION_REQUIRED;
    check("encryption policy refuses the upload", encrypted.ok === false && encrypted.error === "attachment_encryption_required");

    // A revoked connection uploads nothing.
    const connections = await (await fetch(`${base}/mcp`, { headers: { accept: "text/html" } })).text();
    const grantId = /name="grant_id" value="([^"]+)"/.exec(connections)?.[1];
    const revoke = await fetch(`${base}/mcp-oauth/connections/revoke`, { method: "POST", redirect: "manual",
      headers: { "content-type": "application/x-www-form-urlencoded", origin: base }, body: new URLSearchParams({ grant_id: grantId }) });
    const revoked = await cli(UPLOADER, ["--thread", "e2e-thread", "--in", input, "--text", "x", "--allow-loopback-http", "yes"]);
    const finalUsers = (await listThreadMessages("e2e-thread", process.env)).filter((message) => message.role === "user").length;
    check("revoked connection refused", revoke.status === 303 && revoked.ok === false && finalUsers === 1, { error: revoked.error, reason: revoked.reason });
    receipt.ok = true;
  } catch (error) {
    receipt.ok = false;
    receipt.failure = String(error.message || error).slice(0, 200);
  } finally {
    receipt.checks = checks;
    if (server) await new Promise((resolve) => server.close(resolve));
    await closeCache().catch(() => {});
    await fs.rm(home, { recursive: true, force: true, maxRetries: 5 });
    await fs.rm(client, { recursive: true, force: true, maxRetries: 5 });
  }
  process.stdout.write(`${JSON.stringify(receipt)}\n`);
  process.exit(receipt.ok ? 0 : 1);
}

await main();
