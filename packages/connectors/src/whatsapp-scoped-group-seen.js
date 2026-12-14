import {DatabaseSync} from 'node:sqlite';
import {createGroupJournalPruner} from './whatsapp-group-journal-retention.js';

const GROUP_ID = /^\d+(?:-\d+)?@g\.us$/;
const SEEN_PATH = /^\/accounts\/([^/]+)\/chats\/([^/]+)\/seen$/;
const CHAT_SPACING_MS = 5_000;
const GLOBAL_SPACING_MS = 300;
const SEEN_TIMEOUT_MS = 4_000;
const MAX_INPUTS = 64;
const MAX_PROOF_LENGTH = 12_288;
const deny = () => { throw Object.assign(new Error('scoped_worker_operation_denied'), {statusCode: 403}); };

export function isScopedGroupSeenPost(method, pathname) {
  return method === 'POST' && SEEN_PATH.test(pathname);
}

function consumedIds(header, chatId) {
  if (header === undefined) return null;
  if (typeof header !== 'string' || header.length > MAX_PROOF_LENGTH) deny();
  const ids = header.split(',');
  if (ids.length > MAX_INPUTS || new Set(ids).size !== ids.length || ids.some(id =>
    !id.startsWith(`false_${chatId}_`) || !/^[a-zA-Z0-9@._-]{1,192}$/.test(id))) deny();
  return ids;
}

async function beforeDeadline(operation, deadline) {
  const remaining = deadline - Date.now();
  if (remaining <= 0) throw new Error('group_seen_timeout');
  let timer;
  try {
    return await Promise.race([
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error('group_seen_timeout')), remaining);
      }),
      operation(),
    ]);
  } finally { clearTimeout(timer); }
}

// Stay in the browser's cached collection. WWebJS.getChat may call
// findOrCreateLatestChat, which would turn an unread:0 probe into network I/O.
export async function groupUnreadInPage(chatId, consumed, dispatch, deadline) {
  if (Date.now() >= deadline) return 'unavailable';
  const wid = window.require('WAWebWidFactory').createWid(chatId);
  const chat = window.require('WAWebCollections').Chat.get(wid);
  if (!chat || chat.id?._serialized !== chatId || chat.id?.isGroup?.() !== true) return 'unavailable';
  const count = chat.unreadCount;
  if (count === 0) return 'unread:0';
  if (!Number.isSafeInteger(count) || count < 0 || chat.markedUnread || chat.pendingSeenCount !== 0) return 'unavailable';
  if (!consumed) return 'ready';
  if (count > consumed.length || chat.unreadEditTimestampMs != null) return 'unconsumed';
  const models = chat.msgs?.getModelsArray?.();
  if (!Array.isArray(models)) return 'unavailable';
  const incoming = models.filter(message => message?.id?.fromMe === false && !message.isNotification);
  const unread = incoming.slice(-count).map(message => message.id._serialized);
  const seen = new Set(consumed);
  // Both key selectors in the cached sendSeen implementations must agree
  // with the validated tail. Missing history or a different tail is ambiguous.
  const tail = unread.at(-1);
  if (unread.length !== count || !unread.every(id => seen.has(id)) ||
      chat.lastReceivedKey?._serialized !== tail || chat.getLastMsgKeyForAction?.()?._serialized !== tail) return 'unconsumed';
  if (!dispatch) return 'ready';
  // WWebJS.sendSeen delegates here. Build the read boundary in this same
  // browser turn and forbid WhatsApp's availability-deferred read path.
  const backend = window.require('WAWebBackendRuntime');
  if (typeof backend?.isWebDiBackendEnabled !== 'function' || backend.isWebDiBackendEnabled()) return 'unavailable';
  const action = window.require('WAWebUpdateUnreadChatAction');
  const job = window.require('WAWebSendReadReceiptJob');
  const pending = window.require('WAWebDBPendingReadReceiptQueries');
  const query = pending?.queryPendingReadReceiptMsgRows;
  const {ServerStatusCodeError} = window.require('WAWebBackendErrors');
  if (typeof action?.sendSeen !== 'function' || typeof job?.markChatRead !== 'function' ||
      typeof query !== 'function' || typeof ServerStatusCodeError !== 'function') return 'unavailable';

  // The queued native job falls back to all pending rows if its last key is
  // gone. Keep its actual DB snapshot bounded even if another device clears
  // the anchor or a new message reaches IndexedDB after the model check.
  // An HTTP timeout cannot cancel an in-page action. Keep its guard installed
  // until the action settles and let other chats own independent boundaries.
  const guardKey = Symbol.for('orkestr.groupSeenPendingRows');
  const {checks, original} = query[guardKey] ?? {checks: new Map(), original: query};
  if (checks.has(chatId)) return 'unavailable';
  const guard = query[guardKey] ? query : async function (target, threadId, ...args) {
    const check = threadId == null ? checks.get(target) : null;
    const rows = await original.call(this, target, threadId, ...args);
    check?.(rows);
    return rows;
  };
  let checked = false, declined = false;
  checks.set(chatId, rows => {
    const ids = new Set(Array.isArray(rows) ? rows.map(row => row?.id) : []);
    if (Date.now() >= deadline || !unread.every(id => ids.has(id)) || [...ids].some(id => !seen.has(id))) {
      declined = true;
      // The action unwinds its pending counter only for typed provider errors.
      throw new ServerStatusCodeError(409, 'group_seen_boundary_changed');
    }
    checked = true;
  });
  if (guard !== query) {
    guard[guardKey] = {checks, original};
    pending.queryPendingReadReceiptMsgRows = guard;
  }
  try {
    await action.sendSeen({chat, afterAvailable: false});
    if (declined) return 'unconsumed';
    return checked && chat.unreadCount < count ? 'seen' : 'uncertain';
  } catch (error) {
    if (declined && error instanceof ServerStatusCodeError) return 'unconsumed';
    throw error;
  } finally {
    checks.delete(chatId);
    if (pending.queryPendingReadReceiptMsgRows === guard && !checks.size) {
      pending.queryPendingReadReceiptMsgRows = original;
    }
  }
}

