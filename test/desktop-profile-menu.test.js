import assert from 'node:assert/strict';
import test from 'node:test';
import { profileMenuGuard } from '../v2/tools/desktop_profile_menu.mjs';

function fixture() {
  const node = (id, parent = null) => ({
    id, parent,
    matches(selector) {
      return (id === 'menu' && selector === '[role="menu"]')
        || (id === 'shell' && (selector === '[popover]:popover-open' || selector.startsWith('div:')));
    },
  });
  const shell = node('shell');
  const menu = node('menu', shell);
  menu.innerText = 'Sample';
  const link = node('profile', menu);
  link.href = 'https://example.invalid/profile';
  const opener = { getAttribute(key) { return this[key] ?? null; } };
  const links = [link];
  const controls = [link];
  const openers = [opener];
  const surfaces = [shell, menu];
  const guard = profileMenuGuard({
    contains(root, el) {
      for (let n = el; n; n = n.parent) if (n === root) return true;
      return false;
    },
    controls: () => controls,
    profileLinks: () => links,
    visible: el => !el.hidden,
    names: (el, button) => button['aria-controls'] === el.id || button['aria-owns'] === el.id,
    openers: () => openers,
  });
  const capture = () => guard.capture(surfaces, new Set([shell]), opener);
  return { shell, menu, link, links, controls, opener, openers, surfaces, guard, capture };
}

test('one open shell and its menu can be named by the same unique opener', () => {
  for (const id of [null, 'menu', 'shell']) {
    const f = fixture();
    f.opener['aria-controls'] = id;
    const first = f.capture();
    assert.equal(first.menu, f.menu);
    assert.ok(f.guard.same(first, f.guard.capture([f.menu, f.shell], new Set([f.menu]), f.opener)));
    assert.ok(f.guard.unchangedWhileOpen(first, f.surfaces));
  }
});

for (const [label, change] of Object.entries({
  'extra button': f => f.controls.push({ parent: f.shell }),
  'two profile links': f => f.links.push({ ...f.link }),
  'hidden link': f => { f.link.hidden = true; },
  'unrelated opener': f => { f.opener['aria-controls'] = 'other'; },
  'two targets': f => Object.assign(f.opener, { 'aria-controls': 'menu', 'aria-owns': 'shell' }),
  'two openers': f => f.openers.push({}),
  'sibling menu': f => { f.menu.parent = null; },
  'missing shell': f => f.surfaces.shift(),
  'third popup': f => f.surfaces.push(f.shell),
})) {
  test('refuses ' + label, () => {
    const f = fixture();
    const snapshot = f.capture();
    change(f);
    assert.equal(f.capture(), null);
    assert.equal(f.guard.unchangedWhileOpen(snapshot, f.surfaces), false);
  });
}

test('stale evidence cannot be reused after a change before dismissal', () => {
  for (const change of [
    f => { f.link.href += '/other'; },
    f => { f.menu.innerText = 'Other'; },
    f => { f.links[0] = { ...f.link }; },
    f => { f.opener['aria-controls'] = 'shell'; },
  ]) {
    const f = fixture();
    const snapshot = f.capture();
    change(f);
    assert.ok(f.capture());
    assert.equal(f.guard.unchangedWhileOpen(snapshot, f.surfaces), false);
  }
});
