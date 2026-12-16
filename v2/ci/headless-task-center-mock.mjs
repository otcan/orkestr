// The Task Center reads the same synthetic request cards as Needs you.
const statuses = ['needs_you', 'working', 'waiting', 'ready_for_review', 'stalled', 'completed', 'unknown'];

const counter = (rows, open) => ({
  ...Object.fromEntries(statuses.map(status => [status, rows.filter(row => row.state === status).length])),
  needs_you: open.length, total: rows.length, exact: true,
});

function cursorPage(rows, query, max) {
  const match = /^page\+(\d+)&fixture$/.exec(query.get('cursor') ?? '');
  const start = Number(match?.[1] ?? 0);
  const limit = Math.min(max, Number(query.get('limit') ?? 50));
  const next = start + limit;
  return { rows: rows.slice(start, next), next_cursor: next < rows.length ? `page+${next}&fixture` : null,
    total: rows.length, truncated: next < rows.length };
}

function projectedGoals(state, thread) {
  return (thread.goals ?? []).map(goal => {
    const request = goal.pending_decision;
    if (!request) return goal;
    const answer = state.ledgerPosts.find(({ command }) =>
      command.kind === 'request.respond' && command.request_id === request.id);
    if (!answer) return { ...goal, next_recommendation: request.recommended ?? goal.next_recommendation };
    const approved = answer.command.response.option === 'approve';
    return { ...goal,
      objective: approved ? request.context : goal.objective,
      next_recommendation: approved ? request.recommended : goal.next_recommendation,
      pending_decision: null,
      latest_decision: { id: request.id, short_ref: request.short_ref, revision: 1,
        state: approved ? 'satisfied' : 'declined' },
    };
  });
}

const goalRank = goal => goal.pending_decision?.state === 'open' ? 0
  : ({ active: 1, paused: 2, failed: 2, done: 3 }[goal.status] ?? 4);

async function goalWrite(state, req, res, url, json, body) {
  const match = /^\/api\/v2\/task-center\/goals\/([^/]+)$/.exec(url.pathname);
  const create = req.method === 'POST' && url.pathname === '/api/v2/task-center/goals';
  if (!create && !(req.method === 'PUT' && match)) return false;
  if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') {
    json(res, 403, { message: 'CSRF required' });
    return true;
  }
  const thread = state.taskCenter.threads.find(thread =>
    create ? thread.conversation.id === url.searchParams.get('conversation')
      : thread.goals?.some(goal => goal.id === match[1]));
  const old = create ? null : thread?.goals.find(goal => goal.id === match[1]);
  const write = JSON.parse(await body(req));
  (state.taskCenter.goalAttempts ??= []).push(write);
  if (state.taskCenter.failGoalWrite) {
    state.taskCenter.failGoalWrite = false;
    json(res, 503, { message: 'Synthetic goal write interruption' });
    return true;
  }
  if (!thread?.enrolled || (!create && old.revision !== write.expected_revision)) {
    json(res, 409, { code: 'ledger_revision_conflict', message: 'Goal changed' });
    return true;
  }
  const goal = {
    ...old, id: old?.id ?? '00000000-0000-4000-8000-00000000800' + (state.taskCenter.goalWrites?.length ?? 0),
    title: write.title, objective: write.objective, status: write.status, owner: 'owner', owner_authored: true,
    progress: write.progress ?? old?.progress, next_recommendation: write.next_step ?? old?.next_recommendation, as_of_ms: Date.now(),
    evidence: old?.evidence ?? [], blockers: old?.blockers ?? [], linked_task_ids: old?.linked_task_ids ?? [],
    revision: (old?.revision ?? 0) + 1, last_actor: 'owner', priority: old?.priority ?? (thread.goals?.length ?? 0) + 1,
  };
  (state.taskCenter.goalWrites ??= []).push({ ...write, id: goal.id });
  if (old) thread.goals = thread.goals.map(value => value.id === old.id ? goal : value);
  else (thread.goals ??= []).push(goal);
  if (write.position) {
    const ordered = thread.goals.filter(item => item.id !== goal.id);
    ordered.splice(write.position - 1, 0, goal);
    thread.goals = ordered.map((item, index) => ({ ...item, priority: index + 1 }));
  }
  state.taskCenterSequence += 1;
  json(res, create ? 201 : 200, { command_id: write.command_id, kind: 'goal.set',
    applied: true, duplicate: false, event_sequence: state.taskCenterSequence,
    goal: { id: goal.id, revision: goal.revision } });
  return true;
}

