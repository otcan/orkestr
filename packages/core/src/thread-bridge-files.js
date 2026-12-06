// Connector files for the thread bridge: send_file_to_thread, list_thread_files
// and get_thread_file. All file handling (fetching, type/zip/AV/secret/PII
// checks, storage, links, audit) lives in the root `ocf` CLI of the
// orkestr-connector-files package; this module only authorizes the call with
// the bridge's own checks, runs the CLI with an argv array (never a shell) and
// maps its single JSON answer. It never logs or returns file content other
// than what `ocf read` returns on purpose.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { authorization, target } from "./thread-bridge.js";
import { listThreadMessageCandidates } from "./threads.js";
import { checkBridgeMessageBudget, sendBridgeMessage } from "./thread-bridge-messaging.js";

export const DEFAULT_CONNECTOR_FILES_CLI = "/usr/local/libexec/orkestr-connector-files/ocf";
const DEFAULT_PYTHON = "/usr/bin/python3";
const INGEST_TIMEOUT_MS = 135_000;
const DEFAULT_TIMEOUT_MS = 105_000;
const MAX_STDOUT_BYTES = 1024 * 1024;
const FILE_ID = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/;
const MIME_TYPE = /^[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]{0,126}\/[A-Za-z0-9][A-Za-z0-9!#$&^_.+-]{0,126}$/;

export const FILE_UPLOAD_FALLBACK = "No downloadable file was attached. Ask Can to upload the file through this chat's Orkestr V2 web UI instead.";

function fail(code, statusCode = 400, extra = {}) {
  throw Object.assign(new Error(code), { statusCode, ...extra });
}

export function connectorFilesCliPath(env = process.env) {
  return String(env.ORKESTR_CONNECTOR_FILES_CLI || "").trim() || DEFAULT_CONNECTOR_FILES_CLI;
}

// The tools exist only on hosts where the CLI is installed.
export function connectorFilesAvailable(env = process.env) {
  try { return existsSync(connectorFilesCliPath(env)); } catch { return false; }
}

// execFile-shaped wrapper around spawn: execFile cannot start a child in its own
// process group (it drops `detached`), and the group is what a timeout must kill.
function execDetached(file, args, options, callback) {
  const child = spawn(file, args, { env: options.env, shell: false, detached: true, windowsHide: true, stdio: ["pipe", "pipe", "ignore"] });
  const chunks = [];
  let size = 0;
  let failure = null;
  let done = false;
  const finish = (error) => {
    if (done) return;
    done = true;
    clearTimeout(timer);
    callback(error, Buffer.concat(chunks).toString("utf8"));
  };
  const killTree = () => { try { process.kill(-child.pid, options.killSignal); } catch { /* gone */ } };
  const timer = setTimeout(() => { failure = Object.assign(new Error("timeout"), { killed: true, signal: options.killSignal }); killTree(); }, options.timeout);
  child.stdout.on("data", (chunk) => {
    size += chunk.length;
    if (size > options.maxBuffer) {
      failure = Object.assign(new Error("maxBuffer exceeded"), { code: "ERR_CHILD_PROCESS_STDIO_MAXBUFFER" });
      killTree();
      return;
    }
    chunks.push(chunk);
  });
  child.on("error", (error) => finish(error));
  child.on("close", (code, signal) => finish(failure || (code === 0 ? null : Object.assign(new Error(`exit ${code}`), { code, signal }))));
  return child;
}

// Runs `python3 -I -S -B <cli> <args>` and returns the parsed JSON object.
// Exit 0 resolves; exit 2 (policy refusal) and every other failure throw an
// Error whose message is the CLI's error code and whose `detail` is its text.
// `options.input` is written to the child's stdin (secrets such as signed URLs
// never go on argv). The child leads its own process group; on any failure or
// timeout the whole group is killed so scanners it started do not outlive the
// call. `options.timeoutMs` and `options.execFileImpl` are for tests.
export function runConnectorFiles(args, env = process.env, options = {}) {
  const cli = connectorFilesCliPath(env);
  const python = String(env.ORKESTR_CONNECTOR_FILES_PYTHON || "").trim() || DEFAULT_PYTHON;
  const timeout = options.timeoutMs || DEFAULT_TIMEOUT_MS;
  const run = options.execFileImpl || execDetached;
  return new Promise((resolve, reject) => {
    if (!connectorFilesAvailable(env)) return reject(Object.assign(new Error("connector_files_unavailable"), { statusCode: 503 }));
    let child = null;
    const killGroup = () => {
      if (!child?.pid) return;
      try { process.kill(-child.pid, "SIGKILL"); } catch { /* group already gone */ }
    };
    child = run(python, ["-I", "-S", "-B", cli, ...args], {
      timeout,
      killSignal: "SIGKILL",
      maxBuffer: MAX_STDOUT_BYTES,
      encoding: "utf8",
      shell: false,
      detached: true,
      windowsHide: true,
      env: { PATH: "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin", LANG: "C.UTF-8", PYTHONDONTWRITEBYTECODE: "1" },
    }, (error, stdout) => {
      if (error) killGroup();
      if (error?.code === "ERR_CHILD_PROCESS_STDIO_MAXBUFFER") return reject(Object.assign(new Error("connector_files_output_too_large"), { statusCode: 502 }));
      if (error && (error.killed || error.signal) && !stdout) return reject(Object.assign(new Error("connector_files_timeout"), { statusCode: 504 }));
      let payload = null;
      try {
        const parsed = JSON.parse(String(stdout || ""));
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) payload = parsed;
      } catch { /* handled below */ }
      if (!payload) return reject(Object.assign(new Error("connector_files_bad_output"), { statusCode: 502 }));
      const exitCode = error ? Number(error.code) : 0;
      if (!error && payload.ok !== false) return resolve(payload);
      const code = typeof payload.error === "string" && /^[a-z0-9_.:-]{1,80}$/i.test(payload.error) ? payload.error : "connector_files_failed";
      const detail = typeof payload.detail === "string" ? payload.detail.slice(0, 500) : "";
      reject(Object.assign(new Error(code), { statusCode: exitCode === 2 ? 422 : 502, detail, cliExit: Number.isFinite(exitCode) ? exitCode : 1 }));
    });
    if (child?.stdin) {
      child.stdin.on("error", () => {});
      child.stdin.end(typeof options.input === "string" ? options.input : "");
    }
  });
}

