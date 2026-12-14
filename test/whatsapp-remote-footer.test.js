import assert from "node:assert/strict";
import test from "node:test";
import { remoteLayerFooter, remoteLayerMetadata } from "../packages/connectors/src/whatsapp-remote-footer.js";
import { appendWhatsAppDebugFooter, stripWhatsAppDebugFooter, whatsappDebugFooter } from "../packages/connectors/src/whatsapp-formatting.js";
import { normalizedDeliveryText } from "../packages/connectors/src/whatsapp-delivery-ledger.js";

// One footer spec for every model reply (see whatsappDebugFooter):
//   🤖 <provider> <model>/<effort> · <Coordinator|Agent> · msg:*final|update*
const LAYER_LINE = /^(?:🤖 |dbg: )[^\n]+$/;
const env = { ORKESTR_WHATSAPP_DEBUG_FOOTER: "1" };
const quotaThread = { whatsAppDebugProviderQuota: {
  codex: { weeklyRemainingPct: 80 },
  claude: { fiveHourRemainingPct: 90, weeklyRemainingPct: 70 },
} };

const scope = { role: "assistant", remoteBackend: "example", remoteThreadId: "example-thread", remoteOriginalInputId: "input-one", remoteMessageId: "export-one" };
const fast = { ...scope, id: "fast", remoteLayer: "fast", remoteProvider: "codex", remoteModel: "gpt-example-mini", remoteObservedReasoningEffort: "low" };
const deep = { ...scope, id: "deep", remoteLayer: "deep", remoteProvider: "codex", remoteModel: "gpt-example", remoteObservedReasoningEffort: "high" };
const coordinator = { ...scope, id: "post", remoteLayer: "coordinator", remoteProvider: "claude", remoteModel: "opus-5.5", remoteIdentitySource: "post" };

function footerLines(message, messages = [], thread = quotaThread, deliveryType = "final") {
  return whatsappDebugFooter({ message, messages, thread, deliveryType, env }).split("\n");
}

function assertSpec(lines, layerLine) {
  assert.equal(lines[0], layerLine);
  assert.match(lines[0], LAYER_LINE);
  assert.deepEqual(lines.slice(1, 3), ["codex wk: 80%", "claude 5h: 90% wk: 70%"]);
  assert.match(lines[3], /^q:\d+ · load:\d+% · api:\d+% · help:\/help$/);
  assert.equal(lines.length, 4);
}

test("a first reply carries only its own identity, no pending second layer", () => {
  assertSpec(footerLines(fast), "🤖 codex gpt-example-mini/low · Agent · msg:*final*");
  assertSpec(footerLines(fast, [fast, deep]), "🤖 codex gpt-example-mini/low · Agent · msg:*final*");
});

test("a final answer carries only its own identity, never the first reply's", () => {
  assertSpec(footerLines(deep, [fast, deep]), "🤖 codex gpt-example/high · Agent · msg:*final*");
});

test("a grouped final keeps its own identity; imported first-reply metadata is not shown", () => {
  const imported = remoteLayerMetadata({ layer: "deep", phase: "final_answer", sourceInputId: "input-last", quoteSource: true,
    quickProvider: "codex", quickModel: "gpt-example-mini", quickObservedReasoningEffort: "low" });
  assert.deepEqual(imported, { remoteLayer: "deep", remoteOriginalInputId: "input-last", remoteQuickProvider: "codex",
    remoteQuickModel: "gpt-example-mini", remoteQuickEffort: "low", remoteQuoteSource: true });
  const grouped = { ...deep, ...imported };
  assertSpec(footerLines(grouped, [fast]), "🤖 codex gpt-example/high · Agent · msg:*final*");
});

test("a final with no first reply (timer, health probe) shows the same one line", () => {
  const timer = { ...deep, ...remoteLayerMetadata({ layer: "deep", phase: "final_answer", quick: "none" }) };
  assert.equal(timer.remoteQuickState, "none");
  assertSpec(footerLines(timer, [fast]), "🤖 codex gpt-example/high · Agent · msg:*final*");
  assertSpec(footerLines({ ...deep, remoteOriginalInputId: undefined }, [fast]), "🤖 codex gpt-example/high · Agent · msg:*final*");
});

test("timer answer delivered as timer_reply carries the same model-reply footer", () => {
  const timer = { ...deep, remoteQuickState: "none" };
  assertSpec(footerLines(timer, [], quotaThread, "timer_reply"), "🤖 codex gpt-example/high · Agent · msg:*final*");
});

