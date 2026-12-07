// Settings > This device > Notifications, driven through the real UI against
// the workspace harness (app lane A3d). The page's Notification and
// PushManager are synthetic: no permission prompt and no push service.
import assert from 'node:assert/strict';
import { PUSH_PUBLIC_KEY } from './headless-push-mock.mjs';

// Leave Settings the way a person does; the next opening mounts it afresh.
async function backToChat(page) {
  await page.evaluate(() => {
    const button = [...document.querySelectorAll('button')].find(b => b.textContent.trim() === 'Back to chat' && !b.disabled);
    if (!button) throw new Error('Missing button Back to chat');
    button.click();
  });
  await page.waitForSelector('#composer', { timeout: 15000 });
}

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
    const push = window.__syntheticPush = { asked: 0, keys: [], unsubscribed: 0, current: null, failUnsubscribe: 0, loseNextStoreAnswer: 0 };
    // The server stores the subscription, but its answer never reaches the
    // page (a network failure after the store).
    const fetch = window.fetch.bind(window);
    window.fetch = async (input, init) => {
      const response = await fetch(input, init);
      if (init?.method === 'PUT' && String(input).endsWith('/api/v2/push/subscription') && push.loseNextStoreAnswer > 0) {
        push.loseNextStoreAnswer -= 1;
        throw new TypeError('synthetic network failure after the store');
      }
      return response;
    };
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
          unsubscribe: async () => {
            if (push.failUnsubscribe > 0) { push.failUnsubscribe -= 1; throw new Error('synthetic unsubscribe failure'); }
            push.unsubscribed += 1; push.current = null; return true;
          },
        };
        return push.current;
      },
    };
    navigator.serviceWorker.getRegistration = async () => ({ pushManager });
  });
  await page.$eval('.global-settings', button => button.click());
  await page.waitForSelector('.push-optin[data-push-state="off"]', { timeout: 15000 });
  assert.equal(await page.evaluate(() => window.__syntheticPush.asked), 0, 'permission asked before the tap');
  // The first store is kept by the server but its answer is lost: the page
  // must not claim on or off, and Try again repeats the same store.
  await page.evaluate(() => { window.__syntheticPush.loseNextStoreAnswer = 1; });
  await clickButton(page, 'Notify me when Orkestr needs me');
  await page.waitForSelector('.push-optin[data-push-state="pending"]', { timeout: 8000 });
  assert.equal(await page.evaluate(() => window.__syntheticPush.unsubscribed), 0, 'an ambiguous store dropped the subscription');
  await clickButton(page, 'Try again');
  await page.waitForSelector('.push-optin[data-push-state="on"]', { timeout: 8000 });
  const synthetic = await page.evaluate(() => window.__syntheticPush);
  assert.equal(synthetic.asked, 1, 'the retry asked for permission again');
  assert.deepEqual(synthetic.keys, [[...Buffer.from(PUSH_PUBLIC_KEY, 'base64url')]]);
  assert.equal(state.pushPuts.length, 2);
  assert.deepEqual(state.pushPuts[1], state.pushPuts[0], 'the retry stores the same subscription');
  assert.equal(state.pushPuts[0].endpoint, 'https://fcm.googleapis.com/fcm/send/headless-synthetic');
  assert.ok(!(await page.content()).includes('headless-synthetic'), 'the endpoint is shown on the page');
  await screenshot(label, 'push-optin-on');
  // The browser cleanup fails once: the server delete still happens and the
  // page says what is left; Try again finishes it.
  await page.evaluate(() => { window.__syntheticPush.failUnsubscribe = 1; });
  await clickButton(page, 'Turn off notifications');
  await page.waitForSelector('.push-optin[data-push-state="off_cleanup"]', { timeout: 8000 });
  assert.equal(state.pushDeletes, 1, 'the server delete was skipped');
  assert.equal(state.pushSubscribed, false);
  await clickButton(page, 'Try again');
  await page.waitForSelector('.push-optin[data-push-state="off"]', { timeout: 8000 });
  assert.equal(await page.evaluate(() => window.__syntheticPush.unsubscribed), 1);
  assert.equal(state.pushDeletes, 2);
  state.pushOffered = false;
  await backToChat(page);
}

/// Without push_v1 in health the opt-in is not shown at all.
export async function pushNotOffered({ page }) {
  await page.$eval('.global-settings', button => button.click());
  await page.waitForSelector('.orkestr-settings', { timeout: 15000 });
  await new Promise(resolve => setTimeout(resolve, 800));
  assert.equal(await page.$('.push-optin'), null, 'opt-in shown by a server without push');
  await backToChat(page);
}
