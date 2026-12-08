import assert from 'node:assert/strict';
import test from 'node:test';
import {readFileSync} from 'node:fs';
import {checkProject, NATIVE_FILES, patchInfoPlist, SHORTCUT_TYPE} from '../scripts/prepare-ios.mjs';

const PLIST = '<?xml version="1.0"?>\n<plist version="1.0">\n<dict>\n\t<key>CFBundleName</key>\n\t<string>App</string>\n</dict>\n</plist>\n';

test('Info.plist gets export compliance and the Change server quick action, once', () => {
  const once = patchInfoPlist(PLIST);
  assert.match(once, /<key>ITSAppUsesNonExemptEncryption<\/key>\n\t<false\/>/);
  assert.ok(once.includes(`<string>${SHORTCUT_TYPE}</string>`));
  assert.ok(once.includes('<string>Change server</string>'));
  assert.equal(patchInfoPlist(once), once, 'idempotent');
  assert.ok(once.trimEnd().endsWith('</dict>\n</plist>'));
});

test('the generated project is checked, never edited', () => {
  const project = (team = '""', id = 'org.example.orkestr') => [
    ...NATIVE_FILES.map((file) => `/* ${file} in Sources */`),
    `DEVELOPMENT_TEAM = ${team};`, `PRODUCT_BUNDLE_IDENTIFIER = ${id};`, `PRODUCT_BUNDLE_IDENTIFIER = ${id};`,
  ].join('\n');
  const ok = {appSwift: 'WindowGroup { CapacitorView() }', project: project(), appId: 'org.example.orkestr'};
  assert.deepEqual(checkProject(ok), []);
  assert.equal(checkProject({...ok, appSwift: 'WindowGroup { Other() }'}).length, 1);
  assert.equal(checkProject({...ok, project: project('ABCDE12345')}).length, 1);
  assert.equal(checkProject({...ok, project: project('""', 'com.other.app')}).length, 1);
  assert.equal(checkProject({...ok, project: project().replace('/* SceneDelegate.swift in Sources */', '')}).length, 1);
});

test('the native files replace generated files and keep the plugin local-only', () => {
  const view = readFileSync(new URL('../native/CapacitorView.swift', import.meta.url), 'utf8');
  assert.match(view, /public struct CapacitorView: View/, 'replaces the generated CapacitorView');
  assert.match(view, /removeData\(ofTypes: WKWebsiteDataStore\.allWebsiteDataTypes\(\)/, 'web data is cleared on a server change');
  assert.match(view, /HTTPCookieStorage\.shared/, 'the native cookie jar is cleared too');
  assert.match(view, /OrkestrRestarts\.shared\.suspend\(\)/, 'no live bridge during a server change');
  assert.match(view, /store\(empty \? origin : nil\)/, 'a server never opens while old cookies remain');
  assert.match(view, /#if DEBUG\n\/\/\/ Debug-only record of bridge generations/, 'the native regression is Debug only');
  // The regression drives the production transition and waits for observable
  // lifecycle facts, with a deadline, never a fixed delay.
  assert.match(view, /OrkestrServer\.change\(to: origin\)\n\s+wait\(/);
  // SwiftUI's removal (dismantle) is the retirement signal; viewDidDisappear
  // is not guaranteed then and only repeats it.
  assert.match(view, /static func dismantleUIViewController[\s\S]*?\.retire\(\)[\s\S]*?bridgeRemoved\(\)/);
  assert.match(view, /override func viewDidDisappear[\s\S]*?retire\(\)/);
  assert.match(view, /func retire\(\) \{[\s\S]*?guard !removed else \{ return \}/);
  // The wipe starts only once no bridge is left (bounded; fails closed).
  assert.match(view, /OrkestrRestarts\.shared\.suspend\(\)[\s\S]*?whenNoBridge \{ gone in[\s\S]*?guard gone else \{\s*store\(nil\)/);
  assert.match(view, /override func webViewConfiguration[\s\S]*OrkestrLifecycle\.shared\.observerAttached/);
  assert.match(view, /finish\(\["timeout waiting for/);
  // The wipe always ends (deadline, exactly one completion) and fails closed
  // to the start page; the regression waits for it and reports its steps.
  assert.match(view, /static let wipeDeadline: TimeInterval = 10/);
  assert.match(view, /DispatchQueue\.main\.asyncAfter\(deadline: \.now\(\) \+ wipeDeadline\)[\s\S]*finish\(false\)/);
  assert.match(view, /guard !finished else \{ return \}/);
  assert.match(view, /seconds: OrkestrServer\.wipeDeadline \+ 15/);
  assert.match(view, /the server change failed closed/);
  const simulator = readFileSync(new URL('../scripts/build-simulator.sh', import.meta.url), 'utf8');
  assert.match(simulator, /seq 1 180/, 'the script waits for the bounded regression');
  assert.doesNotMatch(view, /asyncAfter\(deadline: \.now\(\) \+ 1\.5/);
  assert.doesNotMatch(view, /static func change\(to origin: String\?, completion/, 'no test hook in the production transition');
  const script = readFileSync(new URL('../scripts/build-simulator.sh', import.meta.url), 'utf8');
  assert.match(script, /-OrkestrCookieSelfTest/);
  assert.match(script, /ORKESTR_COOKIE_SELFTEST PASS/);
  for (const method of ['get', 'check', 'set', 'retry', 'clear']) {
    assert.match(view, new RegExp(`@objc func ${method}\\(_ call: CAPPluginCall\\) \\{\\n\\s+local\\(call\\)`), `${method} is local-only`);
  }
  const scene = readFileSync(new URL('../native/SceneDelegate.swift', import.meta.url), 'utf8');
  assert.ok(scene.includes(`"${SHORTCUT_TYPE}"`));
});
