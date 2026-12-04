import assert from "node:assert/strict";
import fs from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { appendThreadMessage, createThread, deleteThreadMessage, listThreadMessages, updateThread, updateThreadMessage } from "../packages/core/src/threads.js";
import { createUser } from "../packages/core/src/users.js";
import { listBridgeThreads, readBridgeChanges, readBridgeHistory } from "../packages/core/src/thread-bridge.js";
import { bridgeThreadStatus, correlatedFinal, inputTurnOutcome, sendBridgeMessage, waitForBridgeReply } from "../packages/core/src/thread-bridge-messaging.js";
import { callThreadBridgeTool } from "../packages/core/src/thread-bridge-mcp.js";
import { runMcpEventDelivery } from "../packages/core/src/mcp-event-delivery.js";
import { subscribeEvent } from "../packages/core/src/mcp-events.js";
import { closeThreadMessageRegistryCache } from "../packages/storage/src/thread-message-registry.js";

const principal = { kind: "delegated-agent", ownerUserId: "owner-a", agentId: "agent-a", grantId: "grant-a", issuer: "orkestr", authMethod: "orkestr-oauth",
  scopes: ["threads:read", "threads:comment", "threads:message"] };
const NO_DELIVERY = { deliver: () => {} };
const grant = { id: "grant-a", ownerUserId: "owner-a", agentId: "agent-a", issuer: "orkestr", authMethod: "orkestr-oauth", enabled: true,
  expiresAt: "2099-01-01T00:00:00Z", observe: "all", reply: "all", message: "all" };

async function fixture(t, grantOverride = {}) {
  const home = await fs.mkdtemp(path.join(os.tmpdir(), "orkestr-bridge-messaging-"));
  const env = { ORKESTR_HOME: home, ORKESTR_THREAD_STORE: "sqlite", ORKESTR_THREAD_MESSAGE_STORE: "sqlite", ORKESTR_THREAD_BRIDGE_ENABLED: "1", ORKESTR_AUTO_RUN_THREAD_INPUT: "0" };
  await fs.writeFile(path.join(home, "thread-bridge-grants.json"), JSON.stringify([{ ...grant, ...grantOverride }]));
  await createUser({ id: "owner-a" }, env);
  await createThread({ id: "thread-a", ownerUserId: "owner-a", name: "Sales", binding: { connector: "whatsapp", chatId: "1203@g.us" } }, env);
  t.after(async () => { await closeThreadMessageRegistryCache(); await fs.rm(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); });
  return env;
}

async function writeGrant(env, grantOverride = {}) {
  await fs.writeFile(path.join(env.ORKESTR_HOME, "thread-bridge-grants.json"), JSON.stringify([{ ...grant, ...grantOverride }]));
}

test("messaging needs the message grant scope and the token scope", async (t) => {
  const env = await fixture(t, { message: undefined });
  await assert.rejects(sendBridgeMessage("thread-a", { text: "Do it", requestId: "r1" }, principal, env), /bridge_thread_not_found/);
  const env2 = await fixture(t);
  const noScope = await callThreadBridgeTool("send_message", { thread_id: "thread-a", text: "Do it" }, { ...principal, scopes: ["threads:read", "threads:comment"] }, env2);
  assert.equal(noScope.isError, true);
  assert.match(noScope.content[0].text, /insufficient_scope/);
});

