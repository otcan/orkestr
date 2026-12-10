// Shared identities and HTTP helpers for the synthetic workspace API.
export const A = '00000000-0000-4000-8000-00000000000a';
export const B = '00000000-0000-4000-8000-00000000000b';
export const C = '00000000-0000-4000-8000-00000000000c';
export const LIMITS = { duration_ms: 900000, attempts: 32, bytes: 67108864, cleanup_ms: 30000, cleanup_attempts: 4, cleanup_bytes: 1048576 };
export const names = { [A]: 'Assistant', [B]: 'Research notes', [C]: 'Queued errands' };
export const uuid = n => `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`;
export const json = (res, status, body) => { res.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store' }); res.end(JSON.stringify(body)); };
export const missing = res => json(res, 404, { code: 'not_found', message: 'Endpoint not found', request_id: 'synthetic', retryable: false });
export const body = req => new Promise(resolve => { let text = ''; req.on('data', c => { text += c; }); req.on('end', () => resolve(text)); });
export const V1_GROUP = 'synthetic-group';
