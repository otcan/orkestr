#!/usr/bin/env node
// Settles open relay routes (routed, never completed) whose WhatsApp input is older
// than a cutoff, by setting routed.completed=1: the relay's own completion flag, the
// same one a delivered final sets. Dry run by default; --apply backs the relay journal
// up first (VACUUM INTO) and prints the open count before and after.
import fs from 'node:fs';
import path from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {pathToFileURL} from 'node:url';

export function settleStaleRoutes({relayDb, journalDb, olderThanDays, now = Date.now(), apply = false, backupPath = ''}) {
  const db = new DatabaseSync(relayDb, {readOnly: !apply}), journal = new DatabaseSync(journalDb, {readOnly: true});
  try {
    const cutoff = now - olderThanDays * 86400000;
    const created = new Map(journal.prepare('SELECT id,created_at FROM group_input').all().map(r => [r.id, Date.parse(r.created_at)]));
    const open = () => db.prepare('SELECT id,thread_id FROM routed WHERE completed=0').all();
    const before = open(), stale = before.filter(r => !(created.get(r.id) >= cutoff));
    const result = {before: before.length, stale: stale.length, settled: 0, after: before.length, backup: ''};
    if (!apply || !stale.length) return result;
    if (!backupPath) throw new Error('settle_backup_required');
    fs.mkdirSync(path.dirname(backupPath), {recursive: true, mode: 0o700});
    db.exec(`VACUUM INTO '${backupPath.replaceAll("'", "''")}'`);
    const update = db.prepare('UPDATE routed SET completed=1 WHERE id=? AND completed=0');
    db.exec('BEGIN IMMEDIATE');
    for (const row of stale) result.settled += Number(update.run(row.id).changes);
    db.exec('COMMIT');
    return {...result, after: open().length, backup: backupPath};
  } finally { db.close(); journal.close(); }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const arg = name => { const i = process.argv.indexOf(name); return i > 0 ? process.argv[i + 1] : ''; };
  const apply = process.argv.includes('--apply');
  const stamp = new Date().toISOString().replace(/[:.]/g, '');
  const relayDb = arg('--relay-db'), journalDb = arg('--journal-db'), days = Number(arg('--older-than-days') || 14);
  if (!relayDb || !journalDb || !(days >= 1)) { console.error('usage: scoped-group-settle-stale.mjs --relay-db F --journal-db F [--older-than-days 14] [--backup-dir D] [--apply]'); process.exit(2); }
  console.log(JSON.stringify(settleStaleRoutes({relayDb, journalDb, olderThanDays: days, apply,
    backupPath: apply ? path.join(arg('--backup-dir') || path.dirname(relayDb), `relay.before-settle-${stamp}.sqlite`) : ''})));
}
