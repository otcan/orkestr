import assert from 'node:assert/strict';
import { A } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';

const PATH = '/api/v2/operator-alerts';
const title = '<img src=x onerror="globalThis.syntheticAlertExecuted=true">';

export async function operatorAlerts({ page, state, origin, phone }) {
  const priorChannel = state.liveChannel;
  const priorAlerts = state.operatorAlerts;
  const reads = () => state.requests.filter(request => request === `GET ${PATH}`).length;
  state.liveChannel = createLive();
  await page.evaluateOnNewDocument(() => {
    globalThis.orkestrLiveTuning = { backoffScale: 0.01, helloMs: 300, sseSyncMs: 30 };
  });
  const badge = count => page.waitForFunction(n => document.querySelector('.global-needs-you .ledger-count')?.textContent === String(n), {}, count);
  const watch = () => page.waitForFunction(path => globalThis.orkestrLive?.current(path), { timeout: 10000 }, PATH);
  const publish = snapshot => {
    state.operatorAlerts = snapshot;
    assert.ok(pushChanged(state, PATH) > 0);
  };
  try {
    await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
    await page.reload({ waitUntil: 'domcontentloaded' });
    await badge(2);
    await watch();
    await page.click('.global-needs-you');
    await page.waitForFunction(() => location.hash === '#ledger' &&
      document.querySelector('.operator-alerts .ledger-status')?.textContent === 'No firing alerts.');
    assert.equal(await page.$('.operator-alerts .operator-alert'), null, 'the empty snapshot has no cards');
    assert.ok(reads() > 0, 'the empty snapshot came from the HTTP fixture');

    const now = Date.now();
    const row = (name, source, severity, lastSeen, actionItem, state = 'firing') => ({
      id: name, name, source, severity, action_item: actionItem, state, title,
      case_id: '#C-1', what: 'Synthetic alert detail', link: 'https://example.invalid/alert',
      count: 3, first_seen: now - 60_000, last_seen: lastSeen,
      resolved_at: state === 'resolved' ? lastSeen : null, updated_ms: lastSeen,
    });
    const first = row('newest', 'synthetic:dev', 'warn', now, true);
    const resolved = row('cleared', 'sample', 'ok', now, false, 'resolved');
    const info = row('notice', 'other', 'info', now - 1000, false);
    const nonAction = row('older', 'synthetic:dev', 'warn', now - 2000, false);
    publish({
      alerts: [first, info, nonAction, resolved], totals: { firing_action: 1, firing: 3, resolved: 1 }, truncated: false,
    });
    await badge(3);
    await page.waitForSelector('.operator-alerts .operator-alert', { visible: true });
    const heading = '.operator-alerts h2';
    assert.equal(await page.$eval(heading, node => node.textContent), 'Alerts');
    assert.deepEqual(await page.$$eval('.operator-alert-group h3', nodes => nodes.slice(0, 2).map(node => node.textContent)),
      ['synthetic:dev', 'other']);
    assert.deepEqual(await page.$$eval('.operator-alert-group:first-of-type h4', nodes => nodes.slice(0, 2).map(node => node.textContent)),
      ['newest', 'older']);
    assert.equal(await page.$eval('.operator-alert-title', node => node.textContent), title);
    assert.equal(await page.$('.operator-alerts img'), null);
    assert.equal(await page.evaluate(() => globalThis.syntheticAlertExecuted), undefined);
    assert.equal(await page.$eval('.operator-alert a', node => node.href), 'https://example.invalid/alert');
    assert.match(await page.$eval('.operator-alert-meta', node => node.textContent), /action item.*× 3.*Last seen/);
    assert.equal(await page.$eval('.operator-alert-meta', node => getComputedStyle(node).display),
      'flex', 'the Alerts stylesheet is applied to alert metadata');
    const chatCounts = await page.$$eval('.chat-needs-you', nodes => nodes.map(node => node.textContent).sort());
    assert.deepEqual(chatCounts, ['1', '1']);
    const summary = '.operator-alerts-resolved summary';
    assert.equal(await page.$eval(summary, node => node.textContent), 'Resolved (1)');
    assert.equal(await page.$('.operator-alerts-resolved[open]'), null);
    await page.focus(summary);
    await page.keyboard.press('Enter');
    await page.waitForSelector('.operator-alerts-resolved[open] h4', { visible: true });

    if (phone) {
      const viewport = page.viewport();
      for (const width of [390, 320, 640]) {
        // Changing touch or mobile emulation reloads the document in Puppeteer.
        await page.setViewport({ ...viewport, width, height: 430 });
        await page.waitForFunction(w => innerWidth === w && location.hash === '#ledger' &&
          document.querySelector('.operator-alerts .operator-alert'), {}, width);
        const { scroll, client } = await page.$eval('.operator-alerts',
          node => ({ scroll: node.scrollWidth, client: node.clientWidth }));
        assert.ok(scroll <= client + 1, `alerts fit ${width} CSS pixels (content ${scroll}, box ${client})`);
      }
      await page.setViewport(viewport);
    }
    await watch();
    await new Promise(resolve => setTimeout(resolve, 750));
    const quiet = reads();
    await new Promise(resolve => setTimeout(resolve, 5250));
    assert.equal(reads(), quiet, 'quiet alerts never use a five-second poll');
    publish({
      alerts: [info, nonAction, resolved, { ...first, state: 'resolved', severity: 'ok', action_item: false }],
      totals: { firing_action: 0, firing: 2, resolved: 2 }, truncated: false,
    });
    await badge(2);
    await page.waitForFunction(() => document.querySelector('.operator-alerts-resolved summary')?.textContent === 'Resolved (2)');
  } finally {
    state.liveChannel = priorChannel;
    state.operatorAlerts = priorAlerts;
  }
}
