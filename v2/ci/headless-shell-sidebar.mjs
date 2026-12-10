import assert from 'node:assert/strict';

export async function sidebarDesktop({ page, label, screenshot, noHorizontalScroll }) {
  // Bounded, keyboard-resizable list, remembered per viewer.
  const handle = await page.$eval('.sidebar-resize', n => ({ role: n.getAttribute('role'), now: Number(n.getAttribute('aria-valuenow')),
    min: Number(n.getAttribute('aria-valuemin')), max: Number(n.getAttribute('aria-valuemax')), label: n.getAttribute('aria-label') }));
  assert.equal(handle.role, 'separator');
  assert.equal(handle.label, 'Resize conversation list');
  const start = await page.$eval('.conversation-sidebar', n => Math.round(n.getBoundingClientRect().width));
  assert.ok(Math.abs(handle.now - start) <= 1, `valuenow ${handle.now} matches ${start}`);
  await page.focus('.sidebar-resize');
  await page.keyboard.press('ArrowRight'); await page.keyboard.press('ArrowRight');
  await page.waitForFunction(w => Math.round(document.querySelector('.conversation-sidebar').getBoundingClientRect().width) === w, { timeout: 5000 }, start + 32);
  await page.keyboard.press('End');
  const widest = Math.min(480, Math.floor((await page.evaluate(() => innerWidth)) * 0.45));
  await page.waitForFunction(w => Math.round(document.querySelector('.conversation-sidebar').getBoundingClientRect().width) === w, { timeout: 5000 }, widest);
  // Dragging past the bound stops at it.
  const box = await (await page.$('.sidebar-resize')).boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + 200);
  await page.mouse.down();
  await page.mouse.move(5, box.y + 200, { steps: 4 });
  await page.mouse.up();
  await page.waitForFunction(() => Math.round(document.querySelector('.conversation-sidebar').getBoundingClientRect().width) === 240, { timeout: 5000 });
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('.conversation-row', { timeout: 15000 });
  await page.waitForFunction(() => Math.round(document.querySelector('.conversation-sidebar').getBoundingClientRect().width) === 240, { timeout: 10000 });
  await page.focus('.sidebar-resize');
  for (let i = 0; i < 5; i++) await page.keyboard.press('ArrowRight');
  // Collapse and restore; the choice survives a reload.
  await page.click('.sidebar-collapse');
  await page.waitForFunction(() => getComputedStyle(document.querySelector('.conversation-sidebar')).display === 'none');
  assert.equal(await page.$eval('.sidebar-collapse', n => [n.getAttribute('aria-expanded'), n.getAttribute('aria-label')].join()), 'false,Show conversation list');
  assert.equal(await page.$('.sidebar-resize'), null, 'no resize handle while collapsed');
  await screenshot(label, 'sidebar-collapsed');
  await noHorizontalScroll();
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer');
  await page.waitForFunction(() => document.querySelector('.workspace')?.dataset.sidebarCollapsed === 'true', { timeout: 10000 });
  await page.click('.sidebar-collapse');
  await page.waitForFunction(() => getComputedStyle(document.querySelector('.conversation-sidebar')).display !== 'none');
  await page.waitForSelector('.sidebar-resize');
}

export async function sidebarRows({ page, label, phone, screenshot }) {
  if (phone) {
    assert.equal(await page.$eval('.sidebar-resize', n => getComputedStyle(n).display), 'none', 'no resize handle on a drawer');
    await page.click('.threads-toggle');
    await page.waitForFunction(() => document.querySelector('.workspace')?.dataset.sidebarOpen === 'true');
  }
  await page.waitForFunction(() => document.querySelectorAll('.conversation-row').length >= 4, { timeout: 20000 });
  await page.waitForFunction(() => [...document.querySelectorAll('.conversation-row')].some(r => r.querySelector('.work-state')?.textContent === 'Queued #2'), { timeout: 20000 });
  const rows = await page.$$eval('.conversation-row', rows => rows.map(r => ({
    name: r.querySelector('.conversation-name').textContent, states: r.querySelectorAll('.work-state').length,
    previews: r.querySelectorAll('.choice-preview').length, badges: r.querySelectorAll('.source-badge, .choice-badges').length,
    channel: r.querySelector('.channel-icon')?.getAttribute('aria-label') ?? null,
    selected: r.querySelector('.conversation-choice').getAttribute('aria-current') === 'page',
    background: getComputedStyle(r.querySelector('.conversation-choice')).backgroundColor,
    height: r.querySelector('.conversation-choice').getBoundingClientRect().height })));
  for (const row of rows) {
    assert.ok(row.states <= 1 && row.previews <= 1 && row.badges === 0, `${row.name}: one state, one preview, no badge pills`);
    assert.ok(row.height >= 44, `${row.name}: row is a full touch target (${row.height}px)`);
  }
  assert.equal(rows.find(r => r.name === 'Synthetic group').channel, 'On V1 · coordinator attached');
  const selected = rows.filter(r => r.selected);
  assert.deepEqual(selected.map(r => r.name), ['Assistant']);
  assert.ok(rows.filter(r => !r.selected).every(r => r.background !== selected[0].background), 'the selected row stands out');
  await screenshot(label, 'sidebar');
  if (phone) {
    // Close by tapping the scrim beside the drawer (its centre can lie under the drawer).
    const { w, h } = await page.evaluate(() => ({ w: innerWidth, h: innerHeight }));
    await page.mouse.click(w - 8, Math.round(h / 2));
    await page.waitForFunction(() => document.querySelector('.workspace')?.dataset.sidebarOpen === 'false');
  }
}