// Audit actor for the CLI; grantId was validated by authorization().
function actorArgs(principal) {
  return ["--actor", `assistant:${principal.grantId}`];
}

// At most one file call per (agent, thread) at a time: each one can start
// scanners worth about 1 GB of memory.
const inFlight = new Set();
async function exclusive(principal, threadId, work) {
  const key = `${principal.agentId}\n${threadId}`;
  if (inFlight.has(key)) fail("connector_files_busy", 429, { detail: "Another file call for this thread is still running. Wait for it to finish, then retry." });
  inFlight.add(key);
  try { return await work(); } finally { inFlight.delete(key); }
}

function pick(object, keys) {
  const out = {};
  for (const key of keys) if (object && Object.prototype.hasOwnProperty.call(object, key)) out[key] = object[key];
  return out;
}
const LIST_KEYS = ["id", "name", "mime", "size", "sha256", "published_at", "expires_at", "note", "pii", "inline"];
const READ_KEYS = ["name", "mime", "text", "offset", "next_offset", "total_chars"];
const LINK_KEYS = ["url", "expires_at"];

// Optional per-thread grant field `files`: "all" | [thread ids] | absent = allowed.
function filesAllowed(grant, threadId) {
  if (grant.files === undefined) return true;
  return grant.files === "all" || (Array.isArray(grant.files) && grant.files.includes(threadId));
}

async function checkedThread(principal, threadId, scope, env) {
  const grant = await authorization(principal, env);
  const thread = await target(threadId, grant, scope, env);
  if (!filesAllowed(grant, thread.id)) fail("bridge_files_not_granted", 403);
  return thread;
}

