// CI-only synthetic browser acceptance. Never uses a host desktop/profile.
import assert from 'node:assert/strict';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { spawn } from 'node:child_process';
import puppeteer from 'puppeteer';
import { submitLogin } from './headless-login.mjs';
import { submitLogout } from './headless-logout.mjs';
import { discoveryMode } from './headless-beta.mjs';
import { verifyIntake } from './headless-intake.mjs';
import { installIntakeCapture } from './headless-receipt-capture.mjs';
import { needsYouAfterChat } from './headless-needs-you-after-chat.mjs';

assert.equal(process.env.CI, 'true', 'Run only in isolated CI');
const home = await mkdtemp(join(tmpdir(), 'orkestr-v2-browser-'));
const origin = 'http://127.0.0.1:47100';
const bootstrap = 'synthetic-ci-bootstrap-token-000000000000';
const server = spawn(process.env.V2_SERVER, [], { env: {
  PATH: process.env.PATH, LANG: 'C.UTF-8', ORKESTR_V2_HOME: home,
  ORKESTR_V2_BIND: '127.0.0.1:47100', ORKESTR_V2_BOOTSTRAP_TOKEN: bootstrap,
  ORKESTR_V2_UI_DIST: process.env.UI_BUNDLE_DIR,
}, stdio: ['ignore', 'ignore', 'pipe'] });
// Do not print server output, cookies, credentials or request headers.
server.stderr.resume();
let browser;
let page;
let stage = 'startup';
const network = [];
const errors = [];
try {
  for (let attempt = 0; ; attempt++) {
    if (server.exitCode !== null) throw new Error('Synthetic server exited');
    try { if ((await fetch(`${origin}/api/v2/health`)).ok) break; } catch {}
    assert.ok(attempt < 100, 'Server readiness timeout');
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  browser = await puppeteer.launch({ headless: true, args: ['--no-sandbox'] });
  page = await browser.newPage();
  page.on('response', response => {
    const url = new URL(response.url());
    if (url.origin === origin && url.pathname.startsWith('/api/v2/')) {
      network.push({ method: response.request().method(), route: url.pathname.replace(/[0-9a-f-]{36}/g, ':id'), status: response.status() });
      if (network.length > 40) network.shift();
    }
  });
  stage = 'login';
  let bearerSeen = false;
  page.on('pageerror', error => errors.push(error.message));
  page.on('request', request => { if (request.headers().authorization) bearerSeen = true; });
  await page.goto(origin, { waitUntil: 'networkidle2' });
  await page.waitForSelector('#username');
  const clickText = async text => {
    const found = await page.evaluate(text => {
      const button = [...document.querySelectorAll('button')].find(b => b.textContent === text);
      if (!button) return false;
      button.click(); return true;
    }, text);
    assert.ok(found, `Missing button: ${text}`);
  };
  await clickText('First-time setup');
  await page.type('#username', 'synthetic-admin');
  await page.type('#password', 'synthetic-password-000000');
  await page.type('#bootstrap', bootstrap);
  await submitLogin(page, origin, clickText, true);
  // Installable web app on the real server and bundle: the worker registers in
  // this secure context and caches exactly the two versioned bundle files.
  stage = 'installable';
  const installable = await page.evaluate(async () => {
    const kind = async path => { const r = await fetch(path, { cache: 'no-store' }); return [r.status, r.headers.get('content-type')]; };
    const registration = await Promise.race([navigator.serviceWorker.ready,
      new Promise((_, reject) => setTimeout(() => reject(new Error('service worker not ready')), 15000))]);
    const keys = await caches.keys();
    const cached = [];
    for (const key of keys) for (const request of await (await caches.open(key)).keys()) { const url = new URL(request.url); cached.push(url.pathname + url.search); }
    const manifest = await (await fetch('/manifest.json', { cache: 'no-store' })).json();
    return { secure: window.isSecureContext, scope: registration.scope, keys, cached: cached.sort(), name: manifest.name,
      link: !!document.querySelector('link[rel="manifest"][href="/manifest.json"]'),
      types: [await kind('/manifest.json'), await kind('/sw.js'), await kind('/icon-180.png'), await kind('/icon-192.png'), await kind('/icon-maskable-512.png')] };
  });
  assert.equal(installable.secure, true, 'loopback page is not a secure context');
  assert.equal(installable.scope, origin + '/');
  assert.ok(installable.link, 'manifest link missing');
  assert.equal(installable.name, 'Orkestr');
  assert.deepEqual(installable.types.map(([status]) => status), [200, 200, 200, 200, 200]);
  assert.match(installable.types[0][1], /^application\/json/);
  assert.match(installable.types[1][1], /^text\/javascript/);
  for (const [, type] of installable.types.slice(2)) assert.equal(type, 'image/png');
  assert.equal(installable.keys.length, 1, 'one release cache expected');
  assert.match(installable.keys[0], /^orkestr-ui-[0-9a-f]{16}-[0-9a-f]{16}$/);
  assert.equal(installable.cached.length, 2, 'only the two versioned bundle files may be cached');
  assert.match(installable.cached[0], /^\/orkestr_v2_ui\.js\?v=[0-9a-f]{16}$/);
  assert.match(installable.cached[1], /^\/orkestr_v2_ui_bg\.wasm\?v=[0-9a-f]{16}$/);
  stage = 'surface';
  const checkSurface = async expected => {
    const reply = await page.evaluate(async () => {
      const response = await fetch('/api/v2/beta', { redirect: 'error', cache: 'no-store' });
      return { status: response.status, body: await response.json() };
    });
    const mode = discoveryMode(reply.status, reply.body);
    if (expected) assert.deepEqual(mode, expected, 'Discovery changed across authentication/reload');
    if (mode.kind === 'configured') await page.waitForSelector('#composer');
    else {
      await page.waitForFunction(() => document.body.textContent.includes('Models are not connected yet. Open Connect models'));
      assert.equal(await page.$('#composer'), null, 'Unconfigured beta exposed composer');
      assert.equal(await page.$('nav[aria-label="Conversation"]'), null, 'Unconfigured beta exposed scoped navigation');
    }
    return mode;
  };
  const mode = await checkSurface();
  const cookies = await browser.cookies();
  const session = cookies.find(cookie => cookie.name === 'orkestr_v2_session');
  // An ordinary sign-in (no opt-in) keeps the fixed 12 h cookie.
  const ordinaryLife = session.expires - Date.now() / 1000;
  assert.ok(ordinaryLife > 43_000 && ordinaryLife <= 43_260, `Ordinary cookie lifetime ${ordinaryLife}`);
  assert.ok(session?.httpOnly);
  assert.equal(session.sameSite, 'Strict');
  if (mode.kind === 'configured') {
  stage = 'durable-intake';
  const text = 'Synthetic CI rendering message';
  const conversation = mode.conversation;
  const path = `/api/v2/conversations/${conversation}/messages`;
  // Capture a cloned page fetch body before Send; CDP may not retain it.
  await page.evaluate(installIntakeCapture, path);
  // Register before Send; transient presentation text is not durable evidence.
  const responsePending = page.waitForResponse(response =>
    response.url() === `${origin}${path}` && response.request().method() === 'POST');
  await page.type('#composer', text);
  const [response] = await Promise.all([responsePending, clickText('Send')]);
  assert.equal(response.status(), 202, 'Fresh input must be admitted');
  const input = JSON.parse(response.request().postData());
  stage = 'receipt-capture';
  await page.waitForFunction(() => ['complete','failed'].includes(globalThis.__orkestrCIReceipt?.state));
  const captured = await page.evaluate(() => globalThis.__orkestrCIReceipt);
  assert.equal(captured.state, 'complete', 'Actual Send receipt capture failed');
  assert.equal(captured.status, 202);
  const receipt = captured.body;
  stage = 'canonical-history';
  const snapshot = await page.evaluate(async conversation => {
    const response = await fetch(`/api/v2/conversations/${conversation}?after=0&limit=100`);
    if (response.status !== 200) throw new Error('Canonical history unavailable');
    return response.json();
  }, conversation);
  verifyIntake({ input, receipt, snapshot, conversation, text });
  stage = 'reload-render';
  await page.reload({ waitUntil: 'networkidle2' });
  await checkSurface(mode);
  await page.waitForFunction(() => document.querySelector('.chat-messages')?.textContent.includes('Synthetic CI rendering message'));
  const rejected = await page.evaluate(async conversation => {
    const response = await fetch(`/api/v2/conversations/${conversation}/messages`, {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ client_message_id: 'synthetic-csrf-rejected', text: 'must not persist' }),
    });
    return response.status;
  }, conversation);
  assert.equal(rejected, 403);
  } else {
    stage = 'blocked-cookie-resume';
    await page.reload({ waitUntil: 'networkidle2' });
    await checkSurface(mode);
  }
  stage = 'needs-you-after-chat';
  await needsYouAfterChat(browser, origin, home);
  stage = 'confirmed-sign-out';
  // Deterministically cover the actual unavailable-revocation contract. The
  // first DELETE does not reach the synthetic server; the UI must retain its
  // authenticated state and reconcile before a second gesture can revoke it.
  let refusedLogout = 0;
  await page.setRequestInterception(true);
  page.on('request', request => {
    if (request.isInterceptResolutionHandled()) return;
    const refuse = request.url() === `${origin}/api/v2/browser/session`
      && request.method() === 'DELETE' && refusedLogout === 0;
    if (refuse) refusedLogout += 1;
    const pending = refuse
      ? request.respond({ status: 503, contentType: 'application/json', body: '{"error":"unavailable"}' })
      : request.continue();
    pending.catch(() => errors.push('Synthetic request interception failed'));
  });
  await submitLogout(page, origin, clickText);
  assert.equal(refusedLogout, 1, 'Unavailable revocation scenario was not exercised');
  await page.reload({ waitUntil: 'networkidle2' });
  await page.waitForSelector('#username');
  // Opt-in "stay signed in": offered on sign-in because the server advertises
  // browser_devices_v1, and off by default.
  stage = 'remember-opt-in';
  await page.waitForSelector('#remember');
  assert.equal(await page.$eval('#remember', element => element.checked), false, 'Stay signed in must default to off');
  await page.click('#remember');
  // Exercise a fresh password login after server-confirmed revocation, not just resume.
  await page.type('#username', 'synthetic-admin');
  await page.type('#password', 'synthetic-password-000000');
  await submitLogin(page, origin, clickText);
  await checkSurface(mode);
  const replacement = (await browser.cookies()).find(cookie => cookie.name === 'orkestr_v2_session');
  assert.ok(replacement?.httpOnly);
  assert.notEqual(replacement.value, session.value, 'Login reused revoked session');
  // Install hint on the real bundle: a secure loopback page that is not installed
  // offers an install path and never claims an installation. Without models the
  // app stays on the 'Models are not connected' screen, which shows the hint;
  // configured, it is under Orkestr settings > This device (header button).
  stage = 'install-hint';
  if (mode.kind === 'configured') {
    await page.waitForSelector('.global-settings', { timeout: 15000 });
    await page.click('.global-settings');
  }
  await page.waitForSelector('.install-hint:not([data-install-state="checking"])', { timeout: 15000 });
  const hint = await page.evaluate(() => {
    const element = document.querySelector('.install-hint');
    return { state: element.dataset.installState, text: element.textContent };
  });
  assert.ok(['prompt', 'manual'].includes(hint.state), `Unexpected install state: ${hint.state}`);
  assert.ok(!/is installed on this device/.test(hint.text), 'Install hint claimed an installation');
  // The opted-in sign-in is a remembered device: long-lived cookie, listed
  // without its token, and signing this browser out ends it on the next load.
  stage = 'remembered-device';
  const rememberedLife = replacement.expires - Date.now() / 1000;
  assert.ok(rememberedLife > 29 * 86_400, `Remembered cookie lifetime ${rememberedLife}`);
  const devices = await page.evaluate(async () => {
    const reply = await fetch('/api/v2/browser/devices', { cache: 'no-store' });
    return { status: reply.status, text: await reply.text() };
  });
  assert.equal(devices.status, 200);
  assert.ok(!devices.text.includes(replacement.value), 'Device list exposed the session token');
  const mine = JSON.parse(devices.text).devices.find(device => device.current);
  assert.ok(mine, 'This browser is not listed as a remembered device');
  if (mode.kind === 'configured') {
    await page.waitForSelector('.remembered-device.current', { timeout: 15000 });
  }
  // A second remembered browser, signed out from this one, loses access at once.
  stage = 'remembered-second-browser';
  const otherContext = await browser.createBrowserContext();
  try {
    const second = await otherContext.newPage();
    second.on('pageerror', error => errors.push(error.message));
    await second.goto(origin, { waitUntil: 'networkidle2' });
    await second.waitForSelector('#remember');
    assert.equal(await second.$eval('#remember', element => element.checked), false, 'Stay signed in must default to off');
    await second.type('#username', 'synthetic-admin');
    await second.type('#password', 'synthetic-password-000000');
    await second.click('#remember');
    const signedIn = second.waitForResponse(response => response.url() === `${origin}/api/v2/browser/session`
      && response.request().method() === 'POST', { timeout: 10000 });
    await second.evaluate(() => [...document.querySelectorAll('button')].find(button => button.textContent === 'Continue').click());
    assert.equal((await signedIn).status(), 200);
    await second.waitForFunction(() => !document.querySelector('#username'), { timeout: 10000 });
    const listed = await page.evaluate(async () => (await (await fetch('/api/v2/browser/devices', { cache: 'no-store' })).json()).devices);
    const theirs = listed.find(device => !device.current);
    assert.ok(theirs, 'The second browser is listed as another remembered device');
    const signedOut = await page.evaluate(async id => {
      const session = await (await fetch('/api/v2/browser/session', { cache: 'no-store' })).json();
      return (await fetch(`/api/v2/browser/devices/${id}`, { method: 'DELETE', headers: { 'x-orkestr-csrf': session.csrf_token } })).status;
    }, theirs.id);
    assert.equal(signedOut, 204);
    const after = await second.evaluate(async () => (await fetch('/api/v2/browser/devices', { cache: 'no-store' })).status);
    assert.equal(after, 401, 'A signed-out remembered browser kept access');
    await second.reload({ waitUntil: 'networkidle2' });
    await second.waitForSelector('#username', { timeout: 15000 });
  } finally {
    await otherContext.close();
  }
  stage = 'remembered-device-sign-out';
  const revoked = await page.evaluate(async id => {
    const session = await (await fetch('/api/v2/browser/session', { cache: 'no-store' })).json();
    const reply = await fetch(`/api/v2/browser/devices/${id}`, { method: 'DELETE', headers: { 'x-orkestr-csrf': session.csrf_token } });
    return reply.status;
  }, mine.id);
  assert.equal(revoked, 204);
  await page.reload({ waitUntil: 'networkidle2' });
  await page.waitForSelector('#username', { timeout: 15000 });
  assert.equal(bearerSeen, false, 'Browser sent machine authority');
  assert.deepEqual(errors, [], 'Browser rendering errors');
  console.log(mode.kind === 'configured'
    ? 'PASS: configured beta rendering, exact-scope durable intake/history, cookie resume, CSRF rejection, logout and fresh login; no provider qualification'
    : 'PASS: explicitly unconfigured beta blocked gate, cookie resume, visible logout and fresh login ONLY; durable intake/history/provider browser checks NOT EXERCISED');
} catch (error) {
  // No headers, cookies, input values, raw response bodies or server logs.
  const dom = await page?.evaluate(() => ({
    composer: Boolean(document.querySelector('#composer')),
    login: Boolean(document.querySelector('#username')),
    renderedMessages: document.querySelectorAll('.chat-messages li').length,
    receiptCapture: globalThis.__orkestrCIReceipt?.state ?? 'not-installed',
  })).catch(() => null);
  console.error(JSON.stringify({ stage, error: error.name, network, dom, pageErrorCount: errors.length }));
  throw error;
} finally {
  try {
    await browser?.close();
  } finally {
    try {
      if (server.exitCode === null) {
        const exited = new Promise(resolve => server.once('exit', resolve));
        server.kill('SIGKILL');
        await exited;
      }
    } finally {
      await rm(home, { recursive: true, force: true });
    }
  }
}
