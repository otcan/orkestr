// Settings > This device > Notifications, driven through the real UI against
// the workspace harness (app lane A3d). The page's Notification and
// PushManager are synthetic: no permission prompt and no push service.
import assert from 'node:assert/strict';
import { PUSH_PUBLIC_KEY } from './headless-push-mock.mjs';

function clickButton(page, text) {
  return page.evaluate((text) => {
    const button = [...document.querySelectorAll('.push-optin button')].find(b => b.textContent.trim() === text);
    if (!button) throw new Error(`Missing button ${text}`);
    button.click();
  }, text);
}

export async function pushOptIn({ page, state, screenshot, label }) {
  state.pushOffered = true;
  await page.evaluate(() => {
    const push = window.__syntheticPush = { asked: 0, keys: [], unsubscribed: 0, current: null };
    Object.defineProperty(window, 'Notification', { configurable: true, value: {
      permission: 'default',
      requestPermission: async () => { push.asked += 1; window.Notification.permission = 'granted'; return 'granted'; },
    } });
    if (!('PushManager' in window)) window.PushManager = function PushManager() {};
    const pushManager = {
      getSubscription: async () => push.current,
      subscribe: async (options) => {
        const key = new Uint8Array(options.applicationServerKey);
        push.keys.push([...key]);
        push.current = {
          options: { applicationServerKey: key.buffer },
          toJSON: () => ({ endpoint: 'https://fcm.googleapis.com/fcm/send/headless-synthetic', expirationTime: null,
            keys: { p256dh: 'headless-p256dh', auth: 'headless-auth' } }),
          unsubscribe: async () => { push.unsubscribed += 1; push.current = null; return true; },
        };
        return push.current;
      },
    };
    navigator.serviceWorker.getRegistration = async () => ({ pushManager });
  });
  await page.$eval('.global-settings', button => button.click());
  await page.waitForSelector('.push-optin[data-push-state="off"]', { timeout: 15000 });
  assert.equal(await page.evaluate(() => window.__syntheticPush.asked), 0, 'permission asked before the tap');
  await clickButton(page, 'Notify me when Orkestr needs me');
  await page.waitForSelector('.push-optin[data-push-state="on"]', { timeout: 8000 });
  const synthetic = await page.evaluate(() => window.__syntheticPush);
  assert.equal(synthetic.asked, 1);
  assert.deepEqual(synthetic.keys, [[...Buffer.from(PUSH_PUBLIC_KEY, 'base64url')]]);
  assert.equal(state.pushPuts.length, 1);
  assert.equal(state.pushPuts[0].endpoint, 'https://fcm.googleapis.com/fcm/send/headless-synthetic');
  assert.ok(!(await page.content()).includes('headless-synthetic'), 'the endpoint is shown on the page');
  await screenshot(label, 'push-optin-on');
  await clickButton(page, 'Turn off notifications');
  await page.waitForSelector('.push-optin[data-push-state="off"]', { timeout: 8000 });
  assert.equal(await page.evaluate(() => window.__syntheticPush.unsubscribed), 1);
  assert.equal(state.pushDeletes, 1);
  state.pushOffered = false;
  // A fresh page for the next stage (Settings closed, page stubs gone).
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer');
}

/// Without push_v1 in health the opt-in is not shown at all.
export async function pushNotOffered({ page }) {
  await page.$eval('.global-settings', button => button.click());
  await page.waitForSelector('.orkestr-settings', { timeout: 15000 });
  await new Promise(resolve => setTimeout(resolve, 800));
  assert.equal(await page.$('.push-optin'), null, 'opt-in shown by a server without push');
  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.waitForSelector('#composer');
}
