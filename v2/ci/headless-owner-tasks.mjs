import assert from 'node:assert/strict';
import { A, uuid } from './headless-workspace-fixtures.mjs';

const panel = '.chat-goal-panel';
const bar = '.chat-goal-bar';
const modal = '.owner-task-dialog[open]';
const message = n => `li:has([data-message-id="${uuid(n)}"])`;
const text = (page, selector, expected) => page.waitForFunction(
  (css, value) => document.querySelector(css)?.textContent.includes(value),
  {}, selector, expected,
);
async function clickLabel(page, scope, label) {
  const button = await page.waitForFunction((selector, value) =>
    Array.from(document.querySelectorAll(`${selector} button`))
      .find(button => button.textContent.trim() === value && !button.disabled && button.getClientRects().length),
  {}, scope, label);
  await button.asElement().click();
  await button.dispose();
}

export async function ownerTasks({ page, state, origin, phone }) {
  const firstGoal = uuid(4411), secondGoal = uuid(4412);
  const makeRow = (n, fields) => ({
    task_id: uuid(5500 + n), task_number: n, t_ref: `T-${n}`,
    conversation: { id: A, title: 'Assistant' },
    request_ids: [], state: 'working', revision: 1, owner_status: 'active',
    goal_id: null, linked_message_ids: [], ...fields,
  });
  const primary = makeRow(31, {
    goal_id: firstGoal, current_task: 'Review synthetic samples',
    completion_criteria: 'Two samples reviewed', linked_message_ids: [uuid(4511)],
    evidence: [{ kind: 'test', reference: 'Sample check', validation: 'Recorded result' }],
  });
  state.messages[A] = [
    { message_id: uuid(4511), sequence: 1, actor_kind: 'owner', text: 'Review the samples' },
    { message_id: uuid(4512), sequence: 2, actor_kind: 'owner', text: 'Record a synthetic result' },
  ];
  const oldLive = state.liveChannel;
  const oldTaskCenter = state.taskCenter;
  state.liveChannel = null;
  const goals = [
    { id: firstGoal, priority: 1, title: 'Complete sample review' },
    { id: secondGoal, priority: 2, title: 'Record sample results' },
  ].map(goal => ({
    ...goal, owner: 'owner', owner_authored: true, status: 'active', revision: 1, last_actor: 'owner',
    evidence: [], blockers: [], linked_task_ids: [],
  }));
  state.taskCenter = {
    rows: [],
    threads: [{ conversation: { id: A, title: 'Assistant' }, enrolled: true, goals }],
  };
  const fixture = state.ownerTasks = {
    conversation: A,
    goals: goals.map(({ id, priority, title }) => ({ goal_id: id, goal_n: priority, title })),
    tasks: [primary, makeRow(32, { current_task: 'Check the fixture', owner_status: 'planned' }),
      makeRow(33, { goal_id: firstGoal, current_task: 'Finished review', owner_status: 'done' })],
    plans: {
      [primary.task_id]: { provider: 'claude', updated_ms: Date.now() - 120000, items: [
        { text: 'Prepare the sample', status: 'completed' },
        { text: 'Verify the sample', status: 'in_progress' },
        { text: 'Record the result', status: 'pending' },
      ] },
    },
    posts: [{
      id: uuid(4513), conversation_id: A, request_key: 'fixture-task-registration', author: 'coordinator',
      label: 'Coordinator', provider: null, model: null, text: 'Registered as T-32 → Goal 1.',
      after_sequence: 2, created_ms: Date.now() - 5000, delivered_ms: null,
    }],
    commands: [], loseGoalOnce: true,
  };
  if (phone) await page.setViewport({ width: 320, height: 720, isMobile: true, hasTouch: true });
  try {
    await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForSelector(panel, { visible: true });
    await text(page, `${panel} [data-goal="${firstGoal}"] .chat-goal-group-heading`, 'Goal 1 · main');
    await text(page, `${panel} [data-goal="${secondGoal}"] .chat-goal-group-heading`, 'Goal 2');
    await text(page, `${panel} .chat-goal-no-goal`, 'No goal');
    await page.waitForSelector(`${panel} .chat-goal-no-goal [data-task="${uuid(5532)}"]`, { visible: true });
    await text(page, `${bar} [data-task-slot="thread-open-task-count"]`, '2 open tasks');
    await text(page, '.conversation-choice[aria-current="page"] [data-task-slot="sidebar-open-task-count"]', '2 open tasks');
    await text(page, `#owner-task-row-${primary.task_id} + div`, 'Plan mirrored from Claude Code');
    assert.equal(await page.$eval(`#owner-task-row-${primary.task_id}`, node => node.offsetHeight >= 44), true);

    await clickLabel(page, `${panel} header`, 'New task');
    await page.waitForSelector(modal);
    assert.equal(await page.$eval(`${modal} input[required]`, node => node.value), '');
    await page.keyboard.press('Escape');
    await page.waitForSelector(modal, { hidden: true });

    await clickLabel(page, message(4512), 'Make task');
    await page.waitForSelector(modal);
    assert.equal(await page.$eval(`${modal} input[required]`, node => node.value), 'Record a synthetic result');
    assert.equal(await page.$eval(modal, node => node.getAttribute('aria-labelledby')), 'owner-task-dialog-title');
    if (phone) {
      assert.equal(await page.$eval(modal, node => node.classList.contains('owner-task-dialog-full-width')), true);
      assert.equal(await page.$eval(modal, node => Math.round(node.getBoundingClientRect().width)), 320);
      assert.equal(await page.$eval(`${modal} button[type=submit]`, node => node.offsetHeight >= 44), true);
    }
    assert.equal(await page.evaluate(() => document.activeElement?.matches('.owner-task-dialog input[required]')), true);
    await page.keyboard.press('Escape');
    await page.waitForSelector(modal, { hidden: true });
    assert.equal(await page.evaluate(() => document.activeElement?.textContent.trim()), 'Make task');

    await clickLabel(page, message(4512), 'Link to task');
    await text(page, modal, 'Open tasks');
    assert.ok(!(await page.$eval(modal, node => node.textContent.includes('Finished review'))));
    await page.click(`${modal} [data-task="${primary.task_id}"]`);
    await text(page, message(4512), 'T-31 Review synthetic samples');

    await clickLabel(page, message(4511), 'T-31 Review synthetic samples');
    await page.waitForSelector(`${modal} button[aria-pressed=true]`);
    assert.equal(await page.$eval(`${modal} button[aria-pressed=true]`, node => node.textContent), 'Active');
    assert.equal(await page.$$eval(`${modal} .owner-task-status-buttons button`, nodes => nodes.length), 6);
    await text(page, modal, 'Linked messages (2)');
    await clickLabel(page, modal, 'Waiting');
    await page.select(`${modal} select`, secondGoal);
    await clickLabel(page, modal, 'Save');
    await text(page, modal, 'Synthetic interruption');
    await clickLabel(page, modal, 'Retry save');
    await page.waitForSelector(modal, { hidden: true });
    assert.deepEqual(fixture.commands.map(call => call.command.kind), [
      'task.link_message', 'task.owner_edit', 'task.set_goal', 'task.set_goal',
    ]);
    assert.equal(fixture.commands[2].command_id, fixture.commands[3].command_id);
    assert.equal(fixture.commands[2].command.expected_revision, 3);

    await clickLabel(page, message(4512), 'T-31 Review synthetic samples');
    await page.waitForSelector(`${modal} .owner-task-links > li:nth-child(2) button`);
    await page.click(`${modal} .owner-task-links > li:nth-child(2) button`);
    await text(page, modal, 'Linked messages (1)');
    await clickLabel(page, modal, 'Save');
    await page.waitForSelector(modal, { hidden: true });
    assert.equal(fixture.commands.at(-1).command.kind, 'task.unlink_message');

    await clickLabel(page, message(4512), 'Make task');
    await page.waitForSelector(modal);
    await page.type(`${modal} textarea`, 'Evidence recorded');
    await page.click(`${modal} input[type=checkbox]`);
    await clickLabel(page, modal, 'Create task');
    await page.waitForSelector(modal, { hidden: true });
    await text(page, message(4512), 'T-34 Record a synthetic result');
    assert.equal(fixture.commands.at(-1).command.kind, 'task.owner_create');
    assert.deepEqual(fixture.commands.at(-1).command.source_message_ids, [uuid(4512)]);
    assert.equal(fixture.commands.at(-1).command.start_now, true);

    await clickLabel(page, '.owner-task-registered', 'Not a task');
    await page.waitForSelector('.owner-task-registered', { hidden: true });
    assert.equal(fixture.commands.at(-1).command.kind, 'task.not_a_task');
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);

    await page.goto(`${origin}/#ledger/goals`, { waitUntil: 'domcontentloaded' });
    const goalTasks = id => `.task-center-goal-thread[data-thread="${A}"] [data-goal="${id}"] [data-task-slot="goal-open-tasks"]`;
    await text(page, goalTasks(firstGoal), '0 open tasks');
    assert.equal(await page.$(`${goalTasks(firstGoal)} .owner-task-row`), null);
    await text(page, goalTasks(secondGoal), '1 open task');
    await page.click(`${goalTasks(secondGoal)} [data-task="${primary.task_id}"]`);
    await page.waitForSelector(`${modal} input[required]`);
    assert.equal(await page.$eval(`${modal} input[required]`, node => node.value), 'Review synthetic samples');
    await page.keyboard.press('Escape');
    await page.waitForSelector(modal, { hidden: true });
  } finally {
    state.liveChannel = oldLive;
    state.taskCenter = oldTaskCenter;
    delete state.ownerTasks;
  }
}
