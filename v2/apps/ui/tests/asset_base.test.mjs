import assert from 'node:assert/strict';
import test from 'node:test';
import {uiAssetUrl} from '../src/asset_base.mjs';
const origin='https://example.test';
const document=content=>({querySelector:()=>content?{content}:null,URL:origin+'/'});
test('ordinary startup retains root assets while a pinned page retains its own helper',()=>{
  assert.equal(uiAssetUrl('encrypted_upload.js',document(null),origin),origin+'/encrypted_upload.js');
  const prefix=`/_ui/${'a'.repeat(64)}/`;
  assert.equal(uiAssetUrl('encrypted_upload.js',document(prefix),origin),origin+prefix+'encrypted_upload.js');
  assert.equal(uiAssetUrl('encrypted_upload.js',{...document(null),URL:origin+prefix+'index.html'},origin),origin+prefix+'encrypted_upload.js');
});
test('an asset namespace cannot select another origin, API, filesystem or parent path',()=>{
  for(const value of ['https://other.test/','//other.test/','/api/','/_ui/../','file:///tmp/','/_ui/'+('a'.repeat(63))+'/'])assert.throws(()=>uiAssetUrl('encrypted_upload.js',document(value),origin));
  for(const name of ['..','.','../helper.js','/helper.js','api/x.js','file.js?x'])assert.throws(()=>uiAssetUrl(name,document(null),origin));
});

