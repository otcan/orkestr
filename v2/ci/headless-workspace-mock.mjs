// Synthetic same-origin API for rendering the configured beta workspace in CI.
// Fake IDs and text only; no provider, credential or real server is involved.
import { createServer } from 'node:http';
import { liveChannelMock, snapshotTag } from './headless-live-channel-mock.mjs';
import { readFile } from 'node:fs/promises';
import { extname, join, normalize } from 'node:path';
import { trackerApi } from './headless-tracker-mock.mjs';
import { encryptedUploadMock } from './headless-encrypted-uploads.mjs';
import { localFilesMock } from './headless-local-files-mock.mjs';
import { credentialsApi } from './headless-credentials-mock.mjs';
import { devicesApi } from './headless-devices-mock.mjs';
import { pushApi } from './headless-push-mock.mjs';
import { sitesApi } from './headless-sites-mock.mjs';
import { appLinksApi } from './headless-apps-mock.mjs';
import {
  A, B, C, HOST_STEPS, LIMITS, names, uuid, createState, hostSummary, hostConsumers, hostDisks, hostHistory, json,
  missing, body, liveMap, V1_GROUP, V1_WORKER, V1_INSTANCE_REF, V1_LINKS, sidebar, v1History,
} from './headless-workspace-fixtures.mjs';
import { taskCenterApi } from './headless-task-center-mock.mjs';
import { ownerTasksApi } from './headless-owner-tasks-mock.mjs';
import { conversationApi } from './headless-workspace-conversation-mock.mjs';

export { A, B, C, V1_GROUP, V1_WORKER, V1_INSTANCE_REF, V1_LINKS, FORMATTED, createState } from './headless-workspace-fixtures.mjs';
const types = { '.html': 'text/html', '.js': 'text/javascript', '.wasm': 'application/wasm', '.css': 'text/css' };

