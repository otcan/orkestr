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
import {crc32, HEAD, icon, manifest, REGISTER, serviceWorker, THEME, writeAssets} from '../scripts/pwa_assets.mjs';
const JS = '0123456789abcdef', WASM = 'fedcba9876543210';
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
function worker(cached = []) {
  const listeners = {}, stores = new Map([['orkestr-ui-old', []], ['other-app', []], ...cached]);
  const self = {location: {href: 'https://example.test/sw.js'}, addEventListener: (type, fn) => { listeners[type] = fn; }, skipWaiting: async () => {}, clients: {claim: async () => {}}};
  const caches = {
    open: async key => { if (!stores.has(key)) stores.set(key, []); const list = stores.get(key);
      return {addAll: async files => { list.push(...files.map(f => new URL(f, self.location.href).href)); }, match: async r => list.includes(r.url) ? 'cached:' + r.url : undefined}; },
    keys: async () => [...stores.keys()], delete: async key => stores.delete(key)};
  vm.runInNewContext(serviceWorker(JS, WASM), {self, caches, URL, Promise, Set, fetch: async r => 'network:' + r.url});
  return {listeners, stores};
}
async function fire(listener, request) {
  let response; listener({request, respondWith: value => { response = value; }});
  return response && await response;
}
test('service worker caches only this release and never handles API, live or page requests', async () => {
  const {listeners, stores} = worker();
  let pending; listeners.install({waitUntil: p => { pending = p; }}); await pending;
  const key = `orkestr-ui-${JS}-${WASM}`;
  assert.deepEqual(stores.get(key), [`https://example.test/orkestr_v2_ui.js?v=${JS}`, `https://example.test/orkestr_v2_ui_bg.wasm?v=${WASM}`]);
  listeners.activate({waitUntil: p => { pending = p; }}); await pending;
  assert.deepEqual([...stores.keys()].sort(), [key, 'other-app'].sort());
  assert.equal(await fire(listeners.fetch, {method: 'GET', url: `https://example.test/orkestr_v2_ui_bg.wasm?v=${WASM}`}), `cached:https://example.test/orkestr_v2_ui_bg.wasm?v=${WASM}`);
  for (const request of [{method: 'GET', url: 'https://example.test/api/v2/health'}, {method: 'GET', url: 'https://example.test/api/v2/conversations/x/events'},
    {method: 'GET', url: 'https://example.test/'}, {method: 'GET', url: 'https://example.test/encrypted_upload.js'},
    {method: 'GET', url: 'https://example.test/orkestr_v2_ui_bg.wasm?v=0000000000000000'}, {method: 'POST', url: `https://example.test/orkestr_v2_ui.js?v=${JS}`},
    {method: 'GET', url: `https://other.test/orkestr_v2_ui.js?v=${JS}`}])
    assert.equal(await fire(listeners.fetch, request), undefined, request.url);
  assert.throws(() => serviceWorker('x', WASM));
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