// Installable web app assets (scripts/pwa_assets.mjs, written by bundle.sh).
import {readFileSync, mkdtempSync, readdirSync, rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join as joinPath} from 'node:path';
import vm from 'node:vm';
import {crc32, HEAD, icon, manifest, NOTICE_BODY, NOTICE_TITLE, REGISTER, registerScript, serviceWorker, THEME, tombstoneWorker, workerEnabled, writeAssets} from '../scripts/pwa_assets.mjs';
import {createHash, webcrypto} from 'node:crypto';
const version = bytes => createHash('sha256').update(bytes).digest('hex').slice(0, 16);
const RELEASE_A = {js: Buffer.from('release A js'), wasm: Buffer.from('release A wasm')};
const RELEASE_B = {js: Buffer.from('release B js'), wasm: Buffer.from('release B wasm')};
const JS = version(RELEASE_A.js), WASM = version(RELEASE_A.wasm);
test('manifest makes the UI installable as one standalone app at the root', () => {
  const value = manifest();
  assert.deepEqual([value.name, value.start_url, value.scope, value.id, value.display, value.theme_color], ['Orkestr', '/', '/', '/', 'standalone', THEME]);
  assert.deepEqual(value.icons.map(i => [i.src, i.sizes, i.purpose]), [['/icon-192.png', '192x192', 'any'], ['/icon-512.png', '512x512', 'any'], ['/icon-maskable-512.png', '512x512', 'maskable']]);
});
test('icons are valid PNGs of the stated size', () => {
  for (const [size, maskable] of [[180, false], [192, false], [512, false], [512, true]]) {
    const png = icon(size, maskable);
    assert.deepEqual([...png.subarray(0, 8)], [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
    assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [size, size]);
    for (let at = 8; at < png.length;) {
      const length = png.readUInt32BE(at);
      assert.equal(png.readUInt32BE(at + 8 + length), crc32(png.subarray(at + 4, at + 8 + length)));
      at += 12 + length;
    }
  }
  assert.notDeepEqual(icon(512, true), icon(512));
  assert.throws(() => icon(4096));
});
// Like static_ui.rs: any ?v= is answered with the release the server currently holds.
function server(release, calls = []) {
  return async (request, init) => {
    const url = typeof request === 'string' ? new URL(request, 'https://example.test/sw.js').href : request.url;
    calls.push([url, init?.cache]);
    if (release === 'down') throw new TypeError('network down');
    const path = new URL(url).pathname;
    const body = path === '/orkestr_v2_ui.js' ? release.js : path === '/orkestr_v2_ui_bg.wasm' ? release.wasm : Buffer.from('other');
    return new Response(body, {headers: {'Content-Type': path.endsWith('.wasm') ? 'application/wasm' : 'text/javascript'}});
  };
}
function worker(release, jsVersion = JS, wasmVersion = WASM, stores = new Map([['orkestr-ui-old', new Map()], ['other-app', new Map()]])) {
  const listeners = {}, calls = [];
  const self = {location: {href: 'https://example.test/sw.js'}, addEventListener: (type, fn) => { listeners[type] = fn; }, skipWaiting: async () => {}, clients: {claim: async () => {}}};
  const caches = {
    open: async key => { if (!stores.has(key)) stores.set(key, new Map()); const map = stores.get(key);
      return {put: async (url, response) => { map.set(url, response); }, match: async url => map.get(url)}; },
    keys: async () => [...stores.keys()], delete: async key => stores.delete(key)};
  vm.runInNewContext(serviceWorker(jsVersion, wasmVersion), {self, caches, crypto: webcrypto, Response, URL, Promise, Set, Uint8Array, fetch: server(release, calls)});
  return {listeners, stores, calls, key: `orkestr-ui-${jsVersion}-${wasmVersion}`};
}
async function lifecycle(w, type) { let pending; w.listeners[type]({waitUntil: p => { pending = p; }}); await pending; }
async function fire(w, request) {
  let response; w.listeners.fetch({request, respondWith: value => { response = value; }});
  return response && Buffer.from(await (await response).arrayBuffer()).toString();
}
const at = path => `https://example.test/${path}`;
test('service worker caches this release only after checking its bytes, and leaves everything else alone', async () => {
  const w = worker(RELEASE_A);
  await lifecycle(w, 'install');
  assert.deepEqual([...w.stores.get(w.key).keys()], [at(`orkestr_v2_ui.js?v=${JS}`), at(`orkestr_v2_ui_bg.wasm?v=${WASM}`)]);
  assert.ok(w.calls.every(([, cache]) => cache === 'no-store'));
  assert.equal(w.stores.get(w.key).get(at(`orkestr_v2_ui_bg.wasm?v=${WASM}`)).headers.get('Content-Type'), 'application/wasm');
  await lifecycle(w, 'activate');
  assert.deepEqual([...w.stores.keys()].sort(), [w.key, 'other-app'].sort());
  assert.equal(await fire(w, {method: 'GET', url: at(`orkestr_v2_ui_bg.wasm?v=${WASM}`)}), 'release A wasm');
  for (const request of [{method: 'GET', url: at('api/v2/health')}, {method: 'GET', url: at('api/v2/conversations/x/events')}, {method: 'GET', url: at('')},
    {method: 'GET', url: at('index.html')}, {method: 'GET', url: at('encrypted_upload.js')}, {method: 'GET', url: at('manifest.json')},
    {method: 'GET', url: at('orkestr_v2_ui_bg.wasm?v=0000000000000000')}, {method: 'POST', url: at(`orkestr_v2_ui.js?v=${JS}`)},
    {method: 'GET', url: `https://other.test/orkestr_v2_ui.js?v=${JS}`}])
    assert.equal(await fire(w, request), undefined, request.url);
  assert.throws(() => serviceWorker('x', WASM));
});
test('an upgrade racing installation never stores the other release under this version', async () => {
  // Worker A installs while the server already holds release B (A -> B upgrade).
  const w = worker(RELEASE_B);
  await lifecycle(w, 'install');
  assert.equal(w.stores.get(w.key).size, 0, 'mismatched bytes were cached');
  // Requests for A's files then go to the network instead of a poisoned cache.
  assert.equal(await fire(w, {method: 'GET', url: at(`orkestr_v2_ui.js?v=${JS}`)}), 'release B js');
  assert.equal(w.stores.get(w.key).size, 0);
});
test('after a rollback the old worker never serves its release for the restored one', async () => {
  // Worker B is installed and controlling; the server is rolled back to release A.
  const stores = new Map();
  const b = worker(RELEASE_B, version(RELEASE_B.js), version(RELEASE_B.wasm), stores);
  await lifecycle(b, 'install');
  assert.equal(stores.get(b.key).size, 2);
  // A page of release A asks for A's versioned files: B's worker does not handle them.
  assert.equal(await fire(b, {method: 'GET', url: at(`orkestr_v2_ui.js?v=${JS}`)}), undefined);
  // The next worker (A) installs against the rolled-back server and replaces B's cache.
  const a = worker(RELEASE_A, JS, WASM, stores);
  await lifecycle(a, 'install');
  await lifecycle(a, 'activate');
  assert.deepEqual([...stores.keys()], [a.key]);
  assert.equal(await fire(a, {method: 'GET', url: at(`orkestr_v2_ui.js?v=${JS}`)}), 'release A js');
});
test('an unreachable server during installation caches nothing', async () => {
  const w = worker('down');
  await lifecycle(w, 'install');
  assert.equal(w.stores.get(w.key).size, 0);
});
test('bundle head links the manifest and registers the worker only in a secure context', () => {
  assert.match(HEAD, /<link rel="manifest" href="\/manifest.json">/);
  assert.match(HEAD, /<link rel="apple-touch-icon" href="\/icon-180.png">/);
  assert.match(REGISTER, /window\.isSecureContext/);
  const bundle = readFileSync(new URL('../scripts/bundle.sh', import.meta.url), 'utf8');
  assert.match(bundle, /\$pwa_head<\/head>/);
  assert.match(bundle, /<script>\$pwa_register<\/script>/);
  assert.match(bundle, /pwa_assets\.mjs" "\$UI_BUNDLE_DIR" "\$js_version" "\$wasm_version"/);
});
test('assets are written once into the bundle directory', () => {
  const directory = mkdtempSync(joinPath(tmpdir(), 'pwa-assets-'));
  try {
    writeAssets(directory, JS, WASM);
    assert.deepEqual(readdirSync(directory).sort(), ['icon-180.png', 'icon-192.png', 'icon-512.png', 'icon-maskable-512.png', 'manifest.json', 'sw.js']);
    assert.throws(() => writeAssets(directory, JS, WASM));
  } finally { rmSync(directory, {recursive: true}); }
});

// Kill switch: ORKESTR_UI_SERVICE_WORKER=off and ?nosw=1.
test('the service worker setting accepts only on or off', () => {
  assert.equal(workerEnabled({}), true);
  assert.equal(workerEnabled({ORKESTR_UI_SERVICE_WORKER: 'on'}), true);
  assert.equal(workerEnabled({ORKESTR_UI_SERVICE_WORKER: 'off'}), false);
  for (const value of ['0', 'false', 'OFF', ' off']) assert.throws(() => workerEnabled({ORKESTR_UI_SERVICE_WORKER: value}));
});
test('the tombstone worker deletes the UI caches, unregisters itself and handles no requests', async () => {
  const listeners = {}, stores = new Map([['orkestr-ui-aaaa-bbbb', 1], ['orkestr-ui-old', 1], ['other-app', 1]]);
  let skipped = false, unregistered = false;
  const self = {addEventListener: (type, fn) => { listeners[type] = fn; }, skipWaiting: () => { skipped = true; },
    registration: {unregister: async () => { unregistered = true; return true; }}};
  const caches = {keys: async () => [...stores.keys()], delete: async key => stores.delete(key)};
  vm.runInNewContext(tombstoneWorker(), {self, caches, Promise});
  listeners.install({});
  assert.ok(skipped);
  let pending; listeners.activate({waitUntil: p => { pending = p; }}); await pending;
  assert.deepEqual([...stores.keys()], ['other-app']);
  assert.ok(unregistered);
  assert.equal(listeners.fetch, undefined);
});
async function page(script, {search = '', secure = true, worker = true} = {}) {
  const calls = {register: [], unregistered: 0}, stores = new Map([['orkestr-ui-x-y', 1], ['other-app', 1]]);
  const navigator = worker ? {serviceWorker: {
    register: async (...args) => { calls.register.push(args); },
    getRegistrations: async () => [{unregister: async () => { calls.unregistered++; }}, {unregister: async () => { calls.unregistered++; }}]}} : {};
  const caches = {keys: async () => [...stores.keys()], delete: async key => stores.delete(key)};
  const listeners = {};
  const window = {isSecureContext: secure, addEventListener: (type, fn) => { listeners[type] = fn; }};
  vm.runInNewContext(script, {navigator, location: {search}, window, self: {caches}, caches, URLSearchParams, Promise});
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  return {calls, caches: [...stores.keys()], listeners, window};
}
test('the page registers the worker only in a secure context and unless ?nosw=1', async () => {
  let result = await page(REGISTER);
  assert.equal(JSON.stringify(result.calls.register), JSON.stringify([['/sw.js', {scope: '/'}]]));
  assert.equal(result.calls.unregistered, 0);
  result = await page(REGISTER, {secure: false});
  assert.deepEqual(result.calls.register, []);
  result = await page(REGISTER, {search: '?nosw=0'});
  assert.equal(result.calls.register.length, 1);
  result = await page(REGISTER, {worker: false});
  assert.deepEqual(result.calls.register, []);
});
test('?nosw=1 unregisters every worker and deletes the UI caches instead of registering', async () => {
  const result = await page(REGISTER, {search: '?x=1&nosw=1'});
  assert.deepEqual(result.calls.register, []);
  assert.equal(result.calls.unregistered, 2);
  assert.deepEqual(result.caches, ['other-app']);
});
test('a bundle built with the worker off never registers and always cleans up', async () => {
  for (const search of ['', '?nosw=0']) {
    const result = await page(registerScript(false), {search});
    assert.deepEqual(result.calls.register, []);
    assert.equal(result.calls.unregistered, 2);
    assert.deepEqual(result.caches, ['other-app']);
  }
  const directory = mkdtempSync(joinPath(tmpdir(), 'pwa-assets-off-'));
  try {
    writeAssets(directory, JS, WASM, false);
    assert.equal(readFileSync(joinPath(directory, 'sw.js'), 'utf8'), tombstoneWorker());
  } finally { rmSync(directory, {recursive: true}); }
  assert.match(readFileSync(new URL('../scripts/bundle.sh', import.meta.url), 'utf8'), /ORKESTR_UI_SERVICE_WORKER=off/);
});

// Install hint (Settings > This device): src/install_hint.mjs.
import {environment, installState, isIos, promptInstall} from '../src/install_hint.mjs';
test('the page keeps the browser install prompt for Settings and forgets it once installed', async () => {
  for (const script of [REGISTER, registerScript(false)]) {
    const {listeners, window} = await page(script);
    let prevented = false;
    const event = {preventDefault: () => { prevented = true; }};
    listeners.beforeinstallprompt(event);
    assert.ok(prevented);
    assert.equal(window.__orkestrInstall, event);
    listeners.appinstalled();
    assert.equal(window.__orkestrInstall, null);
  }
});
test('install hint states: installed, insecure, prompt, iPhone/iPad steps, manual', () => {
  const env = over => ({standalone: false, secure: true, prompt: false, ios: false, ...over});
  assert.equal(installState(env({standalone: true, secure: false, prompt: true})), 'installed');
  assert.equal(installState(env({secure: false, prompt: true, ios: true})), 'insecure');
  assert.equal(installState(env({prompt: true, ios: true})), 'prompt');
  assert.equal(installState(env({ios: true})), 'ios');
  assert.equal(installState(env()), 'manual');
  assert.ok(isIos('Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)'));
  assert.ok(isIos('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', 5), 'iPadOS desktop user agent');
  assert.ok(!isIos('Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', 0));
  assert.ok(!isIos('Mozilla/5.0 (Linux; Android 15)', 5));
});
test('install environment reads standalone mode, secure context and a kept prompt', () => {
  const win = over => ({isSecureContext: true, navigator: {userAgent: 'Mozilla/5.0 (X11; Linux x86_64)', maxTouchPoints: 0}, matchMedia: () => ({matches: false}), ...over});
  assert.deepEqual(environment(win()), {standalone: false, secure: true, prompt: false, ios: false});
  assert.equal(environment(win({matchMedia: () => ({matches: true})})).standalone, true);
  assert.equal(environment(win({navigator: {standalone: true, userAgent: 'iPhone'}})).standalone, true);
  assert.equal(environment(win({matchMedia: () => { throw new Error('unsupported'); }})).standalone, false);
  assert.equal(environment(win({isSecureContext: false})).secure, false);
  assert.equal(environment(win({__orkestrInstall: {}})).prompt, true);
});
test('the install button reports only what the browser said, once', async () => {
  let shown = 0;
  const prompt = outcome => ({prompt: async () => { shown++; }, userChoice: Promise.resolve({outcome})});
  const win = {__orkestrInstall: prompt('accepted')};
  assert.equal(await promptInstall(win), 'accepted');
  assert.equal(win.__orkestrInstall, null, 'a prompt can be shown only once');
  assert.equal(await promptInstall(win), 'unavailable');
  assert.equal(await promptInstall({__orkestrInstall: prompt('dismissed')}), 'dismissed');
  assert.equal(await promptInstall({__orkestrInstall: {prompt: async () => { throw new Error('NotAllowedError'); }}}), 'unavailable');
  assert.equal(shown, 2);
});

test('the install hint module still parses after the view strips its exports', () => {
  // install_hint_view.rs evaluates the module text with every "export " removed.
  const source = readFileSync(new URL('../src/install_hint.mjs', import.meta.url), 'utf8').replaceAll('export ', '');
  const AsyncFunction = Object.getPrototypeOf(async () => {}).constructor;
  const run = new AsyncFunction('window', source + '\nreturn installState(environment(window));');
  return run({isSecureContext: true, navigator: {userAgent: 'iPhone'}, matchMedia: () => ({matches: false})})
    .then(state => assert.equal(state, 'ios'));
});

// Web Push (app lane A3c): payload-free notifications.
function pushWorker(windows = []) {
  const listeners = {}, shown = [], focused = [], opened = [];
  const self = {
    location: {href: 'https://example.test/sw.js'},
    addEventListener: (type, fn) => { listeners[type] = fn; },
    registration: {showNotification: async (title, options) => { shown.push([title, options]); }},
    clients: {
      matchAll: async (query) => { assert.equal(JSON.stringify(query), JSON.stringify({type: 'window', includeUncontrolled: true})); return windows; },
      openWindow: async (url) => { opened.push(url); },
    },
  };
  const messages = [];
  for (const client of windows) {
    client.focus = async () => { focused.push(client.url); };
    client.postMessage = (message) => { messages.push([client.url, JSON.stringify(message)]); };
  }
  vm.runInNewContext(serviceWorker(JS, WASM), {self, caches: {}, crypto: webcrypto, Response, URL, Promise, Set, Uint8Array, fetch: async () => { throw new Error('no network'); }});
  return {listeners, shown, focused, opened, messages};
}
async function event(w, type, extra = {}) {
  let pending; w.listeners[type]({...extra, waitUntil: (p) => { pending = p; }}); await pending;
}
test('a push shows one fixed notification and never reads its data', async () => {
  const w = pushWorker();
  const read = () => { throw new Error('push data must not be read'); };
  const data = {json: read, text: read, arrayBuffer: read, blob: read};
  await event(w, 'push', {data});
  await event(w, 'push', {data: null});
  assert.equal(w.shown.length, 2);
  for (const [title, options] of w.shown) {
    assert.equal(title, NOTICE_TITLE);
    assert.equal(JSON.stringify(options), JSON.stringify({body: NOTICE_BODY, tag: 'orkestr-needs-you', renotify: true, icon: 'https://example.test/icon-192.png'}));
  }
  assert.equal(NOTICE_TITLE, 'Orkestr needs you');
});
test('a notification tap focuses this origin\'s window or opens the app root, nothing else', async () => {
  let closed = 0;
  const notification = {close: () => { closed += 1; }, data: {url: 'https://attacker.example.test/'}};
  const foreign = {url: 'https://other.test/'};
  const own = {url: 'https://example.test/?conversation=x'};
  const focus = pushWorker([foreign, own]);
  await event(focus, 'notificationclick', {notification});
  assert.deepEqual([focus.focused, focus.opened], [['https://example.test/?conversation=x'], []]);
  assert.deepEqual(focus.messages, [['https://example.test/?conversation=x', '{"type":"orkestr-needs-you"}']]);
  const open = pushWorker([foreign]);
  await event(open, 'notificationclick', {notification});
  assert.deepEqual([open.focused, open.opened], [[], ['https://example.test/?needs-you=1']]);
  assert.deepEqual(open.messages, [], 'nothing is sent to another origin');
  assert.equal(closed, 2);
});
test('the tombstone worker handles no pushes', () => {
  assert.ok(!tombstoneWorker().includes("'push'"));
  assert.ok(!tombstoneWorker().includes('notificationclick'));
});

// Notifications opt-in (Settings > This device): src/push_optin.mjs, with a
// synthetic PushManager and server. No real push service is involved.
import {pushState, pushSupported, turnOff, turnOn} from '../src/push_optin.mjs';
const PUBLIC_KEY = Buffer.from([4, ...Array(64).fill(7)]).toString('base64url');
function pushWindow({features = ['push_v1'], server = {remembered: true, subscribed: false}, statuses = {}, permission = 'default',
  answer = 'granted', registered = true, existingKey = null, secure = true, failures = {}} = {}) {
  // failures: {unsubscribe: n, registration: n, 'PUT before': n, 'PUT after': n, 'DELETE before': n}
  // makes the next n such calls reject ("after": the server stored it first).
  const log = {fetches: [], asked: 0, subscribed: [], unsubscribed: 0, stored: [], deleted: 0};
  const fail = (name) => { if (failures[name] > 0) { failures[name] -= 1; return true; } return false; };
  let current = null;
  const subscription = (key) => {
    const sub = {
      options: {applicationServerKey: key.buffer},
      toJSON: () => ({endpoint: 'https://fcm.googleapis.com/fcm/send/synthetic', expirationTime: null, keys: {p256dh: 'synthetic-p256dh', auth: 'synthetic-auth'}}),
      unsubscribe: async () => {
        if (fail('unsubscribe')) throw new Error('synthetic unsubscribe failure');
        log.unsubscribed += 1; current = null; return true;
      },
    };
    return sub;
  };
  if (existingKey) current = subscription(existingKey);
  const pushManager = {
    getSubscription: async () => current,
    subscribe: async (options) => { log.subscribed.push(options); current = subscription(options.applicationServerKey); return current; },
  };
  const respond = (status, body) => ({status, ok: status >= 200 && status < 300, json: async () => body});
  const win = {
    isSecureContext: secure,
    navigator: {serviceWorker: {getRegistration: async (scope) => {
      assert.equal(scope, '/');
      if (fail('registration')) throw new Error('synthetic registration failure');
      return registered ? {pushManager} : undefined;
    }}},
    PushManager: function PushManager() {},
    Notification: {permission, requestPermission: async () => { log.asked += 1; win.Notification.permission = answer; return answer; }},
    fetch: async (path, init) => {
      log.fetches.push([init.method, path, init.headers['x-orkestr-csrf'] ?? null, init.body ?? null]);
      assert.equal(init.credentials, 'same-origin');
      const key = `${init.method} ${path}`;
      if (statuses[key]) return respond(statuses[key], {code: 'synthetic'});
      if (key === 'GET /api/v2/health') return respond(200, {features});
      if (key === 'GET /api/v2/push/subscription') return respond(200, server);
      if (key === 'GET /api/v2/push/vapid-key') return respond(200, {public_key: PUBLIC_KEY});
      if (key === 'PUT /api/v2/push/subscription') {
        if (fail('PUT before')) throw new TypeError('synthetic network failure');
        log.stored.push(init.body);
        if (fail('PUT after')) throw new TypeError('synthetic network failure after the store');
        return respond(204, null);
      }
      if (key === 'DELETE /api/v2/push/subscription') {
        if (fail('DELETE before')) throw new TypeError('synthetic network failure');
        log.deleted += 1;
        return respond(204, null);
      }
      throw new Error(`unexpected ${key}`);
    },
  };
  return {win, log, current: () => current};
}
test('the opt-in reports the honest state and never asks for permission on its own', async () => {
  const cases = [
    [{features: []}, 'disabled'],
    [{statuses: {'GET /api/v2/push/subscription': 404}}, 'disabled'],
    [{secure: false}, 'unsupported'],
    [{registered: false}, 'unsupported'],
    [{statuses: {'GET /api/v2/push/subscription': 401}}, 'expired'],
    [{server: {remembered: false, subscribed: false}}, 'not_remembered'],
    [{permission: 'denied'}, 'denied'],
    [{}, 'off'],
    [{server: {remembered: true, subscribed: true}}, 'off'],
    [{existingKey: Uint8Array.from(Buffer.from(PUBLIC_KEY, 'base64url'))}, 'off'],
    [{server: {remembered: true, subscribed: true}, existingKey: Uint8Array.from(Buffer.from(PUBLIC_KEY, 'base64url'))}, 'on'],
    [{statuses: {'GET /api/v2/health': 500}}, 'disabled'],
    [{statuses: {'GET /api/v2/push/subscription': 500}}, 'error'],
  ];
  for (const [options, expected] of cases) {
    const {win, log} = pushWindow(options);
    assert.equal(await pushState(win), expected, JSON.stringify(options));
    assert.equal(log.asked, 0, 'no permission prompt without a tap');
    assert.ok(log.fetches.every(([method]) => method === 'GET'));
  }
  const disabled = pushWindow({features: []});
  await pushState(disabled.win);
  assert.deepEqual(disabled.log.fetches.map(([, path]) => path), ['/api/v2/health']);
  assert.equal(pushSupported({isSecureContext: true, navigator: {}}), false);
});
test('turning on asks once, subscribes with the server key and stores it with CSRF', async () => {
  const {win, log, current} = pushWindow();
  assert.equal(await turnOn(win, 'synthetic-csrf'), 'on');
  assert.equal(log.asked, 1);
  assert.equal(log.subscribed.length, 1);
  assert.equal(log.subscribed[0].userVisibleOnly, true);
  assert.deepEqual([...log.subscribed[0].applicationServerKey], [...Buffer.from(PUBLIC_KEY, 'base64url')]);
  const put = log.fetches.find(([method]) => method === 'PUT');
  assert.deepEqual(put.slice(0, 3), ['PUT', '/api/v2/push/subscription', 'synthetic-csrf']);
  assert.equal(JSON.parse(put[3]).endpoint, 'https://fcm.googleapis.com/fcm/send/synthetic');
  assert.ok(current());
});
test('a refused or dismissed permission subscribes nothing', async () => {
  for (const [answer, expected] of [['denied', 'denied'], ['default', 'off']]) {
    const {win, log} = pushWindow({answer});
    assert.equal(await turnOn(win, 'synthetic-csrf'), expected);
    assert.deepEqual([log.subscribed.length, log.fetches.length], [0, 0]);
  }
});
test('a subscription made with another key is replaced, and a refused store is undone', async () => {
  const other = pushWindow({existingKey: Uint8Array.from([4, ...Array(64).fill(1)])});
  assert.equal(await turnOn(other.win, 'synthetic-csrf'), 'on');
  assert.deepEqual([other.log.unsubscribed, other.log.subscribed.length], [1, 1]);
  for (const [status, expected] of [[403, 'not_remembered'], [401, 'expired'], [400, 'error']]) {
    const {win, log, current} = pushWindow({statuses: {'PUT /api/v2/push/subscription': status}});
    assert.equal(await turnOn(win, 'synthetic-csrf'), expected);
    assert.equal(log.unsubscribed, 1);
    assert.equal(current(), null);
  }
});
test('turning off unsubscribes in the browser and deletes on the server with CSRF', async () => {
  const {win, log, current} = pushWindow({server: {remembered: true, subscribed: true}, existingKey: Uint8Array.from(Buffer.from(PUBLIC_KEY, 'base64url'))});
  assert.equal(await turnOff(win, 'synthetic-csrf'), 'off');
  assert.equal(log.unsubscribed, 1);
  assert.equal(current(), null);
  assert.deepEqual(log.fetches.map((call) => call.slice(0, 3)), [['DELETE', '/api/v2/push/subscription', 'synthetic-csrf']]);
  const expired = pushWindow({statuses: {'DELETE /api/v2/push/subscription': 401}});
  assert.equal(await turnOff(expired.win, 'x'), 'expired');
});
test('push_optin_view.rs can evaluate the module without its exports', async () => {
  const source = readFileSync(new URL('../src/push_optin.mjs', import.meta.url), 'utf8').replaceAll('export ', '');
  const {win} = pushWindow();
  const run = new Function('window', `${source}\nreturn pushState(window);`);
  assert.equal(await run(win), 'off');
});

test('a store that fails on the network keeps the subscription, says pending and retries to on', async () => {
  for (const when of ['PUT before', 'PUT after']) {
    const {win, log, current} = pushWindow({failures: {[when]: 1}});
    assert.equal(await turnOn(win, 'synthetic-csrf'), 'pending', when);
    assert.ok(current(), `${when}: the browser subscription is kept`);
    assert.equal(log.unsubscribed, 0, when);
    assert.equal(log.stored.length, when === 'PUT after' ? 1 : 0, when);
    // Try again: no new permission prompt answer needed, same subscription, same body.
    assert.equal(await turnOn(win, 'synthetic-csrf'), 'on', when);
    assert.equal(log.asked, 1, `${when}: the retry asks no second time`);
    assert.equal(log.subscribed.length, 1, `${when}: no second subscription`);
    assert.ok(log.stored.length >= 1 && log.stored.every((body) => body === log.stored[0]), `${when}: the same subscription is stored`);
  }
});
test('a definite refusal keeps an earlier valid subscription and removes only a new one', async () => {
  const key = Uint8Array.from(Buffer.from(PUBLIC_KEY, 'base64url'));
  const kept = pushWindow({existingKey: key, statuses: {'PUT /api/v2/push/subscription': 500}});
  assert.equal(await turnOn(kept.win, 'synthetic-csrf'), 'error');
  assert.deepEqual([kept.log.unsubscribed, kept.log.subscribed.length], [0, 0]);
  assert.ok(kept.current(), 'the earlier subscription stays');
  const fresh = pushWindow({statuses: {'PUT /api/v2/push/subscription': 500}});
  assert.equal(await turnOn(fresh.win, 'synthetic-csrf'), 'error');
  assert.deepEqual([fresh.log.unsubscribed, fresh.current()], [1, null]);
});
test('turning off deletes on the server even when the browser cleanup fails, and says so', async () => {
  const key = Uint8Array.from(Buffer.from(PUBLIC_KEY, 'base64url'));
  for (const failure of ['unsubscribe', 'registration']) {
    const {win, log, current} = pushWindow({server: {remembered: true, subscribed: true}, existingKey: key, failures: {[failure]: 1}});
    assert.equal(await turnOff(win, 'synthetic-csrf'), 'off_cleanup', failure);
    assert.equal(log.deleted, 1, `${failure}: the server delete still happened`);
    assert.ok(current(), `${failure}: the browser subscription is still there`);
    assert.equal(await turnOff(win, 'synthetic-csrf'), 'off', `${failure}: retry`);
    assert.equal(current(), null);
  }
  const {win, log} = pushWindow({server: {remembered: true, subscribed: true}, existingKey: key, failures: {'DELETE before': 1}});
  assert.equal(await turnOff(win, 'synthetic-csrf'), 'error');
  assert.equal(log.deleted, 0);
  assert.equal(await turnOff(win, 'synthetic-csrf'), 'off');
  assert.equal(log.deleted, 1);
});

// "Needs you" after a tap: the page asks the server which conversation waits.
async function needsYouPage({search = '?needs-you=1', answers = [], hash = ''} = {}) {
  const calls = [], replaced = [], swListeners = {};
  const location = {search, pathname: '/', hash};
  const replies = [...answers];
  const fetch = async (path, init) => {
    calls.push([path, init.credentials]);
    const [status, body] = replies.shift() ?? [500, null];
    return {status, ok: status === 200, json: async () => body};
  };
  const navigator = {serviceWorker: {register: async () => {}, getRegistrations: async () => [],
    addEventListener: (type, fn) => { swListeners[type] = fn; }}};
  const window = {isSecureContext: true, addEventListener: () => {}};
  const history = {replaceState: (_state, _title, url) => { replaced.push(url); }};
  const setTimeout = (fn) => { fn(); return 0; };
  vm.runInNewContext(REGISTER, {navigator, location, window, self: {caches: {}}, caches: {}, URLSearchParams, Promise, fetch, history, setTimeout});
  for (let i = 0; i < 20; i++) await new Promise((resolve) => setImmediate(resolve));
  return {calls, replaced, location, swListeners};
}
const WAITING = '0f8fad5b-d9cb-469f-a165-70867728950e';
test('after a tap the app opens the waiting conversation, also once the owner signs in', async () => {
  const direct = await needsYouPage({search: '?needs-you=1&x=2', answers: [[200, {items: [{kind: 'approval', conversation_id: WAITING}]}]]});
  assert.deepEqual(direct.calls, [['/api/v2/push/needs-you', 'same-origin']]);
  assert.deepEqual(direct.replaced, ['/?x=2'], 'the marker leaves the address bar');
  assert.equal(direct.location.hash, `#conversation/${WAITING}`);
  const signIn = await needsYouPage({answers: [[401, null], [401, null], [200, {items: [{conversation_id: WAITING}]}]]});
  assert.equal(signIn.calls.length, 3, 'asked again until signed in');
  assert.equal(signIn.location.hash, `#conversation/${WAITING}`);
  for (const answers of [[[200, {items: []}]], [[200, {items: [{conversation_id: '../x'}]}]], [[404, null]]]) {
    const none = await needsYouPage({answers});
    assert.equal(none.location.hash, '', JSON.stringify(answers));
  }
  const plain = await needsYouPage({search: ''});
  assert.deepEqual(plain.calls, [], 'no lookup without a tap');
  // A tap while the app is open arrives as a message from the worker.
  plain.swListeners.message({data: {type: 'orkestr-needs-you'}});
  for (let i = 0; i < 10; i++) await new Promise((resolve) => setImmediate(resolve));
  assert.equal(plain.calls.length, 1);
});
