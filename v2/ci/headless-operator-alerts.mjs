import assert from 'node:assert/strict';
import { A } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';

const PATH = '/api/v2/operator-alerts';
const title = '<img src=x onerror="globalThis.syntheticAlertExecuted=true">';

export async function mockOperatorAlerts(page) {
  await page.evaluateOnNewDocument(path => {
    const fetch = globalThis.fetch.bind(globalThis);
    globalThis.operatorAlertReads = 0;
    globalThis.operatorAlertSnapshot = {
      alerts: [], totals: { firing_action: 0, firing: 0, resolved: 0 }, truncated: false,
    };
    globalThis.fetch = (input, init) => {
      if (input !== path || init?.method !== 'GET') return fetch(input, init);
      globalThis.operatorAlertReads++;
      return Promise.resolve(new Response(JSON.stringify(globalThis.operatorAlertSnapshot), {
        headers: { 'Content-Type': 'application/json' },
      }));
    };
  }, PATH);
}

export async function operatorAlerts({ page, state, origin, phone }) {
  const priorChannel = state.liveChannel;
  state.liveChannel = createLive();
  await page.evaluateOnNewDocument(() => {
    globalThis.orkestrLiveTuning = { backoffScale: 0.01, helloMs: 300, sseSyncMs: 30 };
  });
  const badge = count => page.waitForFunction(n => document.querySelector('.global-needs-you .ledger-count')?.textContent === String(n), {}, count);
  const watch = () => page.waitForFunction(path => globalThis.orkestrLive?.current(path), { timeout: 10000 }, PATH);
  const publish = async snapshot => {
    await page.evaluate(value => { globalThis.operatorAlertSnapshot = value; }, snapshot);
    assert.ok(pushChanged(state, PATH) > 0);
  };
  try {
    await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
    await badge(2);
    await watch();
    await page.click('.global-needs-you');
    await page.waitForFunction(() => document.querySelector('.operator-alerts')?.textContent.includes('No firing alerts.'));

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
    await publish({
      alerts: [first, info, nonAction, resolved], totals: { firing_action: 1, firing: 3, resolved: 1 }, truncated: false,
    });
    await badge(3);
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
        await page.setViewport({ width, height: 430 });
        const overflows = await page.$eval('.operator-alerts', node => node.scrollWidth > node.clientWidth + 1);
        assert.equal(overflows, false, `alerts fit ${width} CSS pixels`);
      }
      await page.setViewport(viewport);
    }
    await watch();
    await new Promise(resolve => setTimeout(resolve, 750));
    const quiet = await page.evaluate(() => globalThis.operatorAlertReads);
    await new Promise(resolve => setTimeout(resolve, 5250));
    assert.equal(await page.evaluate(() => globalThis.operatorAlertReads), quiet, 'quiet alerts never use a five-second poll');
    await publish({
      alerts: [info, nonAction, resolved, { ...first, state: 'resolved', severity: 'ok', action_item: false }],
      totals: { firing_action: 0, firing: 2, resolved: 2 }, truncated: false,
    });
    await badge(2);
    await page.waitForFunction(() => document.querySelector('.operator-alerts-resolved summary')?.textContent === 'Resolved (2)');
  } finally {
    state.liveChannel = priorChannel;
  }
}
