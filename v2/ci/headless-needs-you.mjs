import assert from 'node:assert/strict';
import {visibleClick} from './headless-request-answer-layout.mjs';
import { A, B, C } from './headless-workspace-mock.mjs';
import { uuid } from './headless-workspace-fixtures.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';
import { operatorAlerts } from './headless-operator-alerts.mjs';

const APPROVAL_DIGEST = 'd'.repeat(64);
const requestId = n => `00000000-0000-4000-8000-${String(900 + n).padStart(12, '0')}`;
export const request = (n, thread, name, kind, question, extra = {}) => ({
  conversation_title: name, task_title: 'Synthetic task', task_short_ref: 'T-1', waiting_ms: 60_000,
  request: {
    id: requestId(n), short_ref: `R-${n}`, conversation_id: thread, request_key: `example-${n}`,
    state: 'open', kind, question, revision: 1, blocking: true, delivery: 'web_only',
    after_answer: 'Continue the synthetic task.', created_ms: n * 1000, updated_ms: n * 1000,
    ...extra,
  },
});

export async function needsYou({ page, state, origin, phone }) {
  const oldest = request(1, A, 'Assistant', 'approval', 'Approve the sample report?', {
    action: { digest: APPROVAL_DIGEST, summary: 'Save the sample report' },
  });
  const next = request(3, A, 'Assistant', 'choice', 'Which sample format?', {
    options: [{ key: 'plain', label: 'Plain text' }, { key: 'table', label: 'Table' }],
  });
  const elsewhere = request(2, B, 'Research notes', 'information', 'What is the sample title?');
  oldest.source = { reference: {kind: 'post', id: requestId(80)}, request_revision: 1, text_sha256: 'a'.repeat(64) };
  state.ledgerItems = [next, elsewhere, oldest];

  const badge = count => page.waitForFunction(n => document.querySelector('.global-needs-you .ledger-count')?.textContent === String(n), {}, count);
  const pill = count => page.waitForFunction(n => document.querySelector('.ledger-pill')?.textContent === `Needs you here ${n}`, {}, count);
  const go = async (id, name) => {
    await page.goto(`${origin}/#conversation/${id}`, { waitUntil: 'domcontentloaded' });
    await page.waitForFunction(title => document.querySelector('.conversation-heading h2')?.textContent === title, {}, name);
    await page.waitForSelector('#composer');
  };
  const chatBadges = () => page.$$eval('.conversation-choice', nodes => Object.fromEntries(nodes
    .filter(n => n.querySelector('.chat-needs-you'))
    .map(n => [n.querySelector('.conversation-name').textContent, Number(n.querySelector('.chat-needs-you').textContent)])));

  await go(A, 'Assistant');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await badge(3);
  await pill(2);
  await page.waitForSelector('.conversation-choice .chat-needs-you');
  assert.deepEqual(await chatBadges(), { Assistant: 2, 'Research notes': 1 });

  await page.click('.global-needs-you');
  await page.waitForFunction(() => location.hash === '#ledger');
  await page.waitForSelector('.ledger-today .today-answer');
  await page.waitForFunction(() => location.hash === '#ledger' &&
    document.querySelector('.global-needs-you')?.getAttribute('aria-current') === 'page');
  const decisions = await page.$$eval('.ledger-today [data-request]', nodes => nodes.map(n => ({
    title: n.querySelector('a').textContent,
    request: n.dataset.request,
    link: n.querySelector('a').getAttribute('href'),
  })));
  assert.deepEqual(decisions, [
    { title: 'Assistant', request: 'R-1', link: `#conversation/${A}` },
    { title: 'Assistant', request: 'R-3', link: `#conversation/${A}` },
    { title: 'Research notes', request: 'R-2', link: `#conversation/${B}` },
  ]);
  assert.equal(state.ledgerPosts.length, 0, 'opening approval cards sends nothing');
  await page.click('.ledger-today [data-request] a');
  await page.waitForSelector('#needs-you-here [data-request="R-1"] .ledger-open-request');
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${A}`);
  const secondVisible = () => page.$eval('#needs-you-here [data-request="R-3"]', n => n.getClientRects().length > 0);
  assert.equal(await secondVisible(), !phone);
  if (phone) {
    await page.waitForSelector('#needs-you-here [data-request="R-1"] .ledger-open-request', { visible: true });
    assert.equal(await page.$eval('.ledger-more button', n => n.textContent), '1 more: Which sample format?');
    await page.click('.ledger-more button');
    await page.waitForSelector('.ledger-more button[aria-expanded=true]');
    assert.equal(await secondVisible(), true);
  }

  await page.click('.ledger-hide');
  await page.waitForSelector('#needs-you-here', { hidden: true });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await pill(2);
  const hideKey = `orkestr.v2.needsYouHidden.${A}.${A}`;
  assert.equal(await page.evaluate(key => localStorage.getItem(key), hideKey), 'count:2');
  await page.waitForSelector('#composer');
  assert.equal(await page.$('#needs-you-here'), null, 'the strip stays hidden across reload');
  state.browserGlobal = B;
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#needs-you-here [data-request="R-1"]');
  state.browserGlobal = A;
  await page.reload({ waitUntil: 'domcontentloaded' });
  await pill(2);
  await go(B, 'Research notes');
  await page.waitForSelector('#needs-you-here [data-request="R-2"]');
  await go(C, 'Queued errands');
  assert.equal(await page.$('.ledger-pill'), null, 'a chat with zero open requests has no pill');
  assert.equal(await page.$('#needs-you-here'), null);

  await go(A, 'Assistant');
  await page.click('#more-tabs-toggle');
  const executionDetails = await page.waitForFunction(() => [...document.querySelectorAll('.more-item')].find(button => button.textContent === 'Execution details'));
  await executionDetails.asElement().click();
  await page.waitForFunction(() => location.hash.endsWith('/work'));
  await page.click('.ledger-pill');
  await page.waitForFunction(() => document.activeElement?.id === 'needs-you-here');
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${A}`);
  assert.equal(state.ledgerPosts.length, 0, 'navigation and reveal send nothing');

  if (phone) {
    await page.evaluateOnNewDocument(() => {
      for (const method of ['getItem', 'setItem']) {
        const original = Storage.prototype[method];
        Storage.prototype[method] = function (key, ...args) {
          if (key.startsWith('orkestr.v2.needsYouHidden.')) throw new DOMException('Synthetic storage block', 'SecurityError');
          return original.call(this, key, ...args);
        };
      }
    });
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#needs-you-here [data-request="R-1"]');
    await page.click('.ledger-hide');
    await page.waitForSelector('#needs-you-here', { hidden: true });
    await page.click('.ledger-pill');
    await page.waitForSelector('#needs-you-here [data-request="R-1"]');
  }
  assert.equal(await page.$('#needs-you-here .ledger-actions'), null, 'overview cards only navigate');
  await page.click('#needs-you-here [data-request="R-1"] .ledger-open-request');
  await page.waitForSelector('.request-thread-context .request-original-question');
  await page.waitForSelector('.request-thread-context .ledger-actions button');
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${A}/request/${requestId(1)}`);
  assert.equal(state.ledgerPosts.length, 0, 'opening exact question is read only');
  assert.equal(await page.$$eval('#composer', nodes => nodes.length), 1, 'one original thread composer');
  assert.ok(await page.$eval('.request-original-question', node => node.textContent.includes('Approve the sample report?')));
  await page.click('.request-thread-context > button');
  assert.equal(await page.$eval('#composer', node => node === document.activeElement), true);
  state.ledgerLoseNext = true;
  const approve = '.request-thread-context [data-request="R-1"] .ledger-actions button:first-child';
  await page.click(approve);
  await page.waitForSelector('#needs-you-here [role="alert"]');
  await page.click(approve);
  await badge(2);
  await pill(1);
  assert.deepEqual(await chatBadges(), { Assistant: 1, 'Research notes': 1 });
  assert.equal(state.ledgerPosts.length, 2);
  assert.match(state.ledgerPosts[0].command_id, /^web-/);
  assert.deepEqual(state.ledgerPosts[0], state.ledgerPosts[1], 'retry reuses the same command id and payload');
  assert.deepEqual(state.ledgerPosts[1].command, {
    kind: 'request.respond', request_id: requestId(1), expected_request_revision: 1,
    response: { kind: 'approval', decision: 'approve', action_digest: APPROVAL_DIGEST },
  });
  const source = uuid(7115);
  const priorLive = state.liveChannel;
  state.liveChannel = createLive();
  const question = request(4, C, 'Queued errands', 'approval', 'Approve the sample limit?', {
    delivery: 'in_reply', action: { digest: APPROVAL_DIGEST, summary: 'Save the sample limit' },
  });
  question.question_anchor = { completion_event_id: source, acceptance_sequence: 15 };
  state.anchoredQuestion = { answer: 15, text: `${question.request.short_ref} ${question.request.question}` };
  state.ledgerItems.push(question);
  await page.goto(`${origin}/#ledger`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  const link = '.ledger-today [data-request="R-4"] .today-answer';
  await page.waitForSelector(link);
  assert.equal(await page.$eval(link, node => node.textContent), 'Answer');
  const intakeBefore = state.intakePosts.length;
  const focused = () => page.waitForFunction((event, text) => document.activeElement?.id === `transcript-message-${event}` &&
    document.activeElement.textContent.includes(text), {}, source, state.anchoredQuestion.text);
  await page.click(link);
  await page.waitForSelector('.request-thread-context .request-source-link');
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${C}/request/${question.request.id}`);
  assert.equal(await page.$$eval('#composer', nodes => nodes.length), 1);
  await page.click('.request-thread-context .request-source-link');
  await focused();
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${C}?question=${source}&at=15`);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await focused();
  const returnLink = `#transcript-message-${source} .request-source-links a`;
  await page.waitForSelector(returnLink, { visible: true });
  assert.equal(await page.$eval(returnLink, node => node.getAttribute('href')), `#conversation/${C}/request/${question.request.id}`);
  assert.equal(await page.$('.request-thread-context'), null, 'the focused source mounts no second decision form');
  assert.equal(await page.$$eval('#composer', nodes => nodes.length), 1);
  await page.click(returnLink);
  await page.waitForSelector('.request-thread-context [aria-label="Approval for R-4"]');
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${C}/request/${question.request.id}`);
  assert.equal(await page.$('.composer-answer-mode'), null, 'returning to request details remains discussion');
  assert.equal(await page.$$eval('#composer', nodes => nodes.length), 1);
  assert.equal(state.ledgerPosts.length, 2, 'opening the exact question records no decision');
  assert.equal(state.intakePosts.length, intakeBefore, 'opening the exact question sends no input');
  const controls = '.request-thread-context [data-request="R-4"]';
  await page.waitForSelector(`${controls} [aria-label="Approval for R-4"]`, { visible: true });
  assert.equal(await page.$('#needs-you-here [data-request="R-4"]'), null, 'the exact request keeps the duplicate strip collapsed');
  assert.equal(await page.$('.anchored-request-controls'), null, 'the accepted source adds navigation, not a second decision form');
  await page.type('#composer', 'Why is that the limit?');
  assert.equal(await page.$eval('#composer', node => node.value), 'Why is that the limit?',
    'delayed request-context focus must preserve the whole clarification draft');
  assert.equal(await page.$eval('#composer', node => document.activeElement === node), true);
  assert.equal(state.ledgerPosts.length, 2, 'typing clarification makes no approval command');
  const messagePath = `${origin}/api/v2/conversations/${C}/messages`;
  const admitted = page.waitForResponse(response => response.url() === messagePath && response.request().method() === 'POST');
  await page.click('.message-composer button[type="submit"]');
  assert.equal((await admitted).status(), 202);
  assert.equal(state.ledgerPosts.length, 2, 'sending clarification makes no approval command');
  assert.equal(state.intakePosts.length, intakeBefore + 1);
  assert.equal(state.intakePosts.at(-1).text, 'Why is that the limit?');
  assert.equal(state.intakePosts.at(-1).owner_input_source, 'web_composer');

  const requestsPath = '/api/v2/ledger/needs-you';
  await page.waitForFunction(path => globalThis.orkestrLive?.current(path), {}, requestsPath);
  question.request.revision = 2;
  const revisedDigest = 'e'.repeat(64);
  question.request.action = { digest: revisedDigest, summary: 'Save the revised sample limit' };
  pushChanged(state, requestsPath);
  const approveCurrent = `${controls} .ledger-actions button:first-child`;
  await page.waitForSelector(`${approveCurrent}:disabled`);
  assert.match(await page.$eval(`${controls} .ledger-action`, node => node.textContent), /revised sample limit/);
  await visibleClick(page, `${controls} .ledger-error button`);
  await page.waitForSelector(`${approveCurrent}:not(:disabled)`);
  await visibleClick(page, approveCurrent);
  await page.waitForFunction(target => document.querySelector(target)?.textContent.includes('This request is satisfied.'), {}, controls);
  assert.deepEqual(state.ledgerPosts.at(-1).command, {
    kind: 'request.respond', request_id: requestId(4), expected_request_revision: 2,
    response: { kind: 'approval', decision: 'approve', action_digest: revisedDigest },
    source: question.question_anchor,
  });
  assert.equal(state.ledgerPosts.length, 3, 'one explicit control sends one decision');
  assert.equal(state.intakePosts.length, intakeBefore + 1, 'the decision uses the existing ledger form');
  state.liveChannel = priorLive;
  delete state.anchoredQuestion;
  await operatorAlerts({ page, state, origin, phone });
}

export async function needsYouTablet({ page, state, origin }) {
  const path = '/api/v2/ledger/needs-you';
  const reads = () => state.requests.filter(request => request === `GET ${path}`).length;
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  const badge = count => page.waitForFunction(n => document.querySelector('.global-needs-you .ledger-count')?.textContent === String(n), {}, count);
  const watch = () => page.waitForFunction(url => globalThis.orkestrLive?.current(url), { timeout: 10000 }, path);
  state.browserGlobal = undefined;
  state.ledgerLimit = 2;
  state.ledgerItems = [
    request(1, A, 'Assistant', 'information', 'What is the first title?'),
    request(2, A, 'Assistant', 'information', 'What is the second title?'),
    request(3, B, 'Research notes', 'information', 'What is the third title?'),
  ];
  const omitted = state.ledgerItems[2];
  const taskId = '00000000-0000-4000-8000-000000005201';
  omitted.request.task_id = taskId;
  state.taskCenter = { threads: [], pageSize: 1, rows: [
    { conversation: { id: B, title: 'Research notes' }, task_id: '00000000-0000-4000-8000-000000005200',
      task_number: 1, revision: 1, state: 'completed', current_task: 'An earlier sample', request_ids: [] },
    { conversation: { id: B, title: 'Research notes' }, task_id: taskId,
      task_number: 2, revision: 1, state: 'waiting', current_task: 'Review the paused sample', request_ids: [omitted.request.id] },
  ] };
  state.taskCenterQueries = [];
  state.liveChannel = createLive();
  await page.evaluateOnNewDocument(() => {
    globalThis.orkestrLiveTuning = { backoffScale: 0.01, helloMs: 300, sseSyncMs: 30 };
  });
  await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await badge(2);
  await watch();
  await page.waitForSelector('#needs-you-here [data-request="R-2"]', { visible: true });
  await sleep(750);
  const quietReads = reads();
  await sleep(5500);
  assert.equal(reads(), quietReads, 'quiet live channel does not poll after five seconds');
  await page.click('.ledger-hide');
  await page.waitForFunction(key => localStorage.getItem(key) === 'count:2', {},
    `orkestr.v2.needsYouHidden.viewer.${A}`);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await badge(2);
  await watch();
  await page.waitForSelector('#composer');
  assert.equal(await page.$('#needs-you-here'), null, 'the generic storage key restores Hide');
  state.ledgerItems.push(request(4, A, 'Assistant', 'information', 'What is the fourth title?'));
  pushChanged(state, path);
  await badge(2);
  await page.click('.global-needs-you');
  await page.waitForFunction(() => location.hash === '#ledger');
  await page.waitForSelector('.today-all');
  await page.click('.today-all');
  await page.waitForSelector('.ledger-page .ledger-omitted');
  assert.deepEqual(await page.$$eval('.thread-snapshot h4', nodes => nodes.map(n => n.textContent)), ['Assistant']);
  assert.equal(await page.$eval('.ledger-page .ledger-omitted', n => n.textContent),
    'More requests are not included in this preview.');
  assert.equal(await page.$eval('.global-needs-you', n => n.getAttribute('aria-label')),
    'Today, 2 questions awaiting input in the current preview');
  await page.goto(`${origin}/#conversation/${B}/current-work`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.current-work .ledger-omitted');
  await page.waitForSelector('.scoped-request-links .task-center-more[aria-disabled=false]');
  assert.equal(await page.$('.current-work-questions'), null, 'a count alone cannot invent a question');
  const posts = state.ledgerPosts.length;
  const contextReads = () => state.requests.filter(call => call === 'GET /api/v2/conversations/:id/ledger/requests/:id').length;
  const beforeContext = contextReads();
  await page.click('.scoped-request-links .task-center-more[aria-disabled=false]');
  const exactLink = `.scoped-request-links a[href="#conversation/${B}/request/${omitted.request.id}"]`;
  await page.waitForSelector(exactLink);
  assert.equal(state.ledgerLimit, 2, 'paged thread reads reach omitted requests without enlarging the global preview');
  assert.equal(contextReads(), beforeContext, 'listing scoped links does not fetch each request');
  assert.equal(await page.$$eval(exactLink, links => links.length), 1);
  assert.ok(state.taskCenterQueries.some(query => query.conversation === B && query.cursor === 'page+1&fixture'));
  assert.ok(state.taskCenterQueries.every(query => !query.status), 'requests on paused tasks are not filtered out');
  await page.click(exactLink);
  await page.waitForSelector('.request-thread-context [data-request="R-3"]');
  assert.equal(state.ledgerPosts.length, posts, 'opening a scoped request is read-only');
  assert.equal(state.ledgerLimit, 2);
  await page.goto(`${origin}/#conversation/${B}/current-work`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.scoped-request-links .task-center-more[aria-disabled=false]');
  await page.click('.scoped-request-links .task-center-more[aria-disabled=false]');
  await page.waitForSelector(exactLink);
  await watch();
  state.ledgerOffline = true;
  pushChanged(state, path);
  await page.waitForSelector('.global-needs-you .ledger-update-error', { visible: true });
  await page.waitForFunction(() => document.querySelector('.current-work')?.textContent.includes('Current questions are unavailable.'));
  assert.equal(await page.$('.current-work > .current-work-questions'), null, 'a failed global snapshot is not a current question');
  await page.waitForSelector(exactLink);
  assert.equal(state.ledgerLimit, 2, 'scoped navigation survives a failed global preview');
  state.ledgerOffline = false;
  pushChanged(state, path);
  await page.waitForSelector('.global-needs-you .ledger-update-error', { hidden: true });
  delete state.ledgerLimit;
}
