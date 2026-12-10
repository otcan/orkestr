// Synthetic workspace state and response helpers shared by the headless mock.
import { deviceState } from './headless-devices-mock.mjs';
import { pushMockState } from './headless-push-mock.mjs';

export const A = '00000000-0000-4000-8000-00000000000a';
export const B = '00000000-0000-4000-8000-00000000000b';
export const C = '00000000-0000-4000-8000-00000000000c';
export const LIMITS = { duration_ms: 900000, attempts: 32, bytes: 67108864, cleanup_ms: 30000, cleanup_attempts: 4, cleanup_bytes: 1048576 };
export const names = { [A]: 'Assistant', [B]: 'Research notes', [C]: 'Queued errands' };
export const uuid = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;

// Synthetic formatted messages: agent Markdown, WhatsApp-style emphasis, the
// relay's reply context and a JSON-escaped relay text.
const LONG_URL = 'https://example.invalid/synthetic/' + 'very-long-path-segment-'.repeat(8) + 'end?query=' + 'x'.repeat(40);
export const FORMATTED = {
  markdown: ['## Synthetic status', '', 'The **build** passed and the *deploy* is `pending`. See [the runbook](https://example.invalid/runbook).', '',
    '- First item with a long link ' + LONG_URL, '  - Nested item', '1. Ordered one', '2. Ordered two', '',
    '| Check | Result | Notes |', '|---|:---:|---|', '| rust-v2 | **green** | all 512 synthetic tests passed in the hosted runner |',
    '| browser | ~~red~~ green | a long note that makes this table wider than a phone screen on purpose |', '',
    '```sh', 'cargo test --offline --locked -p orkestr-v2-ui -- --nocapture --test-threads=1 # a very long synthetic command line', '```'].join('\n'),
  whatsapp: ['*Synthetic WhatsApp summary*', '', '\u2022\u2060  \u2060*Bold item* with _italic_ and ~strike~', '\u2022\u2060  \u2060Second item, snake_case_name stays', '',
    '```synthetic code with *stars* kept```'].join('\n'),
  reply: '[WhatsApp: synthetic-group]\n\n[Replying to Orkestr message from 15:23: "Synthetic quoted answer…"]\n\nWhich check was this? <b>not html</b>',
  escaped: '{"status":{"completed":"Synthetic notification.\\n\\n| Gene | rsID |\\n|---|---|\\n| SYN1 | rs0001 |\\n\\n**Done**"}}',
};