test("a sent message is queued as labelled, internal input and is idempotent", async (t) => {
  const env = await fixture(t);
  const { checkpoint } = await listBridgeThreads(principal, env);
  const sent = await sendBridgeMessage("thread-a", { text: "Prepare the offer", requestId: "req-1" }, principal, env, NO_DELIVERY);
  const again = await sendBridgeMessage("thread-a", { text: "Prepare the offer", requestId: "req-1" }, principal, env, NO_DELIVERY);
  assert.equal(again.messageId, sent.messageId);
  assert.equal(again.duplicate, true);
  const inputs = (await listThreadMessages("thread-a", env)).filter((message) => message.role === "user");
  assert.equal(inputs.length, 1);
  const [input] = inputs;
  assert.equal(input.source, "thread_bridge_message");
  assert.equal(input.state, "queued");
  assert.notEqual(input.visibility, "internal", "the owner sees the request in the thread");
  assert.equal(input.chatId || "", "", "the answer is not routed to WhatsApp");
  assert.equal(input.bridgeAgentId, "agent-a");
  // Internal input is not part of the visible history; status shows it queued.
  assert.equal((await bridgeThreadStatus("thread-a", principal, env)).state, "queued");
  await updateThreadMessage("thread-a", input.id, { state: "running" }, env);
  assert.equal((await bridgeThreadStatus("thread-a", principal, env)).state, "working");
  await updateThreadMessage("thread-a", input.id, { state: "completed" }, env);
  const answer = await appendThreadMessage("thread-a", { role: "assistant", source: "claude-code", phase: "final_answer", state: "completed", text: "Offer prepared.", parentMessageId: input.id }, env);
  const status = await bridgeThreadStatus("thread-a", principal, env);
  assert.equal(status.state, "idle");
  assert.equal(status.lastAnswer.messageId, answer.id);
  const waited = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 1 }, env);
  assert.equal(waited.status, "answered");
  assert.equal(waited.reply.text, "Offer prepared.");
  const changes = await readBridgeChanges(principal, { cursor: checkpoint }, env);
  assert.deepEqual(changes.events.map((event) => event.messageId), [answer.id], "own message is not echoed, the answer is");
});

test("wait_for_reply reports failures and keeps waiting bounded", async (t) => {
  const env = await fixture(t);
  const sent = await sendBridgeMessage("thread-a", { text: "Slow task", requestId: "slow" }, principal, env, NO_DELIVERY);
  const pending = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 1, pollMs: 100 }, env);
  assert.equal(pending.status, "still_working");
  await updateThreadMessage("thread-a", sent.messageId, { state: "failed", error: "Selected model is at capacity" }, env);
  const failed = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 1 }, env);
  assert.equal(failed.status, "failed");
  assert.match(failed.error, /capacity/);
  const other = await appendThreadMessage("thread-a", { role: "user", source: "ui", text: "Owner input", state: "completed" }, env);
  await assert.rejects(waitForBridgeReply("thread-a", other.id, principal, { timeoutSeconds: 1 }, env), /bridge_message_not_found/);
});

test("the delegated message shows as the assistant's in history and is not delivered back as an event", async (t) => {
  const env = await fixture(t);
  const calls = [];
  const fetchImpl = async (url, options) => {
    const json = JSON.parse(options.body);
    calls.push(json);
    return json.type === "verification" ? { status: 200, text: JSON.stringify({ challenge: json.challenge }) } : { status: 200, text: "" };
  };
  await subscribeEvent({ name: "thread.message.created", arguments: { actors: ["assistant", "automation", "human"] },
    delivery: { mode: "webhook", url: "https://receiver.example.com/cb", secret: `whsec_${Buffer.alloc(32, 1).toString("base64")}` } }, principal, { env, fetchImpl });
  const sent = await sendBridgeMessage("thread-a", { text: "Visible request", requestId: "vis" }, principal, env, NO_DELIVERY);
  await updateThreadMessage("thread-a", sent.messageId, { state: "completed" }, env);
  await appendThreadMessage("thread-a", { role: "assistant", source: "claude-code", phase: "final_answer", state: "completed", text: "Done.", parentMessageId: sent.messageId }, env);
  await runMcpEventDelivery(env, { fetchImpl });
  assert.deepEqual(calls.filter((entry) => entry.data).map((entry) => entry.data.text), ["Done."]);
  const history = await readBridgeHistory("thread-a", principal, {}, env);
  const request = history.messages.find((message) => message.text === "Visible request");
  assert.deepEqual(request.actor, { kind: "delegated-agent", agentId: "agent-a" });
});

