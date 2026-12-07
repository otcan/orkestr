import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {DatabaseSync} from 'node:sqlite';
import {settleStaleRoutes} from '../scripts/scoped-group-settle-stale.mjs';

function setup(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'settle-'));
  t.after(() => fs.rmSync(dir, {recursive: true, force: true}));
  const relayDb = path.join(dir, 'relay.sqlite'), journalDb = path.join(dir, 'transport.sqlite');
  const r = new DatabaseSync(relayDb), j = new DatabaseSync(journalDb);
  r.exec(`CREATE TABLE routed(id TEXT PRIMARY KEY,thread_id TEXT NOT NULL,message_id TEXT NOT NULL,completed INTEGER NOT NULL DEFAULT 0);
    INSERT INTO routed VALUES('old','t1','m1',0),('new','t1','m2',0),('done','t1','m3',1),('gone','t2','m4',0);`);
  j.exec(`CREATE TABLE group_input(id TEXT,chat_id TEXT,body TEXT,created_at TEXT);
    INSERT INTO group_input VALUES('old','g','a','2026-10-01T00:00:00Z'),('new','g','b','2026-12-06T00:00:00Z'),('done','g','c','2026-10-01T00:00:00Z');`);
  r.close(); j.close();
  return {dir, relayDb, journalDb, now: Date.parse('2026-12-07T00:00:00Z')};
}

test('dry run reports stale open routes and changes nothing', t => {
  const s = setup(t);
  assert.deepEqual(settleStaleRoutes({...s, olderThanDays: 14}), {before: 3, stale: 2, unparsable: 0, settled: 0, after: 3, backup: ''});
});

test('apply backs up first, settles only old open routes and reports before and after', t => {
  const s = setup(t), backupPath = path.join(s.dir, 'bk', 'before.sqlite');
  const res = settleStaleRoutes({...s, olderThanDays: 14, apply: true, backupPath});
  assert.deepEqual([res.before, res.stale, res.settled, res.after], [3, 2, 2, 1]);
  const open = new DatabaseSync(s.relayDb).prepare('SELECT id FROM routed WHERE completed=0').all().map(r => r.id);
  assert.deepEqual(open, ['new']);
  assert.deepEqual(new DatabaseSync(s.relayDb).prepare('SELECT id,reason FROM route_closed ORDER BY id').all().map(r => [r.id, r.reason]), [['gone', 'settled'], ['old', 'settled']]);
  const bk = new DatabaseSync(backupPath, {readOnly: true});
  assert.equal(bk.prepare('SELECT count(*) n FROM routed WHERE completed=0').get().n, 3); bk.close();
});

test('apply without a backup path is refused', t => {
  assert.throws(() => settleStaleRoutes({...setup(t), olderThanDays: 14, apply: true}), /settle_backup_required/);
});

test('an empty journal or an unparsable time never settles a route', t => {
  const s = setup(t);
  const j = new DatabaseSync(s.journalDb);
  j.exec("UPDATE group_input SET created_at='garbage' WHERE id='old'"); j.close();
  const res = settleStaleRoutes({...s, olderThanDays: 14, apply: true, backupPath: path.join(s.dir, 'b.sqlite')});
  assert.equal(res.unparsable, 1);
  const open = new DatabaseSync(s.relayDb).prepare('SELECT id FROM routed WHERE completed=0 ORDER BY id').all().map(r => r.id);
  assert.deepEqual(open, ['new', 'old']);
  const e = setup(t), j2 = new DatabaseSync(e.journalDb); j2.exec('DELETE FROM group_input'); j2.close();
  assert.throws(() => settleStaleRoutes({...e, olderThanDays: 14, apply: true, backupPath: path.join(e.dir, 'b.sqlite')}), /settle_journal_empty/);
  assert.equal(new DatabaseSync(e.relayDb).prepare('SELECT count(*) n FROM routed WHERE completed=0').get().n, 3);
});
