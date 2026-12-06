import assert from "node:assert/strict";
import test from "node:test";
import { singleAgentFooter } from "../packages/connectors/src/whatsapp-agent-footer.js";
import { stripWhatsAppDebugFooter, whatsappDebugFooter } from "../packages/connectors/src/whatsapp-formatting.js";

test("one model line: provider, model/effort and role from the reply producer only", () => {
  const message = { remoteProvider: "codex", remoteModel: "example-model", remoteObservedReasoningEffort: "high",
    remoteQuickProvider: "claude", remoteQuickModel: "unrelated-model", remoteLayer: "deep" };
  assert.equal(singleAgentFooter(message), "🤖 codex example-model/high · Agent");
  assert.equal(singleAgentFooter({ ...message, remoteObservedReasoningEffort: undefined }), "🤖 codex example-model · Agent");
  // A provider without a reported model keeps the "?" slot; effort stays observed.
  delete message.remoteModel;
  assert.equal(singleAgentFooter(message), "🤖 codex ?/high · Agent");
  assert.equal(singleAgentFooter({ remoteProvider: "codex", remoteModel: "unreported" }), "🤖 codex ? · Agent");
  assert.equal(singleAgentFooter({}), "🤖 Agent");
  assert.equal(singleAgentFooter({ remoteModel: "pending" }), "🤖 Agent");
  assert.equal(singleAgentFooter({ remoteProvider: "codex", remoteModel: "example", remoteObservedReasoningEffort: "turbo" }), "🤖 codex example · Agent");
});

test("a coordinator post shows its own post identity and effort, role Coordinator", () => {
  const post = { remoteLayer: "coordinator", remoteIdentitySource: "post", remoteProvider: "claude-code", remoteModel: "opus-5.5" };
  assert.equal(singleAgentFooter(post), "🤖 claude-code opus-5.5 · Coordinator");
  assert.equal(singleAgentFooter({ ...post, remoteObservedReasoningEffort: "max" }), "🤖 claude-code opus-5.5/max · Coordinator");
  // Adapter export fields directly on the message are the same facts.
  assert.equal(singleAgentFooter({ remoteLayer: "coordinator", remoteIdentitySource: "post", provider: "claude-code", model: "opus-5.5", observedReasoningEffort: "high" }),
    "🤖 claude-code opus-5.5/high · Coordinator");
});

test("unverified coordinator identities and control characters are never substituted", () => {
  assert.equal(singleAgentFooter({ remoteLayer: "coordinator", remoteProvider: "codex", remoteModel: "example" }), "🤖 Coordinator");
  assert.equal(singleAgentFooter({ remoteProvider: "codex\nforged", remoteModel: "example" }), "🤖 example · Agent");
});

test("the line never names a layer, a version or a pending state", () => {
  for (const message of [{}, { remoteLayer: "fast", remoteProvider: "codex", remoteModel: "m" }, { remoteLayer: "deep" },
    { remoteLayer: "coordinator" }, { remoteLayer: "post", remoteProvider: "claude", remoteModel: "m" }]) {
    assert.doesNotMatch(singleAgentFooter(message), /Quick|Fast|Deep|pending|V1|V2|—/);
  }
});

test("new and historical footers are stripped before appending one footer", () => {
  const old = "⚡ Quick: codex old · 🧠 Deep: codex example · ▶ Deep\ncodex wk: 50%\nclaude: no data\nq:0 · help:/help";
  const single = "🤖 codex example\ncodex wk: 50%\nclaude: no data\nq:0 · help:/help";
  const next = "🤖 codex example/high · Agent · msg:*final*\ncodex wk: 50%\nclaude: no data\nq:0 · help:/help";
  assert.equal(stripWhatsAppDebugFooter(`Answer\n\n${old}\n\n${single}\n\n${next}`), "Answer");
  assert.equal(stripWhatsAppDebugFooter("Answer mentions 🤖 within a sentence."), "Answer mentions 🤖 within a sentence.");
});

test("a remote progress export reads as an update on every delivery path (ORK-819)", () => {
  const env = { ORKESTR_WHATSAPP_DEBUG_FOOTER: "1" };
  const message = { role: "assistant", remoteMessageId: "remote-1", remoteProvider: "codex", remoteModel: "example-model", remoteKind: "progress" };
  assert.match(whatsappDebugFooter({ message, deliveryType: "final", env }), /^🤖 codex example-model · Agent · msg:\*update\*\n/);
  assert.match(whatsappDebugFooter({ message: { ...message, remoteKind: undefined }, deliveryType: "final", env }), /^🤖 codex example-model · Agent · msg:\*final\*\n/);
  assert.match(whatsappDebugFooter({ message: { ...message, remoteKind: undefined }, deliveryType: "progress", env }), /^🤖 codex example-model · Agent · msg:\*update\*\n/);
});
