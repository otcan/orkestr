// Conversation-scoped routes for the synthetic workspace API.
import { liveAnswerApi } from './headless-live-answer.mjs';
import { agentAttachmentApi, markedPayload } from './headless-agent-attachments.mjs';
import { workspaceFilesApi } from './headless-workspace-files-mock.mjs';
import { A, B, C, LIMITS, V1_GROUP, body, json, missing, names, uuid } from './headless-workspace-fixtures.mjs';

async function intake(state, req, res, id) {
  if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
  const input = JSON.parse(await body(req));
  let receipt = state.intake[input.client_message_id];
  if (!receipt) {
    const earlierReplies = id === C && state.anchoredQuestion ? (state.silentReplies ? 28 : 25) : 0;
    const sequence = Math.max(earlierReplies, ...state.messages[id].map(message => message.sequence)) + 1;
    const n = 400 + Object.keys(state.intake).length * 2;
    receipt = { conversation: id, request: input.client_message_id, message_id: uuid(n), event_id: uuid(n + 1), sequence, status: 'accepted' };
    if (state.coordinatorIntake === id && input.owner_input_source === 'web_composer') {
      receipt.disposition = 'coordinator_attached';
    }
    state.intake[input.client_message_id] = receipt;
    const original = state.messages[id].find(message => message.message_id === input.reply_to?.message_id);
    const quote = original && {
      message_id: original.message_id, author: original.actor_kind, sent_at: null,
      text: original.text, is_own_reply: false, unavailable: false,
    };
    const text = quote
      ? `[Replying to your message: "${quote.text}"] [quoted message id: ${quote.message_id}]\n\n${input.text}`
      : input.text;
    state.messages[id].push({
      message_id: receipt.message_id, sequence, actor_kind: 'owner', text,
      ...(quote ? { reply_to: quote } : {}),
      ...(receipt.disposition ? { origin: receipt.disposition } : {}),
    });
  }
  state.intakePosts.push({ conversation: id, ...input });
  // Admitted, but the answer is lost: the client must retry with the same key.
  if (state.intakeLoseNext) { state.intakeLoseNext = false; return json(res, 504, { code: 'unavailable', message: 'Synthetic lost answer' }); }
  const { conversation, request, ...wire } = receipt;
  return json(res, 202, wire);
}

// The server's revision contract, enough for the chat to show its effect.
async function revisions(state, req, res, id, target) {
  const rows = state.messages[id], row = rows.find(m => m.message_id === target);
  if (!row) return missing(res);
  state.revisionHistory ??= {};
  const history = state.revisionHistory[target] ??= [];
  if (req.method === 'GET') return json(res, 200, { conversation_id: id, message_id: target, original_text: row.text, revisions: history });
  if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
  const request = JSON.parse(await body(req));
  (state.revisionPosts ??= []).push({ conversation: id, target, ...request });
  if (state.revisionRefuse) return json(res, 403, { code: 'not_owner_message', message: 'Only your own messages can be edited or deleted' });
  const revision = history.length + 1, sequence = Math.max(...rows.map(m => m.sequence)) + 1, n = 9500 + rows.length * 2;
  const change = { revision, kind: request.kind, ...(request.text ? { text: request.text } : {}), source: 'web', revised_at_ms: 1 };
  history.push({ revision_id: uuid(n + 900), revision, kind: request.kind, ...(request.text ? { text: request.text } : {}), source: 'web', notice_message_id: uuid(n), agent_notified: true, agent_saw_earlier_text: true, created_at_ms: 1 });
  row.revisions = { can_revise: request.kind === 'edit', latest: change };
  rows.push({ message_id: uuid(n), sequence, actor_kind: 'owner', origin: 'revision', text: '[Message corrected] synthetic notice',
    revisions: { can_revise: false, notice_for: { target_message_id: target, change, agent_notified: true, agent_saw_earlier_text: true } } });
  return json(res, 201, { revision_id: uuid(n + 900), conversation_id: id, message_id: target, revision, kind: request.kind, notice_message_id: uuid(n),
    notice_event_id: uuid(n + 1), notice_sequence: sequence, agent_notified: true, agent_saw_earlier_text: true, created_at_ms: 1, duplicate: false });
}

