#!/usr/bin/env node
// End-to-end exercise of MCP file download with synthetic data only.
// Starts a throwaway Orkestr server on 127.0.0.1 with a fresh temporary home,
// connects the way an assistant does (OAuth client registration, consent with
// file access ticked, PKCE code exchange), and downloads a synthetic PDF of
// --size-bytes (default 10 MiB) with the command-line client over the real
// /mcp route; then a resume after an interruption, a small file, and a revoked
// connection. Prints one JSON receipt (never the token) and exits 0 only when
// every check passed. Nothing outside the temporary directories is touched.
//
// From a checkout (see README.md):
//   npm ci --ignore-scripts && npm run build:server
//   node examples/mcp-file-download/e2e-synthetic.mjs [--size-bytes 10485760]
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
const CLIENT = path.join(here, "download-thread-file.mjs");
const REDIRECT = "https://chatgpt.com/connector_platform_oauth_redirect";
const sha256 = (bytes) => crypto.createHash("sha256").update(bytes).digest("hex");

function option(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  return index > 0 ? process.argv[index + 1] : fallback;
}

// Deterministic synthetic PDF-shaped bytes.
function syntheticPdf(size) {
  const head = Buffer.from("%PDF-1.7\n1 0 obj << /Type /Catalog >> endobj\n");
  const tail = Buffer.from("\ntrailer << /Root 1 0 R >>\n%%EOF\n");
  const body = Buffer.alloc(size - head.length - tail.length);
  for (let block = 0, offset = 0; offset < body.length; block += 1) offset += crypto.createHash("sha256").update(`e2e-${block}`).digest().copy(body, offset);
  return Buffer.concat([head, body, tail]);
}

async function headCommit() {
  return (await run("git", ["-C", root, "rev-parse", "HEAD"]).catch(() => ({ stdout: "unknown" }))).stdout.trim();
}

