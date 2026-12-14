import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { EventEmitter } from "node:events";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import test from "node:test";
import { runCli } from "../apps/cli/src/commands.js";

const claudeSession = "11111111-1111-4111-8111-111111111111";
const codexSession = "22222222-2222-4222-8222-222222222222";
const claudeJob = "example-job";
const unit = "orkestr-codex-coordinator.service";
const now = 1_800_000_000_000;

function capture() {
  let text = "";
  return { write(value) { text += String(value); }, text: () => text };
}

async function fixture(t, { incumbent = "codex", live = true, service = "active" } = {}) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-coordinator-cli-"));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const stateDir = path.join(root, "worker state");
  const workerDir = path.join(root, "worker");
  const claudeConfigDir = path.join(root, "claude");
  const codexHome = path.join(root, "codex");
  const proc = path.join(root, "proc");
  const attachmentFile = path.join(root, "attached.json");
  const cursorDir = path.join(claudeConfigDir, "jobs", claudeJob, "tmp");
  await Promise.all([stateDir, workerDir, proc, cursorDir].map((dir) => fs.mkdir(dir, { recursive: true })));
  await Promise.all([
    fs.writeFile(path.join(root, "coordinator.json"), JSON.stringify({
      workerDir, stateDir, claudeConfigDir, codexHome, attachmentFile, claudeJobId: claudeJob, claudeSessionId: claudeSession,
    })),
    fs.writeFile(attachmentFile, JSON.stringify({
      session: incumbent === "claude" ? claudeSession : codexSession, live_until: now / 1000 + (live ? 60 : -60),
    })),
    fs.writeFile(path.join(cursorDir, "orkrust-last-seq"), "123\n"),
    fs.writeFile(path.join(cursorDir, "orkrust-last-post-ms"), "456\n"),
  ]);
  const db = new DatabaseSync(path.join(stateDir, "coordinator.sqlite3"));
  t.after(() => db.close());
  db.exec(`
    CREATE TABLE meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE inbox (ordinal INTEGER PRIMARY KEY, key TEXT UNIQUE, offset INTEGER, done INTEGER NOT NULL);
    CREATE TABLE outbox (inbox_key TEXT, part INTEGER, text TEXT, receipt TEXT);
    INSERT INTO meta VALUES ('session', '${codexSession}'), ('active', '${incumbent === "codex" ? 1 : 0}');
  `);
  const calls = [];
  const signals = new EventEmitter();
  const behavior = { service, claudeStatus: "idle", run: null };
  const ctx = {
    env: { ORKESTR_OVERLAY_DIR: root },
    coordinatorUserInfo: () => ({ username: "orkestr", homedir: root }),
    coordinatorNow: () => now,
    coordinatorProcDir: proc,
    coordinatorSignals: signals,
    fetchImpl: async () => assert.fail("Coordinator commands must not call the Orkestr API"),
    spawnSyncImpl(command, args, options) {
      if (["flock", "sqlite3"].includes(command)) {
        if (command === "sqlite3") {
          assert.ok(args.includes("-readonly"));
          assert.match(args.find((arg) => arg.startsWith("file:")), /^file:.*worker%20state\/coordinator\.sqlite3\?mode=ro$/);
        }
        return spawnSync(command, args, options);
      }
      calls.push([command, ...args]);
      if (command === "systemctl") {
        assert.deepEqual(args, ["show", "-p", "LoadState", "-p", "ActiveState", unit]);
        return { status: 0, stdout: `LoadState=loaded\nActiveState=${behavior.service}\n` };
      }
      if (command === "claude") {
        assert.deepEqual(args, ["agents", "--json"]);
        return { status: 0, stdout: JSON.stringify([{ id: claudeJob, sessionId: claudeSession, status: behavior.claudeStatus }]) };
      }
      assert.fail(`Unexpected command ${command}`);
    },
    spawnImpl(command, args, options) {
      calls.push([command, ...args]);
      const child = new EventEmitter();
      queueMicrotask(() => {
        if (behavior.run?.(command, args, options, child)) return;
        if (command === "sudo") behavior.service = args[2] === "stop" ? "inactive" : "active";
        child.emit("exit", 0, null);
      });
      return child;
    },
  };
  const auditFile = path.join(stateDir, "cli-audit.jsonl");
  return {
    db, calls, signals, behavior, workerDir, stateDir, proc, codexHome, claudeConfigDir,
    async run(args, context = {}) {
      const stdout = capture();
      const stderr = capture();
      const code = await runCli(args, { ...ctx, stdout, stderr, ...context });
      return { code, stdout: stdout.text(), stderr: stderr.text() };
    },
    async audit() {
      const records = (await fs.readFile(auditFile, "utf8")).trim().split("\n").map((line) => JSON.parse(line));
      for (const record of records) {
        assert.deepEqual(Object.keys(record).sort(), ["action", "outcome", "provider", "ts", "user"]);
        assert.equal(record.ts, new Date(now).toISOString());
        assert.equal(record.user, "orkestr");
      }
      return records.map(({ action, outcome }) => [action, outcome]);
    },
    auditFile,
  };
}

