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
  goals[0].work_fields = { wait: { kind: 'conditions', conditions: [{
    actor: { kind: 'agent', conversation_id: A },
    reason: 'The sample format changed', condition: 'The revised sample passes validation',
  }] } };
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
    if (phone) {
      const workspace = '.workspace[data-sidebar-open]';
      await page.waitForSelector(workspace);
      if (await page.$eval(workspace, node => node.dataset.sidebarOpen) === 'false') {
        await page.click('.threads-toggle');
      }
    }
    await page.waitForSelector(toggle, { visible: true });
  };

  await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer');
  await text(bar, 'Goal 1');
  await text(bar, goals[0].title);
  await text(bar, '+1 goal');
  await text(bar + ' .chat-goal-wait', 'The sample format changed');
  assert.equal(await page.$eval(`${bar} [data-task-slot]`, node => node.textContent), '');
  const composerVisible = async width => {
    await page.waitForFunction(() => {
      const field = document.querySelector('#composer');
      const area = field?.getBoundingClientRect();
      if (!area || area.height < 44 || area.left < 0 || area.right > innerWidth ||
          area.top < 0 || area.bottom > innerHeight + 1) return false;
      const hit = document.elementFromPoint(area.x + area.width / 2, area.y + area.height / 2);
      return hit === field;
    }, { timeout: 5000 }).catch(error => {
      throw new Error(`The composer must stay visible and at least 44px tall at ${width}px`, { cause: error });
    });
  };
  if (phone) {
    for (const width of [320, 390]) {
      await page.setViewport({ width, height: width === 320 ? 720 : 844, isMobile: true, hasTouch: true });
      await page.waitForSelector(panel, { hidden: true });
      await page.waitForSelector(bar + ' .chat-goal-wait', { visible: true });
      await composerVisible(width);
      await page.waitForSelector('[aria-label="Expand goals"]', { visible: true });
      await page.click('[aria-label="Expand goals"]');
      await page.waitForSelector(panel, { visible: true });
      await page.waitForSelector(bar + ' .chat-goal-wait', { hidden: true });
      await text(panel + ' .recorded-work-wait', 'The sample format changed');
      await composerVisible(width);
      await page.click('[aria-label="Collapse goals"]');
    }
    await page.click('[aria-label="Expand goals"]');
  } else {
    await text(panel, 'No goal');
    const width = await page.$eval(panel, node => node.getBoundingClientRect().width);
    assert.ok(width >= 320 && width <= 360, `Desktop goals panel width ${width}`);
  }
  await text(panel, 'Goal 1 · main');
  await text(panel, 'Goal 2');
  await text(panel, 'Done when');
  await text(panel, 'Who acts next');
  await text(panel, 'This thread');
  await text(panel, 'The revised sample passes validation');
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));

  const opener = `${bar} .task-center-goal-editor button[aria-haspopup=dialog]`;
  await page.click(opener);
  await page.waitForSelector('dialog[open] form[aria-label="Edit goal"]', { visible: true });
  await text('dialog[open] h3', 'Edit goal 1 of 2');
  await page.keyboard.press('Escape');
  await page.waitForSelector('dialog[open]', { hidden: true });
  await page.waitForFunction(selector => document.activeElement === document.querySelector(selector), {}, opener);

  await openSidebar();
  await text(line, goals[0].title);
  await text(line, '+1 goal');
  assert.equal(await page.$('.sidebar-goal-editor'), null, 'edit stays in the thread header');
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

  const transcript = '.conversation-scroll';
  await page.waitForFunction(selector => {
    const scroll = document.querySelector(selector);
    return scroll?.dataset.pinned === 'true' && scroll.scrollHeight > scroll.clientHeight;
  }, {}, transcript);
  await page.$eval(transcript, scroll => {
    scroll.scrollTop = 0;
    scroll.dispatchEvent(new Event('scroll'));
  });
  await page.waitForSelector('.jump-latest', { visible: true });
  const jump = await page.$eval('.jump-latest', button => {
    const bounds = button.getBoundingClientRect();
    const scroll = document.querySelector('.conversation-scroll').getBoundingClientRect();
    return { top: bounds.top, height: bounds.height, transcriptBottom: scroll.bottom };
  });
  assert.ok(jump.top >= jump.transcriptBottom, 'Jump to latest stays outside the transcript');
  if (phone) assert.ok(jump.height >= 44, 'Jump to latest has a 44px touch target');
  await page.click('.jump-latest');
  await page.waitForFunction(selector => document.querySelector(selector)?.dataset.pinned === 'true', {}, transcript);

  state.goalBarHistoryUnavailable = true;
  try {
    await page.reload({ waitUntil: 'domcontentloaded' });
    await text(bar, goals[0].title);
    await text('.conversation-scroll .empty-conversation[role=alert]', 'Conversation history is unavailable.');
    await page.waitForSelector('.connection-bar button', { visible: true });
    assert.equal(await page.$eval('.connection-bar', el => getComputedStyle(el).gridRowStart), 'connection');
    await page.click('[aria-label="Build version details"]');
    await text('#header-build-details', 'Web version:');
    await page.keyboard.press('Escape');
    if (phone) await composerVisible(390);
  } finally {
    state.goalBarHistoryUnavailable = false;
  }
  await page.click('.connection-bar button');
  await page.waitForSelector('.conversation-scroll .empty-conversation[role=alert]', { hidden: true });
  assert.equal(await page.$eval('.conversation-scroll', el => getComputedStyle(el).gridRowStart), 'transcript');


  const blocked = await page.evaluateOnNewDocument(() => {
    for (const method of ['getItem', 'setItem']) {
      const storage = Storage.prototype[method];
      Storage.prototype[method] = function (key, ...args) {
        if (key === 'orkestr.sidebar.show-goals') throw new DOMException('Synthetic storage block', 'SecurityError');
        return storage.call(this, key, ...args);
      };
    }
  });
  try {
    await page.reload({ waitUntil: 'domcontentloaded' });
    await openSidebar();
    await text(line, goals[0].title);
    await page.click(toggle);
    await page.waitForSelector(line, { hidden: true });
  } finally {
    await page.removeScriptToEvaluateOnNewDocument(blocked.identifier);
  }

  state.taskCenter.threads[0].goals = [];
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text(bar, 'Set goal');
  assert.equal(await page.$(panel), null, 'empty enrolled threads have no goal panel');
  if (phone) await composerVisible(390);
}