async function admit(state, req, res, id) {
  if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
  const request = JSON.parse(await body(req));
  state.windowPosts.push(request);
  if (state.windowDelayMs) await new Promise(resolve => setTimeout(resolve, state.windowDelayMs));
  if (state.windowMode === 'uncertain') return json(res, 503, { code: 'unavailable', message: 'Synthetic uncertainty' });
  const join = request.window_id !== null;
  const status = { window_id: join ? request.window_id : uuid(500 + state.windowPosts.length), conversation_id: id,
    generation: join ? request.expected_generation : request.expected_generation + 1, state: 'active',
    input_message_id: request.input_message_id, input_event_id: request.input_event_id, predecessor_window_id: null,
    opened_at_ms: 1000, work_deadline_ms: 871000, expires_at_ms: 901000, limits: LIMITS };
  state.window[id] = status;
  return json(res, 201, { status, input_message_id: request.input_message_id, input_event_id: request.input_event_id,
    input_request_key: request.input_request_key, request_key: request.request_key, duplicate: false });
}

// Synthetic live map: one live view with a running agent, one idle view, one delegated to B.
// The text of Queued errands' answer `payload`, or null.
function answerPayload(state, payload) {
  const n = Number(payload.slice(-4)) - 7300;
  const markers = { 26: '  NO_REPLY\n', 27: '`NO_REPLY`', 28: 'Why does NO_REPLY appear?' };
  if (n < 1 || n > (state.silentReplies ? 28 : 25) || payload !== uuid(7300 + n)) return null;
  const question = state.anchoredQuestion?.answer === n ? state.anchoredQuestion.text : undefined;
  return { payload_id: payload, conversation_id: C, run_id: uuid(7000 + n), text: question ?? markers[n] ?? `Synthetic answer ${n}` };
}

