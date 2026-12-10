import assert from 'node:assert/strict';
import { A } from './headless-workspace-mock.mjs';
import { createLive } from './headless-live-channel-mock.mjs';

export async function goalBar({ page, state, origin, phone }) {
  const goal = (n, title) => ({
    id: '00000000-0000-4000-8000-00000000008' + n, title, owner: 'owner', owner_authored: true,
    objective: 'Two audited reports are published', status: n === 1 ? 'active' : 'paused',
    as_of_ms: Date.now(), progress: 'One report published', next_recommendation: 'Verify the second report',
    priority: n, revision: 1, evidence: [], blockers: [], linked_task_ids: [], last_actor: 'owner',
  });
  const conversation = { id: A, title: 'Assistant' };
  const goals = [goal(1, 'Publish reliable sample coverage'), goal(2, 'Maintain an independent catalog')];
  state.taskCenter = { rows: [], threads: [{ conversation, enrolled: true, goals_enabled: false, goals }] };
  state.liveChannel = createLive();
  const bar = '.chat-goal-bar';
  const panel = '.chat-goal-panel';
  const line = '.choice-goal';
  const toggle = '.sidebar-show-goals input';
  const text = (selector, phrase) => page.waitForFunction(
    (selector, phrase) => document.querySelector(selector)?.textContent.includes(phrase),
    { timeout: 10000 }, selector, phrase);
  const openSidebar = async () => {
    if (phone && await page.$eval('.workspace', n => n.dataset.sidebarOpen) === 'false') {
      await page.click('.threads-toggle');
    }
  };

  await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer');
  await text(bar, 'Goal 1');
  await text(bar, goals[0].title);
  await text(bar, '+1 goal');
  await text(panel, 'Goal 1 · main');
  await text(panel, 'Goal 2');
  await text(panel, 'Done when');
  assert.equal(await page.$eval(`${bar} [data-task-slot]`, node => node.textContent), '');
  if (phone) {
    await page.click('[aria-label="Collapse goals"]');
    await page.waitForSelector(panel, { hidden: true });
    await page.click('[aria-label="Expand goals"]');
    await page.waitForSelector(panel, { visible: true });
  } else {
    await text(panel, 'No goal');
    const width = await page.$eval(panel, node => node.getBoundingClientRect().width);
    assert.ok(width >= 320 && width <= 360, `Desktop goals panel width ${width}`);
  }
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));

  await page.click(`${bar} .task-center-goal-editor button`);
  await page.waitForSelector('dialog[open] form[aria-label="Edit goal"]', { visible: true });
  await text('dialog[open] h3', 'Edit goal 1 of 2');
  await page.keyboard.press('Escape');
  await page.waitForSelector('dialog[open]', { hidden: true });

  await openSidebar();
  await text(line, goals[0].title);
  await text(line, '+1 goal');
  await page.click('.sidebar-goal-editor button');
  await page.waitForSelector('dialog[open]', { visible: true });
  await text('dialog[open] h3', 'Edit goal 1 of 2');
  await page.keyboard.press('Escape');
  await page.waitForSelector('dialog[open]', { hidden: true });
  await page.click(toggle);
  await page.waitForSelector(line, { hidden: true });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer');
  await openSidebar();
  assert.equal(await page.$eval(toggle, node => node.checked), false);
  assert.equal(await page.$(line), null);
  await page.click(toggle);
  await text(line, goals[0].title);
  if (phone) await page.click('[aria-label="Close conversations"]');
}