export function createState() {
  const archived = Array.from({ length: 60 }, (_, i) => ({
    archive_sequence: i + 1, source_instance: 'synthetic-v1', source_thread_id: 'thread-a', snapshot_id: 'snapshot-1',
    message: { source_message_id: `m${i + 1}`, source_position: i + 1, source_cursor: i + 1, role: i % 2 ? 'assistant' : 'user',
      phase: null, state: 'done', source_kind: null, created_at: '2026-01-01T00:00:00Z', updated_at: null,
      text: i === 49 ? FORMATTED.escaped : `Imported synthetic message ${i + 1}`, attachments: [] },
  }));
  const messages = { [A]: [{ message_id: uuid(101), sequence: 1, actor_kind: 'owner', text: 'Native synthetic message' }], [B]: [], [C]: [] };
  const window = {
    [A]: null,
    [B]: { window_id: uuid(201), conversation_id: B, generation: 1, state: 'active', input_message_id: uuid(202), input_event_id: uuid(203),
      predecessor_window_id: null, opened_at_ms: 1000, work_deadline_ms: 871000, expires_at_ms: 901000, limits: LIMITS },
    [C]: null,
  };
  const queued = { [C]: [{ conversation_id: C, request_key: 'synthetic-queued', input_message_id: uuid(301), input_event_id: uuid(302),
    input_request_key: 'synthetic-input', state: 'queued', position: 2, queued_at_ms: 2000, window_id: null, withdrawal: null }] };
  // windowMode: 'accept' admits; 'uncertain' answers 503 after the request is seen.
  return { ...deviceState(), ...pushMockState(), archived, messages, window, queued, trackers: {}, requests: [], intake: {}, intakePosts: [], intakeLoseNext: false, windowPosts: [], windowMode: 'accept', windowDelayMs: 0, marks: [],
    // v1Posts: every POST seen; v1Inputs: admitted once per key. The first post's answer is lost (504).
    v1Posts: [], v1Inputs: [], v1LoseFirst: true, v1Polls: 0, uploads: [],
    // ORK-786: a conversation's execution status as the test sets it
    // ({phase, run_id, revision, capabilities, ...}), or 'unavailable' (503).
    execution: {},
    ledgerItems: [], ledgerPosts: [], ledgerLoseNext: false, ledgerOffline: false,
    ledgerLimit: 200, browserGlobal: A, liveChannel: null,
    taskCenter: null, taskCenterSequence: 0, taskCenterQueries: [], taskCenterContinuation: undefined,
    // ORK-797: this many payload reads of Queued errands answer 503 first.
    payloadBusy: 0,
    // "New WhatsApp chat": the first attempt stops at the adapter binding.
    chatPosts: [], chatStopFirst: true,
    // Chat settings, desktops and timers of conversation A.
    settings: { schema_version: 1, conversation_id: A, revision: 2, provider: 'codex', model: 'synthetic-model', reasoning_effort: 'medium',
      honor_no_reply: true, reply_prefix: 'synthetic:', reply_footer: null, provider_generation: 0, updated_at_ms: 1 },
    // Its Fast model choice (unset: the Codex Fast defaults apply).
    fastConversation: null,
    fastSettings: { schema_version: 1, conversation_id: A, revision: 0, model: null, reasoning_effort: null, parallel_replies: false, updated_at_ms: null }, fastSettingsPuts: [],
    desktopActions: [], deskReserved: false, deskRuntime: { 'idle-desk': 'inactive', 'held-desk': 'active', 'unbound-desk': 'unknown' }, deskOwnerActions: [], deskStopConflict: false, deskStartFailure: false,
    deskSharing: { schema_version: 1, share_all_desks: false, revision: 0, updated_at_ms: null }, sharingPuts: [], settingsPuts: [], bindingPuts: [], signInPosts: [], signIn: { codex: { signed_in: false, method: null, login: null } }, desktopBindings: {}, timerCalls: [], timerPause: null, chatTimerPause: null,
    // Linked V1 chat management (synthetic V1 state behind the server).
    v1Model: { model: 'synthetic-model', effort: 'low' }, v1Calls: [],
    v1Timers: [{ id: 'timer-1', label: 'Synthetic digest', cadence: 'daily', time: '08:00', every: null, timezone: 'Europe/Berlin',
      run_at: null, prompt: 'Synthetic prompt', enabled: true, owned_by_v2: false, next_run_at: '2026-01-02T07:00:00Z', last_run_at: null, last_error: null }],
    v1WhatsApp: { reply_prefix: 'synthetic:', suppress_updates: true, suppress_debug_footer: false, additional_participants_enabled: false, additional_participant_ids: [] } };
}

