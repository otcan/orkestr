// Replies to V2 timer turns on a thread delegated to the remote runtime.
//
// A V2 timer fires inside the remote runtime, so its reply has no relay-routed
// WhatsApp input to answer. V1 materializes a local parent for it (source
// "orkestr-v2-timer") and records a server event; the timer notification loop
// then delivers the imported reply to the thread's own bound chat through the
// same proof journal, route fence and uncertain rules as a V1 timer run, and
// reports the outcome back to V1 (`scoped-relay-delivery`) so the mirror
// acknowledgement settles the remote input. Proof chain: server event -> its
// materialized parent (bound to this remote thread) -> the imported final
// reply whose parentMessageId is that parent.
//
// Kept free of core imports: the standalone bridge's import graph stays closed.
import {notificationKey} from './whatsapp-timer-notification-proof.js';
import {FAST_TIMER_SOURCE_ID, decodeReplyEntry, encodeReplyEntry, needsYouReplyPart, validQuotedMessageId, replyEntrySendFields, scopedGroupReplyChunks, scopedReplyDeliveryType, scopedReplyHeader} from './whatsapp-scoped-group-formatting.js';

export const remoteTimerParentEvent = 'whatsapp_remote_timer_parent_materialized';
const remoteTimerParentSource = 'orkestr-v2-timer';
const finalPhases = new Set(['final', 'final_answer']);
const visible = m => !['hidden', 'internal', 'private'].includes(m.visibility) && m.signalMode !== 'record_only' && m.deliveryMode !== 'record_only' && m.notify !== false && m.notificationEligible !== false;
const pick = (...values) => values.map(v => String(v || '').trim()).find(Boolean) || '';

export function remoteTimerEventEligible(event, config, scope, since, now) {
  const at = Date.parse(event?.ts);
  return event?.type === remoteTimerParentEvent && event.ownerUserId === config.ownerUserId && scope.threads.has(event.target)
    && event.targetType === 'thread' && pick(event.messageId) && pick(event.remoteThreadId) && pick(event.remoteMessageId)
    && Number.isFinite(at) && at >= since && at <= now;
}

// The WhatsApp input a burst Quick reply quotes, or ''. V2 marks such a reply
// (`quoteSource`, imported as remoteQuoteSource) and names the adapter id of the
// input it answers (`sourceInputId` -> remoteOriginalInputId). That id is the
// remoteMessageId V1 recorded when it forwarded exactly one local relay input;
// `routedInput` maps that local message to the relay-routed WhatsApp message.
// Any missing link yields '' and the reply goes out unquoted.
export function quotedSourceInput({threadId, parent, answer, messages, remoteThreadId, routedInput}) {
  if (answer?.remoteQuoteSource !== true || answer.remoteLayer !== 'fast' || parent?.timerId !== FAST_TIMER_SOURCE_ID
      || typeof routedInput !== 'function') return '';
  const source = pick(answer.remoteOriginalInputId);
  if (!source) return '';
  const inputs = messages.filter(m => m.role === 'user' && m.remoteMessageId === source && m.remoteThreadId === remoteThreadId);
  if (inputs.length !== 1) return '';
  let id = '';
  try { id = pick(routedInput(threadId, inputs[0].id)); } catch { return ''; }
  return validQuotedMessageId(id) ? id : '';
}

// A Quick reply is only worth sending ahead of its Deep final. V2 exports a
// final only once that input's Quick has a definite transport decision: sent,
// or withdrawn after its short ordering wait (the V2 adapter then marks it
// superseded and never replays it). A Quick still unsent here when the final
// for the same input is in V1 was withdrawn, so it is dropped, never sent late
// (e.g. backlog flushed after a relay restart). Independently, a Quick older
// than QUICK_MAX_AGE_MS after its input no longer reads as a quick answer.
export const QUICK_MAX_AGE_MS = 120_000;
export function isQuickReply(parent, answer) {
  return parent?.timerId === FAST_TIMER_SOURCE_ID || answer?.remoteLayer === 'fast';
}
export function quickDropReason({parent, answer, messages, remoteThreadId, now}) {
  if (!isQuickReply(parent, answer)) return '';
  const source = pick(answer.remoteOriginalInputId);
  const inputs = source ? messages.filter(m => m?.role === 'user' && m.remoteMessageId === source && m.remoteThreadId === remoteThreadId) : [];
  if (source) {
    const inputIds = new Set(inputs.map(m => m.id));
    const final = messages.some(m => m && m.id !== answer.id && m.role === 'assistant' && m.state === 'completed' && finalPhases.has(m.phase)
      && m.remoteThreadId === remoteThreadId && m.remoteLayer !== 'fast' && m.parentMessageId !== parent.id
      && (m.remoteOriginalInputId === source || inputIds.has(m.parentMessageId)));
    if (final) return 'superseded_by_final';
  }
  const times = [answer.createdAt, parent?.createdAt, ...inputs.map(m => m.createdAt)].map(Date.parse).filter(Number.isFinite);
  if (times.length && now - Math.min(...times) > QUICK_MAX_AGE_MS) return 'quick_stale';
  return '';
}

