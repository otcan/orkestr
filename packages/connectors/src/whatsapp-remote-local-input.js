// V1-local input on a thread delegated to a remote runtime (Orkestr V2).
//
// The scoped relay forwards WhatsApp group input itself. Everything else V1
// queues for a delegated thread (thread-to-thread and agent messages, watch
// results, Worker assignments, mailbox and job signals, CLI `orkestr send`, the
// V1 web UI) is forwarded here as the adapter's `v1_local` input kind, with its
// source and origin. The reply comes back through the remote mirror import as
// an ordinary final answer on this thread, so the requester receives it the
// way V1 delivers any reply (a watch result, a bridge read, the UI). V1 never
// sends that reply to the WhatsApp group itself; the V2 adapter posts a
// separate copy marked as a reply to the requester (`local_reply_mirror`),
// unless the origin says `groupReply: false` (a connected assistant's
// `deliver_to_whatsapp: false`).
//
// Forwarding is idempotent: the public message id keys the adapter's ledger,
// the body is deterministic, and the acknowledgement (`remoteMessageId`) is
// recorded on the local message. A restart re-sends an unacknowledged input and
// the adapter answers with the same remote id.
import { appendEvent } from "../../storage/src/store.js";
import { getThread, updateThreadMessage } from "../../core/src/threads.js";
import { backendForBinding, remoteJson, remoteWhatsAppRuntimeBinding } from "./whatsapp-remote-runtime.js";
import { uploadRemoteInputAttachments } from "./whatsapp-remote-attachment-upload.js";
import { checkBridgeFileDispatch, isBridgeFileInput } from "../../core/src/thread-bridge-dispatch.js";
import { scopedRelayRemoteAccountId } from "./whatsapp-scoped-relay-remote.js";

export const localInputKind = "v1_local";
export const localInputUnsupported = "remote_runtime_local_input_unsupported";
const textLimit = 24_000;
const labelLimit = 64;
const kindsCacheMs = 60_000;
const defaultMaxAgeMs = 24 * 60 * 60 * 1000;
const kindsCache = new Map();

const externalSources = new Set(["mailbox_route", "job_alert_email", "vm_mailbox_relay", "agent_job"]);
const sourceLabels = {
  ui: "Orkestr web UI",
  cli: "Orkestr CLI",
  mailbox_route: "Mailbox route",
  job_alert_email: "Job alert e-mail",
  vm_mailbox_relay: "Mailbox relay",
  agent_job: "Agent job",
  worker_assignment: "Worker assignment",
  orkestr_worker_handoff: "Worker handoff",
  thread_bridge_message: "Connected assistant",
  thread_watch: "Thread watch",
  manual: "Owner (manual)",
  manual_recovery: "Owner (manual recovery)",
};
const ownerSources = new Set(["ui", "web", "manual", "manual_recovery"]);

function clean(value) {
  return String(value ?? "").trim();
}

function label(value, fallback) {
  const text = clean(value).replace(/[\u0000-\u001f\u007f:]/g, " ").replace(/\s+/g, " ").trim().slice(0, labelLimit).trim();
  return text || fallback;
}

function senderRef(value) {
  const text = clean(value);
  return /^[A-Za-z0-9_.:@-]{1,128}$/.test(text) ? text : "";
}

function sourceType(message = {}) {
  const source = clean(message.source).toLowerCase().replace(/[^a-z0-9_.:-]/g, "_").slice(0, 64);
  return /^[a-z0-9]/.test(source) ? source : "v1_input";
}

async function threadLabel(threadId, env) {
  const thread = threadId ? await getThread(threadId, env).catch(() => null) : null;
  return label(thread?.bindingName || thread?.name, threadId);
}

