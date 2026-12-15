import assert from 'node:assert/strict';
import { A, B } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';
import { request } from './headless-needs-you.mjs';
import { goalBar } from './headless-thread-goals.mjs';
import { goalAuthoring } from './headless-task-center-goal-authoring.mjs';
import { allGoals, jobsDecisionCards, taskCenterGoals } from './headless-task-center-goals.mjs';
import { answerLayout, visibleClick } from './headless-request-answer-layout.mjs';
import { unassignedInput } from './headless-unassigned-input.mjs';

const WATCH = '/api/v2/ledger/needs-you';
const COUNTERS = '/api/v2/task-center/counters';
const id = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const assistant = { id: A, title: 'Assistant' };
const research = { id: B, title: 'Research notes' };
const row = (n, conversation, state, current_task, extra = {}) => ({
  conversation, task_id: id(2000 + n), task_number: n, state, current_task, request_ids: [],
  revision: 1, objective: null, status: null, waiting_for: null, responsible: null, next_action: null,
  last_progress_ms: null, next_check_ms: null, evidence: null, completion_criteria: null, ...extra,
});
const thread = (conversation, extra = {}) => ({
  conversation, objective: null, blockers: [], latest_progress: null,
  enrolled: false, enrollment_source: null, excluded_reason: null, ...extra,
});