test("coordinator post: its declared post identity, never the native Deep", () => {
  assertSpec(footerLines(coordinator, [fast, deep, coordinator]), "🤖 claude opus-5.5 · Coordinator · msg:*final*");
  assertSpec(footerLines({ ...coordinator, remoteOriginalInputId: undefined }), "🤖 claude opus-5.5 · Coordinator · msg:*final*");
  const attributed = {
    ...coordinator,
    remoteProvider: "codex",
    remoteModel: "gpt-example",
    ...remoteLayerMetadata({ identitySource: "post", observedReasoningEffort: "high" }, { postAuthor: "coordinator" }),
  };
  assertSpec(footerLines(attributed, [fast, deep]), "🤖 codex gpt-example/high · Coordinator · msg:*final*");
  // A Claude Code coordinator post as the adapter exports it, with and without effort.
  const exported = { provider: "claude-code", model: "opus-5.5", identitySource: "post", layer: "coordinator" };
  const posted = (remote) => ({ ...scope, remoteProvider: remote.provider, remoteModel: remote.model,
    ...remoteLayerMetadata(remote, { timerId: "post", postAuthor: "coordinator" }) });
  assertSpec(footerLines(posted(exported)), "🤖 claude-code opus-5.5 · Coordinator · msg:*final*");
  assertSpec(footerLines(posted({ ...exported, observedReasoningEffort: "high" })), "🤖 claude-code opus-5.5/high · Coordinator · msg:*final*");
  const old = { ...coordinator, remoteIdentitySource: undefined, remoteProvider: "codex", remoteModel: "unreported" };
  assert.equal(remoteLayerFooter(old, [fast, deep]), "🤖 Coordinator");
  assert.deepEqual(remoteLayerMetadata({ provider: "codex", model: "unreported" }, { postAuthor: "coordinator" }), { remoteLayer: "coordinator", remoteProvider: null, remoteModel: null });
  assert.deepEqual(remoteLayerMetadata({ phase: "final_answer", provider: "codex", model: "native-deep" }, { timerId: "post", postAuthor: "coordinator" }), { remoteLayer: "coordinator", remoteProvider: null, remoteModel: null });
});

test("a native question keeps its run identity; any other post is a plain agent line", () => {
  const question = remoteLayerMetadata({ layer: "deep", identitySource: "run", runId: "run-one", sourceInputId: "input-one" }, { timerId: "post", postAuthor: "assistant_question" });
  assert.equal(question.remoteLayer, "deep");
  assert.equal(remoteLayerFooter({ ...deep, ...question }, [fast]), "🤖 codex gpt-example/high · Agent");
  assert.deepEqual(remoteLayerMetadata({ phase: "final_answer" }, { timerId: "post" }), { remoteLayer: "post" });
  assert.equal(remoteLayerFooter({ ...scope, remoteLayer: "post", remoteProvider: "claude", remoteModel: "opus-5.5" }), "🤖 claude opus-5.5 · Agent");
});

test("a provider without a reported model keeps the slot shape and never prints unknown or settings", () => {
  const message = { ...deep, remoteModel: "unreported", remoteObservedReasoningEffort: undefined, model: "configured-wrong", codexReasoningEffort: "xhigh" };
  const footer = whatsappDebugFooter({ message, thread: { codexModel: "thread-wrong", codexReasoningEffort: "xhigh" }, env: { OPENAI_MODEL: "env-wrong" } });
  assert.match(footer, /^🤖 codex \? · Agent · msg:\*final\*\n/);
  assert.doesNotMatch(footer, /unknown|configured-wrong|thread-wrong|env-wrong|xhigh/);
  assert.equal(remoteLayerFooter({ ...scope, remoteLayer: "deep" }), "🤖 Agent");
});

test("adapter refusal notices are notices: quota and q/load lines only", () => {
  const imported = remoteLayerMetadata({ kind: "notice", source: "rust-v2-adapter", phase: "final_answer" });
  assert.deepEqual(imported, { remoteLayer: "notice" });
  const notice = { ...scope, id: "notice", ...imported, remoteProvider: "codex", remoteModel: "unreported" };
  const lines = footerLines(notice, [fast]);
  assert.deepEqual(lines.slice(0, 2), ["codex wk: 80%", "claude 5h: 90% wk: 70%"]);
  assert.match(lines[2], /^q:\d+ · load:/);
  assert.equal(lines.length, 3);
  assert.equal(remoteLayerFooter(fast, [notice]), "🤖 codex gpt-example-mini/low · Agent");
  assert.deepEqual(remoteLayerMetadata({ kind: "notice", phase: "final_answer", layer: "deep" }), { remoteLayer: "notice" });
  assert.deepEqual(remoteLayerMetadata({ kind: "notice", firstResponse: true }), { remoteLayer: "fast" });
});

