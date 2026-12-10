import assert from 'node:assert/strict';
import { A, B, C } from './headless-workspace-mock.mjs';
import { createLive } from './headless-live-channel-mock.mjs';
import { request } from './headless-needs-you.mjs';

const id = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const goal = (n, fields) => ({
  id: id(n), title: 'Review a sample', objective: null, status: 'unknown', owner: 'unknown',
  as_of_ms: Date.now() - 60000, progress: null, evidence: [], blockers: [], linked_task_ids: [],
  next_recommendation: null, revision: 1, source_failure: null, last_actor: 'agent',
  last_agent_run_id: id(4050), pending_decision: null, latest_decision: null, ...fields,
});
const thread = (id, title, goals) => ({
  conversation: { id, title }, goals, goals_enabled: true, enrolled: true, blockers: [],
  objective: null, latest_progress: null, enrollment_source: 'fixture', excluded_reason: null,
});
const decision = (number, conversation, title, context) =>
  request(number, conversation, title, 'choice', 'Change the approved objective?', {
    blocking: false, context, recommended: 'Compare the synthetic evidence.',
    after_answer: 'Approval records this objective in the ledger.',
    options: [{ key: 'approve', label: 'Approve' }, { key: 'decline', label: 'Decline' }],
  });

export async function taskCenterGoals({ page, state, origin, phone }) {
  const approve = decision(21, B, 'Synthetic sales desk', 'Review two sample reports');
  const decline = decision(22, C, 'Synthetic customer radar', 'Switch to an unverified sample');
  const threads = [
    thread(A, 'Synthetic outreach lane', [
      goal(4001, { title: 'Qualify a sample list', status: 'failed',
        blockers: ['Waiting for recovery from input_unavailable'],
        next_recommendation: 'Review the recorded failure and propose a recovery step.' }),
      goal(4002, { title: 'Review a second sample' }),
    ]),
    thread(B, 'Synthetic sales desk', [goal(4003, { pending_decision: approve.request })]),
    thread(C, 'Synthetic customer radar', [goal(4004, {
      status: 'paused', objective: 'Retain the verified sample', pending_decision: decline.request,
    })]),
  ];
  state.taskCenter = { rows: [], threads };
  state.ledgerItems = [approve, decline];
  state.taskCenterContinuation = undefined;
  state.liveChannel = createLive();
  const panel = n => `.task-center-goal[data-goal="${id(n)}"]`;
  const content = (css, text) => page.waitForFunction(
    (selector, value) => document.querySelector(selector)?.textContent.includes(value),
    { timeout: 10000 }, css, text);
  const open = n => page.click(`${panel(n)} summary`);
  if (phone) await page.setViewport({ width: 320, height: 720, isMobile: true, hasTouch: true });

  await page.goto(`${origin}/#ledger/threads`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await content('[aria-label="By thread"]', '3 threads');
  await content('.task-center-counters', '0 total tasks');
  await content('.global-needs-you .ledger-count', '2');
  await content(`${panel(4002)} summary [data-state=unknown]`, 'Unknown');
  await open(4001);
  await content(`${panel(4001)} .task-center-goal-detail`, 'Waiting for recovery from input_unavailable');
  await content(`${panel(4001)} .task-center-goal-detail`, 'propose a recovery step');
  assert.equal(await page.$(`${panel(4001)} .ledger-card`), null);
  await open(4003);
  await open(4004);
  await content(`${panel(4003)} .ledger-card`, 'Review two sample reports');
  await content(`${panel(4003)} .task-center-fields .task-center-unknown`, 'unknown');
  await content(`${panel(4004)} summary [data-state=paused]`, 'Paused');
  assert.ok(await page.evaluate(() => {
    const pane = document.querySelector('.workspace-page');
    return document.documentElement.scrollWidth <= innerWidth && pane.scrollWidth <= pane.clientWidth;
  }), 'expanded goal details fit the viewport');

  const choose = async (n, item, option) => {
    const buttons = `${panel(n)} .ledger-actions button`;
    const which = option === 'approve' ? 0 : 1;
    await page.waitForSelector(buttons, { visible: true });
    const target = (await page.$$(buttons))[which];
    await target.click();
    await page.waitForSelector(`${panel(n)} .ledger-card`, { hidden: true });
    assert.equal(state.ledgerPosts.at(-1).command.kind, 'request.respond');
    assert.equal(state.ledgerPosts.at(-1).command.request_id, item.request.id);
    assert.deepEqual(state.ledgerPosts.at(-1).command.response, { kind: 'choice', option });
  };
  await choose(4003, approve, 'approve');
  await content(`${panel(4003)} .task-center-fields`, 'Review two sample reports');
  await content(`${panel(4003)} .task-center-fields`, 'Approved (R-21)');
  await choose(4004, decline, 'decline');
  await content(`${panel(4004)} .task-center-fields`, 'Retain the verified sample');
  await content(`${panel(4004)} .task-center-fields`, 'Declined (R-22)');
  await page.waitForFunction(() => document.querySelector('.global-needs-you .ledger-count')?.textContent === '0');
  await content(`${panel(4004)} summary [data-state=paused]`, 'Paused');

  // A sparse unchanged-turn receipt leaves Core's projected goals and the
  // watch revision alone. Exercise a fresh browser read of that same snapshot.
  const posts = state.ledgerPosts.length;
  await page.reload({ waitUntil: 'domcontentloaded' });
  await content('[aria-label="By thread"]', '3 threads');
  assert.equal(await page.$$eval('.task-center-goal', nodes => nodes.length), 4);
  assert.equal(await page.$$eval('.task-center-goal .ledger-card', nodes => nodes.length), 0);
  assert.equal(state.ledgerPosts.length, posts);
  await content('.task-center-counters', '0 total tasks');
  if (phone) await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
}