test("coordinator status reports selection, heartbeat, standby, queue and the last delivered reply", async (t) => {
  const f = await fixture(t, { incumbent: "claude", live: false });
  f.db.exec(`
    INSERT INTO inbox VALUES (1, 'last', 100, 1), (2, 'older', 50, 1), (3, 'pending', 200, 0);
    INSERT INTO outbox VALUES ('last', 2, 'second part', 'receipt-2'), ('last', 1, 'first part', 'receipt-1'),
      ('older', 1, 'older reply', 'old-receipt'), ('pending', 1, 'unfinished', NULL);
  `);
  const result = await f.run(["coordinator", "status", "--json"]);
  assert.equal(result.code, 0, result.stderr);
  const status = JSON.parse(result.stdout);
  assert.deepEqual(status.active, { provider: "claude", session: claudeSession, live: false, liveUntil: now / 1000 - 60 });
  assert.deepEqual(status.standby, { provider: "codex", state: "parked" });
  assert.equal(status.queueLength, 1);
  assert.equal(status.unsentParts, 1);
  assert.deepEqual(status.lastReply, { provider: "codex", text: "first part\nsecond part" });
  await assert.rejects(fs.stat(f.auditFile), { code: "ENOENT" });
});

test("coordinator commands use the effective host identity and never resolve a thread", async (t) => {
  const f = await fixture(t);
  const help = await f.run(["attach", "--help"]);
  assert.match(help.stdout, /orkestr attach --coordinator claude\|codex \[--read-only\]/);
  for (const args of [
    ["attach", "--coordinator", "codex", "--read-only"],
    ["coordinator", "status"],
    ["coordinator", "switch", "claude", "--yes"],
  ]) {
    const result = await f.run(args, { coordinatorUserInfo: () => ({ username: "other" }) });
    assert.equal(result.code, 1);
    assert.match(result.stderr, /effective host user orkestr/);
  }
  assert.deepEqual(f.calls, []);
  await assert.rejects(fs.stat(f.auditFile), { code: "ENOENT" });
});

test("coordinator attach opens the exact background Claude job", async (t) => {
  const f = await fixture(t);
  const result = await f.run(["attach", "--coordinator", "claude"]);
  assert.equal(result.code, 0, result.stderr);
  assert.deepEqual(f.calls, [["claude", "attach", claudeJob]]);
  assert.deepEqual(await f.audit(), [["attach", "succeeded"]]);
});

test("read-only attach streams the exact transcript and bypasses pending work and parking", async (t) => {
  const f = await fixture(t);
  f.db.exec("INSERT INTO inbox VALUES (1, 'pending', 0, 0)");
  const claudeProject = path.join(f.claudeConfigDir, "projects", "example");
  const codexDay = path.join(f.codexHome, "sessions", "2026", "01", "01");
  await fs.mkdir(claudeProject, { recursive: true });
  await fs.mkdir(codexDay, { recursive: true });
  await fs.writeFile(path.join(claudeProject, `${claudeSession}.jsonl`), "claude fixture transcript\n");
  await fs.writeFile(path.join(codexDay, `rollout-example-${codexSession}.jsonl`), "codex fixture transcript\n");
  for (const provider of ["codex", "claude"]) {
    const blocked = await f.run(["attach", "--coordinator", provider]);
    assert.equal(blocked.code, 1);
    assert.match(blocked.stderr, /1 queued/);
    const result = await f.run(["attach", "--read-only", "--coordinator", provider]);
    assert.equal(result.code, 0, result.stderr);
    assert.equal(result.stdout, `${provider} fixture transcript\n`);
  }
  assert.deepEqual(f.calls, []);
  assert.deepEqual(await f.audit(), [
    ["attach", "failed"], ["attach", "succeeded"], ["attach", "failed"], ["attach", "succeeded"],
  ]);
});