export function createScopedGroupSeen({config, groupAllowed, now = Date.now}) {
  const {workerAccountId: accountId, ownChatId, journalPath} = config;
  const prune = createGroupJournalPruner('group_seen');
  let db, insert, active = false;
  function journal() {
    if (!db) {
      const opened = new DatabaseSync(journalPath);
      try {
        opened.exec(`PRAGMA busy_timeout=1000;
          CREATE TABLE IF NOT EXISTS group_seen (
            id INTEGER PRIMARY KEY, chat_id TEXT, account_id TEXT NOT NULL,
            status TEXT NOT NULL, at_ms INTEGER NOT NULL
          );
          CREATE INDEX IF NOT EXISTS group_seen_dispatch ON group_seen (account_id,at_ms,chat_id)
            WHERE status='dispatching';
          CREATE INDEX IF NOT EXISTS group_seen_chat ON group_seen (account_id,chat_id,id);`);
        prune(opened, now());
        insert = opened.prepare(`
          INSERT INTO group_seen (chat_id,account_id,status,at_ms)
          SELECT :chat, :account, :status, :at
          WHERE :status <> 'unconsumed' OR (
            SELECT status FROM group_seen WHERE account_id=:account AND chat_id=:chat ORDER BY id DESC LIMIT 1
          ) IS NOT 'unconsumed'`);
        db = opened;
      } catch {
        opened.close();
        throw new Error('group_seen_journal_unavailable');
      }
    }
    return db;
  }

  function record(chatId, status) {
    try {
      const store = journal();
      const at = now();
      const {changes} = insert.run({chat: GROUP_ID.test(chatId || '') ? chatId : null, account: accountId, status, at});
      prune(store, at, changes);
    } catch { throw new Error('group_seen_journal_unavailable'); }
  }

  function allow(account, chatId, body) {
    if (accountId !== 'sender' || account !== accountId || !GROUP_ID.test(chatId || '') ||
        !body || typeof body !== 'object' || Array.isArray(body) || Object.keys(body).length ||
        !groupAllowed(chatId)) deny();
  }

  function request(url, body, header, operator) {
    const [, encodedAccount, encodedChat] = SEEN_PATH.exec(url.pathname) || [];
    let chatId;
    try {
      chatId = decodeURIComponent(encodedChat || '');
      if (url.search || url.href.endsWith('?')) deny();
      allow(encodedAccount, chatId, body);
      if (header === undefined ? operator !== 'root-cli' : operator !== undefined) deny();
      return {chatId, consumed: consumedIds(header, chatId)};
    } catch {
      record(chatId, 'denied');
      deny();
    }
  }

  async function mark(account, client, url, body, header, operator) {
    const {chatId, consumed} = request(url, body, header, operator);
    const reply = (status) => {
      record(chatId, status);
      return {ok: true, accountId, chatId, status};
    };
    if (account !== accountId || !ownChatId || client?.info?.wid?._serialized !== ownChatId) {
      record(chatId, 'denied');
      deny();
    }
    if (!client.pupPage || typeof client.sendSeen !== 'function') return reply('unavailable');
    if (active) return reply('rate_limited');
    active = true;
    const deadline = Date.now() + SEEN_TIMEOUT_MS;
    try {
      let status;
      try {
        status = await beforeDeadline(
          () => client.pupPage.evaluate(groupUnreadInPage, chatId, consumed, false, deadline), deadline,
        );
      }
      catch { return reply('unavailable'); }
      if (status !== 'ready') return reply(['unread:0', 'unconsumed'].includes(status) ? status : 'unavailable');
      const at = now();
      const last = journal().prepare(`SELECT chat_id,at_ms FROM group_seen
        WHERE account_id=? AND status='dispatching' AND at_ms>? ORDER BY at_ms DESC`)
        .all(accountId, at - CHAT_SPACING_MS);
      if (last.some(row => row.chat_id === chatId || at - row.at_ms < GLOBAL_SPACING_MS)) return reply('rate_limited');
      // Dynamic registrations may have changed during the browser probe.
      request(url, body, header, operator);
      if (client.info?.wid?._serialized !== ownChatId) {
        record(chatId, 'denied');
        deny();
      }
      record(chatId, 'dispatching');
      try {
        status = await beforeDeadline(
          async () => consumed
            ? client.pupPage.evaluate(groupUnreadInPage, chatId, consumed, true, deadline)
            : await client.sendSeen(chatId) === true ? 'seen' : 'uncertain',
          deadline,
        );
      } catch { status = 'uncertain'; }
      return reply(['seen', 'unread:0', 'unconsumed', 'unavailable'].includes(status) ? status : 'uncertain');
    } finally { active = false; }
  }

  return {request, mark, notReady(chatId) { record(chatId, 'unavailable'); }, close() { db?.close(); }};
}
