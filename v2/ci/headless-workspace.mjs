// CI-only rendering of the configured beta workspace against a synthetic API.
// Exercises the real WASM bundle at desktop and phone widths; no provider runs.
import assert from 'node:assert/strict';
import puppeteer from 'puppeteer';
import { mkdir } from 'node:fs/promises';
import { A, createState, startMock } from './headless-workspace-mock.mjs';
import { chatScenarios } from './headless-workspace-chat.mjs';
import { controlsScenarios } from './headless-workspace-controls.mjs';
import { historyScenarios } from './headless-workspace-history.mjs';
import { expiredDeviceSession, signOutDevices } from './headless-remembered-devices.mjs';
import { pushNotOffered, pushOptIn } from './headless-push-optin.mjs';

assert.equal(process.env.CI, 'true', 'Run only in isolated CI');
assert.ok(process.env.UI_BUNDLE_DIR, 'UI_BUNDLE_DIR is required');
const { server, state, origin } = await startMock(process.env.UI_BUNDLE_DIR);
const errors = [];
let browser, page, stage = 'startup';
const text = selector => page.$eval(selector, node => node.textContent);
const waitText = (snippet, timeout = 15000) => page.waitForFunction(s => document.body.textContent.includes(s), { timeout }, snippet);
const clickText = async label => {
  const found = await page.evaluate(label => {
    const button = [...document.querySelectorAll('button')].find(b => b.textContent.trim() === label && !b.disabled);
    if (!button) return false;
    button.click(); return true;
  }, label);
  assert.ok(found, `Missing button: ${label}`);
};
const openDrawer = async label => {
  if (label !== 'phone') return;
  await page.click('.threads-toggle');
  await page.waitForFunction(() => document.querySelector('.workspace')?.dataset.sidebarOpen === 'true');
};
const rowText = async (name, selector) => page.evaluate((name, selector) => {
  const row = [...document.querySelectorAll('.conversation-row')].find(r => r.querySelector('.conversation-name')?.textContent === name);
  return row?.querySelector(selector)?.textContent ?? null;
}, name, selector);
const choose = name => page.evaluate(name => [...document.querySelectorAll('.conversation-choice')]
  .find(b => b.querySelector('.conversation-name')?.textContent === name).click(), name);
const screenshot = async (label, name) => {
  const dir = process.env.SCREENSHOT_DIR;
  if (!dir) return;
  await mkdir(dir, { recursive: true });
  await page.screenshot({ path: `${dir}/${label}-${name}.png` });
};
const clickWithin = async (scope, label) => {
  const found = await page.evaluate((scope, label) => {
    const button = [...document.querySelectorAll(`${scope} button`)].find(b => b.textContent.trim() === label && !b.disabled);
    if (!button) return false;
    button.click(); return true;
  }, scope, label);
  assert.ok(found, `Missing button in ${scope}: ${label}`);
};
const noHorizontalScroll = async () => {
  const { scroll, width } = await page.evaluate(() => ({ scroll: document.documentElement.scrollWidth, width: window.innerWidth }));
  assert.ok(scroll <= width, `Horizontal page scroll at ${width}px (${scroll}px content)`);
};

// Wait for the synthetic server state (not the page) to satisfy `check`.
const until = async (check, what, timeout = 20000) => {
  const end = Date.now() + timeout;
  while (!check()) {
    if (Date.now() > end) throw new Error(`Timed out waiting for ${what}`);
    await new Promise(r => setTimeout(r, 50));
  }
};
const composerValue = id => page.$eval(id, n => n.value);
// Start a reply: hover + Reply on desktop, a long press on the phone.
const replyTo = async (label, rowSelector, snippet) => {
  const handle = await page.evaluateHandle((rowSelector, snippet) => [...document.querySelectorAll(rowSelector)]
    .find(li => li.textContent.includes(snippet) && li.dataset.replyable === 'true'), rowSelector, snippet);
  const row = handle.asElement();
  assert.ok(row, `Replyable row with ${snippet}`);
  await row.evaluate(li => li.scrollIntoView({ block: 'center' }));
  if (label === 'phone') {
    const text = await row.$('article .rich-text') ?? await row.$('article p');
    const box = await text.boundingBox();
    await page.touchscreen.touchStart(box.x + 5, box.y + box.height / 2);
    await new Promise(r => setTimeout(r, 750));
    await page.touchscreen.touchEnd();
  } else if (await row.$('.message-menu-toggle')) {
    // ORK-786: Reply is in the message's actions menu, not a hover control.
    await row.$eval('.message-menu-toggle', b => b.click());
    await page.waitForFunction(r => r.querySelector('.message-menu-list'), {}, row);
    await row.$$eval('.message-menu-item', items => items.find(b => b.textContent.trim() === 'Reply').click());
  } else {
    await row.hover();
    assert.ok(await row.$eval('.reply-action', b => getComputedStyle(b).opacity !== '0'), 'Reply shows on hover');
    await row.$eval('.reply-action', b => b.click());
  }
};

