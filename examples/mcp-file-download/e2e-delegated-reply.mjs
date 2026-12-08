#!/usr/bin/env node
// A file the agent of a DELEGATED thread attaches to its reply, end to end:
// the delegated adapter (v2/compat/v1_runtime: HTTP server, ledger, worker,
// reply_files export and its thread-scoped download route) with a SYNTHETIC
// Core (the adapter's own test peer plus agent-attachment manifests and a
// delivery copy; no provider run), and the real Orkestr V1 server (OAuth
// consent with file access, the delegated input forwarder, the reply importer
// that keeps the file before acknowledging, /mcp). Synthetic data only, all on
// 127.0.0.1, temporary directories removed.
//
//   node examples/mcp-file-download/e2e-delegated-reply.mjs [--size-bytes 2097152]
//
// Checks: the report is kept before the acknowledgement and downloaded over
// /mcp byte for byte from the kept copy after it (the adapter no longer serves
// it); a re-import fetches nothing; another binding's route and a revoked
// binding serve nothing; a marker Core does not confirm, a plain-text reply, a
// delivery copy that no longer matches its digest, and a file over 10 MiB are
// handled without keeping anything unverified. One JSON receipt (no token);
// exit 0 only when every check passed.
import { execFile, spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");
const DOWNLOADER = path.join(here, "download-thread-file.mjs");
const REDIRECT = "https://chatgpt.com/connector_platform_oauth_redirect";
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function option(name, fallback) {
  const index = process.argv.indexOf(`--${name}`);
  return index > 0 ? process.argv[index + 1] : fallback;
}

function startAdapter(size) {
  return new Promise((resolve, reject) => {
    const child = spawn("python3", ["-B", path.join(here, "delegated_reply_adapter.py"), String(size)],
      { cwd: root, env: { PATH: process.env.PATH, PYTHONDONTWRITEBYTECODE: "1" }, stdio: ["pipe", "pipe", "pipe"] });
    const lines = [];
    const waiters = [];
    let buffer = "";
    let err = "";
    child.stdout.on("data", (chunk) => {
      buffer += chunk;
      let index;
      while ((index = buffer.indexOf("\n")) >= 0) {
        const line = JSON.parse(buffer.slice(0, index));
        buffer = buffer.slice(index + 1);
        if (waiters.length) waiters.shift()(line); else lines.push(line);
      }
    });
    child.stderr.on("data", (chunk) => { err += chunk; });
    child.on("exit", (code) => reject(new Error(`adapter exited ${code}: ${err.slice(-400)}`)));
    const next = () => new Promise((done) => { if (lines.length) done(lines.shift()); else waiters.push(done); });
    const command = async (cmd) => { child.stdin.write(`${JSON.stringify({ cmd })}\n`); return next(); };
    next().then((info) => resolve({ child, command, ...info }));
  });
}

async function main() {
  const size = Number(option("size-bytes", String(2 * 1024 * 1024)));
  if (!Number.isSafeInteger(size) || size < 1024 || size > 10 * 1024 * 1024) throw new Error("--size-bytes must be 1024..10485760");
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-e2e-reply-home-"));
  const client = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-e2e-reply-client-"));
  const checks = [];
  const check = (name, ok, detail = {}) => { checks.push({ name, ok: Boolean(ok), ...detail }); if (!ok) throw new Error(`check failed: ${name} ${JSON.stringify(detail)}`); };
  const receipt = { commit: (await run("git", ["-C", root, "rev-parse", "HEAD"]).catch(() => ({ stdout: "unknown" }))).stdout.trim(), node: process.version,
    sizeBytes: size, core: "synthetic (adapter test peer + manifests + delivery copy)" };
  let adapter = null;
  let server = null;
  let closeCache = async () => {};
  try {
    adapter = await startAdapter(size);
    const base = `http://127.0.0.1:${adapter.port}`;
    Object.assign(process.env, {
      ORKESTR_HOME: home, ORKESTR_ADMIN_USER_ID: "admin", ORKESTR_AUTH_REQUIRED: "0", ORKESTR_HOST_BOUNDARIES: "0",
      ORKESTR_AUTO_RUN_THREAD_INPUT: "0", ORKESTR_RECOVER_RUNNING_ON_START: "0", ORKESTR_WHATSAPP_AUTOSTART: "0", WHATSAPP_LOCAL_AUTOSTART: "0",
      ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite",
      ORKESTR_REMOTE_THREAD_BACKENDS_JSON: JSON.stringify({ pilot: { baseUrl: base, token: adapter.token, attachmentUpload: true } }),
    });
    const { startServer } = await import(path.join(root, "apps/server/src/server.js"));
    const { createThread, enqueueThreadInput, getThread, listThreadMessages } = await import(path.join(root, "packages/core/src/threads.js"));
    const { createUser } = await import(path.join(root, "packages/core/src/users.js"));
    const { routeHeldLocalInputs } = await import(path.join(root, "packages/core/src/remote-runtime-held-inputs.js"));
    const { forwardLocalInputToRemote } = await import(path.join(root, "packages/connectors/src/whatsapp-remote-local-input.js"));
    const { syncRemoteWhatsAppThreadMessages } = await import(path.join(root, "packages/connectors/src/whatsapp-remote-runtime.js"));
    ({ closeThreadMessageRegistryCache: closeCache } = await import(path.join(root, "packages/storage/src/thread-message-registry.js")));
    const { httpToolCaller } = await import(DOWNLOADER);
    server = await startServer({ port: 0, host: "127.0.0.1" });
    const v1 = `http://127.0.0.1:${server.address().port}`;
    process.env.ORKESTR_MCP_PUBLIC_URL = v1;
    await createUser({ id: "admin" }, process.env).catch(() => null);
    await createThread({ id: "delegated", ownerUserId: "admin", name: "E2E delegated reply", binding: {
      connector: "whatsapp", chatId: "group-1", responderAccountId: "account", remoteBackend: "pilot", remoteThreadId: adapter.remote,
      remoteRuntimeEnabled: true, mirrorToWhatsApp: false,
    } }, process.env);

    // Connect like an assistant, with file access.
    const registration = await (await fetch(`${v1}/mcp-oauth/register`, { method: "POST", headers: { "content-type": "application/json" },
      body: JSON.stringify({ client_name: "E2E reply", redirect_uris: [REDIRECT], token_endpoint_auth_method: "none" }) })).json();
    const verifier = crypto.randomBytes(32).toString("base64url");
    const query = new URLSearchParams({ response_type: "code", client_id: registration.client_id, redirect_uri: REDIRECT,
      code_challenge: crypto.createHash("sha256").update(verifier).digest("base64url"), code_challenge_method: "S256", state: "e2e",
      resource: `${v1}/mcp`, scope: "threads:read threads:comment threads:message" });
    const page = await (await fetch(`${v1}/mcp-oauth/authorize?${query}`)).text();
    const consentId = /name="consent_id" value="([^"]+)"/.exec(page)?.[1];
    const decision = await fetch(`${v1}/mcp-oauth/authorize`, { method: "POST", redirect: "manual",
      headers: { "content-type": "application/x-www-form-urlencoded", origin: "null", "sec-fetch-site": "same-origin" },
      body: new URLSearchParams({ consent_id: consentId, decision: "approve", files: "1" }) });
    const code = new URL(decision.headers.get("location") || "https://invalid.example/").searchParams.get("code");
    const token = (await (await fetch(`${v1}/mcp-oauth/token`, { method: "POST", headers: { "content-type": "application/x-www-form-urlencoded" },
      body: new URLSearchParams({ grant_type: "authorization_code", code, redirect_uri: REDIRECT, client_id: registration.client_id, code_verifier: verifier, resource: `${v1}/mcp` }) })).json()).access_token;
    check("connected with file access", Boolean(consentId && code && token));
    const mcp = httpToolCaller({ url: `${v1}/mcp`, token, allowLoopbackHttp: true });

    // V1's fetches to the adapter, counted by kind.
    const downloads = [];
    const fetchImpl = (url, options) => {
      const match = /\/attachments\/([^/]+)\/download$/.exec(new URL(String(url)).pathname);
      if (match) downloads.push(decodeURIComponent(match[1]));
      return fetch(url, options);
    };
    const adapterGet = (pathName) => fetch(`${base}${pathName}`, { headers: { authorization: `Bearer ${adapter.token}`, accept: "application/octet-stream" } });

    // One turn: a V1 input, forwarded; the adapter's worker answers; V1 imports.
    // For a V1-local input the adapter exports the requester's reply and a
    // group copy (local_reply_mirror.py); both carry the reply's files, so a
    // turn yields every assistant message it added.
    const replies = async () => (await listThreadMessages("delegated", process.env)).filter((message) => message.role === "assistant");
    let handledBefore = 0;
    const turn = async (text, beforeImport = async () => {}) => {
      const known = new Set((await replies()).map((message) => message.id));
      const input = await enqueueThreadInput("delegated", { source: "ui", text, ownerUserId: "admin" }, process.env);
      for (let i = 0; i < 100; i += 1) {
        const message = (await listThreadMessages("delegated", process.env)).find((entry) => entry.id === input.id);
        if (message?.remoteMessageId) break;
        if (message?.state === "failed") throw new Error(`input refused: ${message.error}`);
        await routeHeldLocalInputs(await getThread("delegated", process.env), process.env, { forward: forwardLocalInputToRemote });
        await sleep(100);
      }
      let exports = 0;
      for (let i = 0, stable = 0; i < 150 && stable < 5; i += 1) {
        const state = await adapter.command("exports");
        stable = state.handled > handledBefore && state.count === exports ? stable + 1 : 0;
        exports = state.count;
        await sleep(100);
      }
      handledBefore += 1;
      await beforeImport();
      // Import until this turn's replies have arrived and no more come.
      for (let i = 0, stable = 0, last = -1; i < 80 && stable < 4; i += 1) {
        await syncRemoteWhatsAppThreadMessages(process.env, fetchImpl);
        const count = (await replies()).filter((message) => !known.has(message.id)).length;
        stable = count > 0 && count === last ? stable + 1 : 0;
        last = count;
        await sleep(100);
      }
      // Wait until every imported reply file is settled (kept or recorded as not kept):
      // V1's own background import may still be handling one of them.
      let added = [];
      for (let i = 0; i < 100; i += 1) {
        added = (await replies()).filter((message) => !known.has(message.id));
        const open = added.some((message) => (message.attachments || []).some((entry) => entry.downloadable === false &&
          !message.bridgeReplyFiles?.[entry.id] && !message.bridgeReplyFilesNotKept?.[entry.id]));
        if (!open) break;
        await sleep(100);
      }
      return added;
    };
    // Downloads as the adapter counted them (V1's own background import included).
    const fetched = async (reference) => ((await adapter.command("exports")).served || {})[reference] || 0;

    // 1. The report: kept before the acknowledgement, read over /mcp after it.
    const report = adapter.files.file;
    const first = await turn("Please send me the report.");
    const carrying = first.filter((message) => (message.attachments || []).some((entry) => entry.remoteAttachmentId === report.reference));
    const direct = first.find((message) => message.text === "Here is the report.");
    check("reply imported with the report as a remote attachment", direct && carrying.length >= 1 && carrying.every((message) => {
      const entry = message.attachments.find((item) => item.remoteAttachmentId === report.reference);
      return entry.sha256 === report.sha256 && entry.size === report.size;
    }), { messages: first.length, carrying: carrying.length });
    const keptCopies = carrying.map((message) => message.bridgeReplyFiles?.[message.attachments.find((item) => item.remoteAttachmentId === report.reference).id]);
    check("kept before the acknowledgement, once per message, one shared copy", keptCopies.every((copy) => copy?.sha256 === report.sha256) &&
      new Set(keptCopies.map((copy) => copy.path)).size === 1 && await fetched(report.reference) === carrying.length,
      { downloads: await fetched(report.reference), messages: carrying.length });
    const attached = direct.attachments[0];
    // V1 acknowledged the requester's reply; the group copy waits for the
    // WhatsApp relay, which this harness does not run: its acknowledgement is
    // sent through the adapter's own mirror-acks route (SIMULATED relay).
    const relay = await adapter.command("relay_ack");
    const afterAck = await adapterGet(`/threads/${adapter.remote}/attachments/${report.reference}/download`);
    check("adapter no longer serves it once every export carrying it is acknowledged", afterAck.status === 404, { status: afterAck.status, relayAcks: relay.acks });
    const started = Date.now();
    const out = path.join(client, "report.pdf");
    const cli = await run(process.execPath, [DOWNLOADER, "--url", `${v1}/mcp`, "--thread", "delegated", "--file", attached.id, "--out", out, "--allow-loopback-http", "yes"],
      { env: { PATH: process.env.PATH, ORKESTR_MCP_TOKEN: token } }).catch((error) => error);
    if (String(cli.stdout || "").includes(token)) throw new Error("token printed");
    const got = JSON.parse(String(cli.stdout || "").trim() || "{}");
    const bytes = await fs.readFile(out).catch(() => Buffer.alloc(0));
    check("downloaded over /mcp byte for byte from the kept copy", got.ok === true && got.sha256 === report.sha256 &&
      crypto.createHash("sha256").update(bytes).digest("hex") === report.sha256 && bytes.length === report.size, { calls: got.calls, ms: Date.now() - started });
    receipt.report = { size: report.size, sha256: report.sha256, assistantMessages: first.length, adapterDownloads: await fetched(report.reference), mcpCalls: got.calls, mcpMs: Date.now() - started };
    const before = await fetched(report.reference);
    await syncRemoteWhatsAppThreadMessages(process.env, fetchImpl);
    check("a re-import fetches nothing again", await fetched(report.reference) === before);
    const crossed = await adapterGet(`/threads/${adapter.otherRemote}/attachments/${report.reference}/download`);
    check("another binding's route serves nothing", crossed.status === 404, { status: crossed.status });
    const baseline = await fetched(report.reference); // (the two probes above count as requests)

    // 2. A marker Core does not confirm: no attachment, the text says so.
    const second = await turn("Attach it again.");
    check("unconfirmed marker: text only, nothing fetched", second.length >= 1 && second.every((message) => (message.attachments || []).length === 0) &&
      second.some((message) => /Not sent on WhatsApp: report\.pdf/.test(message.text || "")) && second.every((message) => !/orkestr-attachment/.test(message.text || "")) && await fetched(report.reference) === baseline,
      { messages: second.map((message) => [(message.text || "").slice(0, 90), (message.attachments || []).length]), fetched: await fetched(report.reference), baseline });

    // 3. Plain text: unchanged.
    const third = await turn("Anything else?");
    check("text-only reply unchanged", third.some((message) => message.text === "Just text, no file.") && third.every((message) => (message.attachments || []).length === 0) && await fetched(report.reference) === baseline);

    // 4. The delivery copy changes after the export: the adapter refuses it; nothing kept.
    const notes = adapter.files.corrupt;
    const fourth = await turn("Send the notes.", async () => { await adapter.command("corrupt"); });
    const notesMessages = fourth.filter((message) => (message.attachments || []).some((entry) => entry.remoteAttachmentId === notes.reference));
    check("changed delivery copy: not kept, reason recorded", notesMessages.length >= 1 && notesMessages.every((message) => {
      const entry = message.attachments.find((item) => item.remoteAttachmentId === notes.reference);
      return !message.bridgeReplyFiles?.[entry.id] && message.bridgeReplyFilesNotKept?.[entry.id] === "http_status";
    }) && await fetched(notes.reference) === notesMessages.length, { notKept: notesMessages.map((message) => message.bridgeReplyFilesNotKept) });

    // 5. A file over the bridge's 10 MiB: not fetched, reason recorded.
    const huge = adapter.files.oversize;
    const fifth = await turn("Send the dump.");
    const hugeMessages = fifth.filter((message) => (message.attachments || []).some((entry) => entry.remoteAttachmentId === huge.reference));
    check("over 10 MiB: not fetched, reason recorded", hugeMessages.length >= 1 && hugeMessages.every((message) =>
      message.bridgeReplyFilesNotKept?.[message.attachments.find((item) => item.remoteAttachmentId === huge.reference).id] === "too_large") && await fetched(huge.reference) === 0);

    // Listed honestly over /mcp.
    const listed = (await mcp("list_thread_files", { thread_id: "delegated" })).value?.files || [];
    const byName = Object.fromEntries(listed.filter((file) => file.role === "assistant").map((file) => [file.name, [file.readable, file.ranged || false, file.not_kept_reason || null]]));
    check("list_thread_files shows kept and not-kept files", byName["report.pdf"]?.[0] === true && byName["notes.txt"]?.[2] === "http_status" &&
      byName["huge.bin"]?.[2] === "too_large", { byName });

    // A revoked binding serves nothing.
    await adapter.command("revoke");
    const revoked = await adapterGet(`/threads/${adapter.remote}/attachments/${notes.reference}/download`);
    check("revoked binding serves nothing", revoked.status === 410, { status: revoked.status });
    receipt.downloads = downloads.length;
    receipt.ok = true;
  } catch (error) {
    receipt.ok = false;
    receipt.failure = String(error.message || error).slice(0, 400);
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