test("Codex attach parks once, holds the worker lock, and restarts after the exact session exits", async (t) => {
  const f = await fixture(t);
  f.behavior.run = (command, args, options) => {
    if (command !== "codex") return false;
    assert.equal(options.cwd, f.workerDir);
    assert.equal(options.env.CODEX_HOME, f.codexHome);
    assert.equal(options.env.ORKESTR_API_SESSION_ID, codexSession);
    assert.equal(f.behavior.service, "inactive");
    for (const lock of ["worker.lock", "operator.lock", "cli-operator.lock"]) {
      const result = spawnSync("flock", ["-xn", "-E", "75", path.join(f.stateDir, lock), "true"]);
      assert.equal(result.status, 75, lock);
    }
    return false;
  };
  const result = await f.run(["attach", "--coordinator", "codex"]);
  assert.equal(result.code, 0, result.stderr);
  assert.deepEqual(f.calls, [
    ["systemctl", "show", "-p", "LoadState", "-p", "ActiveState", unit],
    ["sudo", "-n", "systemctl", "stop", unit],
    ["codex", "resume", codexSession],
    ["sudo", "-n", "systemctl", "start", unit],
  ]);
  assert.deepEqual(await f.audit(), [["park", "stopped"], ["release", "restarted"], ["attach", "succeeded"]]);
});

test("Codex attach leaves a previously stopped worker stopped", async (t) => {
  const f = await fixture(t, { service: "inactive" });
  const result = await f.run(["attach", "--coordinator", "codex"]);
  assert.equal(result.code, 0, result.stderr);
  assert.deepEqual(f.calls.map(([command]) => command), ["systemctl", "codex"]);
  assert.deepEqual(await f.audit(), [["park", "already-stopped"], ["release", "left-stopped"], ["attach", "succeeded"]]);
});

test("Codex attach releases on signals and when a turn arrives during parking", async (t) => {
  const f = await fixture(t);
  f.behavior.run = (command, args, options, child) => {
    if (command !== "codex") return false;
    child.kill = (signal) => {
      assert.equal(signal, "SIGTERM");
      assert.equal(f.behavior.service, "inactive");
      queueMicrotask(() => child.emit("exit", null, signal));
    };
    f.signals.emit("SIGTERM");
    return true;
  };
  const interrupted = await f.run(["attach", "--coordinator", "codex"]);
  assert.equal(interrupted.code, 143);
  assert.equal(f.behavior.service, "active");
  assert.equal(f.signals.listenerCount("SIGTERM"), 0);
  f.behavior.run = (command, args) => {
    if (command === "sudo" && args[2] === "stop") f.db.exec("INSERT INTO inbox VALUES (1, 'just arrived', 0, 0)");
    assert.notEqual(command, "codex");
    return false;
  };
  const blocked = await f.run(["attach", "--coordinator", "codex"]);
  assert.equal(blocked.code, 1);
  assert.match(blocked.stderr, /1 queued/);
  assert.equal(f.behavior.service, "active");
  assert.deepEqual(await f.audit(), [
    ["park", "stopped"], ["release", "restarted"], ["attach", "interrupted"],
    ["park", "stopped"], ["release", "restarted"], ["attach", "failed"],
  ]);
});

test("Codex attach restores the worker when the interactive command cannot start", async (t) => {
  const f = await fixture(t);
  f.behavior.run = (command, args, options, child) => {
    if (command !== "codex") return false;
    child.emit("error", new Error("could not launch Codex"));
    return true;
  };
  const result = await f.run(["attach", "--coordinator", "codex"]);
  assert.equal(result.code, 1);
  assert.match(result.stderr, /could not launch Codex/);
  assert.equal(f.behavior.service, "active");
  assert.deepEqual(await f.audit(), [["park", "stopped"], ["release", "restarted"], ["attach", "failed"]]);
});

