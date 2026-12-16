// Goal proposals retain exact request semantics without becoming a dashboard.
import assert from 'node:assert/strict';
import { A, B, C } from './headless-workspace-mock.mjs';
import { createLive } from './headless-live-channel-mock.mjs';
import { request } from './headless-needs-you.mjs';

const id = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
const goal = (n, fields) => ({
  id: id(n), title: 'Review a sample', objective: 'Retain the verified sample', status: 'active', owner: 'unknown',
  as_of_ms: Date.now() - 60000, progress: null, evidence: [], blockers: [], linked_task_ids: [],
  next_recommendation: null, revision: 1, source_failure: null, last_actor: 'agent',
  last_agent_run_id: id(4050), pending_decision: null, latest_decision: null, ...fields,
});
const thread = (id, title, goals, brief) => ({
  conversation: { id, title }, goals, brief, goals_enabled: true, enrolled: true, blockers: [],
  objective: null, latest_progress: null, enrollment_source: 'fixture', excluded_reason: null,
});

export async function taskCenterGoals({ page, state, origin }) {
  const required = request(21, A, 'Assistant', 'choice', 'Approve the changed sample scope?', {
    context: 'Review two sample reports', options: [{ key: 'approve', label: 'Approve' }, { key: 'decline', label: 'Decline' }],
  });
  const suggestion = request(22, B, 'Research notes', 'choice', 'Consider another sample?', {
    blocking: false, context: 'Compare another sample', options: [{ key: 'approve', label: 'Approve' }, { key: 'decline', label: 'Decline' }],
  });
  const expired = request(23, C, 'Queued errands', 'information', 'An expired question', { expires_ms: Date.now() - 1000 });
  const checking = request(24, C, 'Queued errands', 'information', 'An answer being checked', { state: 'response_received' });
  const omitted = request(26, B, 'Research notes', 'choice', 'Approve the second sample scope?', {
    context: 'Keep the newer sample', options: [{ key: 'approve', label: 'Approve' }, { key: 'decline', label: 'Decline' }],
  });
  const purpose = { state: 'Working', attention: false, goal: 'Review the samples' };
  state.ledgerItems = [required, suggestion, expired, checking, omitted];
  state.ledgerLimit = 1;
  state.taskCenter = { rows: [], threads: [
    thread(A, 'Assistant', [goal(4001, { pending_decision: required.request })], purpose),
    thread(B, 'Research notes', [goal(4002, { pending_decision: suggestion.request }),
      goal(4003, { pending_decision: omitted.request })], purpose),
    ...Array.from({ length: 10 }, (_, n) => thread(id(4100 + n), `Quiet sample ${n}`, [], null)),
  ] };
  state.liveChannel = createLive();
  state.taskCenterContinuation = undefined;
  const text = (selector, phrase) => page.waitForFunction((selector, phrase) =>
    document.querySelector(selector)?.textContent.includes(phrase), {}, selector, phrase);
  const link = item => `a[href="#conversation/${item.request.conversation_id}/request/${item.request.id}"]`;
  const posts = state.ledgerPosts.length;
  await page.goto(`${origin}/#ledger/goals`, { waitUntil: 'domcontentloaded' });
  // Replacing the synthetic live channel requires a fresh document subscription.
  await page.reload({ waitUntil: 'domcontentloaded' });
  await text('.thread-overview', required.request.question);
  await text('.thread-overview', 'Some thread summaries are unavailable.');
  await text('.global-needs-you .ledger-count', '1');
  await page.waitForFunction(() => document.querySelectorAll('.thread-snapshot').length === 1);
  assert.equal(await page.$$eval('.thread-snapshot', rows => rows.length), 1,
    'missing summaries do not create an all-thread admin list');
  assert.equal(await page.$('.thread-overview ' + link(suggestion)), null, 'optional reviews do not demand attention');
  assert.equal(await page.$('.task-center-views, .task-center-counters, .task-center-goals'), null);
  assert.equal(state.ledgerPosts.length, posts);

  await page.click('.thread-overview ' + link(required));
  const controls = '.request-thread-context [data-request="R-21"] .ledger-actions button';
  await page.waitForSelector(controls, { visible: true });
  await text('.request-thread-context', required.request.context);
  await page.click(controls);
  await page.waitForFunction(() => document.querySelector('.request-thread-context')?.textContent.includes('satisfied'));
  assert.deepEqual(state.ledgerPosts.at(-1).command.response, { kind: 'choice', option: 'approve' });
  assert.equal(state.ledgerPosts.at(-1).command.request_id, required.request.id,
    'required goal-related decisions retain their exact record');

  await page.goto(`${origin}/#conversation/${B}/current-work`, { waitUntil: 'domcontentloaded' });
  await text('.current-work', 'Purpose');
  await text('.current-work-questions', suggestion.request.question);
  await text('.current-work-questions', omitted.request.question);
  await text('.global-needs-you .ledger-count', '0');
  assert.equal(state.ledgerLimit, 1, 'scoped goal decisions remain reachable without enlarging the global preview');
  assert.equal(await page.$$eval('.current-work ' + link(suggestion), links => links.length), 1,
    'a decision shared by the global and scoped reads has one link');
  assert.equal(await page.$('.current-work textarea, .current-work .ledger-actions'), null);
  assert.equal(state.ledgerPosts.length, posts + 1, 'opening optional review details does not answer');

  // The exact route reloads the current revision, even when its scoped link
  // was rendered before the decision changed and the global preview omits it.
  omitted.request.revision = 3;
  omitted.request.question = 'Approve the latest second sample scope?';
  await page.click('.current-work ' + link(omitted));
  await text('.request-thread-context [data-request="R-26"]', omitted.request.question);
  assert.equal(state.ledgerPosts.length, posts + 1, 'opening an omitted decision sends nothing');
  await page.click('.request-thread-context [data-request="R-26"] .ledger-actions button');
  await page.waitForFunction(() => document.querySelector('.request-thread-context')?.textContent.includes('satisfied'));
  assert.equal(state.ledgerPosts.at(-1).command.request_id, omitted.request.id);
  assert.equal(state.ledgerPosts.at(-1).command.expected_request_revision, 3);
  assert.equal(state.ledgerLimit, 1);

  await page.goto(`${origin}/#conversation/${B}/current-work`, { waitUntil: 'domcontentloaded' });
  await text('.current-work-questions', suggestion.request.question);
  await page.click('.current-work ' + link(suggestion));
  await page.waitForSelector('.request-thread-context [data-request="R-22"]', { visible: true });
  assert.equal(state.ledgerPosts.length, posts + 2);

  // Failed reads cannot turn into reassuring empty or healthy states.
  state.taskCenter.threads = [];
  state.ledgerOffline = true;
  try {
    await page.goto(`${origin}/#ledger`, { waitUntil: 'domcontentloaded' });
    await page.reload({ waitUntil: 'domcontentloaded' });
    await text('.thread-overview', 'Current questions are unavailable.');
    assert.equal(await page.$eval('.thread-overview', node => node.textContent.includes('Nothing new to show.')), false);
  } finally { state.ledgerOffline = false; delete state.ledgerLimit; }
}
