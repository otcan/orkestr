// Synthetic same-origin API for rendering the configured beta workspace in CI.
// Fake IDs and text only; no provider, credential or real server is involved.
import { createServer } from 'node:http';
import { liveChannelMock } from './headless-live-channel-mock.mjs';
import { readFile } from 'node:fs/promises';
import { extname, join, normalize } from 'node:path';
import { trackerApi } from './headless-tracker-mock.mjs';
import { encryptedUploadMock } from './headless-encrypted-uploads.mjs';
import { localFilesMock } from './headless-local-files-mock.mjs';
import { liveAnswerApi } from './headless-live-answer.mjs';
import { agentAttachmentApi, markedPayload } from './headless-agent-attachments.mjs';
import { credentialsApi } from './headless-credentials-mock.mjs';
import { devicesApi } from './headless-devices-mock.mjs';
import { pushApi } from './headless-push-mock.mjs';
import { sitesApi } from './headless-sites-mock.mjs';
import { appLinksApi } from './headless-apps-mock.mjs';
import { workspaceFilesApi } from './headless-workspace-files-mock.mjs';
import {
  A, B, C, HOST_STEPS, LIMITS, names, uuid, createState, hostSummary, hostConsumers, hostDisks, hostHistory, json,
  missing, body, intake, revisions, admit, liveMap, V1_GROUP, V1_WORKER, V1_INSTANCE_REF, V1_LINKS, sidebar, v1History, answerPayload,
} from './headless-workspace-fixtures.mjs';
import { taskCenterApi } from './headless-task-center-mock.mjs';

export { A, B, C, V1_GROUP, V1_WORKER, V1_INSTANCE_REF, V1_LINKS, FORMATTED, createState } from './headless-workspace-fixtures.mjs';
const types = { '.html': 'text/html', '.js': 'text/javascript', '.wasm': 'application/wasm', '.css': 'text/css' };

