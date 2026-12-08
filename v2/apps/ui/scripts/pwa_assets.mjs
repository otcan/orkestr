// Installable web app assets for the V2 UI bundle: manifest, icons, service worker.
// Generated at bundle time (no binary files in Git). The service worker only
// serves the two content-versioned bundle files from its cache, stores them only
// after checking their SHA-256 against the version, and never handles /api, the
// live channel, navigations or other origins.
import {writeFileSync} from 'node:fs';
import {join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {deflateSync} from 'node:zlib';

export const THEME = '#151d23';
const RING = [0xe3, 0xea, 0xef];
const BACKGROUND = [0x15, 0x1d, 0x23];
export const ICONS = [
  {src: '/icon-192.png', sizes: '192x192', type: 'image/png', purpose: 'any'},
  {src: '/icon-512.png', sizes: '512x512', type: 'image/png', purpose: 'any'},
  {src: '/icon-maskable-512.png', sizes: '512x512', type: 'image/png', purpose: 'maskable'},
];
const VERSION = /^[0-9a-f]{16}$/;

export function manifest() {
  return {
    name: 'Orkestr', short_name: 'Orkestr', id: '/', start_url: '/', scope: '/',
    display: 'standalone', background_color: THEME, theme_color: THEME, icons: ICONS,
  };
}

const table = Array.from({length: 256}, (_, n) => {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  return c >>> 0;
});
export function crc32(bytes) {
  let c = 0xffffffff;
  for (const b of bytes) c = table[(c ^ b) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}
function chunk(type, data) {
  const out = Buffer.alloc(12 + data.length);
  out.writeUInt32BE(data.length, 0);
  out.write(type, 4, 'ascii');
  data.copy(out, 8);
  out.writeUInt32BE(crc32(out.subarray(4, 8 + data.length)), 8 + data.length);
  return out;
}

// A ring on the UI's dark surface. Maskable icons keep it inside the 80% safe zone.
export function icon(size, maskable = false) {
  if (!Number.isInteger(size) || size < 16 || size > 1024) throw new Error('icon size');
  const centre = (size - 1) / 2;
  const outer = size * (maskable ? 0.3 : 0.4), inner = outer * 0.62;
  const raw = Buffer.alloc(size * (size * 3 + 1));
  for (let y = 0; y < size; y++) {
    raw[y * (size * 3 + 1)] = 0;
    for (let x = 0; x < size; x++) {
      const d = Math.hypot(x - centre, y - centre);
      const colour = d <= outer && d >= inner ? RING : BACKGROUND;
      raw.set(colour, y * (size * 3 + 1) + 1 + x * 3);
    }
  }
  const header = Buffer.alloc(13);
  header.writeUInt32BE(size, 0);
  header.writeUInt32BE(size, 4);
  header.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', header), chunk('IDAT', deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

// The fixed text of every push notification (pushes carry no payload).
export const NOTICE_TITLE = 'Orkestr needs you';
export const NOTICE_BODY = 'Open Orkestr to see what is waiting for you.';

export function serviceWorker(jsVersion, wasmVersion) {
  if (!VERSION.test(jsVersion) || !VERSION.test(wasmVersion)) throw new Error('bundle versions required');
  return `// Orkestr UI service worker (generated). Caches only this release's versioned bundle files.
// The server answers any ?v= with its current bytes, so each file is cached only
// when its SHA-256 starts with the version in its URL: another release's bytes
// (an upgrade or rollback racing installation) are never stored under this name.
const CACHE = 'orkestr-ui-${jsVersion}-${wasmVersion}';
const FILES = [['./orkestr_v2_ui.js?v=${jsVersion}', '${jsVersion}'], ['./orkestr_v2_ui_bg.wasm?v=${wasmVersion}', '${wasmVersion}']];
const URLS = new Set(FILES.map(([file]) => new URL(file, self.location.href).href));
async function verified(file, version) {
  const response = await fetch(file, {cache: 'no-store', credentials: 'same-origin'});
  if (!response.ok) return null;
  const bytes = await response.arrayBuffer();
  const digest = [...new Uint8Array(await crypto.subtle.digest('SHA-256', bytes))].map((b) => b.toString(16).padStart(2, '0')).join('');
  if (!digest.startsWith(version)) return null;
  return new Response(bytes, {headers: {'Content-Type': response.headers.get('Content-Type') || 'application/octet-stream'}});
}
self.addEventListener('install', (event) => {
  event.waitUntil((async () => {
    const cache = await caches.open(CACHE);
    for (const [file, version] of FILES) {
      const response = await verified(file, version).catch(() => null);
      if (response) await cache.put(new URL(file, self.location.href).href, response);
    }
    await self.skipWaiting();
  })());
});
self.addEventListener('activate', (event) => {
  event.waitUntil(caches.keys()
    .then((keys) => Promise.all(keys.filter((key) => key.startsWith('orkestr-ui-') && key !== CACHE).map((key) => caches.delete(key))))
    .then(() => self.clients.claim()));
});
self.addEventListener('fetch', (event) => {
  const request = event.request;
  if (request.method !== 'GET' || !URLS.has(request.url)) return;
  event.respondWith(caches.open(CACHE).then((cache) => cache.match(request.url)).then((hit) => hit || fetch(request)));
});
// Web Push is payload-free: a push only means "Orkestr needs you". Its data is
// never read, so nothing about a conversation passes through a push service.
// One tag collapses repeats into a single notification.
self.addEventListener('push', (event) => {
  event.waitUntil(self.registration.showNotification(${JSON.stringify(NOTICE_TITLE)}, {
    body: ${JSON.stringify(NOTICE_BODY)},
    tag: 'orkestr-needs-you',
    renotify: true,
    icon: new URL('/icon-192.png', self.location.href).href,
  }));
});
// A tap focuses an open Orkestr window of this origin and asks it to show
// what waits, or opens the app root with ?needs-you=1; it never navigates
// anywhere else. The page asks the server which conversation that is.
self.addEventListener('notificationclick', (event) => {
  event.notification.close();
  const origin = new URL(self.location.href).origin;
  event.waitUntil(self.clients.matchAll({type: 'window', includeUncontrolled: true}).then((windows) => {
    const open = windows.find((client) => new URL(client.url).origin === origin);
    if (!open) return self.clients.openWindow(origin + '/?needs-you=1');
    open.postMessage({type: 'orkestr-needs-you'});
    return open.focus();
  }));
});
`;
}

// Kill switch: ORKESTR_UI_SERVICE_WORKER=off at bundle time ships a tombstone
// worker and a page that never registers one. Release procedure: rebuild the UI
// with ORKESTR_UI_SERVICE_WORKER=off and deploy; browsers fetch sw.js on their
// next update check (it is never HTTP-cached), clear the caches and unregister.
export function workerEnabled(environment = process.env) {
  const value = environment.ORKESTR_UI_SERVICE_WORKER ?? '';
  if (value === '' || value === 'on') return true;
  if (value === 'off') return false;
  throw new Error('ORKESTR_UI_SERVICE_WORKER must be on or off');
}

// Unregistering the worker also ends its push subscription in the browser, so
// the kill switch stops notifications as well.
export function tombstoneWorker() {
  return `// Orkestr UI service worker tombstone (generated): removes the UI caches and itself.
self.addEventListener('install', () => self.skipWaiting());
self.addEventListener('activate', (event) => {
  event.waitUntil(caches.keys()
    .then((keys) => Promise.all(keys.filter((key) => key.startsWith('orkestr-ui-')).map((key) => caches.delete(key))))
    .then(() => self.registration.unregister()));
});
`;
}

export const HEAD = `<link rel="manifest" href="/manifest.json"><meta name="theme-color" content="${THEME}">` +
  `<link rel="apple-touch-icon" href="/icon-180.png"><meta name="apple-mobile-web-app-capable" content="yes">` +
  `<meta name="mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-title" content="Orkestr">`;
// Service workers need a secure context (https or 127.0.0.1); elsewhere the page simply runs without one.
// ?nosw=1 (or a bundle built with the worker off) unregisters every worker of this
// site and deletes the UI caches instead of registering.
export function registerScript(enabled = true) {
  return `(() => {
  // Keep the browser's install prompt for Settings > This device (src/install_hint.mjs).
  window.addEventListener('beforeinstallprompt', (event) => { event.preventDefault(); window.__orkestrInstall = event; });
  window.addEventListener('appinstalled', () => { window.__orkestrInstall = null; });
  // After a "needs you" notification (the push carries nothing): ask the
  // server, as the signed-in owner, which conversation waits, and open it.
  // Before sign-in the answer is 401, so it asks again for two minutes.
  const needsYou = (tries) => fetch('/api/v2/push/needs-you', {credentials: 'same-origin', cache: 'no-store'})
    .then((response) => {
      if (response.status === 401 && tries > 0) return new Promise((done) => setTimeout(() => done(needsYou(tries - 1)), 3000));
      return response.ok ? response.json().then((body) => {
        const item = body && Array.isArray(body.items) ? body.items[0] : null;
        if (item && /^[0-9a-f-]{36}$/.test(item.conversation_id)) location.hash = '#conversation/' + item.conversation_id;
      }) : null;
    })
    .catch(() => {});
  const params = new URLSearchParams(location.search);
  if (params.get('needs-you') === '1') {
    params.delete('needs-you');
    const rest = params.toString();
    history.replaceState(null, '', location.pathname + (rest ? '?' + rest : '') + location.hash);
    needsYou(40);
  }
  if (!('serviceWorker' in navigator)) return;
  navigator.serviceWorker.addEventListener?.('message', (event) => {
    if (event.data && event.data.type === 'orkestr-needs-you') needsYou(40);
  });
  if (${enabled ? "new URLSearchParams(location.search).get('nosw') === '1'" : 'true'}) {
    navigator.serviceWorker.getRegistrations().then((all) => Promise.all(all.map((r) => r.unregister()))).catch(() => {});
    if (self.caches) caches.keys().then((keys) => Promise.all(keys.filter((key) => key.startsWith('orkestr-ui-')).map((key) => caches.delete(key)))).catch(() => {});
    return;
  }
  if (window.isSecureContext) navigator.serviceWorker.register('/sw.js', {scope: '/'}).catch(() => {});
})();`;
}
export const REGISTER = registerScript(true);

export function writeAssets(directory, jsVersion, wasmVersion, enabled = workerEnabled()) {
  writeFileSync(join(directory, 'manifest.json'), JSON.stringify(manifest(), null, 1) + '\n', {flag: 'wx'});
  writeFileSync(join(directory, 'sw.js'), enabled ? serviceWorker(jsVersion, wasmVersion) : tombstoneWorker(), {flag: 'wx'});
  writeFileSync(join(directory, 'icon-180.png'), icon(180), {flag: 'wx'});
  writeFileSync(join(directory, 'icon-192.png'), icon(192), {flag: 'wx'});
  writeFileSync(join(directory, 'icon-512.png'), icon(512), {flag: 'wx'});
  writeFileSync(join(directory, 'icon-maskable-512.png'), icon(512, true), {flag: 'wx'});
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  const [directory, jsVersion, wasmVersion, part] = process.argv.slice(2);
  if (part === 'head') process.stdout.write(HEAD);
  else if (part === 'register') process.stdout.write(registerScript(workerEnabled()));
  else writeAssets(directory, jsVersion, wasmVersion);
}