test("sending is rate-limited per assistant", async (t) => {
  const env = await fixture(t);
  const limited = { ...principal, agentId: "agent-rate" };
  await fs.writeFile(path.join(env.ORKESTR_HOME, "thread-bridge-grants.json"), JSON.stringify([{ ...grant, agentId: "agent-rate" }]));
  for (let index = 0; index < 30; index += 1) await sendBridgeMessage("thread-a", { text: `m${index}`, requestId: `rate-${index}` }, limited, env, NO_DELIVERY);
  const denied = await callThreadBridgeTool("send_message", {
    thread_id: "thread-a", text: "one more", request_id: "rate-31",
  }, limited, env);
  assert.equal(denied.isError, true);
  const error = JSON.parse(denied.content[0].text);
  assert.equal(error.error, "bridge_message_rate_limited");
  assert.equal(error.limit_per_hour, 30);
  assert.ok(Number.isInteger(error.retry_after_seconds));
  assert.ok(error.retry_after_seconds > 0 && error.retry_after_seconds <= 3600);
});

test("operator cap spans threads, never queues denied inputs and permits idempotent replay", async (t) => {
  const agentId = "agent-custom-rate";
  const env = await fixture(t, { agentId });
  env.ORKESTR_THREAD_BRIDGE_MESSAGES_PER_HOUR = "2";
  const sender = { ...principal, agentId };
  await createThread({ id: "thread-b", ownerUserId: "owner-a", name: "Support" }, env);
  const start = 10_000_000;
  const send = (target, requestId, delta = 0) => sendBridgeMessage(
    target, { text: "Synthetic request", requestId }, sender, env, { ...NO_DELIVERY, now: start + delta },
  );
  const first = await send("thread-a", "one");
  await send("thread-b", "two", 2000);
  await assert.rejects(send("thread-b", "three", 3_598_500), {
    message: "bridge_message_rate_limited", retryAfterSeconds: 2, limitPerHour: 2,
  });
  assert.equal((await send("thread-a", "one", 3_599_000)).messageId, first.messageId);
  assert.equal((await listThreadMessages("thread-b", env)).length, 1, "rejected request was never queued");
  assert.equal((await send("thread-b", "three", 3_600_000)).state, "queued");
});

test("invalid settings fall back to the protected default", async (t) => {
  const agentId = "agent-invalid-rate";
  const env = await fixture(t, { agentId });
  const sender = { ...principal, agentId };
  const send = (requestId) => sendBridgeMessage("thread-a", { text: "Synthetic request", requestId }, sender, env, NO_DELIVERY);
  for (let index = 0; index < 30; index += 1) await send("invalid-" + index);
  for (const value of ["", "00", "-1", "1.5", "1e2", "121", "99999999999", "off", "none", "unlimitedx", "-0"]) {
    env.ORKESTR_THREAD_BRIDGE_MESSAGES_PER_HOUR = value;
    await assert.rejects(send("protected"), { message: "bridge_message_rate_limited", limitPerHour: 30 }, value);
  }
  env.ORKESTR_THREAD_BRIDGE_MESSAGES_PER_HOUR = "120";
  assert.equal((await send("operator-raised-cap")).state, "queued");
});

test("the off-switch removes the hourly budget only; permission checks and idempotent replay stay", async (t) => {
  const agentId = "agent-unlimited";
  const env = await fixture(t, { agentId });
  const sender = { ...principal, agentId };
  const send = (requestId, value) => {
    if (value === undefined) delete env.ORKESTR_THREAD_BRIDGE_MESSAGES_PER_HOUR;
    else env.ORKESTR_THREAD_BRIDGE_MESSAGES_PER_HOUR = value;
    return sendBridgeMessage("thread-a", { text: "Synthetic request", requestId }, sender, env, NO_DELIVERY);
  };
  const first = await send("off-0", "0");
  for (let index = 1; index < 125; index += 1) {
    const value = ["0", "unlimited", " UNLIMITED ", " 0 "][index % 4];
    assert.equal((await send(`off-${index}`, value)).state, "queued", `send ${index} with ${JSON.stringify(value)}`);
  }
  const replay = await send("off-0", "unlimited");
  assert.equal(replay.messageId, first.messageId);
  assert.equal(replay.duplicate, true);
  const inputs = (await listThreadMessages("thread-a", env)).filter((message) => message.role === "user");
  assert.equal(inputs.length, 125, "125 sends queued in one hour, the replay was not queued again");
  const noScope = await callThreadBridgeTool("send_message", { thread_id: "thread-a", text: "Do it", request_id: "off-scope" },
    { ...sender, scopes: ["threads:read", "threads:comment"] }, env);
  assert.equal(noScope.isError, true);
  assert.match(noScope.content[0].text, /insufficient_scope/);
  await writeGrant(env, { agentId, message: undefined });
  await assert.rejects(send("off-no-grant", "unlimited"), /bridge_thread_not_found/);
  await writeGrant(env, { agentId });
  // Unset again: the default of 30 applies to new sends.
  for (let index = 0; index < 30; index += 1) await send(`default-${index}`, undefined);
  await assert.rejects(send("default-30", undefined), { message: "bridge_message_rate_limited", limitPerHour: 30 });
});

