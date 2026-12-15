// Reply payloads for the scoped group relay and its timer notifications.
// Only Node built-ins are imported so the standalone bridge's graph stays closed.
import crypto from 'node:crypto';

// The most reply text sent as WhatsApp text; a longer reply also goes as a
// Markdown document. The default covers a whole V2 reply (32 KiB, at most
// 32,768 characters) plus the prefix and the cut note.
export const SCOPED_REPLY_DEFAULT_CHARS = 40000;
export const SCOPED_REPLY_MIN_CHARS = 1000;
export const SCOPED_REPLY_MAX_CHARS = 60000;
// One WhatsApp message of a longer reply, label included (footer excluded).
export const SCOPED_REPLY_PART_CHARS = 4000;
// Numbered parts of one reply at most; more goes as a document instead.
export const SCOPED_REPLY_MAX_PARTS = 16;
export const SCOPED_FOOTER_MAX_CHARS = 4000;
export const SCOPED_ATTACHED_MARKER = '… (full reply attached)';
// Largest single WhatsApp text the scoped send path accepts (String#length):
// the reply budget plus the attachment marker and the footer (payloads frozen
// before numbered parts kept a whole budget in one message).
export const SCOPED_SEND_MAX_TEXT_LENGTH = 65000;
// Shape of a serialized WhatsApp message id a text may quote (reply-to).
// Only the shape: the transport checks it names an input of the same group.
export const validQuotedMessageId = value => typeof value === 'string' && /^[\w@.:-]{1,256}$/.test(value);
export const SCOPED_DOCUMENT_MIMETYPE = 'text/markdown';
export const SCOPED_DOCUMENT_MAX_CHARS = 2_000_000;
export const SCOPED_DOCUMENT_NAME = /^reply-[0-9a-f]{10}\.md$/;
const TRUNCATED_NOTE = '\n\n[Reply truncated: exceeds the attachment limit]';
// A split looks for a natural boundary only in the last quarter of the window.
const BOUNDARY_WINDOW = 0.25;

const segmenter = typeof Intl?.Segmenter === 'function' ? new Intl.Segmenter(undefined, {granularity: 'grapheme'}) : null;

// Relay config `maxReplyChars`, then env ORKESTR_WHATSAPP_MAX_REPLY_CHARS,
// then the default; clamped to the supported range.
export function scopedGroupReplyLimit(config = {}, env = process.env) {
  for (const raw of [config?.maxReplyChars, env?.ORKESTR_WHATSAPP_MAX_REPLY_CHARS]) {
    if (raw === undefined || raw === null || String(raw).trim() === '') continue;
    const value = Number(raw);
    if (!Number.isFinite(value)) continue;
    return Math.min(SCOPED_REPLY_MAX_CHARS, Math.max(SCOPED_REPLY_MIN_CHARS, Math.floor(value)));
  }
  return SCOPED_REPLY_DEFAULT_CHARS;
}

// A payload entry is either a text string (every payload frozen by an older
// build is one) or {document: {filename, mimetype, text}}.
export const isReplyDocument = entry => Boolean(entry && typeof entry === 'object' && entry.document);

export function validReplyDocument(document) {
  return Boolean(document && typeof document === 'object' && SCOPED_DOCUMENT_NAME.test(document.filename || '')
    && document.mimetype === SCOPED_DOCUMENT_MIMETYPE && typeof document.text === 'string' && document.text.trim()
    && document.text.length <= SCOPED_DOCUMENT_MAX_CHARS);
}

// The canonical string form of an entry: the text itself, or a fixed-order
// JSON envelope for a document. It is what timer proofs store and what the
// send journal hashes, so a document is authorized and deduplicated exactly
// like a text.
// Named sources reuse the timer transport for ordinary conversation replies.
// Their transport metadata belongs in the audit rather than a reply heading.
export const POST_TIMER_SOURCE_ID = 'post';
export const FAST_TIMER_SOURCE_ID = 'fast';
// V2 adapter status lines ("Still working…") and the progress notes of a web
// or task-update turn: updates, not answers.
export const UPDATE_TIMER_SOURCE_IDS = new Set(['status', 'work-status', 'web-progress', 'task-update-progress']);
const oneLine = value => String(value || '').replace(/[\r\n]/g, ' ').trim().slice(0, 120);

