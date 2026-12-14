import { uuid } from './headless-workspace-fixtures.mjs';

const lifecycle = task => ({ done: 'completed', dropped: 'cancelled', planned: 'planned' })[task.owner_status] ?? 'active';

export async function ownerTasksApi(state, req, res, url, json, body) {
  const mock = state.ownerTasks;
  if (!mock) return false;
  const { conversation, tasks, goals } = mock;
  const ledger = `/api/v2/ledger/conversations/${conversation}`;
  if (req.method === 'GET' && url.pathname === `${ledger}/tasks`) {
    mock.threadReads += 1;
    const groups = [...goals, { goal_id: null, goal_n: null, title: 'No goal' }].map(goal => ({
      ...goal, tasks: tasks.filter(task => task.goal_id === goal.goal_id),
    }));
    json(res, 200, { groups, total: tasks.length, truncated: false, next_cursor: null });
    return true;
  }
  if (req.method === 'POST' && url.pathname === `${ledger}/tasks-for-messages`) {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') {
      json(res, 403, { message: 'CSRF required' });
      return true;
    }
    const { message_ids } = JSON.parse(await body(req));
    const messages = message_ids.map(message_id => ({
      message_id, truncated: false,
      tasks: tasks.filter(task => task.linked_message_ids.includes(message_id))
        .map(({ task_id, t_ref, current_task }) => ({ task_id, t_ref, title: current_task })),
    }));
    json(res, 200, { messages });
    return true;
  }
  if (req.method === 'GET' && url.pathname.startsWith('/api/v2/ledger/tasks/')) {
    const task = tasks.find(task => url.pathname.endsWith(task.task_id));
    if (!task) return false;
    mock.metaReads.set(task.task_id, (mock.metaReads.get(task.task_id) ?? 0) + 1);
    const created_ms = Date.now() - 300000;
    json(res, 200, {
      task: {
        id: task.task_id, short_ref: task.t_ref, conversation_id: conversation,
        task_key: `fixture-${task.task_number}`, title: task.current_task, outcome: task.current_task,
        acceptance: task.completion_criteria ?? '', revision: task.revision,
        lifecycle: lifecycle(task), control: task.owner_status === 'waiting' ? 'paused' : 'enabled',
        priority: 1, created_by: 'owner', created_ms, updated_ms: created_ms,
        display: task.owner_status === 'waiting' ? 'paused' : (task.owner_status === 'active' ? 'working' : lifecycle(task)), open_requests: 0,
      },
      requests: [], responses: [], continuations: [], runs: [], events: [],
      agent_plan: mock.plans[task.task_id] ?? null,
    });
    return true;
  }
  if (req.method === 'GET' && url.pathname === `/api/v2/conversations/${conversation}/posts`) {
    json(res, 200, { conversation_id: conversation, posts: mock.posts });
    return true;
  }
  if (req.method !== 'POST' || url.pathname !== '/api/v2/ledger/commands') return false;
  const sent = JSON.parse(await body(req));
  if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') {
    json(res, 403, { message: 'CSRF required' });
    return true;
  }
  mock.commands.push(sent);
  const { command, command_id } = sent;
  let task = tasks.find(task => task.task_id === command.task_id);
  if (command.kind === 'task.owner_create') {
    const task_number = 31 + tasks.length;
    task = {
      conversation: { id: conversation, title: 'Assistant' }, task_id: uuid(5500 + task_number),
      task_number, t_ref: `T-${task_number}`, state: command.start_now ? 'working' : 'unknown',
      owner_status: command.start_now ? 'active' : 'planned', request_ids: [],
      revision: 1, current_task: command.title, completion_criteria: command.done_when,
      goal_id: command.goal_id, due_ms: command.due_ms, linked_message_ids: command.source_message_ids,
    };
    tasks.push(task);
  } else {
    if (task && command.kind === 'task.owner_edit' && mock.conflictOwnerEditOnce) {
      mock.conflictOwnerEditOnce = false;
      task.owner_status = 'waiting';
      task.state = 'waiting';
      task.revision += 1;
    }
    if (!task || task.revision !== command.expected_revision) {
      json(res, 409, { message: 'Synthetic revision changed' });
      return true;
    }
    if (command.kind === 'task.set_goal' && mock.loseGoalOnce) {
      mock.loseGoalOnce = false;
      json(res, 503, { message: 'Synthetic interruption' });
      return true;
    }
    if (command.kind === 'task.set_goal' && mock.conflictGoalOnce) {
      mock.conflictGoalOnce = false;
      task.revision += 1;
      json(res, 409, { message: 'Synthetic revision changed' });
      return true;
    }
    if (command.kind === 'task.owner_edit') {
      task.current_task = command.title ?? task.current_task;
      if (command.status) {
        task.owner_status = command.status;
        task.state = ({ waiting: 'waiting', done: 'completed' })[command.status] ?? 'unknown';
      }
      task.completion_criteria = command.done_when ?? task.completion_criteria;
      if ('due_ms' in command) task.due_ms = command.due_ms;
    }
    if (command.kind === 'task.set_goal') task.goal_id = command.goal_id;
    if (command.kind === 'task.link_message') task.linked_message_ids.push(command.message_id);
    if (command.kind === 'task.unlink_message') task.linked_message_ids = task.linked_message_ids.filter(id => id !== command.message_id);
    if (command.kind === 'task.not_a_task') {
      task.owner_status = 'dropped';
      task.state = 'unknown';
      task.linked_message_ids = [];
      task.goal_id = null;
    }
    task.revision += 1;
  }
  json(res, 201, {
    command_id, kind: command.kind, applied: true, duplicate: false,
    event_sequence: mock.commands.length,
    task: { id: task.task_id, short_ref: task.t_ref, revision: task.revision, lifecycle: lifecycle(task), control: task.owner_status === 'waiting' ? 'paused' : 'enabled' },
  });
  return true;
}
