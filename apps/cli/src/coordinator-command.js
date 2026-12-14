import { watchCoordinator } from "./coordinator-watch.js";
import { once } from "node:events";
import fs from "node:fs";
import path from "node:path";
import { appendAuditLine } from "./audit-log.js";
import { coordinatorOutput, lockCoordinatorFile, withCoordinatorSignals } from "./coordinator-process.js";
import {
  claudeEnvironment,
  coordinatorConfig,
  coordinatorServiceState,
  coordinatorTranscript,
  coordinatorUnit,
  legacyWatcherRunning,
  readCoordinatorAttachment,
  readCoordinatorWorker,
  verifyLegacyCursors,
} from "./coordinator-state.js";

const providers = ["claude", "codex"];
const switchScripts = { codex: "cutover-to-codex.sh", claude: "rollback-to-claude.sh" };

function requireDrained({ pending, unsent }) {
  if (pending !== 0 || unsent !== 0) {
    throw new Error(`Codex coordinator has pending work (${pending} queued, ${unsent} unsent reply parts)`);
  }
}

async function withAudit(config, ctx, operation) {
  const file = path.join(config.stateDir, "cli-audit.jsonl");
  const fd = fs.openSync(file, fs.constants.O_APPEND | fs.constants.O_CREAT | fs.constants.O_WRONLY | fs.constants.O_NOFOLLOW, 0o600);
  const audit = async (action, provider, run) => {
    let outcome = "failed";
    try {
      const result = await run();
      if (typeof result === "string") outcome = result;
      else if (result === 0) outcome = "succeeded";
      else if (result > 128) outcome = "interrupted";
      return result;
    } finally {
      appendAuditLine(fd, { ts: new Date((ctx.coordinatorNow || Date.now)()).toISOString(), user: config.username, action, provider, outcome });
    }
  };
  try {
    return await operation(audit);
  } finally {
    fs.closeSync(fd);
  }
}

async function withOperatorLock(config, ctx, operation) {
  const fd = lockCoordinatorFile(path.join(config.stateDir, "cli-operator.lock"), ctx);
  try {
    return await operation(fd);
  } finally {
    fs.closeSync(fd);
  }
}

function claudeBinary(ctx) {
  return ctx.env.ORKESTR_ATTACH_CLAUDE_BIN || "claude";
}

async function showTranscript(config, ctx, provider, session, control) {
  const file = coordinatorTranscript(config, provider, session);
  for await (const chunk of fs.createReadStream(file)) {
    if (control.interrupted()) break;
    if (ctx.stdout.write(chunk) === false) await once(ctx.stdout, "drain");
  }
  return control.exitCode() || 0;
}

async function controlService(control, action) {
  const code = await control.run("sudo", ["-n", "systemctl", action, coordinatorUnit], {
    detached: true, stdio: "ignore",
  });
  if (code !== 0) throw new Error(`Could not ${action} ${coordinatorUnit} (exit ${code})`);
}

async function attachCodex(config, ctx, audit, control, worker, locks) {
  const service = coordinatorServiceState(ctx);
  if (!["active", "inactive", "failed"].includes(service)) {
    throw new Error(`Codex coordinator service is ${service}; retry once its state settles`);
  }
  let workerLock;
  try {
    await audit("park", "codex", async () => {
      if (service === "active") await controlService(control, "stop");
      workerLock = lockCoordinatorFile(path.join(config.stateDir, "worker.lock"), ctx);
      return service === "active" ? "stopped" : "already-stopped";
    });
    // Work could have arrived between the first check and systemd stopping the
    // worker. Check again with its lock held, before opening a second writer.
    const parked = readCoordinatorWorker(config, ctx);
    requireDrained(parked);
    if (parked.session !== worker.session) throw new Error("Saved Codex coordinator session changed while parking");
    return await control.run("codex", ["resume", parked.session], {
      cwd: config.workerDir,
      env: { ...ctx.env, CODEX_HOME: config.codexHome, ORKESTR_API_SESSION_ID: parked.session, ORKESTR_POST_DRY_RUN: "1" },
      interactive: true,
      stdio: ["inherit", "inherit", "inherit", ...locks, workerLock],
    });
  } finally {
    if (workerLock !== undefined) fs.closeSync(workerLock);
    await audit("release", "codex", async () => {
      if (service !== "active") return "left-stopped";
      await controlService(control, "start");
      return "restarted";
    });
  }
}

export async function attachCoordinator(argv, ctx, conversationId = null) {
  const flags = [...argv];
  const at = flags.indexOf("--coordinator");
  const [, provider] = flags.splice(at, 2);
  if (!providers.includes(provider) || flags.length > 1 || flags.some((flag) => flag !== "--read-only")) {
    throw new Error("Usage: orkestr attach --coordinator claude|codex [--read-only]");
  }
  const config = coordinatorConfig(ctx);
  if (conversationId && config.conversationId !== conversationId) {
    throw new Error("No matching coordinator conversation in the host overlay. Use --chat.");
  }
  return withCoordinatorSignals(ctx, (control) => withAudit(config, ctx, (audit) => audit("attach", provider, async () => {
    if (flags.includes("--read-only")) {
      const session = provider === "claude" ? config.claudeSessionId : readCoordinatorWorker(config, ctx).session;
      return showTranscript(config, ctx, provider, session, control);
    }
    return withOperatorLock(config, ctx, async (cliLock) => {
      // The worker's cutover/rollback scripts also take operator.lock.
      const operatorLock = lockCoordinatorFile(path.join(config.stateDir, "operator.lock"), ctx);
      const locks = [cliLock, operatorLock];
      try {
        const worker = readCoordinatorWorker(config, ctx);
        requireDrained(worker);
        if (conversationId) {
          const attached = readCoordinatorAttachment(config, worker, (ctx.coordinatorNow || Date.now)());
          if (!worker.active || worker.draining || !attached?.live || attached.provider !== "codex") {
            throw new Error("The matching Codex coordinator is no longer active. Use --chat.");
          }
        }
        if (provider === "claude") {
          return await control.run(claudeBinary(ctx), ["attach", config.claudeJobId], {
            env: claudeEnvironment(config, ctx), interactive: true, stdio: ["inherit", "inherit", "inherit", ...locks],
          });
        }
        if (!worker.session) throw new Error("Codex coordinator session is unseeded");
        return await attachCodex(config, ctx, audit, control, worker, locks);
      } finally {
        fs.closeSync(operatorLock);
      }
    });
  })));
}