// Delivery type of a V2 pseudo-timer reply, which the footer turns into its
// message type: an operator/system post is a notice ("router_update", compact
// footer), a status line or progress note an update ("progress"), and every
// other reply (timer answer, coordinator post, question, web answer) a final
// ("timer_reply"). Updates and finals keep their agent line.
export function scopedReplyDeliveryType({label, timerId, postAuthor} = {}) {
  const source = String(timerId || '').trim();
  if (UPDATE_TIMER_SOURCE_IDS.has(source)) return 'progress';
  const author = String(postAuthor || '').trim().toLowerCase() ||
    ({operator: 'operator', system: 'operator'})[oneLine(label).toLowerCase()];
  return source === POST_TIMER_SOURCE_ID && author === 'operator' ? 'router_update' : 'timer_reply';
}

export function scopedReplyHeader({label, timerId} = {}) {
  const source = String(timerId || '').trim();
  // The V1 reminder caller supplies only a label. Remote genuine timer IDs
  // are UUIDs; named sources are conversation transport, not reminders.
  const scheduled = !source || /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(source);
  return scheduled ? `⏰ ${oneLine(label) || 'Scheduled task'}` : '';
}

export function encodeReplyEntry(entry) {
  if (!isReplyDocument(entry)) return entry;
  const {filename, mimetype, text} = entry.document;
  return JSON.stringify({document: {filename, mimetype, text}});
}

export function decodeReplyEntry(stored) {
  if (typeof stored !== 'string' || !stored.startsWith('{"document":')) return stored;
  try {
    const parsed = JSON.parse(stored);
    if (validReplyDocument(parsed?.document) && encodeReplyEntry(parsed) === stored) return parsed;
  } catch { /* an unparseable value stays text */ }
  return stored;
}

// Send fields for a stored (string) entry: {text} or {document}.
export function replyEntrySendFields(stored) {
  const entry = decodeReplyEntry(stored);
  return isReplyDocument(entry) ? {document: entry.document} : {text: entry};
}

// Largest end <= `end` that does not split a surrogate pair or a grapheme
// cluster (emoji ZWJ sequences, flags, skin tones, combining marks). Segments
// from the start of the line holding `end` (a position after a line feed is
// always a grapheme boundary): a window starting at an arbitrary point inside
// a run of flags (regional indicator pairs) or a long combining sequence would
// pair them wrongly. Only a first grapheme longer than `end` is hard cut
// (surrogate-safe).
function safeEnd(text, end) {
  if (end >= text.length) return text.length;
  let safe = end;
  if (segmenter) {
    const start = end > 0 ? text.lastIndexOf('\n', end - 1) + 1 : 0;
    let boundary = start;
    for (const {index} of segmenter.segment(text.slice(start, Math.min(text.length, end + 128)))) {
      if (start + index > end) break;
      boundary = start + index;
    }
    if (boundary > 0) safe = boundary;
  }
  const code = text.charCodeAt(safe);
  if (safe > 0 && code >= 0xDC00 && code <= 0xDFFF) safe--;
  return safe;
}