export async function conversationApi(state, req, res, url) {
  const path = url.pathname, q = url.searchParams;
  const m = /^\/api\/v2\/conversations\/([0-9a-f-]{36})(\/.*)?$/.exec(path);
  if (!m || !names[m[1]]) return missing(res);
  const [, id, rest = ''] = m;
  if (state.live?.conversation === id && await liveAnswerApi(state, req, res, rest, { json, q })) return;
  if (state.agentAttachments === id && agentAttachmentApi(state, req, res, rest, { json })) return;
  if (await workspaceFilesApi(state, req, res, id, rest, q, { json, A })) return;
  if (rest === '/intelligence' && req.method === 'GET') {
    const role = (configured, steer, max) => ({ configured, available: false, stop: configured,
      steer: configured && steer, accept: configured, max_parallel: configured ? max : 0 });
    return json(res, 200, { schema_version: 1, conversation_id: id,
      deep: role(true, true, 1), fast: role(state.fastConversation === id, false, 1), worker: role(true, false, 4) });
  }
  if (rest === '' && req.method === 'GET') {
    const after = Number(q.get('after') ?? 0), rows = state.messages[id].filter(x => x.sequence > after);
    const last = Math.max(0, ...state.messages[id].map(x => x.sequence));
    return json(res, 200, { conversation_id: id, scope: { kind: 'global' }, messages: rows, last_sequence: last, next_cursor: null });
  }
  // Accepted answers: Queued errands has 25 (more than one 20-row page), so
  // the chat must follow the pages to show the newest answer.
  if (rest === '/accepted-results' && req.method === 'GET') {
    const after = Number(q.get('after_sequence') ?? 0), limit = Number(q.get('limit') ?? 20);
    const all = id === C ? Array.from({ length: state.silentReplies ? 28 : 25 }, (_, i) => ({ run_id: uuid(7001 + i), completion_event_id: uuid(7101 + i),
      acceptance_event_id: uuid(7201 + i), acceptance_sequence: i + 1, payload_id: uuid(7301 + i), payload_removed: false, auto_accepted: true })) : [];
    const rows = all.filter(r => r.acceptance_sequence > after).slice(0, limit);
    const more = all.some(r => r.acceptance_sequence > (rows.at(-1)?.acceptance_sequence ?? after));
    return json(res, 200, { conversation_id: id, results: rows, next_after_sequence: more ? rows.at(-1).acceptance_sequence : null });
  }
  // Answer texts, one at a time or several in one read (ORK-797).
  const answer = /^\/payloads\/([0-9a-f-]{36})$/.exec(rest);
  if ((answer || rest === '/payloads') && req.method === 'GET' && id === C && state.payloadBusy > 0) {
    state.payloadBusy -= 1;
    return json(res, 503, { code: 'store_unavailable', message: 'Payload unavailable', request_id: 'synthetic', retryable: true });
  }
  if (answer && req.method === 'GET' && id === C) {
    const payload = answerPayload(state, answer[1]);
    if (payload) return json(res, 200, payload);
  }
  if (rest === '/payloads' && req.method === 'GET') {
    const ids = (q.get('ids') ?? '').split(',');
    if (ids.length < 1 || ids.length > 50 || ids.some(p => !/^[0-9a-f-]{36}$/.test(p)) || new Set(ids).size !== ids.length)
      return json(res, 400, { code: 'invalid_id', message: 'Invalid payload identity', request_id: 'synthetic', retryable: false });
    const payloads = id === C ? ids.map(p => markedPayload(state, id, p) ?? answerPayload(state, p)).filter(Boolean) : [];
    return json(res, 200, { conversation_id: id, payloads });
  }
  if (rest === '/events') {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' });
    res.write(': synthetic keep-alive\n\n');
    return;
  }
  if (rest === '/archived-history' && req.method === 'GET') {
    if (id !== A) return json(res, 200, { conversation_id: id, entries: [], next_after: null });
    const after = Number(q.get('after')), limit = Number(q.get('limit'));
    const rows = state.archived.filter(x => x.archive_sequence > after).slice(0, limit);
    const more = state.archived.some(x => x.archive_sequence > (rows.at(-1)?.archive_sequence ?? after));
    return json(res, 200, { conversation_id: id, entries: rows, next_after: more ? rows.at(-1).archive_sequence : null });
  }
  // Message times: the first native message has a fixed past time (Berlin summer).
  if (rest === '/message-times' && req.method === 'GET') {
    const after = Number(q.get('after') ?? 0);
    const times = state.messages[id].filter(m => m.sequence > after).map(m => ({ sequence: m.sequence, kind: 'input',
      at_ms: m.sequence === 1 ? Date.parse('2025-07-01T14:42:05Z') : Date.now(), receipts: [] }));
    return json(res, 200, { conversation_id: id, times, next_after: null });
  }
  // Conversation posts: none in the synthetic workspace.
  if (rest === '/posts' && req.method === 'GET') return json(res, 200, { conversation_id: id, posts: id === C && state.silentReplies ? [
    { id: uuid(7401), conversation_id: id, request_key: 'synthetic-post', author: 'coordinator', label: 'Coordinator', provider: null, model: null,
      text: 'Synthetic post after a suppressed reply', after_sequence: 26, created_ms: 1000, delivered_ms: 2000 }] : [] });
  // V1 workers of the linked V1 thread (Research notes only): one working
  // worker, one nested idle worker and one retired worker.
  if (rest === '/v1-workers' && req.method === 'GET') {
    const now = Date.now();
    const worker = (n, parent, depth, state, extra = {}) => ({ thread_id: `worker-${V1_GROUP}-000${n}`, name: `Synthetic V1 worker ${n}`,
      parent_thread_id: parent, depth, state, last_activity_ms: now - n * 60000, preview: null, openable: state !== 'retired', conversation_id: null, ...extra });
    return json(res, 200, { schema_version: 1, observed_at_ms: now, conversation_id: id, v1_thread_id: id === B ? V1_GROUP : null,
      v1_status: 'ready', retired: id === B ? 1 : 0, truncated: false, workers: id !== B ? [] : [
        worker(1, V1_GROUP, 1, 'working', { preview: { author: 'assistant', text: 'Synthetic V1 worker progress' } }),
        worker(2, `worker-${V1_GROUP}-0001`, 2, 'idle'),
        worker(3, V1_GROUP, 1, 'retired'),
      ] });
  }
  if (rest === '/execution' && req.method === 'GET') {
    const set = state.execution?.[id];
    if (set === 'unavailable') return json(res, 503, { code: 'synthetic_unavailable', message: 'Synthetic status unavailable.' });
    if (set) return json(res, 200, { schema_version: 1, conversation_id: id, observed_at_ms: Date.now(), queue_age_ms: null, progress: null, resources: null, ...set });
    if (id !== B) { res.writeHead(204, { 'cache-control': 'no-store' }); return res.end(); }
    return json(res, 200, { schema_version: 1, conversation_id: B, run_id: uuid(204), revision: 3, observed_at_ms: Date.now(), phase: 'running',
      queue_age_ms: null, progress: null, resources: null, capabilities: { stop: true, steer: true } });
  }
  if (rest === '/settings/models' && req.method === 'GET') return state.catalogUnavailable
    ? json(res, 503, { code: 'model_catalog_unavailable', message: 'Codex model catalog unavailable' })
    : json(res, 200, { models: [
    { id: 'synthetic-model', efforts: ['medium', 'high'] },
    { id: 'synthetic-next-model', efforts: ['high', 'xhigh'] },
  ] });
  if (rest === '/ledger/system-limits' && req.method === 'GET') {
    const defaults = { per_hour: 6, per_day: 24, max_hops: 3 };
    return json(res, 200, { limits: defaults, overridden: false, defaults });
  }
  if (rest === '/settings' && req.method === 'GET') {
    const { default_model, ...settings } = state.settings;
    const includeDefault = q.get('include_default_model') === 'true';
    return json(res, 200, { ...settings, conversation_id: id, default_model: includeDefault ? default_model : undefined });
  }
  if (rest === '/fast/settings' && req.method === 'GET') return json(res, 200, { ...state.fastSettings, conversation_id: id });
  if (rest === '/fast/settings' && req.method === 'PUT') {
    const update = JSON.parse(await body(req)); state.fastSettingsPuts.push(update);
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    if (update.expected_revision !== state.fastSettings.revision) return json(res, 409, { code: 'fast_settings_revision_mismatch', message: 'Fast settings changed elsewhere.' });
    const { expected_revision, parallel_replies = state.fastSettings.parallel_replies, ...fields } = update;
    state.fastSettings = { ...state.fastSettings, ...fields, parallel_replies, revision: state.fastSettings.revision + 1, updated_at_ms: Date.now() };
    return json(res, 200, { ...state.fastSettings, conversation_id: id });
  }
  if (rest === '/settings' && req.method === 'PUT') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const update = JSON.parse(await body(req)); state.settingsPuts.push(update);
    if (update.expected_revision !== state.settings.revision) return json(res, 409, { code: 'settings_revision_conflict', message: 'Settings changed elsewhere.' });
    const { expected_revision, ...fields } = update;
    state.settings = { ...state.settings, ...fields, revision: state.settings.revision + 1 };
    return json(res, 200, state.settings);
  }
  const deskAction = /^\/desktops\/synthetic-desk\/(acquire|release|reset)$/.exec(rest);
  if(deskAction && req.method==='POST') {
    if(req.headers['x-orkestr-csrf']!=='synthetic-csrf')return json(res,403,{code:'csrf',message:'CSRF required'});
    const request=JSON.parse(await body(req)), action=deskAction[1];
    state.desktopActions.push({action,conversation:id,...request});
    if(action==='acquire') {
      state.deskReserved=true;
      return json(res,201,{fencing_token:'synthetic-fence-token',lease:{conversation_id:id,desktop_slug:'synthetic-desk',v1_thread_id:'synthetic-thread',v1_lease_id:'lease-1',fencing_version:1,state:'active',expires_at:null,acquired_at_ms:1,heartbeat_at_ms:2,ended_at_ms:null,end_reason:null}});
    }
    if(request.fencing_token!=='synthetic-fence-token'||!state.deskReserved)return json(res,409,{code:'lost',message:'Reservation lost'});
    if(action==='reset'&&request.confirm!==true)return json(res,400,{code:'confirmation',message:'Confirmation required'});
    if(action==='release')state.deskReserved=false;
    return json(res,200,{ok:true});
  }
  if (rest === '/desktops/synthetic-desk/open' && req.method === 'POST') {
    const request = JSON.parse(await body(req));
    if (Object.keys(request).length || req.headers['x-orkestr-csrf'] !== 'synthetic-csrf')
      return json(res, 403, {code:'desktop_open_denied',message:'Synthetic desktop owner verification failed.'});
    return json(res, 200, {url:'https://desktop.example.test/desktop-share/synthetic?key=fixture',challenge_required:true});
  }
  if (rest === '/desktops' && req.method === 'GET') return json(res, 200, { schema_version: 1, conversation_id: id, shared_with_all_chats: state.deskSharing.share_all_desks,
    binding: state.desktopBindings[id] ?? { schema_version: 1, conversation_id: id, revision: 1, v1_thread_id: 'synthetic-thread', desktop_slugs: ['synthetic-desk'], grant_issued: false, grant_generation: 0 },
    leases: [{ conversation_id: id, desktop_slug: 'synthetic-desk', v1_thread_id: 'synthetic-thread', v1_lease_id: 'lease-1', fencing_version: 1,
      state: 'active', expires_at: '2026-01-01T00:10:00Z', acquired_at_ms: 1, heartbeat_at_ms: 2, ended_at_ms: null, end_reason: null }] });
  if (rest === '/desktop-binding' && req.method === 'PUT') {
    const request = JSON.parse(await body(req)); state.bindingPuts.push(request);
    state.desktopBindings[id] = { schema_version: 1, conversation_id: id, revision: request.expected_revision + 1, v1_thread_id: request.v1_thread_id,
      desktop_slugs: request.desktop_slugs, grant_issued: false, grant_generation: 0 };
    return json(res, 200, state.desktopBindings[id]);
  }
  if (rest === '/timers' && req.method === 'GET') return json(res, 200, { conversation_id: id, pause_until_ms: id === A ? state.chatTimerPause : null,
    pause_until_local: state.chatTimerPause ? 'Thu 22 Oct 09:00 CEST' : null, digests: id !== A ? [] : [
      { id: uuid(711), namespace: uuid(702), slot_ms: 1000, text: 'Digest: Synthetic triage - 3 quiet runs since the last digest.\nNothing new in 3 runs.', item_count: 3, created_ms: 2000, delivered_ms: null }],
    timers: id !== A ? [] : [
    { namespace: uuid(702), source_digest: 'synthetic-calendar', schedule: { kind: 'calendar', timezone: 'Europe/Berlin', weekdays: [1, 2, 3, 4, 5],
        start_minute: 480, end_minute: 1140, every_hours: 1, minutes: [0], summary: 'Hourly at :00, Mon\u2013Fri, 08:00\u201319:00 Europe/Berlin' },
      conversation_id: id, state: 'enabled', dormant_reason: null, revision: state.timerRevision ?? 2, generation: 1, next_due_ms: Date.now() + 1800000,
      controller_armed: true, controller_hold: null, label: 'Synthetic triage', source_thread_id: 'orkestr:calendar', source_namespace: 'orkestr:calendar',
      source_timer_id: uuid(702), source_enabled: false, native: true,
      policy: { revision: 3, silent_mode: 'unless_changed', pause_until_ms: state.timerPause, skip_dates: ['2026-12-25'], skip_timezone: null,
        digest: { timezone: 'Europe/Berlin', minutes: [540] }, digest_since_ms: 1, trigger: null, updated_ms: 1 },
      stats: { last_kind: 'silent', last_summary: 'no news', last_at_ms: Date.now() - 3600000, silent_runs: 4, total_runs: 9 },
      next_due_local: 'Wed 21 Oct 14:00 CEST', last_result_local: 'Wed 21 Oct 13:00 CEST', pause_until_local: state.timerPause ? 'Thu 22 Oct 09:00 CEST' : null },
    { namespace: uuid(701), source_digest: 'synthetic-digest', schedule: { kind: 'zoned_clock', timezone: 'Europe/Berlin', weekday: null, minute_of_day: 420 },
      conversation_id: id, state: 'enabled', dormant_reason: null, revision: 3, generation: 2, next_due_ms: Date.now() + 3600000,
      controller_armed: true, controller_hold: null, label: 'Synthetic morning brief', source_thread_id: 'synthetic-thread',
      source_namespace: 'synthetic', source_timer_id: 'timer-1', source_enabled: true }] });
  if (rest === '/timer-pause' && req.method === 'POST') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const request = JSON.parse(await body(req)); state.timerCalls.push({ scope: 'chat', ...request });
    state.chatTimerPause = request.until_ms; return json(res, 200, { pause_until_ms: request.until_ms });
  }
  if (rest === '/messages' && req.method === 'POST') return intake(state, req, res, id);
  const revisionRoute = /^\/messages\/([0-9a-f-]{36})\/revisions$/.exec(rest);
  if (revisionRoute) return revisions(state, req, res, id, revisionRoute[1]);
  if (rest === '/window' && req.method === 'POST') return admit(state, req, res, id);
  if (rest === '/window' && req.method === 'GET') {
    if (!state.window[id]) { res.writeHead(204, { 'cache-control': 'no-store' }); return res.end(); }
    return json(res, 200, state.window[id]);
  }
  if (rest === '/window/queue') {
    const entries = state.queued[id] ?? [];
    return json(res, 200, { conversation_id: id, capacity: 2, active: 2, queued_total: 3, entries });
  }
  return missing(res);
}
