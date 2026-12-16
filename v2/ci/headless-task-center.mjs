// Thread-based catch-up and exact answers in the real WASM bundle.
import assert from 'node:assert/strict';
import { A, B, C } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';
import { request } from './headless-needs-you.mjs';
import { taskCenterGoals } from './headless-task-center-goals.mjs';
import { currentWork } from './headless-thread-goals.mjs';
import { backgroundWork } from './headless-background-work.mjs';
import { answerLayout, visibleClick } from './headless-request-answer-layout.mjs';
import { unassignedInput } from './headless-unassigned-input.mjs';

const WATCH = '/api/v2/ledger/needs-you';
const COUNTERS = '/api/v2/task-center/counters';
const id = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const brief = fields => ({ state: 'Working', attention: false, work: [], ...fields });
const thread = (id, title, summary) => ({
  conversation: { id, title }, brief: summary, objective: null, blockers: [], latest_progress: null,
  enrolled: true, enrollment_source: 'fixture', excluded_reason: null, goals: [],
});

export async function taskCenter({ page, state, origin, phone }) {
  const ask = request(10, A, 'Assistant', 'information', 'What is the synthetic title?');
  const review = request(11, B, 'Research notes', 'review', 'Review the synthetic result?', { task_id: id(2001) });
  const unlinked = request(12, B, 'Research notes', 'information', 'Which sample should we keep?');
  const quiet = id(3001);
  const checkpoint = id(3002);
  const old = id(3003);
  const reported = id(3004);
  const source = id(3100);
  const verifiedAt = Date.now() - 60000;
  const progress = (progress_kind, summary, occurred_ms) => ({
    subject: { kind: 'task', id: id(2002) },
    progress_kind, summary, occurred_ms,
    evidence: { id: id(3101), recorded_by: 'owner', recorded_ms: occurred_ms,
      evidence: { kind: 'message', source_id: source, source_ms: occurred_ms,
        reason: 'Synthetic evidence', verification: { kind: 'verified', receipt: { kind: 'ledger_event', sequence: 39 } } } },
  });
  const outcome = 'The sample export passed validation.';
  state.ledgerItems = [ask, review, unlinked];
  state.taskCenterContinuation = { id: id(3050), state: 'held', hold: 'paused' };
  state.taskCenter = {
    goalPageSize: 3,
    checkpoints: { [`/api/v2/ledger/tasks/${id(2001)}`]: 'The sample checks passed.' },
    rows: [{ conversation: { id: B, title: 'Research notes' }, task_id: id(2001), task_number: 1,
      state: 'ready_for_review', current_task: 'Review the report', request_ids: [review.request.id], revision: 1 }],
    threads: [
      thread(A, 'Assistant', brief({ goal: 'Build a sample' })),
      { ...thread(C, 'Sample export', brief({ next: 'Compare the final sample', check: 'Tomorrow' })),
        last_verified_progress: progress('checkpoint', 'The routine check passed.', verifiedAt + 1000),
        outcome_before_checkpoint: progress('deliverable', outcome, verifiedAt),
        unassigned_work: { run_id: id(3200), source_message_id: source, source_sequence: 37,
          declared_ms: verifiedAt, next_action: 'Prepare the sample export' } },
      thread(quiet, 'Quiet thread', brief({ goal: 'Keep a catalog' })),
      thread(B, 'Research notes', brief({ reason: 'The sample needs review.', next: 'Apply the review findings' })),
      { ...thread(checkpoint, 'Routine check', brief({ result: 'Routine check passed', verified_ms: verifiedAt,
        next: 'Compare the next sample' })),
        last_verified_progress: progress('checkpoint', 'Routine check passed', verifiedAt) },
      { ...thread(old, 'Older export', null),
        last_verified_progress: progress('deliverable', 'The older export passed', verifiedAt - 3 * 60 * 60 * 1000) },
      thread(reported, 'Unverified export', brief({ result: 'The second sample is ready.' })),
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
  const top = '.thread-snapshots[aria-label="Priority updates"]';
  const other = '.thread-overview > details';
  const row = id => `[data-thread="${id}"]`;
  const questionLink = item => `${top} a[href="#conversation/${item.request.conversation_id}/request/${item.request.id}"]`;
  const noOverflow = async () => {
    assert.ok(await page.evaluate(() => {
      const area = document.querySelector('.workspace-page');
      return document.documentElement.scrollWidth <= innerWidth && area.scrollWidth <= area.clientWidth + 1;
    }), 'catch-up fits the viewport');
  };
  const before = state.ledgerPosts.length;
  await page.goto(`${origin}/#ledger`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text('.heading-title h2', 'Task Center');
  await text(top, outcome);
  await page.waitForSelector(questionLink(review), { visible: true });
  assert.equal(await page.$eval(questionLink(ask), node => node.textContent), ask.request.question);
  assert.deepEqual(await page.$$eval(`${top} > li`, nodes => nodes.map(node => node.dataset.thread).sort()),
    [A, B, C].sort(), 'only exact questions and the recent verified outcome are prioritized');
  assert.equal(await page.$eval(`${top} ${row(C)} h4 a`, node => node.getAttribute('href')), `#conversation/${C}`);
  assert.match(await page.$eval(`${top} ${row(C)} time`, node => node.textContent), /^Verified /);
  assert.equal(await page.$eval(`${top} ${row(C)} a.thread-source`, node => node.getAttribute('href')),
    `#conversation/${C}/history?input=${source}&at=37`);
  assert.equal(await page.$eval(`${top} ${row(C)} a.thread-source`, node => node.textContent), 'Open original input');
  assert.equal(await page.$eval(`${other} > summary`, node => node.textContent), 'Everything else');
  assert.equal(await page.$eval(other, node => node.open), false);
  assert.equal(await page.$(`${top} ${row(quiet)}`), null);
  assert.deepEqual(await page.$eval(`${other} ${row(quiet)}`, node =>
    [node.textContent, node.checkVisibility()]), ['Quiet thread', false]);
  assert.equal(await page.$('.task-center-views, .task-center-counters, .task-center-row, .task-center-goals'), null);
  assert.equal(await page.$('.task-center textarea, .task-center input, .task-center select, .task-center .ledger-actions'), null);
  assert.equal(await page.$$eval(row(B), nodes => nodes.length), 1,
    'a current question outside the thread page still has one thread row');
  await page.waitForSelector('.thread-overview header button', { visible: true });
  await page.waitForSelector('.thread-overview a[href="#ledger/alerts"]', { visible: true });
  await page.waitForSelector('.thread-overview > button.task-center-more[aria-disabled=false]');
  await page.click('.thread-overview > button.task-center-more[aria-disabled=false]');
  await page.waitForSelector(`${other} ${row(checkpoint)}`);
  await page.click('.thread-overview > button.task-center-more[aria-disabled=false]');
  await page.waitForSelector(`${other} ${row(reported)}`);
  assert.equal(await page.$$eval(row(B), nodes => nodes.length), 1, 'pagination does not duplicate the thread');
  assert.equal(await page.$eval(other, node => node.open), false, 'loading more leaves the disclosure closed');
  assert.ok(await page.$(`${other} ${row(old)}`), 'the expired outcome stays in Everything else');
  await page.click(`${other} > summary`);
  assert.equal(await page.$eval(`${other} ${row(quiet)}`, node => node.checkVisibility()), true);
  assert.equal(await page.$eval(`${other} ${row(checkpoint)}`, node => node.querySelectorAll('p').length), 1);
  assert.doesNotMatch(await page.$eval('.thread-overview', node => node.textContent),
    /Planned review|has not recorded how|Waiting for your answer|Current work summary unavailable|No next step is recorded|verification time unavailable/i);
  assert.equal(state.ledgerPosts.length, before, 'opening catch-up is read-only');
  await noOverflow();
  const viewport = page.viewport();
  await page.setViewport({ ...viewport, width: phone ? 320 : 640, height: phone ? 720 : 430 });
  await noOverflow();
  await page.setViewport(viewport);
  await page.waitForFunction((requests, counters) => globalThis.orkestrLive?.current(requests) &&
    globalThis.orkestrLive?.current(counters), { timeout: 10000 }, WATCH, COUNTERS);
  state.taskCenter.threads[1].brief.next = 'Check the synthetic result';
  state.taskCenterSequence += 1;
  assert.ok(pushChanged(state, COUNTERS) > 0);
  await text(`${top} ${row(C)} .thread-next`, 'Planned next step · Check the synthetic result');
  await page.click(questionLink(review));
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
  await page.waitForSelector(questionLink(ask));
  await page.click(questionLink(ask));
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

  // The initial revision read must refresh a thread page that arrived first.
  let releaseCounters;
  state.taskCenterCountersBarrier = new Promise(resolve => { releaseCounters = resolve; });
  try {
    await page.goto(`${origin}/#ledger`, { waitUntil: 'domcontentloaded' });
    await text(top, outcome);
    await page.waitForFunction((requests, counters) => globalThis.orkestrLive?.current(requests) &&
      globalThis.orkestrLive?.current(counters), { timeout: 10000 }, WATCH, COUNTERS);
    const reads = () => state.requests.filter(call => call === 'GET /api/v2/task-center/threads').length;
    const beforeFirstRevision = reads();
    state.ledgerItems = [];
    state.taskCenter.rows = [];
    state.taskCenter.threads = [];
    state.taskCenterSequence += 1;
    releaseCounters();
    pushChanged(state, WATCH);
    await text('.thread-overview', 'Nothing new to show.');
    assert.ok(reads() > beforeFirstRevision, 'the first revision refreshes older thread pages');
  } finally {
    releaseCounters();
    delete state.taskCenterCountersBarrier;
  }
  for (const route of ['overview', 'threads', 'goals', 'coverage', 'all?status=waiting']) {
    await page.goto(`${origin}/#ledger/${route}`, { waitUntil: 'domcontentloaded' });
    await text('.thread-overview', 'Nothing new to show.');
    assert.equal(await page.$('.task-center-views, .task-center-counters'), null, 'legacy links use the same compact page');
  }
  await taskCenterGoals({ page, state, origin, phone });
  await currentWork({ page, state, origin, phone });
  await backgroundWork({ page, state, origin });
  await unassignedInput({ page, state, origin });
}
