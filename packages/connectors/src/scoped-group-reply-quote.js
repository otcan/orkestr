const REPLY_TEXT_MAX = 500;
const REPLY_SNIPPET_MAX = 80;
const collapse = value => String(value || '').replace(/\s+/g, ' ').trim();
const clip = (value, max) => { const text = collapse(value); return text.length > max ? `${text.slice(0, max - 1).trimEnd()}\u2026` : text; };

// The structured reply-to for an input that quoted another message, or null.
// An unresolvable quote is marked `unavailable` instead of guessed. `own` is the
// text Orkestr itself sent (from the relay's journal) when the quote is one of
// its replies. The visible line is what the model reads.
export function buildReplyTo(input, {own = null, ownChatId = '', timeZone = 'Europe/Berlin'} = {}) {
  if (!input.quote_row) return null;
  const quotedId = input.quote_id || null;
  const body = own?.text || input.quote_body || '';
  if (!Number(input.quote_resolved) && !own) {
    return {replyTo: {messageId: quotedId, author: input.quote_author || null, sentAt: input.quote_sent_at || null, text: '', isOwnReply: false, unavailable: true},
      line: '[Replying to an unavailable message]'};
  }
  const sentAt = input.quote_sent_at || own?.sentAt || null;
  const authorDigits = String(input.quote_author || '').split('@')[0];
  const ownerAuthored = !own && Boolean(authorDigits) && authorDigits === String(ownChatId).split('@')[0];
  const replyTo = {messageId: quotedId, author: own ? 'orkestr' : (input.quote_author || null), sentAt, text: clip(body, REPLY_TEXT_MAX), isOwnReply: Boolean(own)};
  let time = '';
  if (sentAt) {
    try { time = new Intl.DateTimeFormat('en-GB', {hour: '2-digit', minute: '2-digit', hour12: false, timeZone}).format(new Date(sentAt)); } catch { time = ''; }
  }
  const who = own ? 'Orkestr message' : (ownerAuthored ? 'your message' : 'earlier message');
  const line = `[Replying to ${who}${time ? ` from ${time}` : ''}: "${clip(body, REPLY_SNIPPET_MAX)}"]`;
  return {replyTo, line};
}

// The text Orkestr sent that a reply-quote points at, or null when the quoted
// message is not one of our recorded replies. The quote id is the serialized
// provider id when WhatsApp resolved it, else the bare stanza id.
export function ownReplyFor(db, quotedId) {
  const id = String(quotedId || '');
  if (!id) return null;
  const suffix = id.includes('_') ? null : `_${id}`;
  const exact = db.prepare('SELECT text,sent_at FROM reply_sent_text WHERE provider_id=?').get(id)
    || (suffix && db.prepare('SELECT text,sent_at FROM reply_sent_text WHERE substr(provider_id,-?)=?').get(suffix.length, suffix));
  if (exact) return {text: exact.text, sentAt: exact.sent_at};
  // Replies sent before the text journal existed: the receipt still proves it is ours.
  const receipts = db.prepare('SELECT provider_ids FROM reply_receipts').all();
  return receipts.some(row => JSON.parse(row.provider_ids || '[]').some(p => p === id || (suffix && String(p).endsWith(suffix)))) ? {text: ''} : null;
}