test("switch requires confirmation, dry-runs with checks, and wraps the drained cutover", async (t) => {
  const f = await fixture(t, { incumbent: "claude" });
  const unconfirmed = await f.run(["coordinator", "switch", "codex"]);
  assert.equal(unconfirmed.code, 1);
  assert.match(unconfirmed.stderr, /requires --yes/);
  f.behavior.claudeStatus = "busy";
  const busy = await f.run(["coordinator", "switch", "codex", "--yes"]);
  assert.equal(busy.code, 1);
  assert.match(busy.stderr, /idle Claude coordinator/);
  f.behavior.claudeStatus = "idle";
  const dryRun = await f.run(["coordinator", "switch", "codex", "--dry-run", "--yes"]);
  assert.equal(dryRun.code, 0, dryRun.stderr);
  assert.match(dryRun.stdout, /cutover-to-codex\.sh --claude-drained/);
  assert.match(dryRun.stdout, /Drain check passed for claude/);
  assert.deepEqual(f.calls, [["claude", "agents", "--json"], ["claude", "agents", "--json"]]);
  const result = await f.run(["coordinator", "switch", "codex", "--yes"]);
  assert.equal(result.code, 0, result.stderr);
  assert.deepEqual(f.calls.at(-1), [path.join(f.workerDir, "cutover-to-codex.sh"), "--claude-drained"]);
  assert.deepEqual(await f.audit(), [["switch", "failed"], ["switch", "failed"], ["switch", "dry-run"], ["switch", "succeeded"]]);
});

test("rollback checks for unsent replies and a stopped legacy watcher before launching", async (t) => {
  const f = await fixture(t);
  f.db.exec("INSERT INTO outbox VALUES ('reply', 1, 'still unsent', NULL)");
  const blocked = await f.run(["coordinator", "switch", "claude", "--yes"]);
  assert.equal(blocked.code, 1);
  assert.match(blocked.stderr, /1 unsent reply parts/);
  assert.deepEqual(f.calls, []);
  f.db.exec("UPDATE outbox SET receipt = 'delivered'");
  const watcher = path.join(f.proc, "1234");
  await fs.mkdir(watcher);
  await fs.writeFile(path.join(watcher, "cmdline"), "python3\0orkrust_watch.py\0");
  const watching = await f.run(["coordinator", "switch", "claude", "--yes"]);
  assert.equal(watching.code, 1);
  assert.match(watching.stderr, /Stop the Claude coordinator watcher/);
  assert.deepEqual(f.calls, []);
  await fs.rm(watcher, { recursive: true });
  const result = await f.run(["coordinator", "switch", "claude", "--yes"]);
  assert.equal(result.code, 0, result.stderr);
  assert.deepEqual(f.calls, [[path.join(f.workerDir, "rollback-to-claude.sh"), "--claude-drained"]]);
  assert.deepEqual(await f.audit(), [["switch", "failed"], ["switch", "failed"], ["switch", "succeeded"]]);
});

test("native V2 attach resumes only the matching active coordinator and restores its service", async (t) => {
  const f = await fixture(t);
  const root = path.dirname(f.stateDir);
  const config = path.join(root, "coordinator.json");
  const conversationId = "22222222-3333-4111-8111-111111111111";
  const adapter = path.join(root, "adapter.json");
  const login = path.join(root, "owner.json");
  await fs.writeFile(adapter, JSON.stringify({ origin: "https://example.test", loopback_url: "http://127.0.0.1:19822" }));
  await fs.writeFile(login, JSON.stringify({ username: "test", password: "example" }));
  const args = ["attach", "--conversation", conversationId];
  const options = {
    env: { ORKESTR_OVERLAY_DIR: root, ORKESTR_V2_ADAPTER_CONFIG: adapter, ORKESTR_V2_OWNER_CREDENTIALS: login },
    stdin: { isTTY: true },
    v2RequestImpl: async ({ method, url }) => {
      if (method === "POST") return { status: 200, headers: { "set-cookie": ["orkestr_v2=test; Path=/api/v2; HttpOnly"] },
        text: JSON.stringify({ csrf_token: "fixture" }) };
      if (method === "DELETE") return { status: 204, headers: {}, text: "" };
      assert.match(url, /\/(settings|execution)\b/);
      return { status: 200, headers: {}, text: JSON.stringify({ conversation_id: conversationId,
        provider: "codex", coordinator_attached: "Coordinator" }) };
    },
  };
  const mismatch = await f.run(args, options);
  assert.match(mismatch.stderr, /matching coordinator conversation/);
  assert.equal(f.calls.length, 0);
  await fs.writeFile(config, JSON.stringify({ ...JSON.parse(await fs.readFile(config, "utf8")), conversationId }));
  const ok = await f.run(args, options);
  assert.equal(ok.code, 0, ok.stderr);
  assert.deepEqual(f.calls.filter(([cmd]) => cmd === "codex"), [["codex", "resume", codexSession]]);
  assert.equal(f.behavior.service, "active");
});

