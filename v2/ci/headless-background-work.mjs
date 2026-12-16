// Background-work controls stay discoverable without mounting a dashboard.
import assert from 'node:assert/strict';
import { A } from './headless-workspace-mock.mjs';
import { createLive } from './headless-live-channel-mock.mjs';
import { visibleClick } from './headless-request-answer-layout.mjs';

const id = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;

export async function backgroundWork({ page, state, origin }) {
  const taskId = id(5101);
  const goal = { id: id(5100), title: 'Maintain sample coverage', objective: 'Keep the sample current',
    owner: 'owner', owner_authored: true, status: 'active', as_of_ms: Date.now(), revision: 4,
    evidence: [], blockers: [], linked_task_ids: [taskId], last_actor: 'owner',
    continuous_task_options: [taskId], continuous: { task_id: taskId, policy_revision: 3,
      max_wakes: 7, wakes_used: 2, hold: null, latest: null } };
  const thread = { conversation: { id: A, title: 'Assistant' }, enrolled: true,
    goals_enabled: true, goals: [goal] };
  const settings = { thread: A, limits: { per_hour: 6, per_day: 24, max_hops: 3 }, writes: [] };
  state.taskCenter = { threads: [thread], iterationSettings: settings, rows: [
    { conversation: thread.conversation, task_id: taskId, task_number: 1, revision: 1,
      state: 'waiting', current_task: 'Verify the next sample', request_ids: [] },
  ] };
  state.ledgerItems = [];
  state.liveChannel = createLive();
  const text = (selector, value) => page.waitForFunction((selector, value) =>
    document.querySelector(selector)?.textContent.includes(value), {}, selector, value);
  const panel = '.background-work-settings';
  const goalSettings = '.background-goal-settings';
  const policy = `${goalSettings} .background-policy[data-goal="${goal.id}"]`;
  const limitsReads = () => state.requests.filter(call => call === 'GET /api/v2/conversations/:id/ledger/system-limits').length;
  const posts = state.ledgerPosts.length;
  const intakes = state.intakePosts.length;
  const before = limitsReads();

  await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer');
  await page.click('#more-tabs-toggle');
  const openSettings = await page.waitForFunction(() => [...document.querySelectorAll('.more-item')]
    .find(button => button.textContent === 'Chat settings'));
  await openSettings.asElement().click();
  await page.waitForSelector('form[aria-label="Thread settings"]');
  await page.waitForSelector(`${panel} > button[aria-expanded=false]`, { visible: true });
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${A}/settings`);
  assert.equal(limitsReads(), before, 'closed settings do not load background-work controls');
  assert.equal(settings.writes.length, 0);
  assert.equal(state.ledgerPosts.length, posts);

  await visibleClick(page, `${panel} > button[aria-expanded=false]`);
  await text(panel, 'Automatic follow-ups on');
  await visibleClick(page, `${panel} [data-follow-ups]`);
  await text(panel, 'Automatic follow-ups off');
  assert.deepEqual(settings.writes.at(-1), { limits: { per_hour: 0, per_day: 0, max_hops: 0 } });
  await page.waitForSelector(`${panel} [data-follow-ups]:not(:disabled)`);
  await visibleClick(page, `${panel} [data-follow-ups]`);
  await text(panel, 'Automatic follow-ups on');
  assert.deepEqual(settings.writes.at(-1), { limits: { per_hour: 3, per_day: 3, max_hops: 3 } });

  await visibleClick(page, '.chat-settings-advanced > summary');
  await visibleClick(page, `${goalSettings} > button[aria-expanded=false]`);
  await text(policy, '2 used of a lifetime limit of 7');
  assert.equal(goal.continuous.max_wakes, 7, 'opening settings preserves the owner’s existing cap');
  assert.equal(goal.continuous.wakes_used, 2, 'opening settings preserves lifetime usage');
  assert.equal(state.ledgerPosts.length, posts, 'reading an existing policy never expands its allowance');
  await text(goalSettings, 'Goal tracking on');
  await page.waitForSelector(`${policy} .disable-continuous-work:not(:disabled)`);
  await visibleClick(page, `${policy} .disable-continuous-work`);
  await text(policy, 'Automatic follow-ups off');
  assert.deepEqual(state.ledgerPosts.at(-1).command, { kind: 'goal.continuous_policy',
    goal_id: goal.id, task_id: taskId, expected_goal_revision: 4, expected_policy_revision: 3, max_wakes: 0 });
  assert.equal(goal.continuous.wakes_used, 2, 'disabling preserves previous usage');

  await visibleClick(page, `${policy} summary`);
  await page.$eval(`${policy} input`, input => {
    input.value = '4'; input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await page.waitForSelector(`${policy} details button:not(:disabled)`);
  await visibleClick(page, `${policy} details button`);
  await text(policy, '2 used of a lifetime limit of 4');
  assert.deepEqual(state.ledgerPosts.at(-1).command, { kind: 'goal.continuous_policy',
    goal_id: goal.id, task_id: taskId, expected_goal_revision: 4, expected_policy_revision: 4, max_wakes: 4 });

  await visibleClick(page, `${goalSettings} [data-goal-updates]`);
  await text(goalSettings, 'Goal tracking off');
  await page.waitForSelector(`${policy} .disable-continuous-work:not(:disabled)`);
  await visibleClick(page, `${policy} .disable-continuous-work`);
  await text(policy, 'Automatic follow-ups off');
  assert.deepEqual(state.ledgerPosts.at(-1).command, { kind: 'goal.continuous_policy',
    goal_id: goal.id, task_id: taskId, expected_goal_revision: 4, expected_policy_revision: 5, max_wakes: 0 });
  assert.equal(goal.continuous.wakes_used, 2, 'an existing policy stays controllable with goal tracking off');
  await visibleClick(page, `${policy} summary`);
  await page.$eval(`${policy} input`, input => {
    input.value = '4'; input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await page.waitForSelector(`${policy} details button:disabled`);
  assert.equal(await page.$eval(`${policy} details button`, button => button.disabled), true,
    'goal tracking off prevents enabling continuous work');
  assert.equal(state.ledgerPosts.length, posts + 3);
  assert.equal(state.intakePosts.length, intakes, 'changing policy does not dispatch work');
}
