// The one model line every model reply carries:
//   🤖 <provider> <model>/<effort> · <role>
// <role> is "Coordinator" for a coordinator post and "Agent" for every other
// reply. Observed facts only, from the reply producer itself: never a sibling
// run's model, never settings. A provider whose model was not reported reads
// "<provider> ?"; an unreported effort is left out; with no observed identity
// the line is just the role.
const EFFORTS = new Set(["low", "medium", "high", "xhigh", "max", "ultra"]);

function observed(value) {
  return typeof value === "string" && /^[A-Za-z0-9._:-]{1,128}$/.test(value) &&
    !["unknown", "unreported", "pending"].includes(value.toLowerCase()) ? value : "";
}

export function agentRole(message = {}) {
  return message.remoteLayer === "coordinator" ? "Coordinator" : "Agent";
}

// "<provider> <model>/<effort>", or "" when neither provider nor model was observed.
export function agentIdentity(providerValue, modelValue, effortValue) {
  const provider = observed(providerValue);
  const model = observed(modelValue);
  if (!provider && !model) return "";
  const effort = EFFORTS.has(effortValue) ? `/${effortValue}` : "";
  return [provider, `${model || "?"}${effort}`].filter(Boolean).join(" ");
}

export function agentLine(identityText = "", role = "Agent") {
  return identityText ? `🤖 ${identityText} · ${role}` : `🤖 ${role}`;
}

export function singleAgentFooter(message = {}) {
  const role = agentRole(message);
  // A coordinator post without its own post identity must not inherit the
  // execution agent's: it shows the role alone.
  if (role === "Coordinator" && message.remoteIdentitySource !== "post") return agentLine("", role);
  return agentLine(agentIdentity(
    message.remoteProvider || message.provider,
    message.remoteModel || message.model,
    message.remoteObservedReasoningEffort || message.observedReasoningEffort,
  ), role);
}