// Who sent this input, as the adapter's origin: owner | agent | external.
export async function localInputOrigin(message = {}, env = process.env) {
  const source = sourceType(message);
  const senderThreadId = clean(message.reportSourceThreadId || message.threadWatchSourceThreadId);
  if (senderThreadId) {
    return { role: "agent", label: await threadLabel(senderThreadId, env), ...(senderRef(senderThreadId) ? { senderRef: senderRef(senderThreadId) } : {}) };
  }
  if (clean(message.bridgeAgentId)) {
    const ref = senderRef(message.bridgeAgentId);
    return {
      role: "agent", label: sourceLabels.thread_bridge_message, ...(ref ? { senderRef: ref } : {}),
      // The assistant opted out of WhatsApp delivery for this message.
      ...(message.bridgeWhatsAppReply === false ? { groupReply: false } : {}),
    };
  }
  if (externalSources.has(source) || clean(message.connector).toLowerCase() === "mailbox") {
    return { role: "external", label: label(sourceLabels[source], "External signal") };
  }
  return { role: ownerSources.has(source) ? "owner" : "agent", label: label(sourceLabels[source], `Orkestr ${source}`) };
}

function attachmentLines(message = {}) {
  return (Array.isArray(message.attachments) ? message.attachments : []).map((entry) => {
    const name = clean(entry?.name || entry?.filename);
    const where = clean(entry?.path || entry?.saved_path || entry?.url);
    return where ? `- ${name && !where.endsWith(name) ? `${name}: ` : ""}${where}` : name ? `- ${name}` : "";
  }).filter(Boolean);
}

// The text sent for one local input. Deterministic, so a re-send is idempotent.
export function localInputText(thread, message = {}, { attachmentUpload = false } = {}) {
  let text = clean(message.text);
  const promptFile = clean(message.promptFile);
  if (promptFile) text = text ? `${text}\n\nPrompt file: ${promptFile}` : `Run the prompt file: ${promptFile}`;
  if (text.length > textLimit) {
    text = `${text.slice(0, textLimit)}…\n(truncated by Orkestr V1; full text: orkestr watch read ${thread.id} --message ${message.id})`;
  }
  const files = attachmentUpload ? [] : attachmentLines(message);
  if (files.length) text = `${text}${text ? "\n\n" : ""}Attachments (files on the Orkestr host):\n${files.join("\n")}`;
  return text;
}

// Input V1 queued for a delegated thread that did not come from the WhatsApp
// group (thread-to-thread, agent, mailbox, CLI, UI ...). `body` is built by
// whatsapp-remote-local-input.js; files go through the same upload route.
// `bridge` (thread-bridge file inputs, see thread-bridge-dispatch.js):
// { expected, beforeInput } - the files must match their verified size and
// sha256, uploads are required (no path fallback), and beforeInput() runs
// after the uploads and before the input is posted.
export async function enqueueRemoteLocalThreadInput({ thread, message, body = {}, bridge = null } = {}, env = process.env, fetchImpl = fetch) {
  const remote = remoteWhatsAppRuntimeBinding(thread, env);
  if (!remote) return null;
  const backend = backendForBinding(remote.binding, env);
  const threadPath = `threads/${encodeURIComponent(remote.remoteThreadId)}`;
  if (bridge && !backend.attachmentUpload) throw Object.assign(new Error("bridge_file_target_changed"), { statusCode: 422, bridgeDispatchRefused: true, attachmentsTransmitted: 0 });
  let transmitted = 0;
  const uploaded = backend.attachmentUpload
    ? await uploadRemoteInputAttachments({
        thread,
        message,
        env,
        expected: bridge?.expected || null,
        onUploaded: (count) => { transmitted = count; },
        post: (upload) => remoteJson(backend, `${threadPath}/attachments`, fetchImpl, { method: "POST", body: JSON.stringify(upload) }),
      }).catch((error) => { throw Object.assign(error, { attachmentsTransmitted: transmitted }); })
    : null;
  if (bridge) {
    const reason = await bridge.beforeInput();
    if (reason) throw Object.assign(new Error(reason), { statusCode: 422, bridgeDispatchRefused: true, attachmentsTransmitted: transmitted });
  }
  const payload = await remoteJson(backend, `${threadPath}/input`, fetchImpl, {
    method: "POST",
    body: JSON.stringify({
      ...body,
      ...(uploaded?.length ? { attachments: uploaded } : {}),
      inputKind: "v1_local",
      role: "user",
      connector: "orkestr-v1",
      publicThreadId: thread?.id || "",
      publicMessageId: message?.id || "",
    }),
  });
  return { ...remote, backend, payload, message: payload?.message || null };
}