test("watch follows only new public events, across partial writes, without taking the worker lock", async (t) => {
  const f = await fixture(t);
  const day = path.join(f.codexHome, "sessions", "2026", "01", "01");
  await fs.mkdir(day, { recursive: true });
  const file = path.join(day, "rollout-example-" + codexSession + ".jsonl");
  const frame = (type, payload) => JSON.stringify({ type, payload }) + "\n";
  const event = (type, message, phase) => frame("event_msg", { type, message, phase });
  await fs.writeFile(file, event("agent_message", "history") + "incomplete");
  let tick = 0;
  const result = await f.run(["coordinator", "watch"], { sleepImpl: async () => {
    if (++tick === 1) {
      assert.equal(spawnSync("flock", ["-xn", path.join(f.stateDir, "worker.lock"), "true"]).status, 0);
      await fs.appendFile(file, "\n" + event("task_started") + event("user_message", "hidden envelope")
        + event("agent_message", "Checking", "commentary")
        + frame("response_item", { type: "function_call", name: "test_tool", arguments: "private" })
        + frame("response_item", { type: "function_call_output", output: "private" })
        + event("agent_message", "Done\x1b", "final_answer").trimEnd());
    } else if (tick === 2) await fs.appendFile(file, "\n" + event("task_complete"));
    else f.signals.emit("SIGINT");
  } });
  assert.equal(result.code, 130, result.stderr);
  assert.match(result.stdout, /Turn started\nIncoming message\nUpdate · Checking\nTool · test_tool\nAnswer · Done\nTurn finished\n$/);
  assert.doesNotMatch(result.stdout, /private|hidden|incomplete|history/);
  assert.deepEqual(f.calls, []);
  assert.equal(f.behavior.service, "active");
});

test("a real child hangup restores service with the in-session input intact exactly once", { timeout: 10000 }, async (t) => {
  const f = await fixture(t);
  let starts = 0;
  const dbPath = path.join(f.stateDir, "coordinator.sqlite3");
  f.behavior.run = (command, args, options, child) => {
    if (command === "sudo" && args[2] === "start") {
      starts++;
      assert.equal(spawnSync("flock", ["-xn", path.join(f.stateDir, "worker.lock"), "true"]).status, 0);
      return false;
    }
    if (command !== "codex") return false;
    assert.equal(f.behavior.service, "inactive");
    assert.equal(options.env.ORKESTR_POST_DRY_RUN, "1");
    assert.deepEqual(args, ["resume", codexSession]);
    const terminal = spawn(process.execPath, ["-e", `
      const db = new (require("node:sqlite").DatabaseSync)(process.argv[1]);
      db.exec("INSERT INTO inbox VALUES (1, 'during-attach', 1, 0)");
      db.close();
      process.kill(process.pid, "SIGHUP");
    `, dbPath], { ...options, env: {} });
    terminal.once("error", (e) => child.emit("error", e));
    terminal.once("exit", (code, signal) => child.emit("exit", code, signal));
    return true;
  };
  const result = await f.run(["attach", "--coordinator", "codex"]);
  assert.equal(result.code, 129, result.stderr);
  assert.equal(starts, 1);
  assert.equal(f.behavior.service, "active");
  assert.equal(f.db.prepare("SELECT value FROM meta WHERE name = 'session'").get().value, codexSession);
  assert.deepEqual(f.db.prepare("SELECT key FROM inbox WHERE done=0").all().map(row => row.key), ["during-attach"]);
  assert.deepEqual(await f.audit(), [["park", "stopped"], ["release", "restarted"], ["attach", "interrupted"]]);
});
