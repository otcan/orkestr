// Settings > This device > Remembered devices, driven through the real UI
// against the workspace harness (app lane A2). Runs last on its page: it
// signs this browser out.
import assert from 'node:assert/strict';
import { CURRENT_DEVICE, OTHER_DEVICE } from './headless-devices-mock.mjs';

async function openSettings(page) {
  await page.$eval('.global-settings', button => button.click());
  await page.waitForSelector('.orkestr-settings', { timeout: 15000 });
}

function clickButton(page, selector, text) {
  return page.evaluate((selector, text) => {
    const button = [...document.querySelectorAll(selector)].find(b => b.textContent.trim() === text);
    if (!button) throw new Error(`Missing button ${text}`);
    button.click();
  }, selector, text);
}

/// Sign out another device, then this browser, with the real buttons.
export async function signOutDevices({ page, state, origin, screenshot, label }) {
  await page.setCookie({ name: 'orkestr_v2_session', value: 'synthetic-remembered', url: origin, path: '/api/v2', httpOnly: true, sameSite: 'Strict' });
  await openSettings(page);
  await page.waitForSelector('.remembered-device.current', { timeout: 15000 });
  const rows = await page.$$eval('.remembered-device', items => items.map(item => item.textContent));
  assert.equal(rows.length, 2);
  assert.ok(rows.some(row => row.includes('Chrome on Linux') && row.includes('(this browser)')));
  assert.ok(rows.some(row => row.includes('Safari on iPhone') && !row.includes('(this browser)')));
  assert.ok(!(await page.content()).includes('synthetic-remembered'), 'Device list shows the session token');
  assert.ok(await page.$eval('.orkestr-settings', node => node.textContent.includes('Remembered devices lists every browser')), 'scope of This device is explained');
  let navigations = 0;
  page.on('framenavigated', frame => { if (frame === page.mainFrame()) navigations += 1; });
  // Another device: signed out, this browser stays signed in.
  await clickButton(page, '.remembered-device:not(.current) button', 'Sign out');
  await page.waitForFunction(() => document.querySelectorAll('.remembered-device').length === 1
    && document.querySelector('.remembered-devices [role="status"]:last-child')?.textContent.includes('That device is signed out.'), { timeout: 8000 });
  assert.deepEqual(state.deviceDeletes, [OTHER_DEVICE]);
  await screenshot(label, 'remembered-devices');
  // This browser: back to the sign-in screen at once, without a reload, and
  // the cookie is gone.
  await clickButton(page, '.remembered-device.current button', 'Sign out this browser');
  await page.waitForSelector('#username', { timeout: 8000 });
  assert.deepEqual(state.deviceDeletes, [OTHER_DEVICE, CURRENT_DEVICE]);
  assert.equal(navigations, 0, 'Signing out this browser reloaded the page');
  const cookies = await page.cookies(`${origin}/api/v2/browser/session`);
  assert.equal(cookies.some(cookie => cookie.name === 'orkestr_v2_session'), false, 'Session cookie not removed');
  // This harness server does not advertise browser_devices_v1, like an older
  // server: the sign-in screen must not offer "Stay signed in".
  await page.waitForFunction(() => document.querySelector('#username') && !document.querySelector('#remember'), { timeout: 4000 });
  await new Promise(resolve => setTimeout(resolve, 500));
  assert.equal(await page.$('#remember'), null, 'Stay signed in offered by a server without the feature');
}

/// A sign-in that already ended (401 on the list) returns to the sign-in screen.
export async function expiredDeviceSession({ page, state }) {
  state.devicesExpired = true;
  // Settings unmounts as soon as the 401 ends the sign-in, so wait for the
  // sign-in screen itself rather than for Settings.
  await page.$eval('.global-settings', button => button.click());
  await page.waitForSelector('#username', { timeout: 8000 });
  assert.ok(state.requests.includes('GET /api/v2/browser/devices'), 'The device list was not requested');
  assert.equal(state.deviceDeletes.length, 0, 'An ended sign-in revoked nothing');
}