// The input kinds the remote runtime accepts for this thread (its health route).
export async function remoteThreadInputKinds(thread, env = process.env, fetchImpl = fetch) {
  const remote = remoteWhatsAppRuntimeBinding(thread, env);
  if (!remote) return [];
  const backend = backendForBinding(remote.binding, env);
  const payload = await remoteJson(backend, `threads/${encodeURIComponent(remote.remoteThreadId)}/health`, fetchImpl, { method: "GET" });
  return Array.isArray(payload?.inputKinds) ? payload.inputKinds.map((kind) => clean(kind)).filter(Boolean) : [];
}

export function localInputMaxAgeMs(env = process.env) {
  const value = Number(env.ORKESTR_REMOTE_LOCAL_INPUT_MAX_AGE_MS || 0);
  return Number.isFinite(value) && value >= 60_000 ? value : defaultMaxAgeMs;
}

async function supportsLocalInput(thread, remote, env, fetchImpl, now) {
  const key = `${remote.backendId}\n${remote.remoteThreadId}`;
  const cached = kindsCache.get(key);
  if (cached && now - cached.at < kindsCacheMs) return cached.supported;
  const kinds = await remoteThreadInputKinds(thread, env, fetchImpl);
  const supported = kinds.includes(localInputKind);
  kindsCache.set(key, { at: now, supported });
  return supported;
}

export function resetLocalInputKindsCacheForTest() {
  kindsCache.clear();
}

function definiteRefusal(error) {
  const status = Number(error?.statusCode || 0);
  if (clean(error?.message) === "binding_capacity_reached") return false;
  return status >= 400 && status < 500 && ![401, 403, 408, 425, 429].includes(status);
}

function errorCode(error, fallback = "remote_runtime_request_failed") {
  const text = clean(error?.message);
  return /^[a-z0-9_:-]{1,120}$/i.test(text) ? text : fallback;
}

async function settleFailed(thread, message, remote, reason, env, extra = {}) {
  const updated = await updateThreadMessage(thread.id, message.id, {
    state: "failed",
    deliveryState: "failed",
    observedVia: "remote_runtime_refused",
    error: reason,
    remoteForwardFailedAt: new Date().toISOString(),
  }, env, { expectedFields: { state: message.state } }).catch(() => null);
  if (updated) {
    await appendEvent({
      type: "remote_runtime_local_input_failed", threadId: thread.id, messageId: message.id, source: clean(message.source) || null,
      remoteBackend: remote.backendId, remoteThreadId: remote.remoteThreadId, reason, ...extra,
    }, env).catch(() => {});
  }
  return updated;
}

// Records a transient hold once per distinct reason; returns null.
async function noteHeld(thread, message, remote, reason, env) {
  if (clean(message.remoteForwardHeld) === reason) return null;
  await updateThreadMessage(thread.id, message.id, { remoteForwardHeld: reason }, env, { expectedFields: { state: message.state } }).catch(() => null);
  await appendEvent({
    type: "remote_runtime_local_input_held", threadId: thread.id, messageId: message.id, source: clean(message.source) || null,
    remoteBackend: remote.backendId, remoteThreadId: remote.remoteThreadId, reason,
  }, env).catch(() => {});
  return null;
}