// --- wait_for_reply: timing and precise input-to-reply correlation ---------

const finalFor = (parentMessageId, text, extra = {}) => ({ role: "assistant", source: "claude-code", phase: "final_answer", state: "completed", text, parentMessageId, ...extra });

test("wait_for_reply waits before the answer exists and returns it when it arrives", async (t) => {
  const env = await fixture(t);
  const sent = await sendBridgeMessage("thread-a", { text: "Please summarize", requestId: "before" }, principal, env, NO_DELIVERY);
  const started = Date.now();
  const waiting = waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 10, pollMs: 50 }, env);
  let appended;
  setTimeout(() => { appended = appendThreadMessage("thread-a", finalFor(sent.messageId, "Summary ready."), env); }, 300);
  const result = await waiting;
  await appended;
  assert.equal(result.status, "answered");
  assert.equal(result.reply.text, "Summary ready.");
  assert.ok(Date.now() - started >= 250, "it really waited for the answer");
});

test("wait_for_reply returns still_working at the timeout and an existing answer immediately", async (t) => {
  const env = await fixture(t);
  const sent = await sendBridgeMessage("thread-a", { text: "Long task", requestId: "timeout" }, principal, env, NO_DELIVERY);
  const started = Date.now();
  const pending = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 1, pollMs: 50 }, env);
  assert.equal(pending.status, "still_working");
  assert.ok(Date.now() - started < 3000);
  const answer = await appendThreadMessage("thread-a", finalFor(sent.messageId, "Finished."), env);
  const done = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 1, pollMs: 50 }, env);
  assert.equal(done.status, "answered");
  assert.equal(done.reply.messageId, answer.id);
});

test("wait_for_reply never takes another input's answer in an active thread", async (t) => {
  const env = await fixture(t);
  const sent = await sendBridgeMessage("thread-a", { text: "Mine", requestId: "mine" }, principal, env, NO_DELIVERY);
  // Activity after our input: the owner's own input and its answer.
  const other = await appendThreadMessage("thread-a", { role: "user", source: "ui", text: "Owner question", state: "completed" }, env);
  await appendThreadMessage("thread-a", finalFor(other.id, "Answer to the owner."), env);
  await appendThreadMessage("thread-a", { role: "assistant", source: "watcher-alert", phase: "final_answer", state: "completed", text: "Unrelated alert" }, env);
  const pending = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 1, pollMs: 50 }, env);
  assert.equal(pending.status, "still_working", "later finals for other inputs do not count");
  const mine = await appendThreadMessage("thread-a", finalFor(sent.messageId, "Answer to the assistant."), env);
  const answered = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 1 }, env);
  assert.equal(answered.reply.messageId, mine.id);
  assert.equal(answered.reply.text, "Answer to the assistant.");
});

test("an answer from the same runtime turn counts when several inputs were batched", async (t) => {
  const env = await fixture(t);
  const first = await sendBridgeMessage("thread-a", { text: "First", requestId: "batch-1" }, principal, env, NO_DELIVERY);
  const second = await sendBridgeMessage("thread-a", { text: "Second", requestId: "batch-2" }, principal, env, NO_DELIVERY);
  await updateThreadMessage("thread-a", first.messageId, { state: "completed", executorTurnId: "claude_turn_batchAAAAAAAAAAAA" }, env);
  await updateThreadMessage("thread-a", second.messageId, { state: "completed", executorTurnId: "claude_turn_batchAAAAAAAAAAAA" }, env);
  await appendThreadMessage("thread-a", finalFor(second.messageId, "Both handled.", { executorTurnId: "claude_turn_batchAAAAAAAAAAAA" }), env);
  const result = await waitForBridgeReply("thread-a", first.messageId, principal, { timeoutSeconds: 1 }, env);
  assert.equal(result.status, "answered");
  assert.equal(result.reply.text, "Both handled.");
});

