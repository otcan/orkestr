import assert from 'node:assert/strict';
import { A, B } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';

export async function goalAuthoring({ page, state, origin, phone }) {
  const thread = (id, title) => ({
    conversation: { id, title }, goals: [], goals_enabled: false, enrolled: true, blockers: [],
    objective: null, latest_progress: null, enrollment_source: 'fixture', excluded_reason: null,
  });
  const a = thread(A, 'Assistant');
  const b = thread(B, 'Research notes');
  state.taskCenter = { rows: [], threads: [a, b] };
  state.ledgerItems = [];
  state.liveChannel = createLive();
  const tab = name => `.task-center-views a[href="#ledger/${name}"]`;
  const form = label => `form[aria-label="${label}"]`;
  const text = (selector, phrase) => page.waitForFunction(
    (selector, phrase) => document.querySelector(selector)?.textContent.includes(phrase),
    { timeout: 10000 }, selector, phrase);
  const button = async (container, label) => {
    const handle = await page.evaluateHandle((selector, text) =>
      [...document.querySelectorAll(`${selector} button`)].find(button => button.textContent.trim() === text),
    container, label);
    assert.ok(handle.asElement(), `Found ${label} in ${container}`);
    await handle.asElement().click();
  };
  const draft = async (label, title, objective, next, status = 'active') => {
    const editor = form(label);
    await page.waitForSelector(editor, { visible: true });
    const set = async (selector, value) => {
      await page.$eval(`${editor} ${selector}`, el => { el.focus(); el.select(); });
      await page.keyboard.type(value);
    };
    await set('label:first-of-type textarea', title);
    await set('label:nth-of-type(2) textarea', objective);
    await page.select(`${editor} select`, status);
  };

  await page.goto(`${origin}/#ledger/threads`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  assert.equal(await page.evaluate(() => innerWidth), phone ? 390 : 1280);
  const byThread = '.task-center-thread:first-child';
  await text(byThread, 'Set goal');
  await button(byThread, 'Set goal');
  await draft('Set goal', 'Publish <sample> coverage', 'Two reports appear in the catalog.', 'Check the first report');
  await button(form('Set goal'), 'Save goal');
  await text(`${byThread} [data-state=owner-set]`, 'Owner-set');
  assert.match(a.goals[0].title, /<sample>/);
  assert.equal(await page.$(`${byThread} sample`), null, 'HTML-looking titles render as text');

  await page.click(tab('goals'));
  const empty = `[data-thread="${B}"]`;
  await text(empty, 'Research notes');
  await button(empty, 'Set goal');
  await draft('Set goal', 'Publish an independent catalog', 'Two independent reports are visible.', 'Review a sample');
  await button(form('Set goal'), 'Save goal');
  await text(empty, '1 goal');
  const row = `.task-center-row[data-goal="${b.goals[0].id}"]`;
  await text(`${row} [data-state=owner-set]`, 'Owner-set');
  await button(row, 'Edit goal');
  await draft('Edit goal', 'Publish the verified independent catalog', 'Two report receipts are visible.', 'Check receipts', 'paused');
  assert.ok(await page.evaluate(() => {
    const pane = document.querySelector('.workspace-page');
    return document.documentElement.scrollWidth <= innerWidth && pane.scrollWidth <= pane.clientWidth;
  }), 'the goal form fits its viewport');
  state.taskCenter.failGoalWrite = true;
  await button(form('Edit goal'), 'Save goal');
  await text(`${row} [role=alert]`, 'unavailable');
  await button(form('Edit goal'), 'Save goal');
  await text(row, 'Publish the verified independent catalog');
  await text(row, 'Two report receipts are visible.');

  await text(`${row} [data-state=paused]`, 'Paused');
  assert.equal(state.taskCenter.goalWrites.length, 3);
  assert.equal(state.taskCenter.goalAttempts.at(-1).command_id, state.taskCenter.goalAttempts.at(-2).command_id);

  await button(empty, 'Add goal');
  await draft('Add goal', 'Publish independent test cases', 'The test cases are checked in.', '');
  await page.click(`${form('Add goal')} input[type=checkbox]`);
  await button(form('Add goal'), 'Save goal');
  await text(empty, '2 goals');
  const main = `${empty} .task-center-row:first-child`;
  await text(main, 'Publish independent test cases');
  assert.equal(await page.$eval(`${main} [data-priority]`, el => el.textContent), '1');

  const update = fields => fetch(`${origin}/api/v2/conversations/${B}/ledger/commands`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', 'x-orkestr-agent-timer-grant': 'synthetic-goal-grant' },
    body: JSON.stringify({ command: { kind: 'goal.update', goal_id: b.goals.find(goal => goal.title === 'Publish the verified independent catalog').id, ...fields } }),
  });
  const rejected = await update({ title: 'Replace the goal', objective: 'Replace the done condition' });
  assert.equal(rejected.status, 409);
  assert.equal((await rejected.json()).code, 'ledger_goal_owner_authored');
  assert.equal((await update({ progress: 'An agent verified the first receipt.' })).status, 201);
  assert.ok(pushChanged(state, '/api/v2/task-center/counters') > 0);
  await text(row, 'An agent verified the first receipt.');
  await text(row, 'Publish the verified independent catalog');
  await text(row, 'Two report receipts are visible.');
  await text(`${row} [data-state=owner-set]`, 'Owner-set');
}
