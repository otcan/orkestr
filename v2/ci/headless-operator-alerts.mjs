import assert from 'node:assert/strict';
import { A } from './headless-workspace-mock.mjs';
import { createLive, pushChanged } from './headless-live-channel-mock.mjs';

const PATH = '/api/v2/operator-alerts';
const title = '<img src=x onerror="globalThis.syntheticAlertExecuted=true">';

export async function operatorAlerts({ page, state, origin, phone }) {
  const priorChannel = state.liveChannel;
  const priorAlerts = state.operatorAlerts;
  const priorItems = state.ledgerItems;
  // A response awaiting validation remains unresolved in the request list.
  state.ledgerItems = priorItems.map(item => item.request.short_ref === 'R-2'
    ? { ...item, request: { ...item.request, state: 'response_received' } } : item);
  const reads = () => state.requests.filter(request => request === `GET ${PATH}`).length;
  state.liveChannel = createLive();
  await page.evaluateOnNewDocument(() => {
    globalThis.orkestrLiveTuning = { backoffScale: 0.01, helloMs: 300, sseSyncMs: 30 };
  });
  const badge = count => page.waitForFunction(n => document.querySelector('.global-needs-you .ledger-count')?.textContent === String(n), {}, count);
  const counter = count => page.waitForFunction(n =>
    document.querySelector('.task-center-counter-grid a[href="#ledger"] strong')?.textContent === String(n), {}, count);
  const tab = '.task-center-views a[href="#ledger/alerts"]';
  const openAlerts = async () => {
    await page.focus(tab);
    await page.keyboard.press('Enter');
    await page.waitForSelector(tab + '[aria-current="page"]');
    assert.equal(await page.evaluate(() => location.hash), '#ledger/alerts');
  };
  const chatCounts = () => page.$$eval('.chat-needs-you', nodes => nodes.map(node => node.textContent).sort());
  const watch = () => page.waitForFunction(path => globalThis.orkestrLive?.current(path), { timeout: 10000 }, PATH);
  const publish = snapshot => {
    state.operatorAlerts = snapshot;
    pushChanged(state, PATH);
  };
  try {
    await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
    await page.reload({ waitUntil: 'domcontentloaded' });
    await badge(2);
    await watch();
    await page.waitForSelector('.chat-needs-you');
    const priorChatCounts = await chatCounts();
    await page.click('.global-needs-you');
    await page.waitForFunction(() => location.hash === '#ledger/overview');
    await page.click('.task-center-views a[href="#ledger"]');
    await page.waitForSelector('.ledger-thread .ledger-card');
    await counter(2);
    assert.equal(await page.evaluate(() => location.hash), '#ledger');
    assert.deepEqual(await page.$$eval('.task-center-views a', links => links.map(link => link.hash)),
      ['#ledger/overview', '#ledger/goals', '#ledger', '#ledger/alerts', '#ledger/threads', '#ledger/all', '#ledger/coverage']);
    assert.equal(await page.$('.operator-alerts'), null);
    await openAlerts();
    await page.waitForFunction(() =>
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
    const info = { ...row('notice', 'other', 'info', now - 1000, false), link: 'http://example.invalid/alert' };
    const nonAction = row('older', 'synthetic:dev', 'warn', now - 2000, false);
    await page.click('.task-center-views a[href="#ledger"]');
    await page.waitForSelector('.ledger-thread .ledger-card');
    publish({
      alerts: [first, info, nonAction, resolved], totals: { firing_action: 4, firing: 6, resolved: 1 }, truncated: true,
    });
    await badge(6);
    await counter(6);
    assert.equal(await page.$$eval('.ledger-thread .ledger-card', cards => cards.length), 2);
    assert.equal(await page.$('.operator-alerts'), null, 'alerts stay out of Needs you after a live update');
    await openAlerts();
    assert.equal(await page.$('.ledger-thread'), null, 'the Alerts view has no request cards');
    await page.waitForSelector('.operator-alerts .operator-alert', { visible: true });
    const heading = '.operator-alerts h2';
    assert.equal(await page.$eval(heading, node => node.textContent), 'Alerts');
    assert.deepEqual(await page.$$eval('.operator-alert-totals li', nodes => nodes.map(node => node.textContent)),
      ['4 firing action items', '6 firing', '1 resolved']);
    await counter(6);
    assert.match(await page.$eval('.task-center-counters > .ledger-meta', node => node.textContent), /^0 total tasks$/);
    assert.deepEqual(await page.$$eval('.operator-alert-group h3', nodes => nodes.slice(0, 2).map(node => node.textContent)),
      ['synthetic:dev', 'other']);
    assert.deepEqual(await page.$$eval('.operator-alert-group:first-of-type h4', nodes => nodes.slice(0, 2).map(node => node.textContent)),
      ['newest', 'older']);
    assert.equal(await page.$eval('.operator-alert-title', node => node.textContent), title);
    assert.equal(await page.$('.operator-alerts img'), null);
    assert.equal(await page.evaluate(() => globalThis.syntheticAlertExecuted), undefined);
    assert.equal(await page.$eval('.operator-alert a', node => node.href), 'https://example.invalid/alert');
    assert.equal(await page.$eval('.operator-alert a', node => node.relList.contains('noopener')), true);
    assert.equal(await page.$eval('.operator-alert-badge[data-severity="info"]',
      node => node.closest('.operator-alert').querySelector('a') === null), true, 'HTTP links are omitted');
    assert.match(await page.$eval('.operator-alert-meta', node => node.textContent), /action item.*× 3.*Last seen/);
    assert.equal(await page.$eval('.operator-alert-meta', node => getComputedStyle(node).display),
      'flex', 'the Alerts stylesheet is applied to alert metadata');
    assert.deepEqual(await chatCounts(), priorChatCounts);
    const summary = '.operator-alerts-resolved summary';
    assert.equal(await page.$eval(summary, node => node.textContent), 'Resolved (1)');
    assert.equal(await page.$('.operator-alerts-resolved[open]'), null);
    await page.focus(summary);
    await page.keyboard.press('Enter');
    await page.waitForSelector('.operator-alerts-resolved[open] h4', { visible: true });

    if (phone) {
      const viewport = page.viewport();
      for (const width of [390, 320]) {
        // Changing touch or mobile emulation reloads the document in Puppeteer.
        await page.setViewport({ ...viewport, width, height: 430 });
        await page.waitForFunction(w => innerWidth === w && location.hash === '#ledger/alerts' &&
          document.querySelector('.operator-alerts .operator-alert'), {}, width);
        const { scroll, client } = await page.$eval('.operator-alerts',
          node => ({ scroll: node.scrollWidth, client: node.clientWidth }));
        assert.ok(scroll <= client + 1, `alerts fit ${width} CSS pixels (content ${scroll}, box ${client})`);
      }
      await page.setViewport({ ...viewport, width: 640, height: 800 });
      await page.evaluate(() => { document.documentElement.style.zoom = '2'; });
      const overflow = await page.$eval('.operator-alerts', node => node.scrollWidth - node.clientWidth);
      assert.ok(overflow <= 1, `alerts fit at 200% zoom (overflow ${overflow})`);
      await page.evaluate(() => { document.documentElement.style.zoom = ''; });
      await page.setViewport(viewport);
    }
    await watch();
    await new Promise(resolve => setTimeout(resolve, 750));
    const quiet = reads();
    await new Promise(resolve => setTimeout(resolve, 5250));
    assert.equal(reads(), quiet, 'quiet alerts never use a five-second poll');
    publish({
      alerts: [info, nonAction, resolved, { ...first, state: 'resolved', severity: 'ok', action_item: false, resolved_at: now }],
      totals: { firing_action: 0, firing: 2, resolved: 2 }, truncated: false,
    });
    await badge(2);
    await counter(2);
    await page.waitForFunction(() => document.querySelector('.operator-alerts-resolved summary')?.textContent === 'Resolved (2)');
  } finally {
    state.liveChannel = priorChannel;
    state.operatorAlerts = priorAlerts;
    state.ledgerItems = priorItems;
  }
}