export async function taskCenter({ page, state, origin, phone }) {
  const ask = request(10, A, 'Assistant', 'information', 'What is the synthetic title?');
  const review = request(11, B, 'Research notes', 'review', 'Review the synthetic result?', {
    task_id: id(2001),
  });
  const unlinked = request(12, B, 'Research notes', 'information', 'Which sample should we keep?');
  state.ledgerItems = [ask, review, unlinked];
  state.taskCenterContinuation = { id: id(3050), state: 'held', hold: 'paused' };
  const reviewedTask = row(1, research, 'ready_for_review', 'Review the report', { request_ids: [review.request.id] });
  state.taskCenter = {
    pageSize: 2,
    checkpoints: { [`/api/v2/ledger/tasks/${id(2001)}`]: 'The sample checks passed.' },
    rows: [
      reviewedTask,
      row(2, assistant, 'working', 'First working task', { next_action: 'Prepare a sample' }),
      row(3, research, 'working', 'Second working task'),
      row(4, assistant, 'working', 'Third working task'),
      row(5, assistant, 'waiting', 'Waiting for an input', {
        status: 'External receipt pending', waiting_for: 'A sample receipt',
        next_action: 'Recheck the receipt',
        goal_id: id(3100), goal_context: { title: 'Validate the sample', objective: 'Publish an approved receipt' },
        work_fields: {
          responsible: { kind: 'agent', conversation_id: A },
          next_check: { kind: 'date', date: '2026-12-14', timezone: 'Europe/Berlin' },
          wait: { kind: 'conditions', conditions: [
            { condition: 'Sample received', reason: 'Confirm the digest', actor: { kind: 'external', label: 'Sample vendor' } },
          ] },
        },
        last_progress_ms: Date.now() - 300000,
        evidence: [{ kind: 'artifact', reference: 'sample-receipt.json', validation: 'Digest verified' }],
      }),
      row(6, assistant, 'unknown', null),
      row(7, assistant, 'needs_you', 'Name a sample', { request_ids: [ask.request.id] }),
    ],
    threads: [
      thread(assistant, { enrolled: true, enrollment_source: 'fixture', objective: 'Build a sample',
        blockers: ['A sample receipt'], latest_progress: { task_id: id(2002), occurred_ms: Date.now() - 300000 } }),
      thread(research),
      ...Array.from({ length: 50 }, (_, index) => thread({ id: id(3000 + index), title: `Example thread ${index + 1}` })),
    ],
  };
  state.liveChannel = createLive();
  await page.evaluateOnNewDocument(() => {
    globalThis.orkestrLiveTuning = { backoffScale: 0.01, helloMs: 300, sseSyncMs: 30, maxWaitMs: 250 };
  });

  const text = (selector, value) => page.waitForFunction(
    (target, expected) => document.querySelector(target)?.textContent.includes(expected),
    { timeout: 10000 }, selector, value);
  const card = '.request-thread-context [data-request="R-11"]';
  const counter = status => `.task-center-counter-grid a[href*="status=${status}"]`;
  const visibleRows = count => page.waitForFunction(n => document.querySelectorAll('.task-center-row').length === n, {}, count);
  const view = hash => page.waitForFunction(h => location.hash === h, {}, hash);
  const noOverflow = async () => {
    const sizes = await page.evaluate(() => {
      const area = document.querySelector('.workspace-page');
      return { viewport: innerWidth, root: document.documentElement.scrollWidth,
        pane: area.clientWidth, content: area.scrollWidth };
    });
    assert.ok(sizes.root <= sizes.viewport && sizes.content <= sizes.pane, JSON.stringify(sizes));
  };

  await page.goto(`${origin}/#ledger`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text('.heading-title h2', 'Task Center');
  await view('#ledger');
  await text('.task-center-counters', '7 total tasks');
  await text('.task-center-counter-grid a[href="#ledger"]', '3');
  await text('.task-center-counter-grid a[href="#ledger"] small', 'items');
  await text(counter('working'), '3');
  await text(`${counter('working')} small`, 'tasks');
  await text('.global-needs-you .ledger-count', '3');
  await text('.ledger-thread [data-request="R-12"]', 'Which sample');
  assert.equal(await page.$('.ledger-thread .ledger-actions'), null);
  await text('.ledger-thread [data-request="R-11"] .ledger-open-request', 'Open in thread');
  await page.waitForSelector('.task-center-views a[href="#ledger"][aria-current="page"]');

  await page.focus(counter('working'));
  await page.keyboard.press('Enter');
  await view('#ledger/all?status=working');
  await visibleRows(2);
  await text('[aria-label="All tasks"]', '3 matching tasks');
  assert.equal(await page.$eval('.task-center-filters select', node => node.value), 'working');
  await page.click('[aria-label="All tasks"] > button.task-center-more');
  await visibleRows(3);
  assert.equal(state.taskCenterQueries.at(-1).cursor, 'page+2&fixture');
  assert.deepEqual(await page.$$eval('.task-center-row', nodes => nodes.map(n => n.dataset.state)),
    ['working', 'working', 'working']);
  await text(`[data-task="${id(2002)}"] .ledger-open-thread`, 'Assistant');
  await text(`[data-task="${id(2003)}"] .ledger-open-thread`, 'Research notes');
  await text(`[data-task="${id(2003)}"]`, 'No goal');
  await noOverflow();

  await page.select('.task-center-filters label:first-child select', 'waiting');
  await view('#ledger/all?status=waiting');
  await visibleRows(1);
  await text('.task-center-row', 'A sample receipt');
  await text('.task-center-row', 'External receipt pending');
  await text('.task-center-row', 'Agent in Assistant');
  await text(`[data-task="${id(2005)}"][data-goal="${id(3100)}"]`, 'Validate the sample');
  assert.doesNotMatch(await page.$eval(`[data-task="${id(2005)}"]`, row => row.textContent), /No goal/);
  await text('.task-center-row', 'Publish an approved receipt');
  await text('.task-center-row', '2026-12-14 (Europe/Berlin)');
  await text('.task-center-row', 'Sample received · Confirm the digest · Sample vendor');
  await text('.task-center-row', 'Recheck the receipt');
  await text('.task-center-row', 'Last recorded activity');
  await page.click('.task-center-row-evidence summary');
  await text('.task-center-row-evidence[open]', 'sample-receipt.json · Digest verified');
  await page.waitForSelector(`.task-center-row a[href="#conversation/${A}"]`);
  await page.select('.task-center-filters label:nth-child(2) select', B);
  await view(`#ledger/all?status=waiting&conversation=${B}`);
  await text('[aria-label="All tasks"]', 'No tasks match these filters.');
  assert.deepEqual(state.taskCenterQueries.at(-1), { status: 'waiting', conversation: B, limit: '50' });
  await page.goBack();
  await view('#ledger/all?status=waiting');
  await visibleRows(1);

  await page.click('.task-center-views a[href="#ledger/threads"]');
  await view('#ledger/threads');
  await text('[aria-label="By thread"]', '52 threads');
  assert.equal(await page.$$('.task-center-thread').then(nodes => nodes.length), 50);
  await text('.task-center-thread', 'A sample receipt');
  await text('.task-center-thread .task-center-thread-counts', '1 card');
  await text('.task-center-thread .task-center-thread-counts', '2 tasks');
  await text('.task-center-thread .task-center-fields', 'Last activity');
  await text('.task-center-enrolled', 'Enrolled');
  await page.click('[aria-label="By thread"] > button.task-center-more');
  await text('.task-center-thread:last-child', 'Example thread 50');
  await page.click(`.task-center-thread a[href="#ledger/all?conversation=${B}"]`);
  await view(`#ledger/all?conversation=${B}`);
  await visibleRows(2);

  await page.click(counter('unknown'));
  await text('[aria-label="All tasks"]', 'No tasks match these filters.');
  await page.select('.task-center-filters label:nth-child(2) select', '');
  await view('#ledger/all?status=unknown');
  await text('.task-center-row .task-center-unknown', 'unknown');
  const unknownFields = await page.$$eval('.task-center-fields .task-center-unknown', fields =>
    fields.map(field => field.parentElement.querySelector('dt')?.textContent));
  assert.deepEqual(unknownFields, [
    'Latest linked run', 'Waiting for', 'Responsible', 'Next action', 'Last recorded activity',
  ], 'missing runtime and work facts each retain an explicit unknown field');
  await noOverflow();
  if (phone) {
    await page.setViewport({ width: 320, height: 720, isMobile: true, hasTouch: true });
    await noOverflow();
    await page.setViewport({ width: 390, height: 844, isMobile: true, hasTouch: true });
  } else {
    // Match the shell suite's CSS viewport at 200% desktop zoom.
    await page.setViewport({ width: 640, height: 430 });
    await noOverflow();
    await page.setViewport({ width: 1280, height: 860 });
  }

  await page.goto(`${origin}/#ledger/all`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.task-center-row [data-request="R-11"] .ledger-open-request');
  await view('#ledger/all');
  assert.equal(await page.$('.task-center-row textarea'), null);
  await page.waitForFunction((requests, counters) => globalThis.orkestrLive?.current(requests) &&
    globalThis.orkestrLive?.current(counters), { timeout: 10000 }, WATCH, COUNTERS);
  const readCount = () => state.requests.filter(call => call === `GET ${COUNTERS}` || call === 'GET /api/v2/task-center/tasks').length;
  await new Promise(resolve => setTimeout(resolve, 400));
  const quietReads = readCount();
  await new Promise(resolve => setTimeout(resolve, 900));
  assert.equal(readCount(), quietReads, 'quiet Task Center watches do not poll');

  state.taskCenter.rows[1].next_action = 'Check the synthetic result';
  state.taskCenterSequence += 1;
  assert.ok(pushChanged(state, COUNTERS) > 0);
  await text(`[data-task="${id(2002)}"]`, 'Check the synthetic result');
  state.taskCenter.rows[5].state = 'working';
  state.taskCenterSequence += 1;
  assert.ok(pushChanged(state, COUNTERS) > 0);
  await page.waitForSelector(counter('unknown'), { hidden: true });
  await page.click('.task-center-row [data-request="R-11"] .ledger-open-request');
  await page.waitForSelector(`${card} .request-answer-start`);
  assert.equal(await page.$('.request-thread-context textarea'), null, 'request context has no second composer');
  assert.equal((await page.$$('.message-composer textarea')).length, 1);
  assert.equal(await page.$('.ledger-strip .ledger-cards'), null,
    'opening an exact request collapses the duplicated cards, without persisting Hide');
  await text(card, 'The sample checks passed');
  assert.equal(await page.$('.composer-answer-mode'), null, 'opening a request remains discussion');
  const postsBeforeMode = state.ledgerPosts.length;
  await page.click(`${card} .request-answer-start`);
  await text('.composer-answer-mode', 'Answering R-11');
  await page.type('#composer', 'Sample review answer');
  await page.click('.composer-discuss');
  assert.equal(await page.$('.composer-answer-mode'), null);
  assert.equal(await page.$eval('#composer', node => node.value), 'Sample review answer');
  assert.equal(state.ledgerPosts.length, postsBeforeMode, 'switching answer intent is read-only');
  await page.click(`${card} .request-answer-start`);
  await page.click('.ledger-pill');
  await page.waitForSelector('.ledger-strip .ledger-cards');
  await text(card, 'Review the synthetic result?');
  await text('.composer-answer-mode', 'Answering R-11');
  await page.focus('#composer');
  assert.equal(await page.$eval('#composer', node => document.activeElement === node), true);
  review.request.revision = 2;
  review.request.question = 'Review the revised synthetic result?';
  assert.ok(pushChanged(state, WATCH) > 0);
  await text(card, 'This request changed');
  await text('.composer-answer-mode', 'This request changed');
  assert.equal(await page.$eval('#composer', node => node.value), 'Sample review answer');
  const focusAfterRefresh = await page.$eval('#composer', node => ({
    retained: document.activeElement === node,
    target: document.activeElement?.id || document.activeElement?.tagName,
  }));
  assert.equal(focusAfterRefresh.retained, true,
    `passive request refresh must preserve composer focus; active: ${focusAfterRefresh.target}`);
  assert.equal(await page.$eval('.message-composer [type=submit]', node => node.disabled), true);
  await answerLayout(page);
  await visibleClick(page, `${card} .ledger-error button`);
  await page.waitForFunction(target => !document.querySelector(target), {}, `${card} .ledger-error button`);
  assert.equal(await page.$eval('#composer', node => node.value), 'Sample review answer');
  await page.waitForFunction(() => document.activeElement === document.getElementById('composer'));
  assert.equal(state.ledgerPosts.length, postsBeforeMode, 'reading a new revision never sends an answer');
  await page.waitForSelector('.message-composer [type=submit]:not(:disabled)');
  await visibleClick(page, '.message-composer [type=submit]');
  await text('.ledger-receipts', 'The answer is saved. The task is paused.');
  assert.equal(state.ledgerPosts.at(-1).command.kind, 'request.respond');
  assert.equal(state.ledgerPosts.at(-1).command.expected_request_revision, 2);
  await text('.request-recorded-answer', 'Sample review answer');
  assert.equal(await page.$('.composer-answer-mode'), null);
  await text('.global-needs-you .ledger-count', '2');

  // A synthetic WhatsApp answer wins the race after the browser owner begins typing.
  await page.goto(`${origin}/#ledger/all?status=needs_you`, {waitUntil:'domcontentloaded'});
  await page.waitForSelector('.task-center-row [data-request="R-10"] .ledger-open-request');
  await page.click('.task-center-row [data-request="R-10"] .ledger-open-request');
  const ordinary = '.request-thread-context [data-request="R-10"]';
  await page.waitForSelector(`${ordinary} .request-answer-start`);
  await page.click(`${ordinary} .request-answer-start`);
  await page.type('#composer', 'Sample title');
  await page.evaluate(hash => { location.hash = hash; }, `#conversation/${B}`);
  await text('.conversation-heading h2', 'Research notes');
  assert.equal(await page.$('.composer-answer-mode'), null, 'answer mode clears on thread change');
  await page.evaluate(hash => { location.hash = hash; }, `#conversation/${A}/request/${ask.request.id}`);
  await page.waitForSelector(`${ordinary} .request-answer-start`);
  assert.equal(await page.$('.composer-answer-mode'), null, 'returning does not re-arm an answer');
  assert.equal(await page.$eval('#composer', node => node.value), 'Sample title');
  await page.click(`${ordinary} .request-answer-start`);
  state.taskCenter.whatsappAnswers = { [ask.request.id]: 'Sample title' };
  (state.ledgerHistory ??= {})[ask.request.id] = {...ask, request: {...ask.request, state: 'satisfied'}};
  state.ledgerItems = state.ledgerItems.filter(item => item.request.id !== ask.request.id);
  await page.click('.message-composer [type=submit]');
  await text('.ledger-receipts', 'Already recorded; nothing new was started.');
  await text('.global-needs-you .ledger-count', '1');

  // Task pages can arrive before the first counters snapshot. Hold every
  // counters read so live recovery cannot accidentally establish a baseline.
  let releaseCounters;
  state.taskCenterCountersBarrier = new Promise(resolve => { releaseCounters = resolve; });
  try {
    await page.goto(`${origin}/#ledger/all`, {waitUntil:'domcontentloaded'});
    await text('[aria-label="All tasks"]', '7 matching tasks');
    await page.waitForFunction((requests, counters) => globalThis.orkestrLive?.current(requests) && globalThis.orkestrLive?.current(counters), {timeout:10000}, WATCH, COUNTERS);
    const taskReads = () => state.requests.filter(call => call === 'GET /api/v2/task-center/tasks').length;
    const beforeFirstCounters = taskReads();
    state.ledgerItems = [];
    state.taskCenter.rows = [];
    state.taskCenter.threads = [];
    state.taskCenterSequence += 1;
    releaseCounters();
    await text('.task-center-counters', '0 total tasks');
    await text('[aria-label="All tasks"]', 'No tasks match these filters.');
    assert.ok(taskReads() > beforeFirstCounters,
      'the first counters snapshot must reread older task pages without another event');
  } finally {
    releaseCounters();
    delete state.taskCenterCountersBarrier;
  }
  assert.ok(pushChanged(state, WATCH) > 0);
  assert.ok(pushChanged(state, COUNTERS) > 0);
  await page.click('.task-center-views a[href="#ledger"]');
  await text('[aria-label="Open requests"]', 'Nothing needs you right now.');
  await page.goto(`${origin}/#ledger/threads`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text('[aria-label="By thread"]', 'No threads to show.');
  await view('#ledger/threads');
  await page.waitForSelector('.task-center-views a[href="#ledger/goals"]', { visible: true });

  const coverage = '[aria-label="Task Center coverage"]';
  const coverageTab = '.task-center-views a[href="#ledger/coverage"]';
  await page.click(coverageTab);
  await view('#ledger/coverage');
  await page.waitForSelector(`${coverageTab}[aria-current="page"]`);
  await text(coverage, '0 enrolled · 1 pending · 0 excluded');
  await page.type(`${coverage} input`, '2');
  await page.click(`${coverage} button[type="submit"]`);
  await text(coverage, 'Eligible for wave 2');
  await page.goBack();
  await view('#ledger/threads');
  await text('[aria-label="By thread"]', 'No threads to show.');
  await page.goForward();
  await view('#ledger/coverage');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text(coverage, 'Eligible for preview');
  await noOverflow();
  await page.click('.task-center-views a[href="#ledger/threads"]');
  await text('[aria-label="By thread"]', 'No threads to show.');
  await taskCenterGoals({ page, state, origin, phone });
  await allGoals({ page, state, origin, phone });
  await jobsDecisionCards({ page, state, origin });
  await goalAuthoring({ page, state, origin, phone });
  await goalBar({ page, state, origin, phone });
  await unassignedInput({ page, state, origin });
}
