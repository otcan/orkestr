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
    if (!answer) return goal;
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
  if (req.method !== 'GET') return false;
  const checkpoint = state.taskCenter?.checkpoints?.[url.pathname];
  if (checkpoint) {
    json(res, 200, { task: { checkpoint } });
    return true;
  }
  if (!url.pathname.startsWith('/api/v2/task-center/')) return false;
  const { rows = [], threads = [], pageSize = 50 } = state.taskCenter ?? {};
  const open = state.ledgerItems.filter(({ request }) => request.state === 'open');
  const current = rows.map(row => {
    const request_ids = row.request_ids.filter(id => open.some(({ request }) => request.id === id));
    return { ...row, request_ids,
      state: row.request_ids.length && !request_ids.length ? 'waiting' : row.state };
  });
  const q = url.searchParams;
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
        .map(goal => ({ conversation: thread.conversation, goal: {
          ...goal, next_recommendation: goal.pending_decision?.recommended ?? goal.next_recommendation,
        } })));
      goals.sort((a, b) => goalRank(a.goal) - goalRank(b.goal) || a.goal.id.localeCompare(b.goal.id));
      json(res, 200, cursorPage(goals, q, state.taskCenter?.goalPageSize ?? 50));
      return true;
    }
    case '/api/v2/task-center/threads':
      json(res, 200, cursorPage(threads.map(thread => ({ ...thread, goals: projectedGoals(state, thread),
        counters: counter(current.filter(row => row.conversation.id === thread.conversation.id),
          open.filter(({ request }) => request.conversation_id === thread.conversation.id)) })), q, 50));
      return true;
    default:
      return false;
  }
}