function coordinatorStatus(config, argv, ctx) {
  const worker = readCoordinatorWorker(config, ctx, { includeReply: true });
  const active = readCoordinatorAttachment(config, worker, (ctx.coordinatorNow || Date.now)());
  const codex = {
    session: worker.session, active: worker.active, draining: worker.draining, service: coordinatorServiceState(ctx),
  };
  const claude = { session: config.claudeSessionId, watcherRunning: legacyWatcherRunning(ctx) };
  const standby = active?.provider === "codex"
    ? { provider: "claude", state: claude.watcherRunning ? "watching" : "watcher stopped" }
    : active?.provider === "claude" ? {
      provider: "codex",
      state: codex.service === "active" && !codex.active ? "parked" : codex.service,
    } : null;
  const lastReply = worker.lastReply === null ? null : { provider: "codex", text: worker.lastReply };
  if (argv.includes("--json")) {
    ctx.stdout.write(`${JSON.stringify({ ok: true, active, standby, codex, claude, queueLength: worker.pending, unsentParts: worker.unsent, lastReply }, null, 2)}\n`);
  } else {
    const selected = active ? `${active.provider} ${active.session} (${active.live ? "live" : "stale"})` : "none";
    ctx.stdout.write([
      `Active coordinator: ${selected}`,
      `Standby: ${standby ? `${standby.provider} (${standby.state})` : "unknown"}`,
      `Codex worker: ${codex.service}${codex.draining ? " (draining)" : ""}`,
      `Codex queue: ${worker.pending} pending, ${worker.unsent} unsent reply parts`,
      `Last Codex reply: ${lastReply?.text ?? "none"}`,
    ].join("\n") + "\n");
  }
  return 0;
}

function verifySwitchDrain(config, ctx, provider) {
  const worker = readCoordinatorWorker(config, ctx);
  requireDrained(worker);
  const active = readCoordinatorAttachment(config, worker);
  if (!active || active.provider === "unknown") throw new Error("Could not identify the incumbent coordinator");
  if (provider === "codex" && !worker.session) throw new Error("Codex coordinator session is unseeded");
  if (legacyWatcherRunning(ctx)) throw new Error("Stop the Claude coordinator watcher before switching");
  verifyLegacyCursors(config);
  if (active.provider === "claude" && provider === "codex") {
    const output = coordinatorOutput(ctx, claudeBinary(ctx), ["agents", "--json"], { env: claudeEnvironment(config, ctx) });
    const jobs = JSON.parse(output);
    const incumbent = Array.isArray(jobs) && jobs.find((job) =>
      job?.id === config.claudeJobId && job.sessionId === config.claudeSessionId);
    if (incumbent?.status !== "idle") throw new Error("Could not verify an idle Claude coordinator job");
  }
  return active.provider;
}

async function switchCoordinator(config, ctx, provider, { yes, dryRun }) {
  const script = path.join(config.workerDir, switchScripts[provider]);
  const result = await withCoordinatorSignals(ctx, (control) => withAudit(config, ctx, (audit) => audit("switch", provider, async () => {
    if (dryRun) {
      ctx.stdout.write(`Plan: verify the incumbent is drained, then run ${script} --claude-drained with --yes on this CLI.\n`);
      const incumbent = verifySwitchDrain(config, ctx, provider);
      ctx.stdout.write(`Drain check passed for ${incumbent}.\n`);
      return "dry-run";
    }
    if (!yes) throw new Error("Coordinator switch requires --yes after confirming the incumbent has drained (or use --dry-run)");
    return withOperatorLock(config, ctx, async (fd) => {
      verifySwitchDrain(config, ctx, provider);
      if (control.interrupted()) return control.exitCode();
      return control.run(script, ["--claude-drained"], {
        env: ctx.env, detached: true, stdio: ["ignore", "inherit", "inherit", fd],
      });
    });
  })));
  return result === "dry-run" ? 0 : result;
}

export async function coordinatorCommand(argv, ctx) {
  const [action, ...args] = argv;
  if (action === "watch" && !args.length) {
    const config = coordinatorConfig(ctx);
    return withCoordinatorSignals(ctx, (control) => withAudit(config, ctx, (audit) =>
      audit("watch", "codex", () => watchCoordinator(config, ctx, control))));
  }
  if (action === "status" && (args.length === 0 || (args.length === 1 && args[0] === "--json"))) {
    return coordinatorStatus(coordinatorConfig(ctx), args, ctx);
  }
  const [provider, ...flags] = args;
  if (action === "switch" && providers.includes(provider)
    && flags.every((flag) => flag === "--yes" || flag === "--dry-run") && new Set(flags).size === flags.length) {
    return switchCoordinator(coordinatorConfig(ctx), ctx, provider, { yes: flags.includes("--yes"), dryRun: flags.includes("--dry-run") });
  }
  throw new Error("Usage: orkestr coordinator status [--json] | watch | switch codex|claude [--yes] [--dry-run]");
}