async function api(state, req, res, url) {
  const path = url.pathname, q = url.searchParams;
  state.requests.push(`${req.method} ${path.replace(/[0-9a-f-]{36}/g, ':id')}`);
  if (path === '/api/v2/health' && req.method === 'GET') return json(res, 200, {
    status: 'ok', product: 'orkestr-v2', build: {format: 'orkestr-v2-build-identity-v1',
      component: 'server', version: '9.8.7-test', source_commit: 'f'.repeat(40), compiled_at_unix: 1700000000},
    deployment: {format: 'orkestr-v2-deployment-times-v1',server: {source_commit:'f'.repeat(40),deployed_at_unix:1700000300}},
    ...(state.pushOffered ? {features: ['push_v1']} : {}),
  });
  if (await trackerApi(state, req, res, url, { json, body })) return;
  if (await credentialsApi(state, req, res, url, { json, body })) return;
  if (await devicesApi(state, req, res, url, { json })) return;
  if (await pushApi(state, req, res, url, { json, body })) return;
  if (await sitesApi(state, req, res, url, { json })) return;
  if (await appLinksApi(state, req, res, url, { json })) return;
  if (path === '/api/v2/desktops' && req.method === 'GET') return json(res,200,{
    schema_version:1, observed_at_ms:Date.now(), resources:[
      {slug:'synthetic-desk',label:'Synthetic desk',state:'running',lease_state:state.deskReserved?'reserved':'unreserved',holder:state.deskReserved?'Assistant':null,expires_at:null},
      {slug:'research-desk',label:'Research desk',state:'stopped',lease_state:'unknown',holder:null,expires_at:null},
      {slug:'unbound-desk',label:'Unbound desk',state:state.deskRuntime['unbound-desk'],lease_state:'unknown',holder:null,expires_at:null},
      {slug:'idle-desk',label:'Idle desk',state:state.deskRuntime['idle-desk'],lease_state:'unreserved',holder:null,expires_at:null},
      {slug:'held-desk',label:'Held desk',state:state.deskRuntime['held-desk'],lease_state:'reserved',holder:'Worker chat',expires_at:'2026-01-01T02:00:00Z'}],
    bindings:[{conversation_id:A,name:'Assistant',desktop_slugs:['synthetic-desk']},{conversation_id:B,name:'Research notes',desktop_slugs:['research-desk']}],
  });
  if (path === '/api/v2/desktop-sharing' && req.method === 'GET') return json(res, 200, state.deskSharing);
  if (path === '/api/v2/desktop-sharing' && req.method === 'PUT') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const request = JSON.parse(await body(req)); state.sharingPuts.push(request);
    if (request.expected_revision !== state.deskSharing.revision) return json(res, 409, { code: 'desktop_sharing_revision_mismatch', message: 'Desk sharing was changed elsewhere. Reload and try again.' });
    state.deskSharing = { schema_version: 1, share_all_desks: request.share_all_desks, revision: state.deskSharing.revision + 1, updated_at_ms: 1 };
    return json(res, 200, state.deskSharing);
  }
  const ownerDesk = /^\/api\/v2\/desktops\/([a-z0-9_-]+)\/(start|stop|link)$/.exec(path);
  if (ownerDesk && req.method === 'POST') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const [, slug, action] = ownerDesk;
    state.deskOwnerActions.push({ action, slug, ...JSON.parse(await body(req)) });
    if (action === 'link') return json(res, 200, { url: `https://desktop.example.test/desktop-share/${slug}?key=fixture`, challenge_required: true, expires_at: '2026-01-01T01:00:00Z' });
    if (action === 'stop') {
      if (state.deskStopConflict) {
        state.deskStopConflict = false;
        return json(res, 409, { code: 'desktop_reservation_changed', message: "This desk's reservation changed since the list was loaded; review it and confirm again" });
      }
      state.deskRuntime[slug] = 'inactive';
      return json(res, 200, { stopped: true, state: 'inactive', reservation_after_verified: true, interrupted_holder: null });
    }
    if (state.deskStartFailure) {
      state.deskStartFailure = false;
      return json(res, 503, { code: 'desktop_action_unknown', message: 'The outcome is unknown; refresh before taking another action' });
    }
    state.deskRuntime[slug] = 'active';
    return json(res, 200, { started: true, state: 'active' });
  }
  if (path === '/api/v2/browser/session' && req.method === 'GET') {
    if (state.signedOut) return json(res, 401, { code: 'unauthorized', message: 'Sign in again' });
    return json(res, 200, { csrf_token: 'synthetic-csrf', global_conversation_id: state.browserGlobal });
  }
  if (path === '/api/v2/beta') {
    const id = q.get('conversation_id') ?? A;
    if (!names[id]) return missing(res);
    return json(res, 200, { schema_version: 1, conversation_id: id, provider: 'codex', role: 'deep',
      controls: { stop: true, steer: true, accept: true }, limits: LIMITS, window: state.window[id] });
  }
  if (await taskCenterApi(state, req, res, url, json, body)) return;
  if (path === '/api/v2/ledger/needs-you' && req.method === 'GET') {
    if (state.ledgerOffline) return json(res, 503, { message: 'Synthetic ledger outage' });
    const open = state.ledgerItems.filter(({ request }) => ['open', 'response_received'].includes(request.state));
    const counts = Object.create(null);
    for (const { request } of open) counts[request.conversation_id] = (counts[request.conversation_id] ?? 0) + 1;
    const items = open.toSorted((a, b) => a.request.created_ms - b.request.created_ms).slice(0, state.ledgerLimit);
    return json(res, 200, { items, by_conversation: counts, total: open.length,
      truncated: items.length < open.length, snapshot_sequence: state.ledgerPosts.length + (state.taskCenterSequence ?? 0) });
  }
  if (path === '/api/v2/ledger' && req.method === 'GET') {
    return json(res, 200, { needs_you: state.ledgerItems, tasks_by_state: [], open_requests: state.ledgerItems.length,
      enrolled_conversations: 2, snapshot_sequence: 0, generated_ms: Date.now() });
  }
  if (path === '/api/v2/ledger/tasks' && req.method === 'GET') return json(res, 200, { tasks: [] });
  if (path === '/api/v2/ledger/commands' && req.method === 'POST') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { message: 'CSRF required' });
    const sent = JSON.parse(await body(req));
    state.ledgerPosts.push(sent);
    if (state.ledgerLoseNext) {
      state.ledgerLoseNext = false;
      return json(res, 503, { message: 'Synthetic interruption' });
    }
    const whatsappAnswer = state.taskCenter?.whatsappAnswers?.[sent.command.request_id];
    if (whatsappAnswer !== undefined) {
      const validation = sent.command.response?.text === whatsappAnswer ? 'duplicate' : 'conflict';
      return json(res, 201, { command_id: sent.command_id, kind: 'request.respond', applied: false, duplicate: false,
        event_sequence: 1, response: { id: uuid(802), validation } });
    }
    state.ledgerItems = state.ledgerItems.filter(item => item.request.id !== sent.command.request_id);
    return json(res, 201, { command_id: sent.command_id, kind: 'request.respond', applied: true, duplicate: false,
      event_sequence: 1, response: { id: uuid(801), validation: 'accepted' }, continuation: state.taskCenterContinuation });
  }
  if (path === '/api/v2/live-map' && req.method === 'GET') return json(res, 200, liveMap());
  if (path === '/api/v2/provider-quotas' && req.method === 'GET') {
    const window = {fiveHourRemainingPct:null,weeklyRemainingPct:40,fiveHourResetsAt:null,weeklyResetsAt:new Date(Date.now()+86400000).toISOString(),observedAt:new Date().toISOString(),stale:false,limited:false};
    return json(res,200,{quota:{codex:window,claude:{...window,weeklyRemainingPct:null,weeklyStatus:'allowed'}},staleAfterMs:21600000});
  }
  if (path.startsWith('/api/v2/provider-sign-in')) return providerSignIn(req, res, path, state);
  if (path === '/api/v2/host-metrics' && req.method === 'GET') return json(res, 200, hostSummary());
  if (path === '/api/v2/host-metrics/consumers' && req.method === 'GET') return json(res, 200, hostConsumers());
  if (path === '/api/v2/host-metrics/disks' && req.method === 'GET') return json(res, 200, hostDisks());
  if (path === '/api/v2/host-metrics/history' && req.method === 'GET') {
    const range = q.get('range');
    if (!HOST_STEPS[range]) return json(res, 400, { code: 'invalid_range', message: 'Range', request_id: 'synthetic', retryable: false });
    return json(res, 200, hostHistory(range));
  }
  if (path === '/api/v2/sidebar' && req.method === 'GET') {
    state.sidebarReads = (state.sidebarReads ?? 0) + 1;
    if (state.sidebarDelayMs) await new Promise(resolve => setTimeout(resolve, state.sidebarDelayMs));
    return json(res, 200, sidebar(state));
  }
  if (path === '/api/v2/sidebar/read' && req.method === 'PUT') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const mark = JSON.parse(await body(req));
    state.marks.push(mark);
    return json(res, 200, mark);
  }
  if (path === '/api/v2/whatsapp-chats' && req.method === 'GET')
    return json(res, 200, { available: true, providers: ['codex', 'claude'], participants: 2, provisions: [] });
  if (path === '/api/v2/whatsapp-chats' && req.method === 'POST') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const request = JSON.parse(await body(req));
    state.chatPosts.push(request);
    const D = uuid(901);
    names[D] = request.name; state.messages[D] = state.messages[D] ?? []; state.window[D] = null;
    const stopped = state.chatStopFirst; state.chatStopFirst = false;
    return json(res, stopped ? 202 : 201, { client_request_id: request.client_request_id, conversation_id: D, name: request.name,
      v1_thread_id: 'synthetic-new-thread', remote_thread_id: uuid(902), workspace: request.workspace ?? null,
      chat_id: '120000000000000009@g.us', stage: stopped ? 'group' : 'relay_pending', error: stopped ? 'adapter_binding_conflict' : null,
      archived: false, created_at_ms: Date.now(), updated_at_ms: Date.now() });
  }
  const link = /^\/api\/v2\/v1-links\/(thr_[A-Za-z0-9_-]{22})$/.exec(path);
  if (link && req.method === 'GET') {
    if (q.get('instance') !== V1_INSTANCE_REF) return missing(res);
    if (link[1] === V1_LINKS.group) return json(res, 200, { kind: 'v1_thread', thread_id: V1_GROUP });
    if (link[1] === V1_LINKS.migrated) return json(res, 200, { kind: 'conversation', conversation_id: B });
    return json(res, 404, { code: 'not_found', message: 'Link not found' });
  }
  const manage = /^\/api\/v2\/v1-threads\/([A-Za-z0-9._:-]+)\/(settings|whatsapp|desktops|timers)(?:\/([A-Za-z0-9._:-]+)(?:\/(pause|resume))?)?$/.exec(path);
  if (manage) {
    const [, thread, area, timer, action] = manage;
    if (thread !== V1_GROUP) return missing(res);
    if (req.method !== 'GET' && req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const input = req.method === 'GET' || req.method === 'DELETE' ? null : JSON.parse(await body(req) || '{}');
    state.v1Calls.push({ method: req.method, area, timer: timer ?? null, action: action ?? null, input });
    if (area === 'settings') {
      if (req.method === 'PUT') state.v1Model = { model: input.model, effort: input.effort };
      return json(res, 200, { thread_id: thread, ...state.v1Model, read_only: false, read_only_reason: null,
        models: [{ id: 'synthetic-model', efforts: ['low', 'high'], default_effort: 'low' }, { id: 'synthetic-large', efforts: ['medium'], default_effort: 'medium' }] });
    }
    if (area === 'whatsapp') {
      if (req.method === 'PUT') state.v1WhatsApp = input;
      return json(res, 200, { thread_id: thread, chat_id: '000@g.us', display_name: 'Synthetic group', enabled: true, delegated: false, ...state.v1WhatsApp });
    }
    if (area === 'desktops') return json(res, 200, { thread_id: thread, grants: [{ slug: 'synthetic-desk', permissions: ['discover', 'acquire'], expires_at: null }], leases: [] });
    if (!timer && req.method === 'GET') return json(res, 200, { thread_id: thread, timers: state.v1Timers });
    if (!timer && req.method === 'POST') {
      const created = { id: `timer-${state.v1Timers.length + 1}`, label: input.label, cadence: input.cadence, time: input.time ?? null, every: input.every ?? null,
        timezone: input.timezone ?? null, run_at: input.run_at ?? null, prompt: input.prompt, enabled: true, owned_by_v2: false, next_run_at: null, last_run_at: null, last_error: null };
      state.v1Timers.push(created); return json(res, 201, created);
    }
    const index = state.v1Timers.findIndex(t => t.id === timer);
    if (index < 0) return missing(res);
    if (req.method === 'DELETE') { state.v1Timers.splice(index, 1); res.writeHead(204); return res.end(); }
    if (action) state.v1Timers[index].enabled = action === 'resume';
    return json(res, 200, state.v1Timers[index]);
  }
  // V1 chat icons: any listed V1 thread gets the V1 design (synthetic SVG here).
  const icon = /^\/api\/v2\/thread-icons\/([A-Za-z0-9._:-]+)$/.exec(path);
  if (icon && req.method === 'GET') {
    if (![V1_GROUP, V1_WORKER].includes(icon[1])) return missing(res);
    res.writeHead(200, { 'content-type': 'image/svg+xml', 'cache-control': 'private, max-age=3600' });
    return res.end('<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="#061006"/><text x="32" y="38" fill="#25d366" font-size="12" text-anchor="middle">ORKESTR</text></svg>');
  }
  // Attach / Paste text: native uploads return the model note; V1 uploads return ids.
  const upload = /^\/api\/v2\/(?:conversations\/([0-9a-f-]{36})\/message-attachments|v1-threads\/([A-Za-z0-9._:-]+)\/uploads)$/.exec(path);
  if (upload && req.method === 'POST') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const request = JSON.parse(await body(req));
    state.uploads.push({ target: upload[1] ?? `v1:${upload[2]}`, ...request });
    const attachments = request.files.map((f, i) => ({ attachment_id: uuid(700 + state.uploads.length * 10 + i), filename: f.filename,
      media_type: f.media_type, byte_length: Buffer.from(f.content_base64, 'base64').length }));
    const note = upload[1] ? `[Files attached in the Orkestr app, manifest ${uuid(799)}:\n` +
      attachments.map(a => `- ${a.filename} (${a.media_type}, ${a.byte_length} bytes, reference ${a.attachment_id}, local file /synthetic/attachments/${a.filename})`).join('\n') + ']' : '';
    return json(res, 200, { manifest_id: upload[1] ? uuid(799) : null, attachments, note });
  }
  const v1 = /^\/api\/v2\/v1-threads\/([A-Za-z0-9._:-]+)\/messages$/.exec(path);
  if (v1 && req.method === 'GET') {
    if (![V1_GROUP, V1_WORKER].includes(v1[1])) return missing(res);
    return json(res, 200, v1History(state, v1[1]));
  }
  if (v1 && req.method === 'POST') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    if (![V1_GROUP, V1_WORKER].includes(v1[1])) return missing(res);
    const input = JSON.parse(await body(req));
    state.v1Posts.push({ thread: v1[1], ...input });
    let index = state.v1Inputs.findIndex(x => x.thread === v1[1] && x.client_message_id === input.client_message_id);
    const duplicate = index >= 0;
    if (!duplicate) { state.v1Inputs.push({ thread: v1[1], ...input }); index = state.v1Inputs.length - 1; }
    if (state.v1LoseFirst) { state.v1LoseFirst = false; return json(res, 504, { code: 'v1_receipt_unknown', message: 'V1 did not confirm.' }); }
    return json(res, duplicate ? 200 : 202, { thread_id: v1[1], message_id: `v1-input-${index}`, duplicate, state: 'queued' });
  }
  if (path === '/api/v2/projects' && req.method === 'GET') return json(res, 200, { next_cursor: null, projects: [
    { project_id: uuid(601), conversation_id: C, name: 'Errand project', resources: { local_git: 'not_configured', local_oxrm: 'not_configured' } }] });
  if (path === '/api/v2/conversations' && req.method === 'GET') return json(res, 200, {
    conversations: [A, B, C].map((id, i) => ({ conversation_id: id, name: names[id], scope: { kind: 'global' }, last_sequence: state.messages[id].length + i })),
    next_cursor: null });
  const timerRead = /^\/api\/v2\/timers\/([0-9a-f-]{36})$/.exec(path);
  if (timerRead && req.method === 'GET') return json(res, 200, { namespace: timerRead[1], source_digest: 'synthetic-calendar',
    schedule: { kind: 'calendar', timezone: 'Europe/Berlin', weekdays: [1, 2, 3, 4, 5], start_minute: 480, end_minute: 1140, every_hours: 1, minutes: [0], summary: 'Hourly at :00, Mon\u2013Fri, 08:00\u201319:00 Europe/Berlin' },
    conversation_id: A, state: 'enabled', dormant_reason: null, revision: 2, generation: 1, next_due_ms: Date.now() + 1800000, controller_armed: true, controller_hold: null,
    instruction: `Synthetic timer instruction: read the synthetic runbook.\nThen report what changed. ${'A long unbroken word '.repeat(3)}${'x'.repeat(400)}` });
  const calendar = /^\/api\/v2\/timers\/(calendar(?:\/preview)?|[0-9a-f-]{36}\/(?:pause|policy|schedule))$/.exec(path);
  if (calendar) {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const request = JSON.parse(await body(req)); state.timerCalls.push({ route: calendar[1].replace(/[0-9a-f-]{36}/, ':id'), method: req.method, ...request });
    if (calendar[1] === 'calendar/preview') return json(res, 200, { summary: 'Hourly at :00', runs_ms: [1, 2, 3],
      runs_local: ['Wed 21 Oct 14:00 CEST', 'Wed 21 Oct 15:00 CEST', 'Wed 21 Oct 16:00 CEST'] });
    if (calendar[1].endsWith('/pause')) { state.timerPause = request.until_ms; return json(res, 200, { revision: 4, pause_until_ms: request.until_ms }); }
    return json(res, 200, calendar[1] === 'calendar' ? { namespace: uuid(703), state: 'enabled' } : { revision: 4 });
  }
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
      conversation_id: id, state: 'enabled', dormant_reason: null, revision: 2, generation: 1, next_due_ms: Date.now() + 1800000,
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