async function api(state, req, res, url) {
  const path = url.pathname, q = url.searchParams;
  state.requests.push(`${req.method} ${path.replace(/[0-9a-f-]{36}/g, ':id')}`);
  if (state.goalBarHistoryUnavailable && req.method === 'GET'
      && /^\/api\/v2\/conversations\/[0-9a-f-]{36}(?:\/(?:accepted-results|archived-history|posts|updates))?$/.test(path)) {
    return json(res, 404, { code: 'synthetic_history_unavailable' });
  }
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
  if (path === '/api/v2/operator-alerts' && req.method === 'GET') {
    res.setHeader('etag', snapshotTag(state, path));
    return json(res, 200, state.operatorAlerts);
  }
  if (await ownerTasksApi(state, req, res, url, json, body)) return;
  if (await taskCenterApi(state, req, res, url, json, body)) return;
  const requestContext = /^\/api\/v2\/conversations\/([^/]+)\/ledger\/requests\/([^/]+)$/.exec(path);
  if (requestContext && req.method === 'GET') {
    const item = state.ledgerItems.find(item => item.request.id === requestContext[2])
      ?? state.ledgerHistory?.[requestContext[2]];
    if (!item || item.request.conversation_id !== requestContext[1]) return missing(res);
    const currentGoal = state.taskCenter?.threads?.flatMap(thread => thread.goals ?? [])
      .find(goal => goal.pending_decision?.id === item.request.id);
    const goal_review = item.goal_review ?? (currentGoal ? {goal_id: currentGoal.id, current_objective: currentGoal.objective} : null);
    const source = item.source ?? null;
    const source_text = source ? [item.request.question, item.request.context, item.request.action?.summary].filter(Boolean).join('\n\n') : null;
    return json(res, 200, {item: {...item, goal_review}, source, source_text});
  }
  if (path === '/api/v2/ledger/needs-you' && req.method === 'GET') {
    if (state.ledgerOffline) return json(res, 503, { message: 'Synthetic ledger outage' });
    res.setHeader('etag', snapshotTag(state, path));
    const open = state.ledgerItems.filter(({ request }) => ['open', 'response_received'].includes(request.state));
    const counts = Object.create(null);
    for (const { request } of open) counts[request.conversation_id] = (counts[request.conversation_id] ?? 0) + 1;
    const items = open.toSorted((a, b) => a.request.created_ms - b.request.created_ms).slice(0, state.ledgerLimit);
    return json(res, 200, { items, by_conversation: counts, total: open.length,
      optional_goal_reviews: open.filter(item => item.goal_review && !item.request.blocking).length,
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
    if (sent.command.kind === 'goal.continuous_policy') {
      const command = sent.command;
      const thread = state.taskCenter?.threads?.find(thread => thread.goals?.some(goal => goal.id === command.goal_id));
      const goal = thread?.goals.find(goal => goal.id === command.goal_id);
      const prior = goal?.continuous;
      if (!goal || command.expected_goal_revision !== goal.revision ||
          command.expected_policy_revision !== (prior?.policy_revision ?? 0)) {
        return json(res, 409, { code: 'ledger_revision_conflict', message: 'Continuous work changed' });
      }
      const valid = Number.isInteger(command.max_wakes) && command.max_wakes >= 0 && command.max_wakes <= 24 &&
        (command.max_wakes === 0 ? prior?.task_id === command.task_id
          : thread.goals_enabled && goal.owner_authored && goal.status === 'active' &&
            goal.continuous_task_options.includes(command.task_id));
      if (!valid) return json(res, 409, { code: 'ledger_scope_conflict', message: 'Continuous work is unavailable' });
      goal.continuous = { ...prior, task_id: command.task_id, max_wakes: command.max_wakes,
        policy_revision: (prior?.policy_revision ?? 0) + 1, wakes_used: prior?.wakes_used ?? 0,
        hold: prior?.hold ?? null, latest: prior?.latest ?? null };
      state.taskCenterSequence = (state.taskCenterSequence ?? 0) + 1;
      return json(res, 201, { command_id: sent.command_id, kind: 'goal.continuous_policy',
        applied: true, duplicate: false, event_sequence: state.taskCenterSequence });
    }
    const whatsappAnswer = state.taskCenter?.whatsappAnswers?.[sent.command.request_id];
    if (whatsappAnswer !== undefined) {
      const validation = sent.command.response?.text === whatsappAnswer ? 'duplicate' : 'conflict';
      return json(res, 201, { command_id: sent.command_id, kind: 'request.respond', applied: false, duplicate: false,
        event_sequence: 1, response: { id: uuid(802), validation } });
    }
    const answered = state.ledgerItems.find(item => item.request.id === sent.command.request_id);
    if (answered) (state.ledgerHistory ??= {})[answered.request.id] = {...answered,
      request: {...answered.request, state: sent.command.response?.decision === 'decline' ? 'declined' : 'satisfied',
        answer: {id: uuid(801), request_id: answered.request.id, request_revision: sent.command.expected_request_revision,
          actor: 'owner', channel: 'web', value: sent.command.response, validation: 'accepted', created_ms: Date.now()}}};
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
    const page = sidebar(state);
    if (q.get('include_goals') === 'true') {
      state.sidebarGoalReads = (state.sidebarGoalReads ?? 0) + 1;
      if (state.rejectSidebarGoalPreviews) {
        return json(res, 400, { code: 'invalid_sidebar_request', message: 'Unexpected query field' });
      }
      const visible = new Set(page.entries.filter(entry => !entry.hidden && !entry.read_only).map(entry => entry.conversation_id));
      const previews = (state.taskCenter?.threads ?? [])
        .filter(thread => visible.has(thread.conversation.id) && (thread.enrolled || thread.goals?.length))
        .map(thread => [thread.conversation.id, { enrolled: thread.enrolled, total: thread.goals?.length ?? 0,
          title: thread.goals?.[0]?.title ?? null }]);
      if (previews.length) page.main_goals = Object.fromEntries(previews);
    }
    return json(res, 200, page);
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
    conversation_id: A, state: 'enabled', dormant_reason: null, revision: state.timerRevision ?? 2, generation: 1, next_due_ms: Date.now() + 1800000, controller_armed: true, controller_hold: null,
    instruction: state.timerText ?? `Synthetic timer instruction: read the synthetic runbook.\nThen report what changed. ${'A long unbroken word '.repeat(3)}${'x'.repeat(400)}` });
  const calendar = /^\/api\/v2\/timers\/(calendar(?:\/preview)?|[0-9a-f-]{36}\/(?:pause|policy|schedule))$/.exec(path);
  if (calendar) {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' });
    const request = JSON.parse(await body(req)); state.timerCalls.push({ route: calendar[1].replace(/[0-9a-f-]{36}/, ':id'), method: req.method, ...request });
    if (calendar[1] === 'calendar/preview') return json(res, 200, { summary: 'Hourly at :00', runs_ms: [1, 2, 3],
      runs_local: ['Wed 21 Oct 14:00 CEST', 'Wed 21 Oct 15:00 CEST', 'Wed 21 Oct 16:00 CEST'] });
    if (calendar[1].endsWith('/pause')) { state.timerPause = request.until_ms; return json(res, 200, { revision: 4, pause_until_ms: request.until_ms }); }
    if (calendar[1].endsWith('/schedule')) {
      if (request.expected_revision !== (state.timerRevision ?? 2)) return json(res, 409, { code: 'conflict' });
      state.timerRevision = request.expected_revision + 1;
      if (request.text !== undefined) state.timerText = request.text;
      return json(res, 200, { revision: state.timerRevision });
    }
    return json(res, 200, calendar[1] === 'calendar' ? { namespace: uuid(703), state: 'enabled' } : { revision: 4 });
  }
  return conversationApi(state, req, res, url);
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
