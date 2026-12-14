const RETENTION_MS = 30 * 24 * 60 * 60 * 1000;
const PRUNE_INTERVAL_MS = 60 * 60 * 1000;
const PRUNE_AFTER_WRITES = 128;
const KEEP_ROWS = 5000;

// Each journal owns its cadence. Call when it opens and after each write
// attempt, including skipped inserts, so light traffic still triggers pruning.
export function createGroupJournalPruner(table) {
  let lastPrunedAt = -Infinity;
  let writes = 0;
  return (db, at, changes = 0) => {
    writes += Number(changes);
    if (writes < PRUNE_AFTER_WRITES && at - lastPrunedAt < PRUNE_INTERVAL_MS) return;
    db.prepare(`DELETE FROM ${table} WHERE at_ms < ? OR id IN (
      SELECT id FROM ${table} ORDER BY at_ms DESC, id DESC LIMIT -1 OFFSET ?
    )`).run(at - RETENTION_MS, KEEP_ROWS);
    lastPrunedAt = at;
    writes = 0;
  };
}