const transcript = () => page.$eval('.conversation-pane > .conversation-scroll', el =>
  ({ gap: el.scrollHeight - el.scrollTop - el.clientHeight, pinned: el.dataset.pinned, scrollable: el.scrollHeight > el.clientHeight + 100 }));

const workspaceScenarios = () => {
  const context = {
    page, state, origin, text, waitText, clickText, openDrawer, rowText, choose,
    screenshot, clickWithin, noHorizontalScroll, until, composerValue, replyTo, transcript,
  };
  return [...chatScenarios(context), ...controlsScenarios(context), ...historyScenarios(context)];
};

let names = [];
try {
  browser = await puppeteer.launch({ headless: true, args: ['--no-sandbox'] });
  for (const [label, viewport] of [['desktop', { width: 1280, height: 860 }], ['phone', { width: 390, height: 844, isMobile: true, hasTouch: true }]]) {
    Object.assign(state, createState());
    // A sidebar read slower than its old 4s refresh interval must complete.
    // Before the fix every timer tick cancelled the awaiting Rust resource,
    // so rows never appeared and additional fetches accumulated.
    state.sidebarDelayMs = 4500;
    state.sidebarReads = 0;
    page = await browser.newPage();
    page.on('pageerror', error => errors.push(error.message));
    await page.setViewport(viewport);
    stage = `${label}:load`;
    await page.goto(`${origin}/#conversation/${A}`, { waitUntil: 'domcontentloaded' });
    await page.waitForSelector('#composer');
    await page.waitForSelector('.conversation-row', { timeout: 12000 });
    assert.equal(state.sidebarReads, 1, 'slow initial sidebar request is not cancelled or overlapped');
    assert.equal(await page.$eval('.conversation-sidebar', n => n.textContent.includes('Conversations unavailable')), false);
    state.sidebarDelayMs = 0;
    // The header keeps a compact version; build, commit and times are in its panel (ORK-786).
    assert.equal(await page.$('.app-heading .deployment-times'), null, 'deployment times are not header clutter');
    await page.click('[aria-label="Build version details"]');
    await page.waitForFunction(() => document.querySelector('#header-build-details')?.textContent.includes('Server deployed: 2023-11-14 22:18:20 UTC'));
    assert.ok(await page.$eval('#header-build-details', node => node.textContent.includes('Web deployed: Not recorded')), 'missing web receipt never borrows server deployment');
    await page.waitForFunction(() => document.querySelector('#header-build-details')?.textContent.includes('Server compiled: 2023-11-14 22:13:20 UTC'));
    assert.ok(await page.$eval('#header-build-details',node=>node.textContent.includes('Web compiled:')), 'web compilation is independently displayed');
    await screenshot(label, 'build-deployment-times');
    await page.click('[aria-label="Build version details"]');

    const scenarios = workspaceScenarios();
    names = scenarios.map(([name]) => name);
    for (const [name, run] of scenarios) {
      stage = `${label}:${name}`;
      await run(label);
    }
    assert.equal(state.requests.some(request => request.includes('/fast/execution')), false,
      'the single-agent interface never polls a second execution role');
    stage = `${label}:layout`;
    await noHorizontalScroll();
    stage = `${label}:dark`;
    await page.emulateMediaFeatures([{ name: 'prefers-color-scheme', value: 'dark' }]);
    await new Promise(resolve => setTimeout(resolve, 400)); // let color transitions settle
    const background = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
    const [r, g, b] = background.match(/\d+/g).map(Number);
    assert.ok(r + g + b < 120, `Dark mode background expected, got ${background}`);
    await screenshot(label, 'chat-dark');
    if (label === 'phone') await openDrawer(label);
    await screenshot(label, 'sidebar-dark');
    await page.emulateMediaFeatures([]);
    // Notifications opt-in (A3d): hidden without push_v1, then on and off
    // with a synthetic PushManager.
    stage = `${label}:push-optin`;
    if (label === 'desktop') {
      await pushNotOffered({ page });
      await pushOptIn({ page, state, screenshot, label });
    }
    // Last on this page: remembered devices sign the browser out (A2).
    stage = `${label}:remembered-devices`;
    if (label === 'desktop') await signOutDevices({ page, state, origin, screenshot, label });
    else await expiredDeviceSession({ page, state });
    await page.close();
  }
  assert.deepEqual(errors, [], 'Browser rendering errors');
  console.log(`PASS: configured workspace rendering (${names.join(', ')}, notifications opt-in, remembered devices) at desktop and phone widths; synthetic API only, no provider qualification`);
} catch (error) {
  const view = await page?.evaluate(() => ({ hash: location.hash, heading: document.querySelector('.heading-title')?.textContent,
    tabs: [...document.querySelectorAll('.v1-tabs button')].map(n => ({ text: n.textContent, current: n.getAttribute('aria-current') })),
    body: document.body.innerText.slice(-4500) })).catch(() => null);
  await screenshot('failure', stage.replace(/[^a-z0-9-]/gi, '-')).catch(() => {});
  console.error(JSON.stringify({ stage, error: error.message, requests: state.requests.slice(-25), pageErrors: errors, view }));
  throw error;
} finally {
  await browser?.close();
  server.close();
  server.closeAllConnections?.();
}
