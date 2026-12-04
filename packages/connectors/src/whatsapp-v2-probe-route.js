import {DatabaseSync} from 'node:sqlite';
import {createKeyedSerial} from './scoped-relay-serial.js';
import {SCOPED_SEND_MAX_TEXT_LENGTH} from './whatsapp-scoped-group-formatting.js';
import {createTimerNotificationProofStore, notificationKey} from './whatsapp-timer-notification-proof.js';

const fail = code => { throw new Error(`v2_probe_${code}`); };
const validId = value => typeof value === 'string' && /^[a-zA-Z0-9._:-]{1,256}$/.test(value);
const validPrincipal = value => validId(value) || /^\d+@(c\.us|lid)$/.test(value || '');
const maxTimerProofAge = 15 * 60 * 1000;
const iso = ms => new Date(ms).toISOString();
const prefixedNonce = /^\[Orkestr health probe\] automated WhatsApp check, please reply: pong #[0-9a-f]{8}$/;

// One text input and one native calendar occurrence. The input source is the
// existing authenticated transport journal. Only its owner rows are eligible.
// All sends use the existing scoped worker's durable provider receipt contract.
export function createV2ProbeRoute({partition, plan, inbox, adapter, send, proofs, now = Date.now}) {
  const {chatId, threadId, name} = partition.group;
  if (!validId(plan.accountId) || !validPrincipal(plan.ownerPrincipal)
      || !validId(plan.timerNamespace) || !prefixedNonce.test(plan.inputText)
      || typeof name !== 'string' || /[\]\r\n]/.test(name) || name.length > 256
      || !partition.native) fail('route_configuration_invalid');

  const serial = createKeyedSerial();
  const inputs = inbox.prepare(`SELECT i.id, i.body FROM group_input i
    LEFT JOIN group_input_author a ON a.id=i.id
    LEFT JOIN group_input_media m ON m.id=i.id
    WHERE i.chat_id=? AND i.body=? AND i.created_at>? AND i.created_at<=?
      AND a.id IS NULL AND m.id IS NULL ORDER BY i.created_at LIMIT 2`);
  const ambiguousSend = inbox.prepare("SELECT 1 FROM group_send WHERE chat_id=? AND state IN ('sending','uncertain') LIMIT 1");
  const sendReceipt = inbox.prepare('SELECT hash,state,provider_id FROM group_send WHERE id=? AND chat_id=? AND parent_id=?');
  const owner = plan.ownerPrincipal;
  const idFor = input => 'wa-probe:' + notificationKey([chatId, input.id]);
  const timerScope = notificationKey([threadId, chatId, plan.timerNamespace]);

  function prepareTimerProof(parent, final, request) {
    const runAt = Date.parse(parent.createdAt);
    if (!Number.isFinite(runAt) || runAt < partition.active || runAt > now() || now() - runAt >= maxTimerProofAge)
      fail('timer_timestamp_refused');
    const proof = proofs.prepare({id: request.requestId, threadId, chatId, timerId: plan.timerNamespace,
      parentId: request.parentId, answerId: final.id, text: request.text, createdAt: iso(runAt), runAt: iso(runAt),
      expiresAt: iso(runAt + maxTimerProofAge)});
    if (proof.chat_id !== chatId || proof.thread_id !== threadId
        || proof.text !== request.text || proof.parent_id !== request.parentId || proof.answer_id !== final.id
        || proof.timer_id !== plan.timerNamespace || !['sent', 'prepared'].includes(proof.state))
      fail('timer_proof_conflict');
  }

  async function providerReceipt(parent, final, request, timer) {
    const existing = sendReceipt.get(request.requestId, chatId, request.parentId);
    if (existing) {
      // The scoped worker hashes the destination, exact text and parent.
      // A late mirror ack can reuse a known provider ID after the timer's
      // send window expires. A new send still requires a fresh proof.
      if (existing.hash !== notificationKey([chatId, request.text, request.parentId])) fail('sender_receipt_conflict');
      if (existing.state !== 'sent') fail('delivery_unresolved');
      return existing.provider_id;
    }
    if (timer) {
      prepareTimerProof(parent, final, request);
      request.notificationId = request.requestId;
    }
    const result = await send(request);
    if (result?.ok !== true || !Array.isArray(result.ids) || result.ids.length !== 1) fail('unconfirmed_sender_receipt');
    return result.ids[0];
  }

  async function sendFinal(parent, final, parentId, timer) {
    const text = final.text;
    if (typeof text !== 'string' || !text.trim() || text.length > SCOPED_SEND_MAX_TEXT_LENGTH
        || final.kind === 'notice' || final.kind === 'progress' || final.attachments?.length) fail('unsupported_final');
    const silent = final.noReply === true;
    if (silent !== (text.trim() === 'NO_REPLY')) fail('silent_final_mismatch');
    const requestId = 'v2-probe:' + notificationKey([threadId, final.id]);
    if (timer && !proofs.claimProbeTimer(timerScope, parentId)) fail('timer_occurrence_conflict');
    let ids = [];
    if (!silent) {
      const providerId = await providerReceipt(parent, final, {chatId, requestId, parentId, text}, timer);
      if (typeof providerId !== 'string' || !providerId || providerId.length > 256 || providerId.startsWith('summary:'))
        fail('unconfirmed_sender_receipt');
      ids = [providerId];
      if (timer) proofs.mark(requestId, 'sent');
    }
    const result = await adapter('POST', 'mirror-acks', {remoteMessageId: final.id, parentPublicMessageId: parent.publicMessageId,
      localMessageId: final.id, publicThreadId: threadId, outcome: silent ? 'no_reply' : 'delivered',
      outboxJobId: requestId, connectorMessageIds: ids});
    if (result?.ok !== true) fail('ack_unconfirmed');
    return {exportId: final.id, timer, duplicate: result.duplicate === true, ids};
  }

  return {
    tick() {
      return serial('probe', async () => {
        if (partition.active > now()) return {ready: false, receipts: []};
        if (ambiguousSend.get(chatId)) fail('delivery_unresolved');
        const [input, another] = inputs.all(chatId, plan.inputText, iso(partition.active), iso(now()));
        if (another) fail('ambiguous_input');
        let admitted = null;
        if (input) {
          const result = await adapter('POST', 'input', {text: `[WhatsApp: ${name}]\n\n${input.body}`,
            publicMessageId: idFor(input), externalId: input.id, publicThreadId: threadId,
            accountId: plan.accountId, chatId, connector: 'whatsapp', source: 'whatsapp_inbound', role: 'user',
            from: owner, senderParticipantId: owner, senderTrustLevel: 'owner', senderEffectiveRole: 'owner',
            externalPrincipal: {connector: 'whatsapp', accountId: plan.accountId, chatId, threadId,
              senderId: owner, participantId: owner}});
          if (result?.ok !== true || !validId(result.message?.id)) fail('intake_unconfirmed');
          admitted = {id: result.message.id, duplicate: result.duplicate === true};
        }

        const page = await adapter('GET', 'messages');
        if (!Array.isArray(page?.messages) || page.truncated) fail('export_listing_incomplete');
        const parents = new Map(page.messages.filter(row => row.role === 'user'
          && row.publicThreadId === threadId && row.chatId === chatId && row.accountId === plan.accountId)
          .map(row => [row.id, row]));
        const work = [];
        for (const final of page.messages.filter(row => row.role === 'assistant')) {
          const parent = parents.get(final.parentMessageId);
          if (!parent || !validId(final.id) || final.phase !== 'final_answer' || final.state !== 'completed'
              || final.source !== 'rust-v2-pilot') fail('export_scope');
          const timer = parent.origin === 'timer' && parent.source === 'orkestr-v2-timer'
            && parent.timerNamespace === plan.timerNamespace && parent.timerSourceId === plan.timerNamespace && !parent.postAuthor;
          const inbound = input && parent.id === admitted.id && parent.publicMessageId === idFor(input)
            && parent.source === 'whatsapp_inbound' && !parent.origin;
          if ((!timer && !inbound) || work.some(job => job.timer === timer)) fail('export_scope');
          work.push({parent, final, parentId: timer ? parent.publicMessageId : input.id, timer});
        }
        // Scope-check the whole page before any provider send. The ledger may
        // still return the same export after a send or mirror-ack timeout.
        const receipts = [];
        for (const job of work) receipts.push(await sendFinal(job.parent, job.final, job.parentId, job.timer));
        return {ready: true, admitted, receipts};
      });
    },
  };
}