test("wait_for_reply reports turns that finish without a reply, and stops when cancelled", async (t) => {
  const env = await fixture(t);
  const silent = await sendBridgeMessage("thread-a", { text: "Just note this", requestId: "silent" }, principal, env, NO_DELIVERY);
  await appendThreadMessage("thread-a", finalFor(silent.messageId, "NO_REPLY"), env);
  assert.equal((await waitForBridgeReply("thread-a", silent.messageId, principal, { timeoutSeconds: 1 }, env)).status, "completed_without_reply");

  // Only the runtime's record that this input's own turn completed counts.
  const noReply = await sendBridgeMessage("thread-a", { text: "Ends without a final", requestId: "no-final" }, principal, env, NO_DELIVERY);
  await updateThreadMessage("thread-a", noReply.messageId, { state: "completed", executorTurnId: "claude_turn_quietAAAAAAAAAAAA" }, env);
  await updateThread("thread-a", { runtime: { activeTurnId: null, lastTurnId: "claude_turn_quietAAAAAAAAAAAA", lastTurnStatus: "completed", state: "ready" } }, env);
  const noFinal = await waitForBridgeReply("thread-a", noReply.messageId, principal, { timeoutSeconds: 10, pollMs: 100 }, env);
  assert.equal(noFinal.status, "completed_without_reply");
  assert.equal(noFinal.reason, "no_final_answer");

  const cancelled = await sendBridgeMessage("thread-a", { text: "Client goes away", requestId: "cancel" }, principal, env, NO_DELIVERY);
  const controller = new AbortController();
  const started = Date.now();
  setTimeout(() => controller.abort(), 200);
  const stopped = await waitForBridgeReply("thread-a", cancelled.messageId, principal, { timeoutSeconds: 30, pollMs: 1000, signal: controller.signal }, env);
  assert.equal(stopped.status, "still_working");
  assert.ok(Date.now() - started < 2000, "an aborted wait returns promptly");
});

test("Codex acceptance lifecycle: an input marked completed at turn/start is not a finished turn", async (t) => {
  const env = await fixture(t);
  // Real Codex adapter: turn/start accepted -> input completed with its turn
  // id immediately, runtime active on that turn, answer arrives later.
  const sent = await sendBridgeMessage("thread-a", { text: "Codex task", requestId: "codex-accept" }, principal, env, NO_DELIVERY);
  await updateThreadMessage("thread-a", sent.messageId, { state: "completed", deliveryState: "delivered", codexTurnId: "turn_codex_1", codexThreadId: "codex_gen_a" }, env);
  await updateThread("thread-a", { state: "working", runtime: { runtimeKind: "codex-app-server", codexThreadId: "codex_gen_a", activeTurnId: "turn_codex_1", state: "working" } }, env);
  const started = Date.now();
  const waiting = waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 15, pollMs: 100 }, env);
  // The wait returns once the final exists, before the turn end below is
  // recorded; that write is awaited so it cannot land after the next steps.
  let projected;
  setTimeout(() => { projected = (async () => {
    // Codex projects the final with the turn id, then records the turn end.
    await appendThreadMessage("thread-a", { role: "assistant", source: "codex-app-server", phase: "final_answer", state: "completed", text: "Codex answer", codexTurnId: "turn_codex_1", codexThreadId: "codex_gen_a" }, env);
    await updateThread("thread-a", { state: "ready", runtime: { runtimeKind: "codex-app-server", codexThreadId: "codex_gen_a", activeTurnId: null, lastTurnId: "turn_codex_1", lastTurnStatus: "completed", state: "ready" } }, env);
  })(); }, 4500);
  const result = await waiting;
  await projected;
  assert.equal(result.status, "answered", "no false completed_without_reply while the Codex turn runs past the grace period");
  assert.equal(result.reply.text, "Codex answer");
  assert.ok(Date.now() - started >= 4000);

  const running = await sendBridgeMessage("thread-a", { text: "Still running", requestId: "codex-running" }, principal, env, NO_DELIVERY);
  await updateThreadMessage("thread-a", running.messageId, { state: "completed", codexTurnId: "turn_codex_2", codexThreadId: "codex_gen_a" }, env);
  await updateThread("thread-a", { runtime: { runtimeKind: "codex-app-server", codexThreadId: "codex_gen_a", activeTurnId: "turn_codex_2", lastTurnId: "turn_codex_1", lastTurnStatus: "completed", state: "working" } }, env);
  assert.equal((await waitForBridgeReply("thread-a", running.messageId, principal, { timeoutSeconds: 4, pollMs: 100 }, env)).status, "still_working");

  await updateThread("thread-a", { runtime: { runtimeKind: "codex-app-server", codexThreadId: "codex_gen_a", activeTurnId: null, lastTurnId: "turn_codex_2", lastTurnStatus: "failed", state: "ready" } }, env);
  assert.equal((await waitForBridgeReply("thread-a", running.messageId, principal, { timeoutSeconds: 4, pollMs: 100 }, env)).status, "failed");

  // No evidence about this input's turn (runtime moved on): keep waiting.
  const unknown = await sendBridgeMessage("thread-a", { text: "Unknown turn", requestId: "codex-unknown" }, principal, env, NO_DELIVERY);
  await updateThreadMessage("thread-a", unknown.messageId, { state: "completed", codexTurnId: "turn_codex_3", codexThreadId: "codex_gen_a" }, env);
  await updateThread("thread-a", { runtime: { runtimeKind: "codex-app-server", codexThreadId: "codex_gen_a", activeTurnId: null, lastTurnId: "turn_codex_4", lastTurnStatus: "completed", state: "ready" } }, env);
  assert.equal((await waitForBridgeReply("thread-a", unknown.messageId, principal, { timeoutSeconds: 4, pollMs: 100 }, env)).status, "still_working");
});