function signInOverview(state, result = 'status') {
  const codex = state.signIn.codex;
  return { result, providers: [
    { provider: 'codex', available: true, signed_in: codex.signed_in, method: codex.method, account: null, subscription: null, checked_at_ms: 1, login: codex.login },
    { provider: 'claude', available: false, reason: 'not_configured' },
  ] };
}
async function providerSignIn(req, res, path, state) {
  if (path === '/api/v2/provider-sign-in' && req.method === 'GET') return json(res, 200, signInOverview(state));
  const match = path.match(/^\/api\/v2\/provider-sign-in\/(codex|claude)\/(start|code|cancel|sign-out)$/);
  if (!match || req.method !== 'POST') return json(res, 404, { code: 'not_found', message: 'Not found' });
  const request = JSON.parse(await body(req) || '{}');
  state.signInPosts.push({ provider: match[1], action: match[2], request });
  const codex = state.signIn.codex;
  if (match[2] === 'start') {
    codex.login = { state: 'waiting', link: state.signInLink ?? 'https://auth.openai.com/codex/device', code: 'ABCD-EFGH1', expires_in_s: 899 };
    return json(res, 202, signInOverview(state, 'started'));
  }
  if (match[2] === 'cancel') {
    codex.login = { state: 'cancelled' };
    return json(res, 200, signInOverview(state, 'accepted'));
  }
  if (match[2] === 'sign-out') {
    codex.signed_in = false; codex.method = null; codex.login = null;
    return json(res, 202, signInOverview(state, 'started'));
  }
  return json(res, 400, { code: 'provider_sign_in_code_refused', message: 'That code was not accepted' });
}