export function connectV2ProbeAdapter({port, remoteThreadId, bearer}) {
  if (!Number.isInteger(port) || port < 1 || port > 65535
      || !/^[0-9a-f-]{36}$/.test(remoteThreadId || '') || typeof bearer !== 'string' || !bearer.trim()) fail('adapter_configuration_invalid');
  const base = `http://127.0.0.1:${port}/threads/${remoteThreadId}/`;
  return async (method, action, body) => {
    const allowed = method === 'GET' ? ['health', 'messages'] : method === 'POST' ? ['input', 'mirror-acks'] : [];
    if (!allowed.includes(action)) fail('adapter_request_scope');
    const response = await fetch(base + action, {method, redirect: 'error', signal: AbortSignal.timeout(5000),
      headers: {authorization: 'Bearer ' + bearer, 'content-type': 'application/json'},
      ...(body === undefined ? {} : {body: JSON.stringify(body)})});
    if (!response.ok) fail('adapter_http_' + response.status);
    return response.json();
  };
}

export async function v2ProbeDrained({adapter, inbox, chatId}) {
  const health = await adapter('GET', 'health');
  if (health?.enabled !== true || health.outstandingInputs !== 0 || health.pendingExports !== 0
      || health.uncertainDeliveries !== 0 || health.stalledInputs !== 0) return false;
  return !inbox.prepare("SELECT 1 FROM group_send WHERE chat_id=? AND state IN ('sending','uncertain') LIMIT 1").get(chatId);
}

export function openV2ProbeRoute({config, plan, partition, adapter, send}) {
  const inbox = new DatabaseSync(config.journalPath, {readOnly: true});
  let proofs;
  try {
    proofs = createTimerNotificationProofStore({path: config.timerNotifications.proofDbPath});
    return {...createV2ProbeRoute({partition, plan, inbox, adapter, send, proofs}),
      close() {proofs.close(); inbox.close();}};
  } catch (error) {
    proofs?.close();
    inbox.close();
    throw error;
  }
}
