// Synthetic remembered-device routes for the workspace harness (app lane A2).
// The harness server is "older": its health does not list browser_devices_v1.
export const CURRENT_DEVICE = '00000000-0000-4000-8000-0000000000d1';
export const OTHER_DEVICE = '00000000-0000-4000-8000-0000000000d2';

export function deviceState() {
  return {
    devices: [
      { id: CURRENT_DEVICE, label: 'Chrome on Linux', created_at: 1_700_000_000, last_seen_at: 1_700_000_000, expires_at: 4_000_000_000, current: true },
      { id: OTHER_DEVICE, label: 'Safari on iPhone', created_at: 1_699_000_000, last_seen_at: 1_699_500_000, expires_at: 4_000_000_000, current: false },
    ],
    deviceDeletes: [],
    devicesExpired: false,
    signedOut: false,
  };
}

export async function devicesApi(state, req, res, url, { json }) {
  const path = url.pathname;
  if (path === '/api/v2/browser/devices' && req.method === 'GET') {
    if (state.devicesExpired || state.signedOut) return json(res, 401, { code: 'unauthorized', message: 'Sign in again' }), true;
    return json(res, 200, { devices: state.devices }), true;
  }
  const one = /^\/api\/v2\/browser\/devices\/([0-9a-f-]{36})$/.exec(path);
  if (one && req.method === 'DELETE') {
    if (req.headers['x-orkestr-csrf'] !== 'synthetic-csrf') return json(res, 403, { code: 'csrf', message: 'CSRF required' }), true;
    const device = state.devices.find(d => d.id === one[1]);
    if (!device) return json(res, 404, { code: 'not_found', message: 'Device not found' }), true;
    state.deviceDeletes.push(device.id);
    state.devices = state.devices.filter(d => d.id !== device.id);
    if (device.current) {
      // Like the server: revoking this browser's own device clears its cookie.
      state.signedOut = true;
      res.setHeader('Set-Cookie', 'orkestr_v2_session=; Path=/api/v2; HttpOnly; SameSite=Strict; Max-Age=0');
    }
    res.writeHead(204); res.end();
    return true;
  }
  return false;
}
