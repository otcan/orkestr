import assert from 'node:assert/strict';
import { A, C } from './headless-workspace-mock.mjs';
import { uuid } from './headless-workspace-fixtures.mjs';
import { request } from './headless-needs-you.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';

const COUNTERS = '/api/v2/task-center/counters';

export async function ledgerToday({ page, state, origin, screenshot }) {
  const saved = { ledgerItems: state.ledgerItems, taskCenter: state.taskCenter, liveChannel: state.liveChannel };
  const question = request(41, A, 'Assistant', 'information', 'Which title should we use for the report?');
  const input = uuid(4201);
  const now = Date.now();
  const hour = 60 * 60 * 1000;
  const verifiedAt = now - 3 * hour;
  const outcome = 'The sample export passed validation.';
  const progress = (progress_kind, summary, occurred_ms) => ({
    subject: { kind: 'task', id: uuid(4202) }, progress_kind, summary, occurred_ms,
    evidence: { id: uuid(4203), recorded_by: 'owner', recorded_ms: occurred_ms,
      evidence: { kind: 'message', source_id: input, source_ms: occurred_ms,
        reason: 'Synthetic evidence', verification: { kind: 'verified', receipt: { kind: 'ledger_event', sequence: 39 } } } },
  });
  const thread = (id, title, fields = {}) => ({
    conversation: { id, title }, blockers: [], enrolled: true, goals: [], ...fields,
  });
  const old = 'The older report was filed.';
  const today = '.ledger-today';
  const needsYou = '[aria-labelledby="today-needs-you"]';
  const changed = '[aria-labelledby="today-changed"]';
  const goto = route => page.goto(`${origin}/${route}`, { waitUntil: 'domcontentloaded' });
  const noOverflow = async () => {
    assert.ok(await page.$eval(today, view =>
      [document.documentElement, view.closest('.workspace-page'), view].every(el => el.scrollWidth <= el.clientWidth + 1)),
    `Today fits ${page.viewport().width} CSS pixels`);
  };
  const headings = () => page.$$eval(`${today} h3`, nodes => nodes.map(node => node.textContent));
  const sections = () => page.$$eval(`${today} > *`, nodes => nodes.map(node => node.tagName));
  const writes = state.ledgerPosts.length;
  const alerts = () => state.requests.filter(call => call === 'GET /api/v2/operator-alerts').length;
  const priorAlerts = alerts();
  try {
    state.ledgerItems = [question];
    state.liveChannel = createLive();
    state.taskCenter = { goalPageSize: 2, rows: [], threads: [
      thread(A, 'Assistant'),
      thread(uuid(4204), 'Quiet thread'),
      thread(uuid(4205), 'Older report', { last_verified_progress: progress('deliverable', old, now - 25 * hour) }),
      thread(C, 'Sample export', {
        last_verified_progress: progress('checkpoint', 'The routine check passed.', now - 5 * 60_000),
        outcome_before_checkpoint: { ...progress('deliverable', outcome, verifiedAt), message_sequence: 37 },
      }),
    ] };
    await goto('#ledger');
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForSelector(`${today} ${changed} li`);
    await page.waitForSelector(`${today} ${needsYou} li`);
    assert.equal(await page.$eval('.heading-title h2', node => node.textContent), 'Today');
    assert.deepEqual(await sections(), ['SECTION', 'SECTION', 'A']);
    assert.deepEqual(await headings(), ['Needs you', 'What changed']);
    assert.deepEqual(await page.$$eval(`${today} ${needsYou} li`, rows => rows.map(row => row.textContent)),
      [`Assistant · ${question.request.question} · Answer`]);
    assert.deepEqual(await page.$$eval(`${today} ${needsYou} li a`, links => links.map(link => link.getAttribute('href'))),
      [`#conversation/${A}`, `#conversation/${A}/request/${question.request.id}`]);
    const time = await page.$eval(`${today} time`, node => node.textContent);
    assert.ok(time.trim());
    assert.deepEqual(await page.$$eval(`${today} ${changed} li`, rows => rows.map(row => row.textContent)),
      [`Sample export · ${outcome} · ${time}`]);
    assert.deepEqual(await page.$$eval(`${today} ${changed} li a`, links => links.map(link => link.getAttribute('href'))),
      [`#conversation/${C}`, `#conversation/${C}/history?input=${input}&at=37`]);
    assert.equal(await page.$(`${today} :is(button,input,select,details), ${today} a[href="#ledger/alerts"]`), null);
    assert.equal(await page.$eval('.global-needs-you .ledger-count', badge => badge.checkVisibility()), false);
    assert.equal(await page.$eval('.today-all', link => link.textContent), 'All threads');
    await noOverflow();
    await screenshot('populated');

    await page.waitForFunction(path => globalThis.orkestrLive?.current(path), {}, COUNTERS);
    const updated = state.taskCenter.threads.at(-1);
    const resolution = 'The missing sample arrived.';
    delete updated.outcome_before_checkpoint;
    updated.last_verified_progress = progress('blocker_resolution', resolution, Date.now());
    state.taskCenterSequence += 1;
    assert.ok(pushChanged(state, COUNTERS) > 0);
    await page.waitForFunction((selector, text) => document.querySelector(selector)?.textContent.includes(text),
      { timeout: 10000 }, changed, resolution);
    assert.equal(await page.$$eval(`${today} ${changed} li`, rows => rows.length), 1);

    await page.click('.today-all');
    await page.waitForSelector('.thread-other > summary', { visible: true });
    await page.click('.thread-other > summary');
    await page.waitForSelector('.thread-overview > button.task-center-more[aria-disabled=false]');
    await page.click('.thread-overview > button.task-center-more[aria-disabled=false]');
    await page.waitForFunction(text => document.querySelector('.thread-other').textContent.includes(text), {}, old);
    const remaining = await page.$eval('.thread-other', node => node.innerText);
    assert.ok(remaining.includes('Quiet thread') && remaining.includes(old));
    await page.waitForSelector('.thread-overview a[href="#ledger/alerts"]');
    assert.equal(alerts(), priorAlerts, 'System alerts only load when opened');
    assert.equal(state.ledgerPosts.length, writes, 'Today and All threads are read-only');

    state.ledgerItems = [];
    state.taskCenter.threads = [];
    await goto('#ledger');
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForSelector(`${today} ${needsYou} p`);
    assert.deepEqual(await sections(), ['SECTION', 'A']);
    assert.deepEqual(await headings(), ['Needs you']);
    assert.equal(await page.$eval(`${today} ${needsYou} p`, node => node.textContent), 'Nothing needs you');
    await noOverflow();
    await screenshot('empty');
    for (const bookmark of ['overview', 'threads', 'coverage', 'goals']) {
      await goto(`#ledger/${bookmark}`);
      await page.waitForSelector(`${today} ${needsYou} p`);
    }
  } finally {
    Object.assign(state, saved);
  }
}
