import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from autonomy_audit import read_snapshot, snapshot_database, snapshot_to_file, write_private
from autonomy_compare import compare
from snapshot import Invalid, canonical
from autonomy_fixture import create, insert, migrate, OWNER, THREAD, TASK, GOAL, REQUEST, TIMER

REVISION = 'a' * 40


class AutonomyAuditTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = Path(self.temporary.name).resolve()
        self.database = self.root / 'synthetic.sqlite'

    def tearDown(self):
        self.temporary.cleanup()

    def snapshot(self):
        return snapshot_database(self.database, REVISION)

    def test_snapshot_preserves_canonical_state_and_is_read_only(self):
        create(self.database).close()
        before_bytes = self.database.read_bytes()
        first, second = self.snapshot(), self.snapshot()
        self.assertEqual(first, second)
        self.assertEqual(self.database.read_bytes(), before_bytes)
        tables = first['tables']
        task = tables['ledger_tasks']['rows'][0]['values']
        self.assertEqual((task['id'], task['revision'], task['control'], task['paused_until_ms']),
                         (TASK, 3, 'paused', 500))
        self.assertEqual(first['continuous_usage'], [{'owner_id': OWNER, 'goal_id': GOAL,
                         'policy_revision': 2, 'max_wakes': 7, 'wakes_used': 2}])
        self.assertEqual(tables['ledger_requests']['rows'][0]['values']['revision'], 2)
        self.assertEqual(tables['production_stop_boundaries']['rows'][0]['values']['through_scope_sequence'], 3)
        self.assertEqual(tables['dormant_timers']['rows'][0]['values']['generation'], 2)
        self.assertEqual(tables['agent_timer_limits']['rows'][0]['values']['daily_creates_max'], 3)
        self.assertEqual(tables['ledger_responses']['rows'], [])
        pending = {row['table'] for row in first['unresolved']}
        self.assertTrue({'ledger_requests', 'ledger_tasks', 'reasoning_inbox', 'production_runs',
                         'execution_window_queue', 'ledger_goal_iterations'} <= pending)
        self.assertNotIn(b'Synthetic private', canonical(first))
        self.assertNotIn(b'fixture-not-credential', canonical(first))
        self.assertTrue(compare(first, second)['preserved'])

    def test_shadow_surfaces_authority_limits_stop_and_timer_changes(self):
        c = create(self.database)
        before = self.snapshot()
        c.execute('UPDATE ledger_continuous_goals SET max_wakes=24')
        c.execute("UPDATE ledger_requests SET state='satisfied'")
        c.execute('UPDATE dormant_timers SET revision=revision+1,next_due_ms=101')
        c.execute('UPDATE ledger_system_limits SET per_day=24')
        c.execute('DELETE FROM production_held_inputs')
        c.commit()
        report = compare(before, self.snapshot())
        self.assertFalse(report['preserved'])
        changed = {row['table'] for row in report['differences']}
        self.assertTrue({'ledger_continuous_goals', 'ledger_requests', 'dormant_timers',
                         'ledger_system_limits', 'production_held_inputs'} <= changed)
        self.assertFalse(report['dispatch_allowed'])
        self.assertFalse(report['rollback_authorized'])
        c.close()

    def test_additive_upgrade_and_empty_downstep_preserve_unresolved_history(self):
        c = create(self.database, 129)
        before = self.snapshot()
        migrate(c, 134)
        after = self.snapshot()
        self.assertTrue(compare(before, after)['preserved'])
        rollback = compare(after, before, 'rollback', 129)
        self.assertTrue(rollback['preserved'])
        self.assertTrue(rollback['schema_only'])
        self.assertEqual(rollback['unresolved_before'], rollback['unresolved_after'])
        self.assertFalse(rollback['live_cutover_proven'])
        with self.assertRaisesRegex(Invalid, 'rollback_target'):
            compare(after, before, 'rollback', 131)
        c.close()

    def test_used_attention_metadata_cannot_disappear_in_rollback(self):
        c = create(self.database, 131)
        insert(c, 'ledger_work_attention', owner_id=OWNER, request_id=REQUEST,
               request_revision=2, affected_action='Synthetic exact action')
        c.commit()
        old = self.snapshot()
        migrate(c, 132)
        neutral = self.snapshot()
        self.assertTrue(compare(neutral, old, 'rollback', 131)['preserved'])
        c.execute('UPDATE ledger_work_attention SET dormant_ms=30')
        c.commit()
        used = self.snapshot()
        result = compare(used, old, 'rollback', 131)
        self.assertFalse(result['preserved'])
        self.assertTrue(any(row.get('column') == 'dormant_ms' for row in result['differences']))
        self.assertEqual(used['tables']['ledger_requests']['rows'][0]['values']['state'], 'open')
        c.close()

    def test_nonempty_new_history_is_not_excused_as_schema_removal(self):
        c = create(self.database, 129)
        old = self.snapshot()
        migrate(c, 134)
        insert(c, 'ledger_work_attention', owner_id=OWNER, request_id=REQUEST,
               request_revision=2, dormant_ms=30)
        c.commit()
        result = compare(self.snapshot(), old, 'rollback', 129)
        self.assertFalse(result['preserved'])
        self.assertIn({'code': 'table_removed', 'table': 'ledger_work_attention', 'rows': 1},
                      result['differences'])
        c.close()

    def test_artifacts_are_private_fresh_and_tamper_evident(self):
        create(self.database).close()
        output = self.root / 'audit.json'
        snapshot_to_file(self.database, output, REVISION)
        self.assertEqual(output.stat().st_mode & 0o777, 0o600)
        self.assertEqual(read_snapshot(output), self.snapshot())
        with self.assertRaisesRegex(Invalid, 'output_exists'):
            snapshot_to_file(self.database, output, REVISION)
        bad = json.loads(output.read_text())
        bad['tables']['ledger_requests']['rows'][0]['values']['state'] = 'satisfied'
        output.write_text(json.dumps(bad))
        with self.assertRaisesRegex(Invalid, 'snapshot_digest'):
            read_snapshot(output)

    def test_checksum_missing_table_and_alias_fail_closed(self):
        c = create(self.database)
        value = self.snapshot()
        incomplete = copy.deepcopy(value)
        del incomplete['tables']['ledger_requests']
        with self.assertRaisesRegex(Invalid, 'canonical_table_missing'):
            compare(value, incomplete)
        c.execute('UPDATE _sqlx_migrations SET checksum=? WHERE version=134', (bytes(48),))
        c.commit()
        with self.assertRaisesRegex(Invalid, 'migration_checksum'):
            self.snapshot()
        link = self.root / 'alias.sqlite'
        link.symlink_to(self.database)
        with self.assertRaisesRegex(Invalid, 'database_copy_required'):
            snapshot_database(link, REVISION)
        c.close()

    def test_cli_reports_counts_only_and_nonzero_for_changed_work(self):
        c = create(self.database)
        before, after = self.root / 'before.json', self.root / 'after.json'
        write_private(before, self.snapshot())
        c.execute('UPDATE ledger_system_limits SET per_hour=3')
        c.commit()
        write_private(after, self.snapshot())
        command = [sys.executable, str(Path(__file__).resolve().parents[1] / 'migrate.py'),
                   'autonomy-compare', str(before), str(after), str(self.root / 'comparison.json')]
        result = subprocess.run(command, text=True, capture_output=True, check=False)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertNotIn(OWNER, result.stdout)
        self.assertNotIn(str(self.root), result.stdout)
        self.assertEqual(json.loads(result.stdout)['result']['differences'], 1)
        c.close()


if __name__ == '__main__':
    unittest.main()