// The browser case exercises refresh after a synthetic agent request. The
// server tests cover the actual Core authorization and command handling.
async function agentGoalUpdate(state, req, res, url, json, body) {
  const match = /^\/api\/v2\/conversations\/([^/]+)\/ledger\/commands$/.exec(url.pathname);
  if (req.method !== 'POST' || !match || req.headers['x-orkestr-agent-timer-grant'] !== 'synthetic-goal-grant') {
    return false;
  }
  const { command } = JSON.parse(await body(req));
  const row = state.taskCenter.threads.find(thread => thread.conversation.id === match[1]);
  const goal = row?.goals?.find(goal => goal.id === command.goal_id);
  if (goal?.owner_authored && (command.title !== undefined || command.objective !== undefined)) {
    json(res, 409, { code: 'ledger_goal_owner_authored', message: 'Owner-authored goal' });
    return true;
  }
  Object.assign(goal, { progress: command.progress, last_actor: 'agent', revision: goal.revision + 1 });
  state.taskCenterSequence += 1;
  json(res, 201, { applied: true });
  return true;
}

export async function taskCenterApi(state, req, res, url, json, body) {
  if (req.method === 'POST' && url.pathname === '/api/v2/task-center/enrollment-plan') {
    const { wave } = JSON.parse(await body(req));
    const reason = wave === null ? 'Eligible for preview' : `Eligible for wave ${wave}`;
    json(res, 200, {
      coverage: { enrolled: 0, pending: 1, excluded: 0 },
      items: [{ conversation: { id: '00000000-0000-4000-8000-00000000000a', title: 'Assistant' },
        wave: wave ?? 1, action: 'enroll', reason }],
      total: 1, truncated: false,
    });
    return true;
  }
  const settings = state.taskCenter?.iterationSettings;
  if (settings) {
    const thread = state.taskCenter.threads.find(row => row.conversation.id === settings.thread);
    const limits = url.pathname === `/api/v2/conversations/${settings.thread}/ledger/system-limits`;
    const goals = url.pathname === '/api/v2/task-center/goals' && url.searchParams.get('conversation') === settings.thread;
    if ((limits || goals) && req.method === 'PUT') {
      if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') {
        json(res, 403, { message: 'Session check failed' });
        return true;
      }
      const payload = JSON.parse(await body(req));
      settings.writes.push(payload);
      if (goals) {
        thread.goals_enabled = payload.goals_enabled;
        json(res, 200, { goals_enabled: thread.goals_enabled, changed: true });
        return true;
      }
      settings.limits = payload.limits;
    }
    if (limits) {
      json(res, 200, { limits: settings.limits, overridden: true,
        defaults: { per_hour: 6, per_day: 24, max_hops: 3 } });
      return true;
    }
  }
  if (await goalWrite(state, req, res, url, json, body)) return true;
  if (await agentGoalUpdate(state, req, res, url, json, body)) return true;
  if (req.method !== 'GET') return false;
  const checkpoint = state.taskCenter?.checkpoints?.[url.pathname];
  if (checkpoint) {
    json(res, 200, { task: { checkpoint } });
    return true;
  }
  if (!url.pathname.startsWith('/api/v2/task-center/')) return false;
  // The initial snapshot race holds all counters reads, including retries,
  // before they capture state. Task pages remain independently readable.
  if (url.pathname === '/api/v2/task-center/counters' && state.taskCenterCountersBarrier) {
    await state.taskCenterCountersBarrier;
  }
  const { rows = [], threads = [], pageSize = 50 } = state.taskCenter ?? {};
  const open = state.ledgerItems.filter(({ request }) => request.state === 'open');
  const current = rows.map(row => {
    const request_ids = row.request_ids.filter(id => open.some(({ request }) => request.id === id));
    return { ...row, request_ids,
      state: row.request_ids.length && !request_ids.length ? 'waiting' : row.state };
  });
  const q = url.searchParams;
  const history = /^\/api\/v2\/task-center\/goals\/([^/]+)\/history$/.exec(url.pathname);
  if (history) {
    const changes = (state.taskCenter?.goalWrites ?? []).filter(write => write.id === history[1]);
    json(res, 200, { events: [...changes].reverse().map((_, index) => ({
      sequence: changes.length - index, revision: changes.length - index,
      actor: 'owner', event: 'goal.set', occurred_ms: Date.now(),
    })), next_before: null });
    return true;
  }
  switch (url.pathname) {
    case '/api/v2/task-center/counters':
      json(res, 200, { ...counter(current, open), snapshot_revision: `fixture-${state.taskCenterSequence}-${state.ledgerPosts.length}` });
      return true;
    case '/api/v2/task-center/tasks':
      (state.taskCenterQueries ??= []).push(Object.fromEntries(q));
      json(res, 200, cursorPage(current.filter(row =>
        (!q.has('status') || row.state === q.get('status')) &&
        (!q.has('conversation') || row.conversation.id === q.get('conversation'))), q, pageSize));
      return true;
    case '/api/v2/task-center/goals/all': {
      const goals = threads.flatMap(thread => projectedGoals(state, thread)
        .map(goal => ({ conversation: thread.conversation, enrolled: thread.enrolled, goal: {
          ...goal, next_recommendation: goal.pending_decision?.recommended ?? goal.next_recommendation,
        } })));
      goals.sort((a, b) => goalRank(a.goal) - goalRank(b.goal) || a.goal.id.localeCompare(b.goal.id));
      json(res, 200, cursorPage(goals, q, state.taskCenter?.goalPageSize ?? 50));
      return true;
    }
    case '/api/v2/task-center/goals': {
      const thread = threads.find(thread => thread.conversation.id === q.get('conversation'));
      const goals = thread ? projectedGoals(state, thread) : [];
      json(res, 200, { goals_enabled: thread?.goals_enabled ?? false, goals, total: goals.length,
        brief: thread?.brief ?? null });
      return true;
    }
    case '/api/v2/task-center/threads': {
      const search = (q.get('search') ?? '').toLowerCase();
      const mode = q.get('goals');
      if (mode) (state.goalThreadQueries ??= []).push(Object.fromEntries(q));
      const needsDecision = thread => thread.goals.some(goal => goal.pending_decision?.state === 'open');
      const matched = threads.map(thread => ({ ...thread, goals: projectedGoals(state, thread)
        .map((goal, index) => ({ ...goal, priority: goal.priority ?? index + 1 })),
        counters: counter(current.filter(row => row.conversation.id === thread.conversation.id),
          open.filter(({ request }) => request.conversation_id === thread.conversation.id)) }))
        .filter(thread => !search || thread.conversation.title.toLowerCase().includes(search) ||
          thread.goals.some(goal => goal.title.toLowerCase().includes(search)));
      const withGoals = matched.filter(thread => thread.goals.length > 0).length;
      const goalCounts = { all: matched.length, with_goals: withGoals,
        decision_needed: matched.filter(needsDecision).length, no_goal_yet: matched.length - withGoals };
      const shown = matched.filter(thread => {
        if (q.get('without_goals') === 'true') return thread.enrolled && !thread.goals.length;
        if (mode === 'with_goals') return thread.goals.length > 0;
        if (mode === 'no_goal_yet') return !thread.goals.length;
        if (mode === 'decision_needed') return needsDecision(thread);
        return true;
      });
      if (mode) shown.sort((a, b) => Number(needsDecision(b)) - Number(needsDecision(a)));
      json(res, 200, { ...cursorPage(shown, q, mode ? state.taskCenter?.goalPageSize ?? 50 : 50),
        ...(mode ? { goal_counts: goalCounts } : {}) });
      return true;
    }
    default:
      return false;
  }
}
