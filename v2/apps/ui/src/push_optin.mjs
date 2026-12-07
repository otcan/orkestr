// Settings > This device: "Notify me when Orkestr needs me" (app lane A3d).
// push_optin_view.rs evaluates this file with every "export " removed.
// Notification permission is asked only inside turnOn, which runs after the
// owner's tap. The subscription goes to this server only; pushes carry no
// payload (the service worker shows a fixed text).

export function pushSupported(win) {
  return Boolean(win.isSecureContext && win.navigator && 'serviceWorker' in win.navigator
    && 'PushManager' in win && 'Notification' in win);
}

async function pushApi(win, method, path, csrf, body) {
  const headers = {Accept: 'application/json'};
  if (csrf) headers['x-orkestr-csrf'] = csrf;
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  return win.fetch(path, {method, credentials: 'same-origin', headers, body: body === undefined ? undefined : JSON.stringify(body)});
}

function base64UrlBytes(text) {
  const padded = text.replaceAll('-', '+').replaceAll('_', '/') + '='.repeat((4 - text.length % 4) % 4);
  return Uint8Array.from(atob(padded), (c) => c.charCodeAt(0));
}

function sameBytes(buffer, bytes) {
  if (!buffer) return false;
  const view = new Uint8Array(buffer);
  return view.length === bytes.length && view.every((value, index) => value === bytes[index]);
}

async function workerRegistration(win) {
  // The page registers /sw.js only when the worker is on; the kill switch
  // ships a tombstone that unregisters itself, so then there is none.
  return (await win.navigator.serviceWorker.getRegistration('/')) || null;
}

// One of: disabled (server has push off), unsupported, expired, not_remembered,
// denied, off, on, error.
export async function pushState(win) {
  try {
    // Without a readable health answer the server's offer is unknown: show nothing.
    const health = await (await pushApi(win, 'GET', '/api/v2/health')).json();
    if (!Array.isArray(health.features) || !health.features.includes('push_v1')) return 'disabled';
    if (!pushSupported(win)) return 'unsupported';
    const response = await pushApi(win, 'GET', '/api/v2/push/subscription');
    if (response.status === 401) return 'expired';
    if (response.status === 404) return 'disabled';
    if (!response.ok) return 'error';
    const server = await response.json();
    if (!server.remembered) return 'not_remembered';
    const registration = await workerRegistration(win);
    if (!registration) return 'unsupported';
    if (win.Notification.permission === 'denied') return 'denied';
    const browser = await registration.pushManager.getSubscription();
    if (server.subscribed && browser) return 'on';
    return 'off';
  } catch {
    return 'error';
  }
}

// Turn on after the owner's tap. A network failure while storing is
// ambiguous (the server may have stored it): the browser subscription is
// kept and the state is "pending"; trying again repeats the same idempotent
// store. A definite refusal removes only a subscription made by this call,
// so an earlier valid one stays.
export async function turnOn(win, csrf) {
  let created = null;
  const undo = async () => { if (created) await created.unsubscribe().catch(() => {}); };
  try {
    // Already granted (a retry): no second prompt.
    const permission = win.Notification.permission === 'granted' ? 'granted' : await win.Notification.requestPermission();
    if (permission !== 'granted') return permission === 'denied' ? 'denied' : 'off';
    const keyResponse = await pushApi(win, 'GET', '/api/v2/push/vapid-key');
    if (keyResponse.status === 401) return 'expired';
    if (!keyResponse.ok) return 'error';
    const key = base64UrlBytes((await keyResponse.json()).public_key);
    const registration = await workerRegistration(win);
    if (!registration) return 'unsupported';
    let subscription = await registration.pushManager.getSubscription();
    if (subscription && !sameBytes(subscription.options && subscription.options.applicationServerKey, key)) {
      // Made for another server key: it can never be used again.
      await subscription.unsubscribe();
      subscription = null;
    }
    if (!subscription) {
      subscription = await registration.pushManager.subscribe({userVisibleOnly: true, applicationServerKey: key});
      created = subscription;
    }
    let stored;
    try {
      stored = await pushApi(win, 'PUT', '/api/v2/push/subscription', csrf, subscription.toJSON());
    } catch {
      return 'pending';
    }
    if (stored.status === 204) return 'on';
    await undo();
    if (stored.status === 401) return 'expired';
    if (stored.status === 403) return 'not_remembered';
    return 'error';
  } catch {
    await undo();
    return 'error';
  }
}

// Turn off: the server stops sending first in importance, so its delete is
// attempted even when the browser cleanup fails. "off_cleanup" means the
// server sends nothing any more but this browser still holds a subscription.
export async function turnOff(win, csrf) {
  let localFailed = false;
  try {
    const registration = await workerRegistration(win);
    const subscription = registration && await registration.pushManager.getSubscription();
    if (subscription) await subscription.unsubscribe();
  } catch {
    localFailed = true;
  }
  try {
    const removed = await pushApi(win, 'DELETE', '/api/v2/push/subscription', csrf);
    if (removed.status === 401) return 'expired';
    if (removed.status !== 204) return 'error';
  } catch {
    return 'error';
  }
  return localFailed ? 'off_cleanup' : 'off';
}
