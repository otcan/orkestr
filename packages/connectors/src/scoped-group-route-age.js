// How long the relay keeps re-reading an open route (a routed input with no
// final yet). A turn that never produced a visible final here (a remote-runtime
// Deep NO_REPLY on a V1 without includeNoReply pages, see
// scoped-group-message-pages.js; a Fast reply delivered under
// its own parent; a silently finished input) stays open forever. Each delivery
// pass re-read the thread history for every such input, oldest first, before
// reaching a new reply: on the busiest group, 44 open routes since days cost
// ~6 s per reply. A remote turn ends within its 4 h window (after a bounded
// admission wait, 30 min by default), so past this window no answer can still
// arrive.
export {createRouteClosing} from './whatsapp-scoped-group-route-close.js';
export const OPEN_ROUTE_MAX_AGE_MS = 6 * 60 * 60 * 1000;

export function createRouteAge(db, now) {
  db.exec('CREATE TABLE IF NOT EXISTS route_opened(id TEXT PRIMARY KEY,opened_ms INTEGER NOT NULL);');
  // Immutable routing order (route_opened.opened_ms moves when a progress update is delivered).
  db.exec('CREATE TABLE IF NOT EXISTS route_order(id TEXT PRIMARY KEY,routed_ms INTEGER NOT NULL);');
  const order = db.prepare('INSERT OR IGNORE INTO route_order(id,routed_ms) VALUES(?,?)');
  const read = db.prepare('SELECT opened_ms FROM route_opened WHERE id=?');
  const insert = db.prepare('INSERT OR IGNORE INTO route_opened(id,opened_ms) VALUES(?,?)');
  const advance = db.prepare('UPDATE route_opened SET opened_ms=? WHERE id=? AND opened_ms<?');
  const complete = db.prepare('UPDATE routed SET completed=1 WHERE id=?');
  // Why a route was closed without its own final (same completed flag the
  // settle script sets; the reason is kept for diagnosis only).
  db.exec('CREATE TABLE IF NOT EXISTS route_closed(id TEXT PRIMARY KEY,reason TEXT NOT NULL,closed_ms INTEGER NOT NULL);');
  const noteClosed = db.prepare('INSERT OR IGNORE INTO route_closed(id,reason,closed_ms) VALUES(?,?,?)');
  const closeOpen = db.prepare('UPDATE routed SET completed=1 WHERE id=? AND thread_id=? AND completed=0');
  // When an open route started: the routing time this relay recorded, or, for
  // a route routed before that record existed, its WhatsApp time (never later
  // than now).
  function openedMs(input) {
    const row = read.get(input.id);
    if (row) return Number(row.opened_ms);
    const at = Date.parse(input.created_at);
    const opened = Number.isFinite(at) ? Math.min(at, now()) : now();
    insert.run(input.id, opened);
    return opened;
  }
  return {
    // Only an already routed input is ever skipped by its age.
    expired: input => now() - openedMs(input) > OPEN_ROUTE_MAX_AGE_MS,
    routed: id => { insert.run(id, now()); order.run(id, now()); },
    // Close an open route that will never get its own final: its window ran
    // out ('expired'), or a later input of the same thread was answered
    // ('superseded'). Returns whether it was open.
    close(id, threadId, reason) {
      const changed = Number(closeOpen.run(id, threadId).changes) > 0;
      if (changed) noteClosed.run(id, reason, now());
      return changed;
    },
    // A delivered final completes the route. A question or progress update
    // shows the turn is still live: the window then counts from that answer,
    // so a turn that asked and waited is still watched for its final. The
    // answer's own time keeps re-reads idempotent.
    answered(id, answer) {
      if (['final_answer', 'final'].includes(answer.phase)) return complete.run(id);
      const at = Date.parse(answer.createdAt);
      if (!Number.isFinite(at)) return;
      const ms = Math.min(at, now());
      advance.run(ms, id, ms);
    },
  };
}
