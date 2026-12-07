// Prepare the native iPhone project from a clean checkout, idempotently:
//
//   cd v2/apps/ios && npm ci && npm run ios:prepare
//
// 1. `cap add ios` once (the generated ios/ folder is not in Git), then
//    `cap sync ios` (start and error pages, configuration).
// 2. Copy native/CapacitorView.swift and native/SceneDelegate.swift over the
//    generated files of the same names. Both are already in the App target,
//    so the Xcode project file is never edited.
// 3. Info.plist: export compliance (standard HTTPS only) and the home screen
//    quick action "Change server".
// 4. Check: the generated App.swift still shows CapacitorView(), the bundle
//    id matches capacitor.config.json, and no signing team is set.
//
// Running it again changes nothing. It never signs, never sets a team and
// never contacts Apple. Building needs a Mac (scripts/build-simulator.sh).
import {execFileSync} from 'node:child_process';
import {copyFileSync, existsSync, readFileSync, writeFileSync} from 'node:fs';
import {dirname, join} from 'node:path';
import {fileURLToPath} from 'node:url';

export const NATIVE_FILES = ['CapacitorView.swift', 'SceneDelegate.swift'];
export const SHORTCUT_TYPE = 'orkestr.change-server';
const PLIST_ADDITIONS = [
  ['ITSAppUsesNonExemptEncryption', '\t<key>ITSAppUsesNonExemptEncryption</key>\n\t<false/>\n'],
  ['UIApplicationShortcutItems', [
    '\t<key>UIApplicationShortcutItems</key>',
    '\t<array>',
    '\t\t<dict>',
    '\t\t\t<key>UIApplicationShortcutItemType</key>',
    `\t\t\t<string>${SHORTCUT_TYPE}</string>`,
    '\t\t\t<key>UIApplicationShortcutItemTitle</key>',
    '\t\t\t<string>Change server</string>',
    '\t\t\t<key>UIApplicationShortcutItemIconSymbolName</key>',
    '\t\t\t<string>server.rack</string>',
    '\t\t</dict>',
    '\t</array>',
    '',
  ].join('\n')],
];

/** Info.plist with the additions; unchanged text when they are present. */
export function patchInfoPlist(text) {
  const end = text.lastIndexOf('</dict>');
  if (end < 0) throw new Error('Info.plist has no top-level dict');
  const missing = PLIST_ADDITIONS.filter(([key]) => !text.includes(`<key>${key}</key>`));
  return missing.length === 0 ? text : text.slice(0, end) + missing.map(([, xml]) => xml).join('') + text.slice(end);
}

/** Problems with the generated project, or []. */
export function checkProject({appSwift, project, appId}) {
  const problems = [];
  if (!/\bCapacitorView\(\)/.test(appSwift)) problems.push('App.swift no longer shows CapacitorView(); this Capacitor template is not the one prepare-ios.mjs expects');
  if (/DEVELOPMENT_TEAM\s*=\s*[A-Z0-9]{10}/.test(project)) problems.push('a signing team is set in project.pbxproj; it must stay out of the repository flow');
  const ids = [...project.matchAll(/PRODUCT_BUNDLE_IDENTIFIER = ([^;]+);/g)].map((m) => m[1].trim());
  if (ids.length === 0 || ids.some((id) => id !== appId)) problems.push(`bundle ids ${JSON.stringify(ids)} differ from capacitor.config.json appId ${appId}`);
  for (const file of NATIVE_FILES) if (!project.includes(`/* ${file} in Sources */`)) problems.push(`${file} is not in the App target`);
  return problems;
}

function main() {
  const root = join(dirname(fileURLToPath(import.meta.url)), '..');
  const app = join(root, 'ios', 'App', 'App');
  const run = (...args) => execFileSync(process.execPath, [join(root, 'node_modules', '@capacitor', 'cli', 'bin', 'capacitor'), ...args], {cwd: root, stdio: 'inherit'});
  if (Number(process.versions.node.split('.')[0]) < 24) throw new Error('Node 24 or newer is required (Capacitor 9)');
  if (!existsSync(join(root, 'node_modules', '@capacitor', 'cli'))) throw new Error('Run `npm ci` in v2/apps/ios first');
  if (!existsSync(join(root, 'ios', 'App', 'App.xcodeproj'))) run('add', 'ios');
  run('sync', 'ios');
  for (const file of NATIVE_FILES) copyFileSync(join(root, 'native', file), join(app, file));
  const plist = join(app, 'Info.plist');
  const before = readFileSync(plist, 'utf8');
  const after = patchInfoPlist(before);
  if (after !== before) writeFileSync(plist, after);
  const appId = JSON.parse(readFileSync(join(root, 'capacitor.config.json'), 'utf8')).appId;
  const problems = checkProject({
    appSwift: readFileSync(join(app, 'App.swift'), 'utf8'),
    project: readFileSync(join(root, 'ios', 'App', 'App.xcodeproj', 'project.pbxproj'), 'utf8'),
    appId,
  });
  if (problems.length) throw new Error(problems.join('\n'));
  console.log(`Prepared ios/ (${appId}, unsigned). On a Mac: npm run ios:simulator`);
}

if (process.argv[1] === fileURLToPath(import.meta.url)) main();
