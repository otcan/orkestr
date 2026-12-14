import fs from "node:fs";
import { once } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import { coordinatorTranscript, readCoordinatorWorker } from "./coordinator-state.js";

// Use only display events. Never print raw frames, internal reasoning,
// command arguments, tool results, or the coordinator's injected context.
function display(line) {
  let item;
  try { item = JSON.parse(line); } catch { return ""; }
  const p = item?.payload;
  if (!p) return "";
  if (item.type === "response_item" && ["function_call", "custom_tool_call"].includes(p.type)) {
    return "Tool · " + (/^[\w.:-]{1,120}$/.test(p.name) ? p.name : "call");
  }
  if (item.type !== "event_msg") return "";
  if (p.type === "task_started") return "Turn started";
  if (p.type === "task_complete") return "Turn finished";
  if (p.type === "turn_aborted") return "Turn interrupted";
  if (p.type === "user_message") return "Incoming message";
  if (p.type !== "agent_message" || typeof p.message !== "string") return "";
  const label = p.phase === "final_answer" ? "Answer" : p.phase === "commentary" ? "Update" : "Message";
  return label + " · " + p.message.replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f]/g, "");
}

export async function watchCoordinator(config, ctx, control) {
  const { session } = readCoordinatorWorker(config, ctx);
  const file = coordinatorTranscript(config, "codex", session);
  const handle = fs.openSync(file, fs.constants.O_RDONLY | fs.constants.O_NOFOLLOW | fs.constants.O_NONBLOCK);
  try {
    const initial = fs.fstatSync(handle);
    if (!initial.isFile()) throw new Error("Expected a regular coordinator transcript");
    const buffer = Buffer.alloc(65536);
    let offset = initial.size;
    let pending = Buffer.alloc(0);
    let dropping = offset > 0 && fs.readSync(handle, buffer, 0, 1, offset - 1) === 1 && buffer[0] !== 10;
    ctx.stdout.write("Watching new Codex coordinator events (read-only). Ctrl-C to leave.\n");
    while (!control.interrupted()) {
      const n = fs.readSync(handle, buffer, 0, buffer.length, offset);
      if (!n) {
        const current = fs.lstatSync(file);
        if (current.ino !== initial.ino || current.dev !== initial.dev || current.size < offset) {
          throw new Error("Coordinator transcript changed. Reopen watch.");
        }
        await (ctx.sleepImpl || delay)(400);
        continue;
      }
      offset += n;
      let start = 0;
      for (let i = 0; i < n; i++) {
        if (buffer[i] !== 10) continue;
        if (!dropping) {
          const line = display(Buffer.concat([pending, buffer.subarray(start, i)]).toString());
          if (line && ctx.stdout.write(line + "\n") === false) await once(ctx.stdout, "drain");
        }
        pending = Buffer.alloc(0);
        dropping = false;
        start = i + 1;
      }
      if (!dropping) {
        pending = Buffer.concat([pending, buffer.subarray(start, n)]);
        if (pending.length > 1024 * 1024) {
          pending = Buffer.alloc(0);
          dropping = true;
        }
      }
    }
    return control.exitCode() || 0;
  } finally {
    fs.closeSync(handle);
  }
}