// Synthetic host metrics: a fixed 12-core host with gentle waves; the 7 d
// range has history only for its last part ("collecting" shading).
const GIB = 1024 ** 3;
export const HOST_STEPS = { '15m': 5000, '1h': 10000, '24h': 300000, '7d': 1800000 };
const HOST_SPAN = { '15m': 900000, '1h': 3600000, '24h': 86400000, '7d': 604800000 };
const wave = (i, n) => 30 + 20 * Math.sin(i / 7 + n);
export function hostSummary() {
  const spark = Array.from({ length: 60 }, (_, i) => Math.round(wave(i, 0) * 10) / 10);
  return { schema_version: 1, collecting: false, observed_at_ms: Date.now() - 2000, interval_ms: 5000, cores: 12, cpu_percent: 31.5,
    memory_used_bytes: 24 * GIB, memory_total_bytes: 64 * GIB, disk_used_bytes: 600 * GIB, disk_free_bytes: 200 * GIB, disk_total_bytes: 846 * GIB,
    spark_cpu: spark, spark_memory: spark.map(() => 37.5), spark_disk: spark.map(() => 75),
    swap_used_bytes: 2 * GIB, swap_total_bytes: 32 * GIB, load: [3.1, 2.8, 2.5],
    mounts: hostDisks().mounts, cpu_cores_percent: Array.from({ length: 12 }, (_, c) => Math.round(wave(c, c))),
    disk_read_bps: 2e5, disk_write_bps: 1.5e6, net_rx_bps: 3e4, net_tx_bps: 2e4 };
}
export function hostConsumers() {
  const spark = Array.from({ length: 30 }, (_, i) => Math.round(wave(i, 1) / 5 * 10) / 10);
  const row = (key, kind, label, extra) => ({ key, kind, label, conversation_id: null, roles: [], cpu_percent: 4.2, cores: 0.5,
    rss_bytes: 2 * GIB, io_read_bps: 1000, io_write_bps: 4000, processes: 3, top_command: 'node', spark_cpu: spark, ...extra });
  return { schema_version: 1, collecting: false, observed_at_ms: Date.now() - 3000, interval_ms: 10000, cores: 12, consumers: [
    row(`conversation:${A}`, 'conversation', 'Assistant', { conversation_id: A, roles: ['deep', 'fast'], cpu_percent: 12.5, cores: 1.5 }),
    row('service:synthetic-v1.service', 'service', 'Synthetic V1 UI', {}),
    row('workspace:synthetic-pa', 'workspace', 'Workspace synthetic-pa', { io_read_bps: null, io_write_bps: null }),
  ] };
}
export function hostDisks() {
  return { schema_version: 1,
    mounts: [{ mount: '/', fs_type: 'ext4', device: '/dev/synthetic', total_bytes: 846 * GIB, used_bytes: 600 * GIB, free_bytes: 200 * GIB }],
    directories: { observed_at_ms: Date.now() - 600000, running: false, readable_bytes: 400 * GIB,
      entries: [{ path: '/home', bytes: 200 * GIB }, { path: '/opt', bytes: 60 * GIB }, { path: '/var', bytes: 40 * GIB }] } };
}
export function hostHistory(range) {
  const step = HOST_STEPS[range], now = Math.floor(Date.now() / step) * step;
  const count = Math.min(range === '7d' ? 200 : 360, HOST_SPAN[range] / step);
  const points = Array.from({ length: count }, (_, k) => {
    const i = k - count + 1, cpu = wave(i, 0);
    return { t_ms: now + i * step, cpu, cores: Array.from({ length: 12 }, (_, c) => Math.max(0, Math.min(100, wave(i, c)))),
      load1: cpu / 8, load5: cpu / 9, load15: cpu / 10, mem_used: 24 * GIB, mem_cache: 30 * GIB, swap_used: 2 * GIB, disk_used: 600 * GIB,
      disk_read_bps: 2e5, disk_write_bps: 1.5e6, net_rx_bps: 3e4, net_tx_bps: 2e4, req_rate: 1.5, req_p50_ms: 2, req_p95_ms: 40 + cpu, req_error_rate: 0 };
  });
  return { schema_version: 1, range, step_ms: step, collecting: false, observed_at_ms: now, history_from_ms: points[0].t_ms, cores: 12,
    memory_total_bytes: 64 * GIB, swap_total_bytes: 32 * GIB, disk_total_bytes: 846 * GIB, points,
    services: [{ label: 'Synthetic adapter', unit: 'synthetic-adapter.service', state: 'active', sub_state: 'running', result: 'success', since_ms: now - 3600000, restarts: 0, healthy: true },
      { label: 'Synthetic probe', unit: 'synthetic-probe.service', state: 'failed', sub_state: 'failed', result: 'exit-code', since_ms: now - 60000, restarts: 0, healthy: false }],
    services_observed_at_ms: now };
}