// Forwards one local input. Returns { forwarded | failed | held } and never
// throws: a transient failure leaves the input queued for the next pass.
export async function forwardLocalInputToRemote({ thread, message, remote }, env = process.env, fetchImpl = fetch, now = Date.now()) {
  const created = Date.parse(message.createdAt || "");
  const expired = Number.isFinite(created) && now - created > localInputMaxAgeMs(env);
  let supported;
  try {
    supported = await supportsLocalInput(thread, remote, env, fetchImpl, now);
  } catch (error) {
    if (expired) return { failed: await settleFailed(thread, message, remote, "remote_runtime_input_expired:unavailable", env) };
    return { held: await noteHeld(thread, message, remote, errorCode(error), env) };
  }
  if (!supported) {
    if (expired) return { failed: await settleFailed(thread, message, remote, `remote_runtime_input_expired:${localInputUnsupported}`, env) };
    return { held: await noteHeld(thread, message, remote, localInputUnsupported, env) };
  }
  // Thread-bridge files: checked against what they were authorized for
  // before anything is sent (thread-bridge-dispatch.js).
  let bridge = null;
  if (isBridgeFileInput(message)) {
    const checked = await checkBridgeFileDispatch(thread, message, env);
    if (!checked.ok) {
      return { failed: await settleFailed(thread, message, remote, `bridge_file_dispatch_refused:${checked.reason}`, env, { attachmentsTransmitted: 0 }) };
    }
    bridge = {
      expected: checked.expected,
      beforeInput: async () => {
        const again = await checkBridgeFileDispatch(thread, message, env);
        return again.ok ? "" : again.reason;
      },
    };
  }
  const binding = remote.binding || {};
  let body;
  let result;
  try {
    // Files are uploaded when the backend accepts uploads, else named by path.
    const { attachmentUpload } = backendForBinding(binding, env);
    body = {
      source: sourceType(message),
      text: localInputText(thread, message, { attachmentUpload }),
      chatId: clean(binding.chatId),
      accountId: scopedRelayRemoteAccountId(binding),
      externalId: clean(message.clientMessageId || message.externalId || message.id),
      origin: await localInputOrigin(message, env),
    };
    result = await enqueueRemoteLocalThreadInput({ thread, message, body, bridge }, env, fetchImpl);
  } catch (error) {
    const code = errorCode(error);
    if (error?.bridgeDispatchRefused) {
      // Files the adapter already accepted stay staged there; no input was posted.
      return { failed: await settleFailed(thread, message, remote, `bridge_file_dispatch_refused:${code}`, env, { attachmentsTransmitted: Number(error.attachmentsTransmitted || 0) }) };
    }
    if (definiteRefusal(error)) return { failed: await settleFailed(thread, message, remote, `remote_runtime_refused:${code}`, env, { status: Number(error?.statusCode || 0) || null }) };
    if (expired) return { failed: await settleFailed(thread, message, remote, `remote_runtime_input_expired:${code}`, env) };
    return { held: await noteHeld(thread, message, remote, code, env) };
  }
  const remoteMessage = result?.message || {};
  const remoteMessageId = clean(remoteMessage.id || remoteMessage.messageId);
  if (!remoteMessageId) return { held: await noteHeld(thread, message, remote, "remote_runtime_unacknowledged", env) };
  const updated = await updateThreadMessage(thread.id, message.id, {
    remoteBackend: remote.backendId,
    remoteThreadId: remote.remoteThreadId,
    remoteMessageId,
    remoteInputKind: localInputKind,
    remoteRoutedAt: new Date(now).toISOString(),
    remoteForwardHeld: null,
    state: clean(remoteMessage.state) || "delivered",
    deliveryState: clean(remoteMessage.deliveryState) || "delivered",
    observedVia: clean(remoteMessage.observedVia) || "remote_runtime_forwarded",
    error: null,
  }, env, { expectedFields: { state: message.state } }).catch(() => null);
  if (updated) {
    await appendEvent({
      type: "remote_runtime_local_input_forwarded", threadId: thread.id, messageId: message.id, source: body.source,
      originRole: body.origin.role, remoteBackend: remote.backendId, remoteThreadId: remote.remoteThreadId, remoteMessageId,
      duplicate: result?.payload?.duplicate === true,
    }, env).catch(() => {});
  }
  return { forwarded: updated };
}