export async function startMock(bundle, state = createState()) {
  const encrypted = await encryptedUploadMock(state);
  const localFiles = localFilesMock(state);
  const live = liveChannelMock(state);
  const server = createServer(async (req, res) => {
    const url = new URL(req.url, 'http://127.0.0.1');
    if (live(req, res, url)) return;
    if (await encrypted(req,res,url.pathname)) return;
    if (await localFiles(req,res,url.pathname)) return;
    if (url.pathname.startsWith('/api/')) return api(state, req, res, url);
    const deep = /^\/instance\/(ins_[A-Za-z0-9_-]{22})\/thread\/(thr_[A-Za-z0-9_-]{22})$/.exec(url.pathname);
    if (deep) { res.writeHead(303, { location: `/#v1-link/${deep[1]}/${deep[2]}`, 'cache-control': 'no-store' }); return res.end(); }
    const file = normalize(['/','/virtual-desks','/virtual-desks/'].includes(url.pathname) ? '/index.html' : url.pathname);
    if (file.includes('..')) return missing(res);
    try {
      const body = await readFile(join(bundle, file));
      res.writeHead(200, { 'content-type': types[extname(file)] ?? 'application/octet-stream' });
      res.end(body);
    } catch { missing(res); }
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  return { server, state, origin: `http://127.0.0.1:${server.address().port}` };
}