test("hidden, deleted and superseded finals never mask a visible replacement; NO_REPLY is explicit", async (t) => {
  const env = await fixture(t);
  const sent = await sendBridgeMessage("thread-a", { text: "Answer me", requestId: "replaced" }, principal, env, NO_DELIVERY);
  // Markers are written the way production writes them: by updates.
  const superseded = await appendThreadMessage("thread-a", finalFor(sent.messageId, "NO_REPLY"), env);
  await updateThreadMessage("thread-a", superseded.id, { supersededBy: "replacement" }, env);
  const deleted = await appendThreadMessage("thread-a", finalFor(sent.messageId, "Draft that was deleted"), env);
  await deleteThreadMessage("thread-a", deleted.id, { reason: "test" }, env);
  const hidden = await appendThreadMessage("thread-a", finalFor(sent.messageId, "Internal note"), env);
  await updateThreadMessage("thread-a", hidden.id, { visibility: "internal" }, env);
  const visible = await appendThreadMessage("thread-a", finalFor(sent.messageId, "The real answer."), env);
  const result = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 1, pollMs: 50 }, env);
  assert.equal(result.status, "answered");
  assert.equal(result.reply.messageId, visible.id);

  // Pure helper: a visible answer beats a NO_REPLY; only-ineligible rows yield nothing.
  const input = { id: "in-1" };
  const base = { role: "assistant", phase: "final_answer", state: "completed", parentMessageId: "in-1" };
  assert.equal(correlatedFinal(input, [{ ...base, id: "a", text: "NO_REPLY" }, { ...base, id: "b", text: "Real" }]).reply.id, "b");
  assert.equal(correlatedFinal(input, [{ ...base, id: "a", text: "NO_REPLY" }]).noReply.id, "a");
  assert.equal(correlatedFinal(input, [{ ...base, id: "a", text: "Old", supersededBy: "x" }, { ...base, id: "c", text: "Gone", deletedAt: "2026-01-01" }]), null);
});

