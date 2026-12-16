import assert from 'node:assert/strict';
import { A } from './headless-workspace-fixtures.mjs';

export async function chatModelSettings({ page, state, origin }) {
  const path = `/api/v2/conversations/${A}/settings`;
  const prior = state.settings;
  const taskCenter = state.taskCenter;
  const followUps = { thread: A, limits: { per_hour: 6, per_day: 24, max_hops: 3 }, writes: [] };
  state.taskCenter = { threads: [{ conversation: { id: A, title: 'Assistant' }, enrolled: false, goals: [] }],
    rows: [], iterationSettings: followUps };
  const writes = state.settingsPuts.length;
  await page.goto(`${origin}/#conversation/${A}`);
  await page.waitForSelector('#composer');
  await page.waitForSelector('.heading-models', { visible: true });
  await page.click('.heading-models');
  await page.waitForSelector('#settings-model', { visible: true });
  assert.equal(new URL(page.url()).hash, `#conversation/${A}/settings`);
  assert.equal(await page.$eval('#settings-model', model => model.tagName), 'SELECT',
    'the model chip must open a selectable catalog');
  await page.waitForSelector('#settings-model option[value="synthetic-next-model"]');
  assert.ok(state.requests.includes('GET /api/v2/conversations/:id/settings/models'));
  assert.equal(await page.$eval('#settings-model', model => model.value), 'synthetic-model');
  assert.equal(await page.$eval('#settings-model', model => model.disabled), false);
  assert.deepEqual(await page.$$eval('#settings-effort option', options => options.map(o => o.value)),
    ['', 'medium', 'high']);
  await page.select('#settings-model', 'synthetic-next-model');
  await page.waitForSelector('#settings-effort option[value="xhigh"]');
  assert.deepEqual(await page.$$eval('#settings-effort option', options => options.map(o => o.value)),
    ['', 'high', 'xhigh']);
  await page.select('#settings-effort', 'xhigh');
  assert.equal(state.settingsPuts.length, writes, 'selecting a model does not save until confirmed');
  const saved = page.waitForResponse(response => new URL(response.url()).pathname === path && response.request().method() === 'PUT');
  await page.click('form[aria-label="Thread settings"] button[type="submit"]');
  assert.equal((await saved).status(), 200);
  assert.equal(state.settingsPuts.at(-1).model, 'synthetic-next-model');
  assert.equal(state.settingsPuts.at(-1).reasoning_effort, 'xhigh');
  await page.waitForFunction(() => document.querySelector('.heading-models')?.textContent === 'synthetic-next-model · xhigh');

  const settings = '.chat-settings';
  const advanced = `${settings} > details`;
  assert.deepEqual(await page.$$eval(`${settings} > *`, children => children.map(el =>
    el.getAttribute('aria-label') ?? el.querySelector('summary')?.textContent ?? el.textContent)), [
    'Chat settings', 'Thread settings', 'Stop', 'Background work settings', 'Advanced',
  ]);
  assert.equal(await page.$eval(advanced, el => el.open), false);
  assert.equal(await page.$(`${settings} #settings-provider, ${settings} #desktop-thread`), null);
  assert.equal(await page.$eval('#settings-goal-footer', field => field.checked), false);
  await page.click('#settings-goal-footer');
  await page.click('#chat-settings-form button[type="submit"]');
  await page.waitForFunction(() => document.querySelector('.settings-status')?.textContent.includes('revision 4'));
  assert.equal(state.settingsPuts.at(-1).goal_footer, true);
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#settings-goal-footer');
  assert.equal(await page.$eval('#settings-goal-footer', field => field.checked), true);
  await page.click('#settings-goal-footer');
  await page.click('#chat-settings-form button[type="submit"]');
  await page.waitForFunction(() => document.querySelector('.settings-status')?.textContent.includes('revision 5'));
  assert.equal(state.settingsPuts.at(-1).goal_footer, false);

  await page.waitForSelector('[data-follow-ups]', { visible: true });
  await page.click('[data-follow-ups]');
  await page.waitForFunction(() => document.querySelector('.background-work-settings')?.textContent.includes('Automatic follow-ups off'));
  assert.deepEqual(followUps.writes, [{ limits: { per_hour: 0, per_day: 0, max_hops: 0 } }]);
  assert.equal(await page.$('[data-goal-updates]'), null);

  await page.click(`${advanced} > summary`);
  await page.waitForSelector(`${advanced}[open] #settings-provider`, { visible: true });
  await page.waitForSelector(`${advanced}[open] #desktop-thread`, { visible: true });
  await page.click(`${advanced} > summary`);
  await page.waitForSelector(`${advanced}:not([open])`);
  assert.equal(await page.$eval('#settings-provider', field => field.getClientRects().length), 0);

  state.catalogUnavailable = true;
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForFunction(() => document.querySelector('.settings-form')?.textContent.includes('Codex catalog unavailable'));
  assert.equal(await page.$eval('#settings-model', field => field.value), 'synthetic-next-model');
  await page.click(`${advanced} > summary`);
  await page.waitForSelector('#settings-custom-model', { visible: true });
  state.catalogUnavailable = false;
  state.taskCenter = taskCenter;
  state.settings = prior;
}
