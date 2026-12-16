import assert from 'node:assert/strict';
import { B } from './headless-workspace-mock.mjs';

// Bookmarks expose the retained owner input without admitting work or marking
// its conversation as read. A changed identity must remount its history read.
export async function unassignedInput({ page, state, origin }) {
  const saved = { taskCenter: state.taskCenter, messages: state.messages[B] };
  const source = { message_id: '00000000-0000-4000-8000-000000009301', sequence: 37,
    actor_kind: 'owner', text: 'Synthetic unassigned owner input' };
  // Retain a later row so a missing source never rewinds the snapshot watermark.
  const later = { message_id: '00000000-0000-4000-8000-000000009303', sequence: 38,
    actor_kind: 'owner', text: 'Later synthetic owner input' };
  const route = `#conversation/${B}/history?input=${source.message_id}&at=${source.sequence}`;
  const history = '[aria-label="Accepted input history"]';
  const text = value => page.waitForFunction((selector, value) =>
    document.querySelector(selector)?.textContent.includes(value), {}, history, value);
  const marks = () => state.marks.filter(mark => mark.key === `v2:${B}`).length;
  const before = { marks: marks(), intake: state.intakePosts.length, ledger: state.ledgerPosts.length };
  try {
    state.messages[B] = [source, later];
    state.taskCenter = { rows: [], threads: [{ conversation: { id: B, title: 'Research notes' },
      enrolled: true, blockers: [], goals: [], unassigned_work: {
        run_id: '00000000-0000-4000-8000-000000009302', source_message_id: source.message_id,
        source_sequence: source.sequence, declared_ms: 1000, next_action: 'Classify the synthetic input',
      } }] };
    await page.goto(`${origin}/#ledger/threads`, { waitUntil: 'domcontentloaded' });
    await page.reload({ waitUntil: 'domcontentloaded' });
    await page.waitForSelector('.thread-other > summary', { visible: true });
    await page.click('.thread-other > summary');
    const link = `.thread-snapshot a[href="${route}"]`;
    await page.waitForSelector(link, { visible: true });
    assert.equal(await page.$eval(link, node => node.textContent), 'Open original input');
    await page.click(link);
    await text('Original owner input');
    await text(source.text);
    assert.equal(await page.$('#composer'), null, 'the source bookmark is a read-only history view');
    await page.reload({ waitUntil: 'domcontentloaded' });
    await text('Original owner input');
    assert.equal(await page.evaluate(() => location.hash), route);

    await page.evaluate(hash => { location.hash = hash; }, route.replace('&at=37', '&at=38'));
    await text('The original owner input is unavailable.');
    assert.equal(await page.$$eval(`${history} .messages li`, nodes => nodes.length), 0);
    await page.evaluate(hash => { location.hash = hash; }, route);
    await text('Original owner input');

    for (const revisions of [{ part_revised: true }, { latest: {
      revision: 1, kind: 'edit', text: 'Edited synthetic input', source: 'web', revised_at_ms: 1000,
    } }]) {
      source.revisions = revisions;
      await page.reload({ waitUntil: 'domcontentloaded' });
      await text('The original owner input is unavailable.');
      assert.equal(await page.$$eval(`${history} .messages li`, nodes => nodes.length), 0);
    }
    delete source.revisions;
    state.messages[B] = [later];
    await page.reload({ waitUntil: 'domcontentloaded' });
    await text('The original owner input is unavailable.');
    assert.equal(marks(), before.marks, 'source inspection preserves unread state');
    assert.equal(state.intakePosts.length, before.intake, 'source inspection admits no work');
    assert.equal(state.ledgerPosts.length, before.ledger, 'source inspection records no answer');
  } finally {
    state.taskCenter = saved.taskCenter;
    state.messages[B] = saved.messages;
  }
}