test("same-turn matching requires the same runtime generation", () => {
  const final = (extra) => ({ role: "assistant", phase: "final_answer", state: "completed", text: "Answer", parentMessageId: "someone-else", ...extra });
  const inputA = { id: "in-a", codexTurnId: "1", codexThreadId: "codex_gen_a" };
  // Codex turn ids repeat per generation: generation B's turn "1" is not ours.
  assert.equal(correlatedFinal(inputA, [final({ id: "b1", codexTurnId: "1", codexThreadId: "codex_gen_b" })]), null);
  assert.equal(correlatedFinal(inputA, [final({ id: "b2", codexTurnId: "1" })]), null, "a final without generation is not matched by turn alone");
  assert.equal(correlatedFinal(inputA, [final({ id: "a1", codexTurnId: "1", codexThreadId: "codex_gen_a" })]).reply.id, "a1");
  // Without any generation only unique Claude attempt ids may match by turn.
  assert.equal(correlatedFinal({ id: "in-x", executorTurnId: "1" }, [final({ id: "x1", executorTurnId: "1" })]), null);
  assert.equal(correlatedFinal({ id: "in-c", executorTurnId: "claude_turn_abcdefABCDEF123" }, [final({ id: "c1", executorTurnId: "claude_turn_abcdefABCDEF123" })]).reply.id, "c1");

  // Turn-end evidence from the runtime counts only for the input's generation.
  const thread = (generation) => ({ runtime: { codexThreadId: generation, activeTurnId: null, lastTurnId: "1", lastTurnStatus: "completed" } });
  assert.equal(inputTurnOutcome(inputA, thread("codex_gen_b")), null);
  assert.equal(inputTurnOutcome(inputA, thread("codex_gen_a")), "completed");
});

test("a generation-B final with the same turn id does not answer a generation-A input", async (t) => {
  const env = await fixture(t);
  const sent = await sendBridgeMessage("thread-a", { text: "Gen A question", requestId: "gen-a" }, principal, env, NO_DELIVERY);
  await updateThreadMessage("thread-a", sent.messageId, { state: "completed", codexTurnId: "1", codexThreadId: "codex_gen_a" }, env);
  await updateThread("thread-a", { runtime: { runtimeKind: "codex-app-server", codexThreadId: "codex_gen_b", activeTurnId: null, lastTurnId: "1", lastTurnStatus: "completed", state: "ready" } }, env);
  await appendThreadMessage("thread-a", { role: "assistant", source: "codex-app-server", phase: "final_answer", state: "completed", text: "Gen B answer", codexTurnId: "1", codexThreadId: "codex_gen_b" }, env);
  const result = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 4, pollMs: 100 }, env);
  assert.equal(result.status, "still_working", "neither the other generation's final nor its turn record ends this wait");
});

test("a prolonged wait with a live signal leaves no abort listeners behind", async (t) => {
  const env = await fixture(t);
  const { getEventListeners } = await import("node:events");
  const sent = await sendBridgeMessage("thread-a", { text: "Slow", requestId: "listeners" }, principal, env, NO_DELIVERY);
  const controller = new AbortController();
  const result = await waitForBridgeReply("thread-a", sent.messageId, principal, { timeoutSeconds: 2, pollMs: 10, signal: controller.signal }, env);
  assert.equal(result.status, "still_working");
  assert.equal(getEventListeners(controller.signal, "abort").length, 0);
});

test("status counts full pending input queue outside transcript tail and separates executor delivery", async t => {
  const env = await fixture(t);
  for (const state of ["queued", "pending_delivery", "awaiting_ack", "delivering", "claimed"]) {
    await appendThreadMessage("thread-a", { role: "user", source: "cli", text: state, state }, env);
  }
  for (let i = 0; i < 205; i++) await appendThreadMessage("thread-a", { role: "assistant", text: `history ${i}`, phase: "final_answer" }, env);
  await appendThreadMessage("thread-a", { role: "user", text: "accepted input", state: "completed", deliveryState: "delivered" }, env);
  await updateThread("thread-a", { runtime: { activeTurnId: "live-turn" } }, env);
  const status = await bridgeThreadStatus("thread-a", principal, env);
  assert.equal(status.queuedMessages, 5);
  assert.equal(status.state, "working", "accepted input is not a completed task while runtime is active");
  await updateThread("thread-a", { runtime: { activeTurnId: null } }, env);
  assert.equal((await bridgeThreadStatus("thread-a", principal, env)).state, "queued");
});
