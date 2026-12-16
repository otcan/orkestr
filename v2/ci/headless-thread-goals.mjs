// Ordinary conversation stays clean; current work is an on-demand read.
import assert from 'node:assert/strict';
import { A } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';

export async function currentWork({ page, state, origin, phone }) {
  const goal = { id: '00000000-0000-4000-8000-000000000081', title: 'Publish reliable sample coverage',
    owner: 'owner', owner_authored: true, objective: 'Two audited reports are published', status: 'active',
    as_of_ms: Date.now(), progress: 'One report published', next_recommendation: 'Verify the second report',
    priority: 1, revision: 1, evidence: [], blockers: [], linked_task_ids: [], last_actor: 'owner' };
  state.taskCenter = { rows: [], threads: [{ conversation: { id: A, title: 'Assistant' }, enrolled: true,
    goals_enabled: false, goals: [goal], brief: { state: 'Working', attention: false,
      goal: goal.objective, result: goal.progress, next: goal.next_recommendation, check: 'After the sample arrives' } }] };
  state.ledgerItems = [];
  state.liveChannel = createLive();
  const text = (selector, phrase) => page.waitForFunction((selector, phrase) =>
    document.querySelector(selector)?.textContent.includes(phrase), {}, selector, phrase);
  const planningReads = () => state.requests.filter(call => /GET \/api\/v2\/(task-center\/(goals|threads|tasks|counters)|conversations\/[^/]+\/(tasks|message-tasks))/.test(call)).length;
  const writes = state.ledgerPosts.length;
  await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer', { visible: true });
  const before = planningReads();
  const sidebarBefore = state.sidebarGoalReads ?? 0;
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer', { visible: true });
  assert.equal(await page.$('.chat-goal-bar, .chat-goal-panel, .choice-goal, .sidebar-show-goals, [data-task-slot="sidebar-open-task-count"], .owner-task-work'), null);
  assert.equal(planningReads(), before, 'opening chat does not read task or goal projections');
  assert.equal(state.sidebarGoalReads ?? 0, sidebarBefore, 'the sidebar no longer requests goal enrichment');
  const viewport = page.viewport();
  if (phone) await page.setViewport({ ...viewport, width: 320, height: 720 });
  assert.ok(await page.$eval('#composer', node => {
    const r = node.getBoundingClientRect();
    return r.height >= 44 && r.top >= 0 && r.bottom <= innerHeight + 1;
  }), 'the composer remains visible without a permanent planning panel');
  await page.setViewport(viewport);
  await page.click('#more-tabs-toggle');
  const open = await page.waitForFunction(() => [...document.querySelectorAll('.more-item')]
    .find(button => button.textContent === 'Current work'));
  await open.asElement().click();
  await text('.current-work', goal.objective);
  await text('.current-work', 'Planned next step');
  await text('.current-work', goal.next_recommendation);
  await text('.current-work', 'Reported result; verification time unavailable.');
  assert.equal(await page.$('.current-work input, .current-work textarea, .current-work select'), null);
  assert.ok(planningReads() > before);
  assert.equal(state.ledgerPosts.length, writes, 'inspection never enrolls, edits or dispatches');
  assert.equal(state.taskCenter.threads[0].goals_enabled, false,
    'existing work remains readable without enabling goal tracking');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text('.current-work', goal.objective);
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${A}/current-work`);
  await page.click('.current-work-links a[href$="/timers"]');
  await text('.timers-screen', 'Schedules');
  await page.goto(`${origin}/#conversation/${A}/current-work`, { waitUntil: 'domcontentloaded' });
  await text('.current-work', goal.objective);
  await page.click('.current-work-links a[href$="/work"]');
  await text('.work-view', 'Execution details');
  await page.click('#conversation-tab-chat');
  await page.waitForSelector('#composer');
  const closed = planningReads();
  state.taskCenterSequence += 1;
  pushChanged(state, '/api/v2/task-center/counters');
  await new Promise(resolve => setTimeout(resolve, 400));
  assert.equal(planningReads(), closed, 'closed inspection surfaces perform no background task reads');
  assert.equal(state.ledgerPosts.length, writes);

  // A legacy filtered task URL opens the thread's current-work inspector.
  await page.goto(`${origin}/#ledger/all?conversation=${A}`, { waitUntil: 'domcontentloaded' });
  await text('.current-work', goal.objective);
  assert.equal(await page.$('.task-center-row, .task-center-counters, .task-center-filters'), null);
}
