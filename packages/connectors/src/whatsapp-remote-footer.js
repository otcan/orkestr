import { agentLine, singleAgentFooter } from "./whatsapp-agent-footer.js";

// Only identities reported by the remote message/run describe remote replies.
// The imported layer metadata decides notices, coordinator posts and quoting;
// the footer shows only the reply's own identity.
const layers = new Set(["fast", "deep", "coordinator", "notice"]);
const efforts = new Set(["low", "medium", "high", "xhigh", "max", "ultra"]);
const token = (value) => typeof value === "string" && /^[A-Za-z0-9._:-]{1,128}$/.test(value) ? value : "";
const known = (value) => token(value) && !["unknown", "unreported"].includes(value.toLowerCase()) ? value : "";

export function remoteLayerMetadata(remote = {}, parent = {}) {
  parent = parent || {};
  const post = parent.timerId === "post" || Boolean(parent.postAuthor);
  // A native question is the Deep run's own post: it keeps its exact-run Deep
  // identity. Any other post without the coordinator author is a plain post.
  const question = parent.postAuthor === "assistant_question" && remote.layer === "deep" && remote.identitySource === "run";
  const layer = parent.postAuthor === "coordinator" ? "coordinator"
    : question ? "deep"
      : post ? "post"
        : remote.firstResponse === true ? "fast"
          : remote.kind === "notice" ? "notice"
            : layers.has(remote.layer) ? remote.layer
              : remote.phase === "final_answer" ? "deep" : "";
  // The Quick run of the input a Deep final answers, as the adapter observed
  // it (V2 #386): a grouped or parallel final names the burst's last
  // input, whose own Quick reply V1 cannot always correlate. `quick: "none"`
  // says no Quick ran for that input (a timer, a probe, Fast off).
  const quick = layer === "deep" || layer === "coordinator" ? {
    ...(remote.quick === "none" ? { remoteQuickState: "none" } : {}),
    ...(known(remote.quickProvider) ? { remoteQuickProvider: remote.quickProvider } : {}),
    ...(known(remote.quickModel) ? { remoteQuickModel: remote.quickModel } : {}),
    ...(efforts.has(remote.quickObservedReasoningEffort) ? { remoteQuickEffort: remote.quickObservedReasoningEffort } : {}),
  } : {};
  return {
    ...(layer ? { remoteLayer: layer } : {}),
    ...(efforts.has(remote.observedReasoningEffort) ? { remoteObservedReasoningEffort: remote.observedReasoningEffort } : {}),
    ...(token(remote.sourceInputId) ? { remoteOriginalInputId: remote.sourceInputId } : {}),
    ...(token(remote.runId) ? { remoteRunId: remote.runId } : {}),
    ...(["run", "post"].includes(remote.identitySource) ? { remoteIdentitySource: remote.identitySource } : {}),
    ...quick,
    // V2 marks a Quick reply that answers one input of a burst, and a grouped
    // Deep final that answers a whole burst (it names the burst's last input);
    // the relay then quotes that input. Only Fast or Deep naming an input qualifies.
    ...((layer === "fast" || layer === "deep") && remote.quoteSource === true && token(remote.sourceInputId) ? { remoteQuoteSource: true } : {}),
    // Older adapters replace a post's identity with the native Deep identity.
    // Only an explicitly preserved post identity can label the coordinator.
    ...(layer === "coordinator" && remote.identitySource !== "post" ? { remoteProvider: null, remoteModel: null } : {}),
  };
}

// The one model line (see whatsapp-agent-footer.js):
//   🤖 <provider> <model>/<effort> · <Coordinator|Agent>
// Only the reply's own observed identity fills it; no other layer's run is
// correlated or shown.
export function remoteLayerFooter(message = {}) {
  return singleAgentFooter(message);
}

// The same line for a reply produced by V1 itself (no remote runtime): the
// thread's own provider and model fill it.
export function localLayerFooter(identityText = "") {
  return agentLine(identityText, "Agent");
}