export const json = (res, status, body) => { res.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store' }); res.end(JSON.stringify(body)); };
export const missing = res => json(res, 404, { code: 'not_found', message: 'Endpoint not found', request_id: 'synthetic', retryable: false });

export const body = req => new Promise(resolve => { let text = ''; req.on('data', c => { text += c; }); req.on('end', () => resolve(text)); });

export async function intake(state, req, res, id) {
  if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
  const input = JSON.parse(await body(req));
  let receipt = state.intake[input.client_message_id];
  if (!receipt) {
    const sequence = state.messages[id].length + 1, n = 400 + Object.keys(state.intake).length * 2;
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
export async function revisions(state, req, res, id, target) {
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

export async function admit(state, req, res, id) {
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
export function liveMap() {
  const now = Date.now();
  const view = (name, thread, sessions, delegated = null) => ({ view: 'whatsapp-group', name, chat_id: `synthetic-${thread}`, thread_id: thread,
    fast_layer: 'V1 thread executor (Codex)', delegated_to_v2: delegated, sessions });
  return { schema_version: 1, observed_at_ms: now, conversations_truncated: false,
    host: { status: 'ready', generated_at_ms: now - 5000, modified_at_ms: now - 5000, views: [
      view('Busy synthetic group', 'thread-busy', [{ session_id: 'synthetic-session-live', kind: 'claude-code', role: 'attached', live: true, last_activity_ms: now - 3000,
        agents: [{ agent_id: 'a01', name: 'Synthetic running agent', status: 'running', started_at_ms: now - 60000, last_activity_ms: now - 2000 },
                 { agent_id: 'a02', name: 'Synthetic finished agent', status: 'finished', started_at_ms: now - 90000, last_activity_ms: now - 80000 }] }]),
      view('Quiet synthetic group', 'thread-quiet', [{ session_id: 'synthetic-session-idle', kind: 'codex', role: 'attached', live: false, last_activity_ms: null, agents: [] }]),
      view('Delegated synthetic group', 'thread-delegated', [], { remote_backend: 'v2', remote_thread_id: B, remote_runtime_enabled: true, conversation_id: B }),
    ] },
    conversations: [A, B, C].map(id => ({ conversation_id: id, name: names[id], partial: false, fast: null,
      deep: id === B ? { run_id: uuid(204), phase: 'running', observed_at_ms: now } : null,
      window: id === B ? { window_id: uuid(201), generation: 1, state: 'active', opened_at_ms: now - 10000, work_deadline_ms: now + 600000, expires_at_ms: now + 700000 } : null,
      workers: id === B ? [{ run_id: uuid(205), session_id: uuid(206), parent_run_id: uuid(204), state: 'running', recovery: 'current_incarnation' }] : [] })) };
}

// Synthetic sidebar: native conversations plus a linked V1 group (with a
// coordinator attached) and its worker sub-chat, newest activity first.
export const V1_GROUP = 'synthetic-group';
export const V1_WORKER = 'worker-synthetic-group-0001';
// Synthetic V1 public references of old deep links.
export const V1_INSTANCE_REF = 'ins_AAAAAAAAAAAAAAAAAAAAAA';
export const V1_LINKS = { group: 'thr_AAAAAAAAAAAAAAAAAAAAAQ', migrated: 'thr_AAAAAAAAAAAAAAAAAAAAAg', unknown: 'thr_AAAAAAAAAAAAAAAAAAAAAw' };
export function sidebar(state) {
  const now = Date.now();
  const entry = (key, name, at, extra = {}) => ({ key, source: key.startsWith('v1:') ? 'v1' : 'v2', name,
    conversation_id: key.startsWith('v2:') ? key.slice(3) : null, v1_thread_id: key.startsWith('v1:') ? key.slice(3) : null,
    parent_key: null, last_activity_ms: at, preview: null, unread: 0, activity: { fast: false, deep: false, workers: 0 },
    read_only: key.startsWith('v1:'), coordinator: false, read_marker: 0, ...extra });
  const marked = key => state.marks.some(m => m.key === key);
  if (state.sidebarEntries) return { schema_version: 1, observed_at_ms: now, v1_status: 'ready', truncated: false,
    entries: state.sidebarEntries(entry, now) };
  return { schema_version: 1, observed_at_ms: now, v1_status: 'ready', truncated: false, entries: [
    entry(`v1:${V1_WORKER}`, 'Synthetic group / Worker 1', now - 60000, { parent_key: `v1:${V1_GROUP}`, read_marker: 4,
      preview: { author: 'assistant', text: 'Synthetic worker progress' } }),
    entry(`v2:${B}`, names[B], now - 120000, { activity: { fast: false, deep: true, workers: 1 }, read_marker: 3,
      preview: { author: 'owner', text: 'Synthetic research question' } }),
    entry(`v1:${V1_GROUP}`, 'Synthetic group', now - 3 * 3600000, { coordinator: true, read_marker: 12,
      preview: { author: 'assistant', text: 'Synthetic coordinator reply' }, unread: marked(`v1:${V1_GROUP}`) ? 0 : 1 }),
    entry(`v2:${A}`, names[A], now - 26 * 3600000, { read_marker: state.messages[A].length,
      preview: { author: 'assistant', text: 'Synthetic assistant answer' }, unread: marked(`v2:${A}`) ? 0 : 2 }),
    entry(`v2:${C}`, names[C], now - 9 * 86400000, { unread: marked(`v2:${C}`) ? 0 : 3, read_marker: 0, preview: { author: 'assistant', text: 'Synthetic errand reply' } }),
  ] };
}

export function v1History(state, thread) {
  const messages = thread === V1_GROUP ? [
    { message_id: 'v1-m10', author: 'owner', text: 'Synthetic owner question on V1', created_at_ms: Date.now() - 4 * 3600000, phase: null, cursor: 10 },
    { message_id: 'v1-m11', author: 'participant', text: 'Synthetic member note', created_at_ms: Date.now() - 3.5 * 3600000, phase: null, cursor: 11 },
    { message_id: 'v1-m12', author: 'assistant', text: 'Synthetic coordinator reply', created_at_ms: Date.parse('2025-07-01T14:42:05Z'), phase: 'final_answer', cursor: 12,
      receipts: [{ kind: 'sent_to_whatsapp', at_ms: Date.parse('2025-07-01T14:42:09Z') }] },
  ] : thread === V1_WORKER ? [
    { message_id: 'v1-w1', author: 'owner', text: FORMATTED.reply, created_at_ms: Date.now() - 3 * 3600000, phase: null, cursor: 1 },
    { message_id: 'v1-w2', author: 'participant', text: FORMATTED.whatsapp, created_at_ms: Date.now() - 2 * 3600000, phase: null, cursor: 2 },
    { message_id: 'v1-w3', author: 'assistant', text: FORMATTED.markdown, created_at_ms: Date.now() - 3600000, phase: 'final_answer', cursor: 3 },
  ] : [];
  if (state.silentReplies && thread === V1_WORKER) messages.push(
    { message_id: 'v1-silent-owner', author: 'owner', text: 'NO_REPLY', phase: null, cursor: 4 },
    { message_id: 'v1-silent-assistant', author: 'assistant', text: '  NO_REPLY\n', phase: 'final_answer', cursor: 5 },
    { message_id: 'v1-marker-example', author: 'assistant', text: 'Why does NO_REPLY appear?', phase: 'final_answer', cursor: 6 },
  );
  // After owner input from the app: V1 works for two polls, then the
  // coordinator's reply appears.
  const inputs = state.v1Inputs.filter(x => x.thread === thread);
  inputs.forEach((x, i) => messages.push({ message_id: `v1-input-${i}`, author: 'owner', text: x.text, created_at_ms: Date.now() - 1000, phase: null, cursor: 20 + 2 * i }));
  let working = false;
  if (inputs.length) {
    state.v1Polls += 1;
    working = state.v1Polls <= 2;
    if (!working) messages.push({ message_id: 'v1-coordinator', author: 'assistant', text: 'Synthetic coordinator answer', created_at_ms: Date.now(), phase: 'final_answer', cursor: 21, coordinator: true });
  }
  messages.sort((a, b) => a.cursor - b.cursor);
  return { thread_id: thread, name: thread === V1_GROUP ? 'Synthetic group' : 'Synthetic group / Worker 1',
    coordinator: thread === V1_GROUP, messages, before_cursor: null, latest_cursor: messages.at(-1)?.cursor ?? 0,
    writable: true, working };
}

// The text of Queued errands' answer `payload`, or null.
export function answerPayload(state, payload) {
  const n = Number(payload.slice(-4)) - 7300;
  const markers = { 26: '  NO_REPLY\n', 27: '`NO_REPLY`', 28: 'Why does NO_REPLY appear?' };
  if (n < 1 || n > (state.silentReplies ? 28 : 25) || payload !== uuid(7300 + n)) return null;
  return { payload_id: payload, conversation_id: C, run_id: uuid(7000 + n), text: markers[n] ?? `Synthetic answer ${n}` };
}
