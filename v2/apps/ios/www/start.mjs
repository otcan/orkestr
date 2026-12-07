// First launch of the Orkestr iPhone app: the owner enters the address of
// their own Orkestr server. Only https is accepted (the same rule as the
// server's ORKESTR_PUBLIC_URL for https), and the address must answer as an
// Orkestr V2 server before it is saved. Nothing is bundled or preset.

const LABEL = '[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?';
const HTTPS = new RegExp(`^https://(${LABEL}(?:\\.${LABEL})*)(?::([1-9][0-9]{0,4}))?$`);

/** The canonical https origin for what the owner typed, or null. */
export function canonicalOrigin(value) {
  if (typeof value !== 'string') return null;
  let text = value.trim();
  if (!/^[\x21-\x7e]{1,255}$/.test(text)) return null;
  if (text.endsWith('/')) text = text.slice(0, -1);
  text = text.toLowerCase();
  const match = HTTPS.exec(text);
  if (!match || match[1] === '0.0.0.0' || (match[2] && Number(match[2]) > 65535)) return null;
  return match[2] === '443' ? text.slice(0, -':443'.length) : text;
}

/**
 * Check and save the address. `check` asks the native OrkestrServer plugin
 * whether the address answers as an Orkestr V2 server (native, so no CORS
 * and no cookies; redirects are refused) and returns ok, not_orkestr or
 * unreachable. `save` is OrkestrServer.set, which restarts the app on that
 * server. Returns invalid, unreachable, not_orkestr, saved or error.
 */
export async function connect({check, save}, typed) {
  const origin = canonicalOrigin(typed);
  if (!origin) return 'invalid';
  let reachable;
  try {
    reachable = await check(origin);
  } catch {
    return 'unreachable';
  }
  if (reachable !== 'ok') return reachable === 'not_orkestr' ? 'not_orkestr' : 'unreachable';
  try {
    await save(origin);
    return 'saved';
  } catch {
    return 'error';
  }
}

export const MESSAGES = {
  invalid: 'Enter the https address of your Orkestr server, for example https://orkestr.example.com',
  unreachable: 'That address did not answer. Check it, and that this iPhone can reach your server.',
  not_orkestr: 'That address answered, but not as an Orkestr server.',
  saved: 'Connecting to your Orkestr…',
  error: 'The address could not be saved. Try again.',
};
