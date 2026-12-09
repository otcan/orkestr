import assert from 'node:assert/strict';
import { A, B, C } from './headless-workspace-mock.mjs';

const APPROVAL_DIGEST = 'd'.repeat(64);
const requestId = n => `00000000-0000-4000-8000-${String(900 + n).padStart(12, '0')}`;
const request = (n, thread, name, kind, question, extra = {}) => ({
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
  await page.waitForSelector('.ledger-thread .ledger-card');
  assert.equal(await page.$eval('.global-needs-you', node => node.getAttribute('aria-current')), 'page');
  assert.equal(await page.evaluate(() => location.hash), '#ledger');
  const groups = await page.$$eval('.ledger-thread', nodes => nodes.map(n => ({
    title: n.querySelector('h3').textContent,
    requests: [...n.querySelectorAll('.ledger-card')].map(card => card.dataset.request),
    link: n.querySelector('a').getAttribute('href'),
  })));
  assert.deepEqual(groups, [
    { title: 'Assistant · 2 open', requests: ['R-1', 'R-3'], link: `#conversation/${A}` },
    { title: 'Research notes · 1 open', requests: ['R-2'], link: `#conversation/${B}` },
  ]);
  assert.equal(state.ledgerPosts.length, 0, 'opening approval cards sends nothing');
  await page.click('.ledger-thread a');
  await page.waitForSelector('#needs-you-here [data-request="R-1"] button');
  assert.equal(await page.evaluate(() => location.hash), `#conversation/${A}`);
  const secondVisible = () => page.$eval('#needs-you-here [data-request="R-3"]', n => n.getClientRects().length > 0);
  assert.equal(await secondVisible(), !phone);
  if (phone) {
    await page.waitForSelector('#needs-you-here [data-request="R-1"] .ledger-actions', { visible: true });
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
  assert.equal(await page.evaluate(key => localStorage.getItem(key), hideKey), '1');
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
  await page.click('#conversation-tab-work');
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
  state.ledgerLoseNext = true;
  const approve = '#needs-you-here [data-request="R-1"] .ledger-actions button:first-child';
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
}