function humanSize(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n < 0) return "unknown size";
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / 1024 / 1024).toFixed(1)} MiB`;
}

function safeName(value) {
  const base = String(value || "").split(/[\\/]/).pop().replace(/[\u0000-\u001f\u007f]/g, "").replace(/^[-.\s]+/, "").trim();
  return base.slice(0, 120);
}

export async function sendFileToThread(input, principal, env = process.env, options = {}) {
  const file = input.file;
  const url = typeof file?.download_url === "string" ? file.download_url.trim() : "";
  if (!url) fail("file_upload_required", 422, { detail: FILE_UPLOAD_FALLBACK });
  if (!/^https:\/\/[^\s]+$/i.test(url) || url.length > 2048) fail("file_url_invalid", 422, { detail: "download_url must be an https URL." });
  const thread = await checkedThread(principal, input.thread_id, "message", env);
  // File sends have their own request_id namespace so a send_message that used
  // the same id is never mistaken for this file's message.
  const requestId = `f.${input.request_id}`;
  // A retry with the same request_id returns the original message without
  // fetching the file again (ingest is rate-limited per conversation).
  const clientMessageId = `bridge-message:${principal.agentId}:${requestId}`;
  const existing = await listThreadMessageCandidates(thread.id, { tailLimit: 200 }, env);
  const duplicate = existing.find((message) => message.clientMessageId === clientMessageId);
  if (duplicate) return { threadId: thread.id, messageId: duplicate.id, state: duplicate.state, duplicate: true };
  // Refuse before the expensive ingest when the send budget is used up.
  checkBridgeMessageBudget(principal.agentId, env, options.now);
  const name = safeName(file.file_name) || "file";
  const mime = typeof file.mime_type === "string" && MIME_TYPE.test(file.mime_type.trim()) ? file.mime_type.trim() : "";
  return exclusive(principal, thread.id, async () => {
    const stored = await runConnectorFiles(
      ["ingest", "--thread", thread.id, ...actorArgs(principal), "--url-stdin", "--name", name, ...(mime ? ["--mime", mime] : [])],
      env, { timeoutMs: INGEST_TIMEOUT_MS, ...options, input: `${url}\n` });
    // Delivery: a bridge input cannot carry an attachment from the vault (see
    // the PR notes), so the message names the chat-readable inbox copy. The vault
    // path is never sent; without a safe chat_path nothing is sent.
    const chatPath = typeof stored.chat_path === "string" ? stored.chat_path : "";
    if (!chatPath.startsWith("/") || chatPath.startsWith("/srv/orkestr-vault/") || /[\u0000-\u001f\u007f]/.test(chatPath)) {
      fail("connector_files_internal_error", 502, { detail: "The file store returned no usable chat-readable path." });
    }
    const sha = String(stored.sha256 || "").slice(0, 12);
    const lines = [`Connected assistant sent file ${safeName(stored.name) || name} (${humanSize(stored.size)}, sha256 ${sha})`];
    if (input.note) lines.push(String(input.note).trim());
    lines.push(`File: ${chatPath}`);
    const sent = await sendBridgeMessage(thread.id, { text: lines.join("\n"), requestId }, principal, env, options.sendOptions || {});
    return { ...sent, file: { id: stored.id, name: stored.name, mime: stored.mime, size: stored.size, sha256: stored.sha256, zip_members: stored.zip_members ?? null, av: stored.av } };
  });
}

export async function listThreadFiles(input, principal, env = process.env, options = {}) {
  const thread = await checkedThread(principal, input.thread_id, "observe", env);
  const listed = await exclusive(principal, thread.id, () => runConnectorFiles(["list", "--thread", thread.id, ...actorArgs(principal)], env, options));
  return { threadId: thread.id, files: (Array.isArray(listed.files) ? listed.files : []).map((entry) => pick(entry, LIST_KEYS)) };
}

export async function getThreadFile(input, principal, env = process.env, options = {}) {
  const thread = await checkedThread(principal, input.thread_id, "observe", env);
  const id = String(input.file_id || "");
  if (!FILE_ID.test(id)) fail("file_not_found", 404);
  return exclusive(principal, thread.id, async () => {
    let mode = input.as_link === true ? "link" : "";
    if (!mode) {
      const listed = await runConnectorFiles(["list", "--thread", thread.id, ...actorArgs(principal)], env, options);
      const entry = (Array.isArray(listed.files) ? listed.files : []).find((item) => item?.id === id);
      if (!entry) fail("file_not_found", 404);
      mode = entry.inline === true ? "read" : "link";
    }
    const args = [mode, "--thread", thread.id, ...actorArgs(principal), "--id", id];
    if (mode === "read" && Number.isInteger(input.offset) && input.offset > 0) args.push("--offset", String(input.offset));
    if (input.confirm_pii === true) args.push("--confirm-pii");
    const answer = await runConnectorFiles(args, env, options);
    return { threadId: thread.id, delivery: mode, ...pick(answer, mode === "read" ? READ_KEYS : LINK_KEYS) };
  });
}
