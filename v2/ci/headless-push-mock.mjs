// Synthetic push routes for the workspace harness (app lane A3d). Health
// lists push_v1 only while a stage sets pushOffered; no push service exists.
export const PUSH_PUBLIC_KEY = Buffer.from([4, ...Array(64).fill(11)]).toString('base64url');

export function pushMockState() {
  return { pushOffered: false, pushSubscribed: false, pushPuts: [], pushDeletes: 0 };
}

export async function pushApi(state, req, res, url, { json, body }) {
  const path = url.pathname;
  if (!path.startsWith('/api/v2/push/')) return false;
  if (!state.pushOffered) return json(res, 404, { code: 'push_disabled', message: 'Notifications are turned off on this server' }), true;
  if (path === '/api/v2/push/vapid-key' && req.method === 'GET') return json(res, 200, { public_key: PUSH_PUBLIC_KEY }), true;
  if (path !== '/api/v2/push/subscription') return false;
  if (req.method === 'GET') return json(res, 200, { remembered: true, subscribed: state.pushSubscribed }), true;
  if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf_rejected', message: 'Browser request rejected' }), true;
  if (req.method === 'PUT') {
    state.pushPuts.push(JSON.parse(await body(req)));
    state.pushSubscribed = true;
    res.writeHead(204); res.end();
    return true;
  }
  if (req.method === 'DELETE') {
    state.pushDeletes += 1;
    state.pushSubscribed = false;
    res.writeHead(204); res.end();
    return true;
  }
  return false;
}