test("a Claude conversation shows the answering Claude run only", () => {
  const quick = { ...fast, remoteProvider: "claude", remoteModel: "haiku-example", remoteObservedReasoningEffort: undefined };
  const final = { ...deep, remoteProvider: "claude", remoteModel: "opus-example", remoteObservedReasoningEffort: "medium" };
  assert.equal(remoteLayerFooter(final, [quick]), "🤖 claude opus-example/medium · Agent");
});

test("other replies, foreign or conflicting, never change a reply's line", () => {
  for (const foreign of [{ ...fast, remoteOriginalInputId: "another-input" }, { ...fast, remoteBackend: "other" }, { ...fast, remoteThreadId: "other" }]) {
    assert.equal(remoteLayerFooter(deep, [foreign]), "🤖 codex gpt-example/high · Agent");
  }
  assert.equal(remoteLayerFooter(deep, [fast, { ...fast, id: "other", remoteModel: "conflict" }]), "🤖 codex gpt-example/high · Agent");
});

test("a V1-native reply keeps its thread identity line", () => {
  const local = { role: "assistant", source: "codex-app-server", phase: "final_answer" };
  const lines = footerLines(local, [], { ...quotaThread, codexModel: "gpt-example", codexReasoningEffort: "low" });
  assertSpec(lines, "dbg: codex/gpt-example/l · msg:*final*");
});

test("footers strip idempotently and every model reply has exactly one layer line", () => {
  const options = { message: deep, messages: [fast], env };
  const text = appendWhatsAppDebugFooter("Answer", options);
  assert.equal(stripWhatsAppDebugFooter(text), "Answer");
  assert.equal(normalizedDeliveryText(text), "Answer");
  assert.equal((appendWhatsAppDebugFooter(text, options).match(/^🤖 /gm) || []).length, 1);
  assert.match(text, /\nq:0 · load:\d+% · api:\d+% · help:\/help$/);
});

test("only explicitly observed remote effort and original identities are imported", () => {
  assert.deepEqual(remoteLayerMetadata({ phase: "final_answer" }), { remoteLayer: "deep" });
  assert.deepEqual(remoteLayerMetadata({ firstResponse: true, reasoningEffort: "xhigh", model: "configured", quickModel: "ignored" }), { remoteLayer: "fast" });
  assert.deepEqual(remoteLayerMetadata({ layer: "deep", sourceInputId: "input-one", runId: "run-one", observedReasoningEffort: "low", identitySource: "run", quickModel: "unreported" }), {
    remoteLayer: "deep", remoteOriginalInputId: "input-one", remoteRunId: "run-one", remoteObservedReasoningEffort: "low", remoteIdentitySource: "run",
  });
});

test("coordinator activity stays separate from a standalone post transport receipt", () => {
  const parent = { id: "p", role: "user", source: "orkestr-v2-timer", timerId: "post",
    postAuthor: "coordinator", text: "Coordinator · Working", remoteBackend: "example", remoteThreadId: "example-thread" };
  const message = { ...coordinator, parentMessageId: parent.id, phase: "final_answer" };
  for (const [activity, display] of [["Starting", "Starting"], ["Working", "🔵 Working"], ["Interrupted", "🔴 Interrupted"], ["Answer part", "Answer part"], ["Finished", "Reply"]]) {
    const lines = footerLines(message, [{ ...parent, text: `Coordinator · ${activity}` }], quotaThread, "timer_reply");
    const type = activity === "Finished" ? "final" : "update";
    assertSpec(lines, `🤖 claude opus-5.5 · Coordinator · ${display} · msg:*${type}*`);
    assert.equal(stripWhatsAppDebugFooter(`Example\n\n${lines.join("\n")}`), "Example");
  }
  for (const changed of [{ postAuthor: "agent" }, { timerId: "reminder" }, { text: "Coordinator" }, { id: "other" },
    { remoteThreadId: "other" }, { remoteBackend: "other" }, { source: "web" }]) {
    assertSpec(footerLines(message, [{ ...parent, ...changed }]), "🤖 claude opus-5.5 · Coordinator · msg:*final*");
  }
  assertSpec(footerLines({ ...message, remoteIdentitySource: "run" }, [parent]), "🤖 Coordinator · msg:*final*");
});