async function main() {
  const size = Number(option("size-bytes", String(10 * 1024 * 1024)));
  if (!Number.isSafeInteger(size) || size < 1024 || size > 10 * 1024 * 1024) throw new Error("--size-bytes must be 1024..10485760");
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-e2e-home-"));
  const client = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-e2e-client-"));
  const checks = [];
  const check = (name, ok, detail = {}) => { checks.push({ name, ok: Boolean(ok), ...detail }); if (!ok) throw new Error(`check failed: ${name}`); };
  Object.assign(process.env, {
    ORKESTR_HOME: home, ORKESTR_ADMIN_USER_ID: "admin", ORKESTR_AUTH_REQUIRED: "0", ORKESTR_HOST_BOUNDARIES: "0",
    ORKESTR_AUTO_RUN_THREAD_INPUT: "0", ORKESTR_RECOVER_RUNNING_ON_START: "0", ORKESTR_WHATSAPP_AUTOSTART: "0", WHATSAPP_LOCAL_AUTOSTART: "0",
    ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite",
  });
  const { startServer } = await import(path.join(root, "apps/server/src/server.js"));
  const { createThread, appendThreadMessage } = await import(path.join(root, "packages/core/src/threads.js"));
  const { createUser } = await import(path.join(root, "packages/core/src/users.js"));
  const { materializeSandboxArtifact } = await import(path.join(root, "packages/core/src/thread-sandbox-artifacts.js"));
  const { closeThreadMessageRegistryCache } = await import(path.join(root, "packages/storage/src/thread-message-registry.js"));
  const { httpToolCaller, downloadThreadFile } = await import(CLIENT);
  const receipt = { commit: await headCommit(), node: process.version, sizeBytes: size };
  let server = null;
  try {
    server = await startServer({ port: 0, host: "127.0.0.1" });
    const base = `http://127.0.0.1:${server.address().port}`;
    process.env.ORKESTR_MCP_PUBLIC_URL = base;
    // A thread whose agent returned a large synthetic PDF and a small CSV.
    await createUser({ id: "admin" }, process.env).catch(() => null);
    await createThread({ id: "e2e-thread", ownerUserId: "admin", name: "E2E synthetic" }, process.env);
    const pdf = syntheticPdf(size);
    const csv = Buffer.from("item,qty\nwidget,3\n");
    for (const [name, bytes, mimetype] of [["report.pdf", pdf, "application/pdf"], ["totals.csv", csv, "text/csv"]]) {
      const stored = await materializeSandboxArtifact({ thread: { id: "e2e-thread" }, filename: name, buffer: bytes, env: process.env });
      await appendThreadMessage("e2e-thread", { role: "assistant", source: "codex-rollout", text: `Here is ${name}.`, attachments: [{ path: stored.path, filename: name, mimetype }] }, process.env);
    }

    // Connect like an assistant: register, consent with file access, PKCE exchange.
    const registration = await (await fetch(`${base}/mcp-oauth/register`, { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ client_name: "E2E synthetic", redirect_uris: [REDIRECT], token_endpoint_auth_method: "none" }) })).json();
    const verifier = crypto.randomBytes(32).toString("base64url");
    const query = new URLSearchParams({ response_type: "code", client_id: registration.client_id, redirect_uri: REDIRECT,
      code_challenge: crypto.createHash("sha256").update(verifier).digest("base64url"), code_challenge_method: "S256", state: "e2e",
      resource: `${base}/mcp`, scope: "threads:read threads:comment" });
    const page = await (await fetch(`${base}/mcp-oauth/authorize?${query}`)).text();
    const consentId = /name="consent_id" value="([^"]+)"/.exec(page)?.[1];
    check("consent page offers file access unticked", consentId && /name="files" value="1"/.test(page) && !/name="files"[^>]*checked/.test(page));
    const decision = await fetch(`${base}/mcp-oauth/authorize`, { method: "POST", redirect: "manual",
      headers: { "content-type": "application/x-www-form-urlencoded", origin: "null", "sec-fetch-site": "same-origin" },
      body: new URLSearchParams({ consent_id: consentId, decision: "approve", files: "1" }) });
    const code = new URL(decision.headers.get("location") || "https://invalid.example/").searchParams.get("code");
    check("consent approved with file access", decision.status === 302 && Boolean(code));
    const tokenResponse = await fetch(`${base}/mcp-oauth/token`, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ grant_type: "authorization_code", code, redirect_uri: REDIRECT, client_id: registration.client_id, code_verifier: verifier, resource: `${base}/mcp` }) });
    const token = (await tokenResponse.json()).access_token;
    check("access token issued", tokenResponse.status === 200 && typeof token === "string" && token.length > 20);
    const childEnv = { PATH: process.env.PATH, ORKESTR_MCP_TOKEN: token };
    const cli = async (args) => {
      const result = await run(process.execPath, [CLIENT, "--url", `${base}/mcp`, "--thread", "e2e-thread", ...args], { env: childEnv }).catch((error) => error);
      if (String(result.stdout || "").includes(token) || String(result.stderr || "").includes(token)) throw new Error("token printed");
      return JSON.parse(String(result.stdout || "").trim() || "{}");
    };

    // The listing over the real route.
    const caller = httpToolCaller({ url: `${base}/mcp`, token, allowLoopbackHttp: true });
    const listed = await caller("list_thread_files", { thread_id: "e2e-thread" });
    const large = listed.value?.files?.find((file) => file.name === "report.pdf");
    const small = listed.value?.files?.find((file) => file.name === "totals.csv");
    check("list_thread_files over /mcp", large && small && small.sha256 === sha256(csv) && large.size === size &&
      (size > 48 * 1024 ? large.ranged === true && large.sha256 === null : large.sha256 === sha256(pdf)));

    // Plain http is refused without the explicit loopback switch.
    check("http endpoint refused without --allow-loopback-http", (await cli(["--file", large.file_id, "--out", path.join(client, "refused.pdf")])).error === "endpoint_not_https");

    // Full download with the command line.
    const full = await cli(["--file", large.file_id, "--out", path.join(client, "report.pdf"), "--allow-loopback-http", "yes"]);
    const fullBytes = await fs.readFile(path.join(client, "report.pdf"));
    check("full download verified", full.ok === true && full.sha256 === sha256(pdf) && sha256(fullBytes) === sha256(pdf) && fullBytes.length === size,
      { calls: full.calls, ms: full.ms, sha256: full.sha256 });
    receipt.full = { calls: full.calls, ms: full.ms, sha256: full.sha256 };

    // Interrupted after a few ranges (library over the same route), resumed with the command line.
    const resumedOut = path.join(client, "resumed.pdf");
    let calls = 0;
    const dropping = async (name, args) => { if (++calls > 3) throw new Error("synthetic_disconnect"); return caller(name, args); };
    const interrupted = await downloadThreadFile({ callTool: dropping, threadId: "e2e-thread", fileId: large.file_id, destination: resumedOut }).catch((error) => error);
    const expectInterrupt = size > 3 * 48 * 1024;
    if (expectInterrupt) {
      check("interruption keeps the partial file", interrupted?.code === "download_interrupted" && (await fs.stat(`${resumedOut}.part`)).size === 3 * 48 * 1024);
      const resumed = await cli(["--file", large.file_id, "--out", resumedOut, "--allow-loopback-http", "yes"]);
      check("resume completes and verifies", resumed.ok === true && resumed.resumedFrom === 3 * 48 * 1024 && sha256(await fs.readFile(resumedOut)) === sha256(pdf),
        { calls: resumed.calls, resumedFrom: resumed.resumedFrom });
      receipt.resume = { resumedFrom: resumed.resumedFrom, calls: resumed.calls };
    }

    // Small file: one call; the whole-file read keeps its embedded resource.
    const smallRun = await cli(["--file", small.file_id, "--out", path.join(client, "totals.csv"), "--allow-loopback-http", "yes"]);
    check("small file in one call", smallRun.ok === true && smallRun.calls === 1 && (await fs.readFile(path.join(client, "totals.csv"))).equals(csv));
    const whole = await caller("read_thread_file", { thread_id: "e2e-thread", file_id: small.file_id });
    check("whole-file read unchanged", Buffer.from(whole.value?.content_base64 || "", "base64").equals(csv) && whole.value.eof === true);

    // A revoked connection reads nothing more.
    const connections = await (await fetch(`${base}/mcp`, { headers: { accept: "text/html" } })).text();
    const grantId = /name="grant_id" value="([^"]+)"/.exec(connections)?.[1];
    const revoke = await fetch(`${base}/mcp-oauth/connections/revoke`, { method: "POST", redirect: "manual",
      headers: { "content-type": "application/x-www-form-urlencoded", origin: base }, body: new URLSearchParams({ grant_id: grantId }) });
    const afterRevoke = await cli(["--file", large.file_id, "--out", path.join(client, "revoked.pdf"), "--allow-loopback-http", "yes"]);
    check("revoked connection refused", revoke.status === 303 && afterRevoke.ok === false, { error: afterRevoke.error, reason: afterRevoke.reason });
    const left = (await fs.readdir(client)).filter((name) => name.startsWith("revoked"));
    check("nothing written for the revoked download", left.length === 0 || left.every((name) => name.endsWith(".part") || name.endsWith(".part.json")), { left });
    receipt.ok = true;
  } catch (error) {
    receipt.ok = false;
    receipt.failure = String(error.message || error).slice(0, 200);
  } finally {
    receipt.checks = checks;
    if (server) await new Promise((resolve) => server.close(resolve));
    await closeThreadMessageRegistryCache().catch(() => {});
    await fs.rm(home, { recursive: true, force: true, maxRetries: 5 });
    await fs.rm(client, { recursive: true, force: true, maxRetries: 5 });
  }
  process.stdout.write(`${JSON.stringify(receipt)}\n`);
  process.exit(receipt.ok ? 0 : 1);
}

await main();