// The thread is still delegated to the same remote thread the parent came from.
export function delegatedTo(thread, remoteThreadId) {
  const b = thread?.binding || {};
  if (String(b.connector || 'whatsapp').trim().toLowerCase() !== 'whatsapp') return false;
  if (b.remoteRuntimeEnabled === false || b.remoteRouterEnabled === false) return false;
  return Boolean(remoteThreadId) && pick(b.remoteThreadId, b.remoteRuntimeThreadId, b.delegatedThreadId) === remoteThreadId;
}

export function createRemoteTimerReplies({config, api, send, formatter, env, now, proofs, fence, scope, thread, runTtlMs, routedInput}) {
  const at = () => new Date(now()).toISOString();
  const report = (threadId, answer, body) => api(
    `/api/threads/${encodeURIComponent(threadId)}/messages/${encodeURIComponent(answer.id)}/scoped-relay-delivery`,
    {method: 'POST', body});
  // A definite non-send: tell V1 so the remote input settles, then close the run.
  async function close(threadId, event, answer, outcome, reason, state) {
    await report(threadId, answer, {outcome, reason});
    proofs.finish(event.messageId, state, at());
  }

  const chunkRows = baseId => { const rows = []; for (let i = 0; ; i++) { const row = proofs.get(baseId + ':' + i); if (!row) break; rows.push(row); } return rows; };
  // The thread's newest page merged over what this pass already read.
  async function latest(threadId, messages) {
    const page = await api(`/api/threads/${encodeURIComponent(threadId)}/messages?limit=200`);
    const all = new Map(messages.map(m => [m.id, m]));
    for (const m of page?.messages || []) all.set(m.id, m);
    return [...all.values()];
  }
  // Withdraws a superseded or stale Quick: unsent chunks are revoked (the
  // transport refuses a revoked proof) and V1 is told it was not sent. An
  // uncertain chunk stays unresolved; chunks already sent are still reported.
  async function dropQuick(threadId, event, parent, answer, messages, baseId) {
    const reason = quickDropReason({parent, answer, messages, remoteThreadId: event.remoteThreadId, now: now()});
    if (!reason) return false;
    const rows = chunkRows(baseId);
    if (rows.some(row => row.state === 'uncertain')) throw new Error('timer_notification_delivery_unresolved');
    for (const row of rows) if (row.state !== 'sent' && row.state !== 'revoked') proofs.mark(row.id, 'revoked');
    const sentIds = rows.filter(row => row.state === 'sent').map(row => row.id);
    if (sentIds.length) {
      await report(threadId, answer, {requestIds: sentIds, connectorMessageIds: proofs.receipts(sentIds), deliveredAt: at()});
      proofs.finish(event.messageId, 'delivered', at());
    } else await close(threadId, event, answer, 'suppressed', reason, 'superseded');
    return true;
  }

  async function deliver(threadId, t, event, messages, since) {
    const chatId = scope.threads.get(threadId);
    if (!delegatedTo(t, event.remoteThreadId)) { proofs.finish(event.messageId, 'ineligible', at()); return 0; }
    const parent = messages.find(m => m.id === event.messageId);
    const parentAt = Date.parse(parent?.createdAt);
    if (!parent || parent.role !== 'user' || parent.source !== remoteTimerParentSource || parent.remoteThreadId !== event.remoteThreadId
        || parent.remoteMessageId !== event.remoteMessageId || !Number.isFinite(parentAt) || parentAt < since || parentAt > now()) {
      proofs.finish(event.messageId, 'unverified', at()); return 0;
    }
    const answer = messages.filter(m => m.parentMessageId === parent.id && m.role === 'assistant' && m.state === 'completed'
        && finalPhases.has(m.phase) && pick(m.remoteMessageId) && m.remoteThreadId === event.remoteThreadId && (!m.chatId || m.chatId === chatId))
      .sort((a, b) => Number(a.cursor || 0) - Number(b.cursor || 0)).at(-1);
    if (!answer) {
      if (now() - Date.parse(event.ts) > runTtlMs) proofs.finish(event.messageId, 'expired', at());
      return 0;
    }
    // V1's acknowledgement loop reports an exact NO_REPLY itself.
    if (String(answer.text || '').trim() === 'NO_REPLY') { proofs.finish(event.messageId, 'no_reply', at()); return 0; }
    if (answer.deliveryState === 'delivered') { proofs.finish(event.messageId, 'delivered', at()); return 0; }
    const baseId = 'timer:' + notificationKey([threadId, event.messageId]);
    const prior = proofs.get(baseId + ':0');
    const quick = isQuickReply(parent, answer);
    const work = parent.timerId === 'work-status' || event.timerSourceId === 'work-status' || answer.remoteWorkDeadline !== undefined;
    // Checked on every pass, so also for a Quick prepared before a restart.
    if (quick && await dropQuick(threadId, event, parent, answer, messages, baseId)) return 0;
    let chunks;
    if (prior) {
      if (!work && prior.state === 'uncertain') throw new Error('timer_notification_delivery_unresolved');
      chunks = [];
      for (let i = 0; ; i++) { const row = proofs.get(baseId + ':' + i); if (!row) break; chunks.push(row.text); }
    } else {
      const answerAt = Date.parse(answer.createdAt);
      if (t.binding.mirrorReplies === false) { await close(threadId, event, answer, 'suppressed', 'mirror_replies_disabled', 'suppressed'); return 0; }
      if (!visible(answer) || !String(answer.text || '').trim()) { await close(threadId, event, answer, 'suppressed', 'not_visible', 'suppressed'); return 0; }
      if (!Number.isFinite(answerAt) || answerAt > now() || now() - answerAt > scope.maxAgeMs)
        { await close(threadId, event, answer, 'suppressed', 'expired', 'expired'); return 0; }
      let current = t;
      try { const {quota} = await api(`/api/quota/providers?ownerUserId=${encodeURIComponent(config.ownerUserId)}`, {timeoutMs: 1000}); if (quota) current = {...current, whatsAppDebugProviderQuota: quota}; } catch {}
      const label = {label: String(parent.text || '').replace(/^Scheduled timer:\s*/, ''), timerId: parent.timerId, postAuthor: parent.postAuthor};
      const header = scopedReplyHeader(label);
      // Only an operator/system post is a notice; timer answers, coordinator
      // posts and web answers are finals and status lines updates, each with
      // its agent line (ORK-819: "router_update" made every one a notice).
      chunks = scopedGroupReplyChunks({text: header ? `${header}\n${answer.text}` : answer.text, message: {...answer, chatId}, thread: current, messages, config, formatter, env, deliveryType: scopedReplyDeliveryType(label)});
      proofs.prepareBatch(chunks.map((entry, i) => ({id: baseId + ':' + i, threadId, chatId, timerId: pick(parent.timerId, event.timerSourceId, 'v2-timer'),
        parentId: parent.id, answerId: answer.id, text: encodeReplyEntry(entry), createdAt: answer.createdAt, runAt: event.ts,
        expiresAt: new Date(answerAt + scope.maxAgeMs).toISOString()})));
    }
    // Presentation only: the proof and journal authorize text and parent, never
    // the quote, and the transport drops a quote outside this chat.
    const quotedMessageId = quotedSourceInput({threadId, parent, answer, messages, remoteThreadId: event.remoteThreadId, routedInput});
    let sent = 0;
    for (let i = 0; i < chunks.length; i++) {
      const id = baseId + ':' + i, row = proofs.get(id);
      if (row.state === 'sent' || row.state === 'revoked') continue;
      const recoverWork = () => {
        if (!work) return false;
        const prior = fence.confirmation({id, hash:notificationKey([chatId,row.text,parent.id])});
        if (!prior) return false;
        proofs.confirmWork(id, [prior.providerId], prior.deliveredAt);
        return true;
      };
      // The transport can commit before the timer proof journal. A read
      // never resends, including after withdrawal, restart or expiry.
      if (recoverWork()) continue;
      if (row.state === 'uncertain') throw new Error('timer_notification_delivery_unresolved');
      if (Date.parse(row.expires_at) < now()) { proofs.mark(id, 'revoked'); continue; }
      if (!delegatedTo(await thread(threadId), event.remoteThreadId)) { proofs.mark(id, 'revoked'); continue; }
      if (work) {
        const deadline = Number(answer.remoteWorkDeadline);
        const valid = parent.timerId === 'work-status' && Number.isSafeInteger(deadline)
          && deadline > now() && deadline <= now() + 300000;
        const permission = valid && await api(
          `/api/threads/${encodeURIComponent(threadId)}/messages/${encodeURIComponent(answer.id)}/scoped-work-admission`,
          {method:'POST', body:{}});
        if (!permission || permission.ok !== true || permission.allowed !== true
            || permission.threadId !== threadId || permission.messageId !== answer.id || deadline <= now()) {
          proofs.mark(id, 'revoked'); continue;
        }
      }
      fence.assertActive(config.routeControl.routeId);
      // Send time: the newest messages, so a final imported since this pass
      // began still withdraws the Quick.
      if (quick && await dropQuick(threadId, event, parent, answer, await latest(threadId, messages), baseId)) return sent;
      try {
        const fields = replyEntrySendFields(row.text);
        const r = await send({chatId, requestId: id, notificationId: id, parentId: parent.id, ...fields,
          ...(i === 0 && quotedMessageId && fields.text !== undefined ? {quotedMessageId} : {})});
        if (r.ok !== true || !r.ids?.length) throw new Error('unconfirmed');
        if (work) { if (!recoverWork()) throw new Error('work_delivery_receipt_missing'); }
        else { proofs.mark(id, 'sent'); proofs.receipt(id, r.ids); }
        sent++;
      } catch (error) {
        if (error?.definitive === true) {
          // Rejected before dispatch: nothing reached the provider.
          proofs.mark(id, 'revoked');
          if (work && chunkRows(baseId).some(part => part.state === 'sent')) {
            for (const part of chunkRows(baseId)) if (part.state === 'prepared') proofs.mark(part.id, 'revoked');
            break; // report real receipts, never retry a partial send as an unsent notice
          }
          await close(threadId, event, answer, 'failed', 'send_rejected', 'rejected');
          throw new Error('timer_notification_send_rejected');
        }
        const recovered = fence.unknown({id, hash: notificationKey([chatId, row.text, parent.id]), route: config.routeControl.routeId});
        if (recovered.providerId) {
          if (work) { if (!recoverWork()) throw new Error('work_delivery_receipt_missing'); }
          else { proofs.mark(id, 'sent'); proofs.receipt(id, [recovered.providerId]); }
          sent++;
        }
        else { proofs.mark(id, 'uncertain'); throw new Error('timer_notification_delivery_unresolved'); }
      }
    }
    // Report the confirmed send; a failed report retries next tick without resending.
    const requestIds = chunks.map((_, i) => baseId + ':' + i).filter(id => proofs.get(id)?.state === 'sent');
    if (!requestIds.length) { await close(threadId, event, answer, 'suppressed', 'expired', 'expired'); return sent; }
    const part = needsYouReplyPart(requestIds.map(id => decodeReplyEntry(proofs.get(id).text)), answer.text, answer.remoteLedgerFooter);
    const footer = part === null ? {} : {footerMessageIds: part < 0 ? [] : proofs.receipts([requestIds[part]])};
    const deliveredAt = work ? proofs.workSentAt(requestIds.at(-1)) : at();
    if (!deliveredAt) throw new Error('work_delivery_receipt_missing');
    await report(threadId, answer, {requestIds, connectorMessageIds: proofs.receipts(requestIds), ...footer, deliveredAt});
    proofs.finish(event.messageId, 'delivered', at());
    return sent;
  }
  return {deliver};
}
