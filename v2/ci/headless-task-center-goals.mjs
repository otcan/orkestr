import assert from 'node:assert/strict';
import { A, B, C } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';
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
  const sample = { state: 'Paused', attention: false, observed_ms: Date.now() };
  threads[0].brief = { ...sample, state: 'Internal blocker', attention: true,
    work: [
      { state: 'blocked', title: 'Send samples', detail: 'Verify the account' },
      { state: 'verified', title: 'Test import', expires_ms: Date.now() + 3600000 },
      { state: 'verified', title: 'Expired sample', expires_ms: Date.now() - 60000 },
    ],
    reason: 'Unable to verify the sender', actor: 'This thread', next: 'Check the account mapping' };
  threads[1].brief = { ...sample, state: 'Review scheduled', check: '2099-01-02' };
  threads[2].brief = sample;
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

  await page.goto(`${origin}/#ledger/overview`, { waitUntil: 'domcontentloaded' });
  await content('.thread-snapshot', 'Unable to verify the sender');
  await content('.thread-work','🔴 Blocked · Send samples · Verify the account');
  await content('.thread-work','🟢 Verified · Test import');
  await page.waitForFunction(() => document.querySelectorAll('.thread-work li').length === 2);
  assert.equal(await page.$$eval('.thread-snapshot', rows => rows.length), 1);
  assert.equal(await page.$eval('.thread-snapshot', node => node.hash), `#conversation/${A}`);
  assert.equal(await page.$('.thread-snapshot button'), null);
  await page.click('.thread-overview button[aria-pressed=false]');
  await content('.thread-snapshots', 'Review scheduled');
  await content('.thread-snapshots', 'Paused');
  assert.equal(await page.$$eval('.thread-snapshot', rows => rows.length), 3);
  assert.equal(await page.$eval('.thread-overview', node => node.scrollWidth <= node.clientWidth + 1), true);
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
  await content(`${panel(4003)} .ledger-card`, approve.request.question);
  await content(`${panel(4003)} .task-center-fields .task-center-unknown`, 'unknown');
  await content(`${panel(4004)} summary [data-state=paused]`, 'Paused');
  assert.ok(await page.evaluate(() => {
    const pane = document.querySelector('.workspace-page');
    return document.documentElement.scrollWidth <= innerWidth && pane.scrollWidth <= pane.clientWidth;
  }), 'expanded goal details fit the viewport');

  const choose = async (n, item, option) => {
    if (!await page.$eval(panel(n), node => node.open)) await open(n);
    assert.equal(await page.$(`${panel(n)} .ledger-actions`), null);
    await page.click(`${panel(n)} .ledger-open-request`);
    const buttons = '.request-thread-context .ledger-actions button';
    const which = option === 'approve' ? 0 : 1;
    await page.waitForSelector(buttons, { visible: true });
    await content('.request-thread-context', item.request.context);
    const target = (await page.$$(buttons))[which];
    await target.click();
    await page.waitForSelector('.request-thread-context .ledger-status');
    await page.goto(`${origin}/#ledger/threads`, {waitUntil:'domcontentloaded'});
    await content('[aria-label="By thread"]', '3 threads');
    await open(n);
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

export async function allGoals({ page, state, origin, phone }) {
  const approve = decision(23, A, 'Assistant', 'Check the sample reports');
  const decline = decision(24, B, 'Research notes', 'Switch to an unverified sample');
  const verifiedMessage = {
    subject: { kind: 'goal', id: id(4106) }, progress_kind: 'deliverable',
    occurred_ms: Date.now() - 60000, summary: 'Sample result verified',
    evidence: { id: id(4112), recorded_by: 'owner', recorded_ms: Date.now(),
      evidence: { kind: 'message', source_id: id(4113), source_ms: Date.now(),
        reason: 'Synthetic source message', verification: {
          kind: 'verified', receipt: { kind: 'goal_event', sequence: 16 },
        } } },
  };
  const threads = [
    thread(A, 'Assistant', [
      goal(4101, { title: 'Unknown result', as_of_ms: null }),
      goal(4102, { title: 'Paused result', status: 'paused' }),
      goal(4103, { title: 'Goal under review', status: 'done', pending_decision: approve.request,
        objective: 'Current sample outcome', next_recommendation: approve.request.recommended,
        recorded: { status: 'done', next_step: 'Finish the existing sample.' } }),
    ]),
    thread(B, 'Research notes', [
      goal(4104, { title: 'Completed result', status: 'done' }),
      goal(4105, { title: 'Failed result', status: 'failed', next_recommendation: 'Inspect the failure.' }),
      goal(4106, { title: 'Active result', status: 'active', progress: 'Three samples verified',
        next_recommendation: 'Compare the final sample.',
        last_verified_progress: { ...verifiedMessage, message_sequence: 17 } }),
      goal(4107, { title: 'Another goal under review', status: 'active', pending_decision: decline.request }),
    ]),
  ];
  threads.push({ ...thread(id(4099), 'Unenrolled sample', []), enrolled: false });
  state.taskCenter = { rows: [], threads, goalPageSize: 1 };
  state.ledgerItems = [approve, decline];
  state.liveChannel = createLive();
  const tab = '.task-center-views a[href="#ledger/goals"]';
  const list = '[aria-label="Goals"]';
  const row = n => `${list} .task-center-row[data-goal="${id(n)}"]`;
  const counters = '/api/v2/task-center/counters';
  const expectText = (selector, value) => page.waitForFunction(
    (selector, value) => document.querySelector(selector)?.textContent.includes(value),
    { timeout: 10000 }, selector, value);
  const ordered = async numbers => {
    await page.waitForFunction(
      (list, ids) => [...document.querySelectorAll(`${list} .task-center-row`)]
        .map(n => n.dataset.goal).join(',') === ids.join(','),
      { timeout: 10000 }, list, numbers.map(id));
  };

  await page.goto(`${origin}/#ledger`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector(tab, { visible: true });
  await page.click(tab);
  await page.waitForSelector(`${tab}[aria-current="page"]`);
  assert.equal(await page.evaluate(() => innerWidth), phone ? 390 : 1280);
  await expectText(list, '2 threads');
  const filters = '.task-center-goal-filters button';
  const filterCounts = (all, goals, needed, empty) => page.waitForFunction((selector, expected) =>
    [...document.querySelectorAll(selector)].map(button => button.textContent.trim()).join('|') === expected.join('|'),
  {}, filters, [`All threads ${all}`, `With goals ${goals}`, `Decision needed ${needed}`, `No goal yet ${empty}`]);
  const filter = index => page.click(`${filters}:nth-child(${index})`);
  await filterCounts(3, 2, 2, 1);
  await filter(4);
  await expectText(`${list} [data-thread="${id(4099)}"]`, 'Enroll this thread in Task Center to set a goal.');
  await filterCounts(3, 2, 2, 1);
  await filter(1);
  await ordered([4101, 4102, 4103]);
  await page.click(`${list} button[aria-disabled=false]`);
  await ordered([4101, 4102, 4103, 4104, 4105, 4106, 4107]);
  await expectText('.global-needs-you .ledger-count', '2');
  await expectText(`${row(4103)} [data-request="R-23"]`, approve.request.question);
  await expectText(`${row(4103)} [data-request="R-23"]`, 'Optional goal review');
  await expectText(`${row(4107)} [data-request="R-24"]`, decline.request.question);
  assert.equal(await page.$$eval(`${list} [data-state=needs_you]`, nodes => nodes.length), 2);
  assert.equal(await page.$eval(`[data-thread="${A}"] header a`, a => a.hash), `#conversation/${A}`);
  await expectText(`[data-thread="${A}"] header a`, 'Assistant');
  assert.equal(await page.$(`${row(4101)} [data-priority]`), null);
  await expectText(`${row(4103)} details`, 'Finish the existing sample.');
  await expectText(`${row(4105)} > details`, 'Suggested next step');
  assert.equal(await page.$eval(`${row(4105)} > details`, n => n.textContent.includes('Last recorded next step')), false);
  assert.equal(await page.$eval(`${row(4103)} dl`, n => n.textContent.includes('Compare the synthetic evidence.')), false);
  await expectText(`${row(4106)} details`, 'Three samples verified');
  assert.equal(await page.$eval(`${row(4106)} details a`, a => a.hash), `#conversation/${B}/history?input=${id(4113)}&at=17`);
  await expectText(`${row(4106)} dl`, 'Compare the final sample.');
  assert.deepEqual(await page.$$eval(`${row(4106)} > .goal-answers dt`, nodes =>
    nodes.map(node => node.textContent)), ['Goal', 'What changed', 'What happens next', 'Why you’re needed']);
  await expectText(`${row(4106)} > .goal-answers`, 'Sample result verified');
  await expectText(`${row(4106)} > .goal-answers`, 'If you do nothing');
  await expectText(`${row(4106)} small`, 'min ago');
  assert.equal(await page.$$eval(`${row(4101)} dl .task-center-unknown`, nodes => nodes.length), 0);
  assert.ok(await page.evaluate(() => {
    const pane = document.querySelector('.workspace-page');
    return document.documentElement.scrollWidth <= innerWidth && pane.scrollWidth <= pane.clientWidth;
  }), 'goal rows and decision cards fit the viewport');

  const choose = async (n, item, option) => {
    assert.equal(await page.$(`${row(n)} .ledger-actions`), null);
    await page.click(`${row(n)} > details > summary`);
    await page.click(`${row(n)} .ledger-open-request`);
    const buttons = '.request-thread-context .ledger-actions button';
    await page.waitForSelector(buttons, { visible: true });
    await expectText('.request-thread-context', `Proposed outcome ${item.request.context}`);
    await expectText('.request-thread-context', `Proposed next step ${item.request.recommended}`);
    const position = option === 'approve' ? 1 : 2;
    await expectText(`${buttons}:nth-child(${position})`, option === 'approve' ? 'Approve goal change' : 'Keep current goal');
    await page.click(`${buttons}:nth-child(${position})`);
    await page.waitForSelector('.request-thread-context .ledger-status');
    const { command } = state.ledgerPosts.at(-1);
    assert.equal(command.kind, 'request.respond');
    assert.equal(command.request_id, item.request.id);
    assert.equal(command.expected_request_revision, item.request.revision);
    assert.deepEqual(command.response, { kind: 'choice', option });
    await page.goto(`${origin}/#ledger/goals`, {waitUntil:'domcontentloaded'});
    await expectText(list, '2 threads');
  };
  await choose(4103, approve, 'approve');
  await filterCounts(3, 2, 1, 1);
  await page.waitForSelector(`${list} li[data-thread="${B}"]:first-child`);
  await filter(3);
  await ordered([4104, 4105, 4106, 4107]);
  await choose(4107, decline, 'decline');
  await filterCounts(3, 2, 0, 1);
  await filter(2);
  await ordered([4101, 4102, 4103]);
  await page.click(`${list} button[aria-disabled=false]`);
  await ordered([4101, 4102, 4103, 4104, 4105, 4106, 4107]);
  await expectText('.global-needs-you .ledger-count', '0');

  await page.waitForFunction(() => location.hash === '#ledger/goals');
  threads[1].goals[2].progress = 'Four samples verified';
  state.taskCenterSequence += 1;
  assert.ok(pushChanged(state, counters) > 0, 'Goals uses the Task Center live watch');
  await expectText(`${row(4106)} details`, 'Four samples verified');

  const search = '[aria-label="Search threads and goals"]';
  const before = state.goalThreadQueries.length;
  await page.type(search, 'Research');
  await filterCounts(1, 1, 0, 0);
  assert.deepEqual(state.goalThreadQueries.slice(before).map(query => query.search).filter(Boolean), ['Research']);
  await expectText(`${list} [data-thread]`, 'Research notes');

  const panel = `${list} [data-thread="${B}"] .iteration-settings`;
  const off = { per_hour: 0, per_day: 0, max_hops: 0 };
  const enabled = { per_hour: 3, per_day: 3, max_hops: 3 };
  threads[1].goals_enabled = false;
  const settings = { thread: B, limits: off, writes: [] };
  state.taskCenter.iterationSettings = settings;
  await page.click(`${panel} button[aria-expanded=false]`);
  await expectText(panel, 'Agent goal updates off');
  await expectText(panel, 'Automatic follow-ups off');
  assert.deepEqual(settings.writes, []);
  await page.click(`${panel} [data-goal-updates]`);
  await expectText(panel, 'Agent goal updates on');
  assert.deepEqual(settings.writes, [{ goals_enabled: true }]);
  assert.deepEqual(settings.limits, off);
  await page.click(`${panel} [data-follow-ups]`);
  await expectText(panel, 'Automatic follow-ups on');
  assert.deepEqual(settings.writes[1], { limits: enabled });
  settings.limits = { ...enabled, per_day: 1 };
  await page.click(`${panel} [data-follow-ups]`);
  await expectText(`${panel} [role=alert]`, 'Settings or session changed');
  assert.equal(settings.writes.length, 2, 'changed settings require a fresh read');
  await page.click(`${panel} button:last-child`);
  await expectText(panel, '1 per day');
  await page.click(`${panel} [data-follow-ups]`);
  await expectText(panel, 'Automatic follow-ups off');
  assert.deepEqual(settings.writes[2], { limits: off });
  assert.equal(threads[0].goals_enabled, true);


  state.taskCenter = { rows: [], threads: [] };
  state.taskCenterSequence += 1;
  assert.ok(pushChanged(state, counters) > 0);
  await expectText(list, 'No matching threads');
  assert.equal(await page.$(`${list} .task-center-row`), null);
}

export async function jobsDecisionCards({ page, state, origin }) {
  const title = 'Qualified freelance leads and recruiter replies are ready for review';
  const review = decision(10, A, 'Jobs',
    'Each of the three candidates accepts a verified freelance engagement on their own confirmed terms.');
  // Keep the Jobs short ref without reusing the earlier R-10 response history.
  review.request.id = id(4121);
  review.request.question = `Change the objective for ${title}?`;
  review.goal_review = { goal_id: id(4120), current_objective: null };
  const approval = request(18, A, 'Jobs', 'approval', 'Send the revised recruiter reply shown below?', {
    id: id(4122),
    action: { digest: 'e'.repeat(64), summary: 'Send the revised reply to recruiter@example.test, without an attachment.' },
    context: 'Ask for the scope, start, allocation and work-location requirements of remote mandates.',
    after_answer: 'Verify the exact draft before sending it once.',
  });
  approval.task_short_ref = null;
  approval.task_title = null;
  state.ledgerItems = [review, approval];
  state.taskCenter = { rows: [], threads: [thread(A, 'Jobs', [
    goal(4120, { title, status: 'active', pending_decision: review.request,
      progress: 'Inbox checked. No new sends. Listing B has a conversation-only DPIA question.',
      blockers: ['Verify the original listing and recruiter before drafting.'],
      next_recommendation: 'Review Listing A and verify the other opportunities.',
      recorded: { status: 'active', next_step: 'Continue weekday inbox triage and source checks.' },
      work_fields: {
        responsible: { kind: 'agent', conversation_id: A },
        next_check: { kind: 'date', date: '2026-12-14', timezone: 'Europe/Berlin' },
      },
    }),
  ])] };
  const posts = state.ledgerPosts.length;
  const text = (selector, value) => page.waitForFunction(
    (target, expected) => document.querySelector(target)?.textContent.includes(expected),
    { timeout: 10000 }, selector, value);

  await page.goto(`${origin}/#ledger`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text('[aria-label="Actions and questions"] h3', 'Actions and questions · 1');
  await text('[aria-label="Optional goal reviews"] h3', 'Optional goal reviews · 1');
  await text('[aria-label="Actions and questions"] [data-request="R-18"]', approval.request.question);
  assert.equal(await page.$('[aria-label="Actions and questions"] .ledger-actions'), null);
  await text('[aria-label="Optional goal reviews"] [data-request="R-10"]', review.request.question);
  assert.equal(await page.$$eval('[aria-label="Open requests"] [data-request]', cards => cards.length), 2);

  const previousOwnerTasks = state.ownerTasks;
  state.ownerTasks = {
    conversation: A, goals: [{ goal_id: id(4120), goal_n: 1, title }], tasks: [], threadReads: 0,
  };
  try {
    await page.click('.task-center-views a[href="#ledger/goals"]');
    const card = `.task-center-row[data-goal="${id(4120)}"]`;
    await text('[aria-label="Owner decisions"] [data-request="R-18"]', approval.request.question);
    assert.equal(await page.$('[aria-label="Owner decisions"] [data-request="R-10"]'), null);
    await text(`${card} [data-request="R-10"]`, 'Work can continue.');
    await text(`${card} > details`, 'Scheduled review');
    await text(`${card} > .goal-answers`, 'Continue weekday inbox triage and source checks.');
    await text(`${card} > details`, 'Listing B');
    await text(`${card} > details`, 'Notes from the thread');
    await text(`${card} > details`, 'Verify the original listing and recruiter before drafting.');
    assert.equal(await page.$eval(`${card} > .goal-answers`, node => node.textContent.includes('Verify the original listing')), false);
    assert.equal(await page.$$eval('[aria-label="Owner decisions"] [data-request]', cards => cards.length), 1);
    assert.equal(await page.$eval(`${card} details`, details => details.open), false);
    assert.equal(await page.$(`${card} [data-request="R-18"]`), null);
    await page.click(`${card} > details > summary`);
    await page.click(`${card} [data-request="R-10"] .ledger-open-request`);
    await text('.request-thread-context', 'No accepted objective yet');
    await text('.request-thread-context', 'Work can continue. Answer in the web app.');
    await page.goto(`${origin}/#conversation/${A}/request/${approval.request.id}`, {waitUntil:'domcontentloaded'});
    await text('.request-thread-context', approval.request.action.summary);
    assert.equal(await page.$$eval('#composer', nodes => nodes.length), 1);
  } finally {
    state.ownerTasks = previousOwnerTasks;
  }

  state.ledgerItems = [request(25, A, 'Jobs', 'approval', '', {
    id: id(4123),
    action: { digest: 'c'.repeat(64), summary: 'Synthetic action with incomplete details.' },
  })];
  await page.goto(`${origin}/#ledger`, { waitUntil: 'domcontentloaded' });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text('[data-request="R-25"]', 'Decision details unavailable.');
  assert.equal(await page.$('[data-request="R-25"] .ledger-actions'), null);
  assert.equal(state.ledgerPosts.length, posts);
}