const SENTENCE_END = /[.!?…。！？]["'”’)\]]*(?=\s)/gu;

// The first part of `text` within `limit` code units: cut at the last
// paragraph break, line break, sentence end or space in the final quarter of
// the window, and hard cut (grapheme-safe) only when none exists.
export function scopedReplyPreview(text, limit) {
  if (text.length <= limit) return text;
  const end = safeEnd(text, limit);
  const floor = Math.floor(end * (1 - BOUNDARY_WINDOW));
  let cut = end;
  const paragraph = text.lastIndexOf('\n\n', end), line = text.lastIndexOf('\n', end);
  if (paragraph >= floor && paragraph > 0) cut = paragraph;
  else if (line >= floor && line > 0) cut = line;
  else {
    let sentence = -1;
    for (const match of text.slice(floor, Math.min(text.length, end + 1)).matchAll(SENTENCE_END)) {
      const at = floor + match.index + match[0].length;
      if (at <= end) sentence = at;
    }
    if (sentence > 0) cut = sentence;
    else for (let i = end; i >= floor && i > 0; i--) if (text[i] === ' ' || text[i] === '\t') { cut = i; break; }
  }
  return text.slice(0, Math.max(1, cut)).trimEnd() || text.slice(0, end);
}

// `text` as numbered WhatsApp messages of at most `size` code units each:
// "<prefix> (i/n)" on the first line, then the next part, cut like a preview
// (paragraph, line, sentence end or space in the window's last quarter, never
// inside a grapheme). Whitespace at a cut is dropped, nothing else. Null when
// the reply needs more than SCOPED_REPLY_MAX_PARTS parts, or when the label
// would take more than half of a part (an oversized prefix).
export function scopedReplyParts(text, size, prefix = '') {
  const head = (index, count) => `${prefix ? `${prefix} ` : ''}(${index}/${count})`;
  const room = size - head(SCOPED_REPLY_MAX_PARTS, SCOPED_REPLY_MAX_PARTS).length - 1;
  if (room < size / 2) return null;
  const parts = [];
  for (let rest = text.trim(); rest; rest = rest.slice(parts.at(-1).length).trimStart()) {
    if (parts.length === SCOPED_REPLY_MAX_PARTS) return null;
    parts.push(scopedReplyPreview(rest, room));
  }
  return parts.map((part, index) => `${head(index + 1, parts.length)}\n${part}`);
}

export function scopedReplyDocumentName(seed) {
  return `reply-${crypto.createHash('sha256').update(String(seed)).digest('hex').slice(0, 10)}.md`;
}

// Inject the product formatter so a minimal transport installation can reuse
// its existing immutable Orkestr release without copying the application.
// A reply of one part (SCOPED_REPLY_PART_CHARS, or a smaller budget) is one
// message. A longer reply within the budget is numbered parts ("(1/3)"), the
// footer on the last. A reply over the budget (or SCOPED_REPLY_MAX_PARTS) is
// one message with its first part, the attachment marker and the footer,
// followed by the full text as a Markdown document. Callers freeze the
// returned entries before the first send attempt and send them in order;
// retries reuse them, so older frozen chunks stay intact.
const needsYouBlock = text => String(text || '').trim().match(
  /\n\n(—\n\*Needs you here \([1-9]\d*\)\*\n[^\n]+(?:\n[^\n]+){0,3})$/,
)?.[1];

function finalLedgerSuffix(text, footer) {
  return typeof footer === 'string' && footer.length > 0 && footer.length <= 360
    && !/[\r\n\u2028\u2029]/u.test(footer) && text.endsWith(`\n\n${footer}`) ? `\n\n${footer}` : '';
}

// Null means there was no footer. A missing part (-1) has no provider receipt.
export function needsYouReplyPart(entries, text, ledgerFooter) {
  const body = String(text || '').trimEnd();
  const suffix = finalLedgerSuffix(body, ledgerFooter);
  const footer = needsYouBlock(suffix ? body.slice(0, -suffix.length) : body);
  return footer ? entries.findLastIndex(entry => typeof entry === 'string' && entry.includes(`\n\n${footer}`)) : null;
}

export function scopedGroupReplyChunks({text, message, thread, messages, config, formatter, env = process.env, deliveryType = 'final'}) {
  const final = ['final', 'timer_reply'].includes(deliveryType);
  const ledger = final ? finalLedgerSuffix(text.trimEnd(), message?.remoteLedgerFooter) : '';
  const bodyWithQuestions = ledger ? text.trimEnd().slice(0, -ledger.length) : text;
  const needsYou = final ? needsYouBlock(bodyWithQuestions) : null;
  const withoutQuestions = needsYou ? bodyWithQuestions.trim().slice(0, -needsYou.length).trimEnd() : bodyWithQuestions;
  // Keep the bounded display block on the last part, outside the body
  // budget. The separate Needs you suffix retains its own receipt identity.
  const work = final
    ? withoutQuestions.match(/\n\n(—\n\*This thread\*(?:\n(?:🔵 Working|🟢 Verified|🟡 Waiting|🔴 Blocked|🟠 Needs you) · [^\n]{1,140}){1,5})$/u)?.[1] : null;
  const draft = work ? withoutQuestions.slice(0, -work.length).trimEnd() : withoutQuestions;
  const clean = formatter ? formatter.stripWhatsAppDebugFooter(draft) : draft;
  const prefix = String(config.replyPrefix || '').trim();
  const content = prefix && !clean.toLowerCase().startsWith(prefix.toLowerCase()) ? `${prefix} ${clean}` : clean;
  if (!content.trim()) return [];
  const limit = scopedGroupReplyLimit(config, env);
  const footerEnv = config.appendDebugFooter === true ? {...env, ORKESTR_WHATSAPP_DEBUG_FOOTER: '1'} : env;
  let suffix = '';
  if (formatter && config.appendDebugFooter !== false && formatter.shouldAppendWhatsAppDebugFooter(message, footerEnv, deliveryType, thread, messages)) {
    const footer = formatter.whatsappDebugFooter({message, thread, messages, deliveryType, env: footerEnv});
    if (footer.length > SCOPED_FOOTER_MAX_CHARS) throw new Error('group_footer_too_large');
    suffix = `\n\n${footer}`;
  }
  suffix = ledger + suffix;
  if (needsYou) suffix = `\n\n${needsYou}${suffix}`;
  if (work) suffix = `\n\n${work}${suffix}`;
  // Entries are exactly what is sent: the bridge trims outbound text, so an
  // untrimmed entry would no longer match its frozen timer proof.
  const body = content.trim();
  const part = Math.min(limit, SCOPED_REPLY_PART_CHARS);
  // The footer rides on the message and does not count against the budget.
  if (body.length <= part) return [body + suffix];
  const marker = `\n\n${SCOPED_ATTACHED_MARKER}`;
  // A footer already embedded at the end of the reply text (a final "dbg:"
  // block of up to five lines) stays on the message too, not only in the file.
  const embedded = suffix === ledger ? body.match(/\n\n((?:dbg: |🤖 |⚡ Quick:|🧠 (?:Deep|Coordinator):)[^\n]*(?:\n[^\n]+){0,4})$/) : null;
  const keepEmbedded = embedded && embedded[1].length <= SCOPED_FOOTER_MAX_CHARS;
  if (keepEmbedded) suffix += `\n\n${embedded[1]}`;
  const lead = keepEmbedded ? body.slice(0, embedded.index).trimEnd() : body;
  // The budget counts the reply text, not an embedded footer.
  if (lead.length <= limit) {
    // Every part carries the reply prefix; the reply's own leading prefix is
    // not repeated after the label.
    const prefixed = prefix && lead.toLowerCase().startsWith(prefix.toLowerCase());
    const parts = scopedReplyParts(prefixed ? lead.slice(prefix.length) : lead, part, prefix);
    if (parts?.length === 1) return [lead + suffix];
    if (parts) return [...parts.slice(0, -1), parts.at(-1) + suffix];
  }
  const preview = scopedReplyPreview(lead, part - marker.length);
  const whole = clean.trim();
  const full = whole.length > SCOPED_DOCUMENT_MAX_CHARS
    ? scopedReplyPreview(whole, SCOPED_DOCUMENT_MAX_CHARS - TRUNCATED_NOTE.length) + TRUNCATED_NOTE : whole;
  const filename = scopedReplyDocumentName(message?.id || content);
  return [preview + marker + suffix, {document: {filename, mimetype: SCOPED_DOCUMENT_MIMETYPE, text: full}}];
}
