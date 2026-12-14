import assert from 'node:assert/strict';
import { A, B } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';

const tab = name => `.task-center-views a[href="#ledger/${name}"]`;
const form = label => `dialog[open][aria-modal="true"] form[aria-label="${label}"]`;
const button = async (page, container, label) => {
  const handle = await page.waitForFunction((selector, text) =>
    [...document.querySelectorAll(`${selector} button`)].find(button =>
      button.textContent.trim() === text && !button.matches(':disabled') && button.getClientRects().length),
    { timeout: 10000 }, container, label);
  try {
    await handle.asElement().click();
  } finally {
    await handle.dispose();
  }
};

function emptyThreads(state) {
  const thread = (id, title) => ({
    conversation: { id, title }, goals: [], goals_enabled: false, enrolled: true, blockers: [],
    objective: null, latest_progress: null, enrollment_source: 'fixture', excluded_reason: null,
  });
  const a = thread(A, 'Assistant');
  const b = thread(B, 'Research notes');
  state.taskCenter = { rows: [], threads: [a, b] };
  state.ledgerItems = [];
  state.liveChannel = createLive();
  return { a, b };
}

export async function goalEditorOpens({ page, state, origin }) {
  emptyThreads(state);
  await page.goto(`${origin}/#ledger/goals`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector(tab('goals'), { visible: true });
  await page.click('.task-center-goal-filters button:first-child');
  await button(page, `[data-thread="${A}"]`, 'Set goal');
  const dialog = 'dialog[open][aria-modal="true"][aria-label="Set goal"]';
  await page.waitForSelector(`${dialog} form[aria-label="Set goal"]`, { visible: true });
  assert.equal(state.taskCenter.goalAttempts?.length ?? 0, 0, 'opening the editor never writes a goal');
  await button(page, dialog, 'Cancel');
  await page.waitForSelector(dialog, { hidden: true });
}

export async function goalAuthoring({ page, state, origin, phone }) {
  const { a, b } = emptyThreads(state);
  const text = (selector, phrase) => page.waitForFunction(
    (selector, phrase) => document.querySelector(selector)?.textContent.includes(phrase),
    { timeout: 10000 }, selector, phrase);
  const click = (container, label) => button(page, container, label);
  const draft = async (label, title, objective, status = 'active') => {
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
  const byThread = `.task-center-thread:has(a[href="#conversation/${A}"])`;
  await click(byThread, 'Set goal');
  await draft('Set goal', 'Publish <sample> coverage', 'Two reports appear in the catalog.');
  await click(form('Set goal'), 'Save goal');
  await text(`${byThread} [data-state=owner-set]`, 'Owner-set');
  assert.match(a.goals[0].title, /<sample>/);
  assert.equal(await page.$(`${byThread} sample`), null, 'HTML-looking titles render as text');

  await page.click(tab('goals'));
  await page.waitForSelector('.task-center-goal-filters button:first-child', { visible: true });
  await page.click('.task-center-goal-filters button:first-child');
  const empty = `[data-thread="${B}"]`;
  await text(empty, 'Research notes');
  await click(empty, 'Set goal');
  await draft('Set goal', 'Publish an independent catalog', 'Two independent reports are visible.');
  await click(form('Set goal'), 'Save goal');
  await text(empty, '1 goal');
  const row = `.task-center-row[data-goal="${b.goals[0].id}"]`;
  await text(`${row} [data-state=owner-set]`, 'Owner-set');
  await page.click(`${row} > details > summary`);
  await click(row, 'Edit goal');
  const dialog = `${row} dialog[open]`;
  await page.waitForSelector(`${dialog}[aria-modal=true]`);
  assert.equal(await page.$eval(`${dialog} textarea`, el => document.activeElement === el), true);
  await click(dialog, 'History');
  await text(`${dialog} [aria-label="Goal history"]`, 'Goal set');
  await page.keyboard.press('Escape');
  await page.waitForSelector(dialog, { hidden: true });
  await page.waitForFunction(selector =>
    document.activeElement === document.querySelector(`${selector} button[aria-haspopup=dialog]`), {}, row);
  await page.keyboard.press('Enter');
  await draft('Edit goal', 'Publish the verified independent catalog', 'Two report receipts are visible.', 'paused');
  assert.ok(await page.evaluate(() => {
    const pane = document.querySelector('.workspace-page');
    return document.documentElement.scrollWidth <= innerWidth && pane.scrollWidth <= pane.clientWidth;
  }), 'the goal form fits its viewport');
  b.goals[0].revision += 1;
  b.goals[0].progress = 'A newer observation from the thread';
  await click(form('Edit goal'), 'Save goal');
  await text(`${row} [role=alert]`, 'Reload latest');
  assert.equal(await page.$eval(`${form('Edit goal')} [type=submit]`, el => el.disabled), true);
  await click(dialog, 'Reload latest');
  await text(`${dialog} dl`, 'A newer observation from the thread');
  assert.equal(await page.$eval(`${dialog} textarea`, el => el.value), 'Publish the verified independent catalog');
  if (!phone) {
    await page.setViewport({ width: 640, height: 430 });
    assert.ok(await page.$eval(dialog, el => {
      const area = el.getBoundingClientRect();
      return area.left >= 0 && area.right <= innerWidth && area.top >= 0 && area.bottom <= innerHeight;
    }), 'the modal fits the equivalent 200% desktop zoom viewport');
    await page.setViewport({ width: 1280, height: 860 });
  }
  state.taskCenter.failGoalWrite = true;
  await click(form('Edit goal'), 'Save goal');
  await text(`${row} [role=alert]`, 'unavailable');
  await click(form('Edit goal'), 'Save goal');
  await text(row, 'Publish the verified independent catalog');
  await text(row, 'Two report receipts are visible.');

  await text(`${row} [data-state=paused]`, 'Paused');
  assert.equal(state.taskCenter.goalWrites.length, 3);
  assert.equal(state.taskCenter.goalWrites.at(-1).expected_revision, 2);
  assert.equal(b.goals[0].progress, 'A newer observation from the thread');
  assert.equal(state.taskCenter.goalAttempts.at(-1).command_id, state.taskCenter.goalAttempts.at(-2).command_id);

  await click(empty, 'Add goal');
  await draft('Add goal', 'Publish independent test cases', 'The test cases are checked in.');
  await page.click(`${form('Add goal')} input[type=checkbox]`);
  await click(form('Add goal'), 'Save goal');
  await text(empty, '2 goals');
  const main = `${empty} .task-center-row:first-child`;
  await text(`${main} h4`, 'Publish independent test cases');
  assert.deepEqual(await page.$$eval(`${empty} .task-center-row h4`, rows => rows.map(row => row.textContent)),
    ['Publish independent test cases', 'Publish the verified independent catalog']);

  if (!await page.$eval(`${row} > details`, details => details.open)) {
    await page.click(`${row} > details > summary`);
  }
  await click(row, 'Edit goal');
  await page.waitForSelector(dialog, { visible: true });
  await page.select(`${dialog} select`, 'done');
  await click(dialog, 'Move up');
  // Check the tell-thread control by its label without relying on dialog ordering.
  const tell = await page.evaluateHandle(selector => [...document.querySelectorAll(`${selector} label`)]
    .find(label => label.textContent.includes('Tell the thread now'))?.querySelector('input'), dialog);
  await tell.asElement().click();
  await click(form('Edit goal'), 'Save goal');
  await text(`${main} [data-state=done]`, 'Done');
  assert.equal(state.taskCenter.goalWrites.at(-1).position, 1);
  assert.equal(state.taskCenter.goalWrites.at(-1).tell_thread, true);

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
