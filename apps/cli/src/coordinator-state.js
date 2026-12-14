import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { coordinatorOutput } from "./coordinator-process.js";

export const coordinatorUnit = "orkestr-codex-coordinator.service";
const sessionIdPattern = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const jobIdPattern = /^[0-9a-z][0-9a-z-]*$/i;

export function coordinatorConfig(ctx) {
  const { username, homedir } = (ctx.coordinatorUserInfo || os.userInfo)();
  if (username !== "orkestr") throw new Error("Coordinator commands require the effective host user orkestr");
  if (!ctx.env.ORKESTR_OVERLAY_DIR) throw new Error("Set ORKESTR_OVERLAY_DIR to a private overlay with coordinator.json");
  const file = path.resolve(ctx.env.ORKESTR_OVERLAY_DIR, "coordinator.json");
  let config;
  try {
    config = JSON.parse(fs.readFileSync(file, "utf8"));
  } catch {
    throw new Error("Could not read the private overlay coordinator.json");
  }
  const { workerDir, stateDir, claudeJobId, claudeSessionId } = config || {};
  const {
    attachmentFile = "/var/lib/orkestr-coordinator/coordinator-attached.json",
    claudeConfigDir = path.join(homedir, ".claude"),
    codexHome = path.join(homedir, ".codex"),
  } = config || {};
  if (![workerDir, stateDir, attachmentFile, claudeConfigDir, codexHome].every((value) =>
    typeof value === "string" && path.isAbsolute(value))
    || !jobIdPattern.test(claudeJobId || "") || !sessionIdPattern.test(claudeSessionId || "")) {
    throw new Error("Invalid coordinator.json paths or Claude identifiers");
  }
  return { conversationId: config.conversationId, username, workerDir, stateDir, claudeJobId, claudeSessionId, attachmentFile, claudeConfigDir, codexHome };
}

const latestReplySql = `(
  SELECT group_concat(text, char(10)) FROM (
    SELECT text FROM outbox WHERE inbox_key = (
      SELECT i.key FROM inbox i JOIN outbox o ON o.inbox_key = i.key
      WHERE i.done = 1 AND o.receipt IS NOT NULL ORDER BY i.offset DESC, i.ordinal DESC LIMIT 1
    ) AND receipt IS NOT NULL ORDER BY part
  )
) AS lastReply`;

export function readCoordinatorWorker(config, ctx, { includeReply = false } = {}) {
  // coordinator.py status opens the database read-write and runs migrations.
  // Read its status fields and the outbox in a single SQLite snapshot.
  const sql = `SELECT
    (SELECT value FROM meta WHERE name = 'session') AS session,
    COALESCE((SELECT value FROM meta WHERE name = 'active'), '') = '1' AS active,
    COALESCE((SELECT value FROM meta WHERE name = 'draining'), '') <> '' AS draining,
    (SELECT count(*) FROM inbox WHERE done = 0) AS pending,
    (SELECT count(*) FROM outbox WHERE receipt IS NULL) AS unsent${includeReply ? `, ${latestReplySql}` : ""}`;
  const database = pathToFileURL(path.join(config.stateDir, "coordinator.sqlite3"));
  const output = coordinatorOutput(ctx, "sqlite3", ["-batch", "-bail", "-init", "/dev/null", "-readonly", "-json", `${database.href}?mode=ro`, sql]);
  const [worker] = JSON.parse(output);
  if (!worker || (worker.session !== null && !sessionIdPattern.test(worker.session))) {
    throw new Error("Invalid saved Codex coordinator session");
  }
  return { ...worker, active: Boolean(worker.active), draining: Boolean(worker.draining) };
}

export function readCoordinatorAttachment(config, worker, now = Date.now()) {
  let record;
  try {
    record = JSON.parse(fs.readFileSync(config.attachmentFile, "utf8"));
  } catch (error) {
    if (error.code === "ENOENT") return null;
    throw new Error("Could not read coordinator attachment record");
  }
  if (!sessionIdPattern.test(record?.session || "") || !Number.isFinite(record.live_until)) {
    throw new Error("Invalid coordinator attachment record");
  }
  const provider = record.session === config.claudeSessionId ? "claude"
    : record.session === worker.session ? "codex" : "unknown";
  return { provider, session: record.session, live: record.live_until >= now / 1000, liveUntil: record.live_until };
}

export function coordinatorServiceState(ctx) {
  const output = coordinatorOutput(ctx, "systemctl", ["show", "-p", "LoadState", "-p", "ActiveState", coordinatorUnit]);
  const values = Object.fromEntries(output.split("\n").map((line) => line.split("=")));
  if (values.LoadState !== "loaded" || !values.ActiveState) throw new Error("Could not verify the Codex coordinator service state");
  return values.ActiveState;
}

export function legacyWatcherRunning(ctx) {
  const proc = ctx.coordinatorProcDir || "/proc";
  for (const pid of fs.readdirSync(proc).filter((entry) => /^\d+$/.test(entry))) {
    let argv;
    try {
      argv = fs.readFileSync(path.join(proc, pid, "cmdline"), "utf8").split("\0");
    } catch (error) {
      if (["ENOENT", "ESRCH", "EACCES", "EPERM"].includes(error.code)) continue;
      throw error;
    }
    if (path.basename(argv[0]).includes("python")
      && argv.slice(1).some((arg) => path.basename(arg) === "orkrust_watch.py")) return true;
  }
  return false;
}

export function claudeEnvironment(config, ctx) {
  return { ...ctx.env, CLAUDE_CONFIG_DIR: config.claudeConfigDir, DISABLE_AUTOUPDATER: "1" };
}

export function verifyLegacyCursors(config) {
  const directory = path.join(config.claudeConfigDir, "jobs", config.claudeJobId, "tmp");
  for (const cursor of ["orkrust-last-seq", "orkrust-last-post-ms"]) {
    let value;
    try {
      value = fs.readFileSync(path.join(directory, cursor), "utf8").trim();
    } catch {
      throw new Error(`Could not read Claude coordinator cursor ${cursor}`);
    }
    if (!/^\d+$/.test(value)) throw new Error(`Invalid Claude coordinator cursor ${cursor}`);
  }
}

export function coordinatorTranscript(config, provider, session) {
  if (!session) throw new Error("Codex coordinator session is unseeded");
  const root = provider === "claude" ? config.claudeConfigDir : config.codexHome;
  const pattern = provider === "claude"
    ? `projects/*/${session}.jsonl`
    : `sessions/*/*/*/rollout-*-${session}.jsonl`;
  const files = fs.globSync(pattern, { cwd: root });
  if (files.length !== 1) throw new Error(`Expected one ${provider} coordinator transcript`);
  return path.join(root, files[0]);
}
