import assert from 'node:assert/strict';
import test from 'node:test';
import {readFileSync, readdirSync, statSync} from 'node:fs';
import {join, relative} from 'node:path';

const root = new URL('..', import.meta.url).pathname;
const read = (path) => readFileSync(join(root, path), 'utf8');

test('the app has a placeholder id, a local start page and no preset server', () => {
  const config = JSON.parse(read('capacitor.config.json'));
  assert.equal(config.appName, 'Orkestr');
  assert.match(config.appId, /^org\.example\./, 'the real bundle id is an owner decision');
  assert.equal(config.webDir, 'www');
  assert.deepEqual(config.server, {errorPath: 'error.html'}, 'only the local error page: no preset server URL, no cleartext');
  const pkg = JSON.parse(read('package.json'));
  for (const [name, version] of Object.entries({...pkg.dependencies, ...pkg.devDependencies})) {
    assert.match(name, /^@capacitor\//);
    assert.match(version, /^\d+\.\d+\.\d+$/, `${name} is pinned exactly`);
  }
  assert.equal(pkg.private, true);
});

test('the start and error pages load only their own scripts and cannot fetch anywhere', () => {
  for (const [page, script] of [['www/index.html', './app.mjs'], ['www/error.html', './error.mjs']]) {
    const html = read(page);
    assert.match(html, /connect-src 'none'/, page);
    const scripts = [...html.matchAll(/<script[^>]*src="([^"]+)"/g)].map((m) => m[1]);
    assert.deepEqual(scripts, [script], page);
    assert.ok(!/https?:\/\/(?!orkestr\.example\.com)/.test(html.replace(/http-equiv/g, '')), `${page}: no remote resource`);
  }
});

function files(dir) {
  return readdirSync(dir).flatMap((name) => {
    const path = join(dir, name);
    if (name === 'node_modules' || name === 'ios') return [];
    return statSync(path).isDirectory() ? files(path) : [path];
  });
}

test('no signing material, team id or HealthKit capability is in this folder', () => {
  const forbiddenNames = /\.(p12|p8|cer|pem|key|mobileprovision|provisionprofile|entitlements)$/i;
  const forbiddenText = [
    /DEVELOPMENT_TEAM\s*=\s*[A-Z0-9]{10}/,
    /-----BEGIN [A-Z ]*PRIVATE KEY-----/,
    /com\.apple\.developer\.healthkit/,
    /NSHealth(Share|Update)UsageDescription/,
    /import HealthKit/,
  ];
  for (const path of files(root)) {
    const name = relative(root, path);
    assert.ok(!forbiddenNames.test(name), `${name} looks like signing or entitlement material`);
    if (name.endsWith('.md') || name.startsWith('tests/')) continue; // the plan and this test name them
    const text = readFileSync(path, 'utf8');
    for (const pattern of forbiddenText) assert.ok(!pattern.test(text), `${name} contains ${pattern}`);
  }
});
