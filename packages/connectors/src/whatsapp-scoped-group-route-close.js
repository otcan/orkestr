// Closes open relay routes that can no longer get a final of their own, without
// dropping a later answer: the route is only marked completed (reason in route_closed).
import {readGroupInputs} from './scoped-group-inbox.js';
import {isSilentNoReply} from './scoped-group-message-pages.js';

const isFinal = answer => ['final_answer', 'final'].includes(answer.phase);

export function createRouteClosing({db, inbox, key, heldInputIds, routeAge}) {
  // A real (non-silent) final proves the turn answered; a NO_REPLY sent nothing.
  const proves = answer => isFinal(answer) && Boolean(String(answer.text || '').trim()) && !isSilentNoReply(answer);

  function hasUnsentReply(route, messages) {
    for (const message of messages) {
      if (message.role !== 'assistant' || message.parentMessageId !== route.message_id) continue;
      const saved = db.prepare('SELECT chunks FROM reply_payloads WHERE id=?').get(key(`${route.id}:${message.id}`));
      if (!saved) continue;
      for (let index = 0; index < JSON.parse(saved.chunks).length; index++)
        if (!db.prepare("SELECT 1 FROM replies WHERE id=? AND state='sent'").get(`reply:${key(`${route.id}:${message.id}:${index}`)}`)) return true;
    }
    return false;
  }

  return {
    // Past its window no answer can still arrive: close quietly. True when the route is expired.
    expired(route, input, group) {
      if (!route || !routeAge.expired(input)) return false;
      routeAge.close(input.id, group.threadId, 'expired');
      return true;
    },
    // A burst of inputs is answered once, under the newest one. When a later-routed input's
    // real final has been delivered, the older open routes of the same chat are closed so they
    // leave the open count and the per-pass history re-read. 'Older' is the immutable routing
    // time (rowid breaks ties; legacy routes order by rowid), never WhatsApp time: an input queued on an offline phone has
    // an old created_at but is routed later. An operator-held
    // input, or a route with unsent reply chunks is never closed. A superseded route stays
    // deliverable through the late-reply path. If the relay stops before this runs, the older
    // routes close at expiry.
    supersede(input, group, messages, delivered) {
      if (!delivered.some(proves)) return;
      // Routing order: the immutable routed_ms, then rowid. A legacy route without routed_ms sorts
      // first (ms 0) by rowid, and WhatsApp time is never used.
      const rank = 'SELECT r.rowid AS r,COALESCE(o.routed_ms,0) AS ms FROM routed r LEFT JOIN route_order o ON o.id=r.id WHERE r.id=?';
      const own = db.prepare(rank).get(input.id);
      if (!own) return;
      const chatIds = new Set(readGroupInputs(inbox).filter(row => row.chat_id === input.chat_id).map(row => row.id));
      const older = db.prepare(`SELECT r.id,r.message_id FROM routed r LEFT JOIN route_order o ON o.id=r.id WHERE r.thread_id=? AND r.completed=0
        AND (COALESCE(o.routed_ms,0)<? OR (COALESCE(o.routed_ms,0)=? AND r.rowid<?))`).all(group.threadId, own.ms, own.ms, own.r);
      for (const route of older) {
        if (heldInputIds.has(route.id) || !chatIds.has(route.id) || hasUnsentReply(route, messages)) continue;
        routeAge.close(route.id, group.threadId, 'superseded');
      }
    },
    // A completed route as the late-reply path reads it, flagged when it was superseded.
    readLateRoute(id) {
      const row = db.prepare('SELECT * FROM routed WHERE id=? AND completed=1').get(id);
      return row && {...row, superseded: Boolean(db.prepare("SELECT 1 FROM route_closed WHERE id=? AND reason='superseded'").get(id))};
    },
  };
}
