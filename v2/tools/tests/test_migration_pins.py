import importlib.util
import json
from pathlib import Path
import shutil
import sqlite3
import tempfile
import unittest

TOOLS = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('migration_pins', TOOLS / 'migration_pins.py')
PINS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PINS)
FIXTURE = Path(__file__).with_name('fixtures') / 'migration_pins'
MIGRATION = '0128_ledger_run_plans.sql'


class PublicMigrationPolicy(unittest.TestCase):
    def test_public_cutoff_cannot_exempt_migration_0136_without_companions(self):
        with tempfile.TemporaryDirectory() as temporary:
            store = Path(temporary)
            forward = store / 'migrations' / '0136_cutoff_probe.sql'
            forward.parent.mkdir()
            forward.write_text('CREATE TABLE cutoff_probe (id);')
            marker = store / 'migrations-down' / PINS.READER.FIRST_VERSION_FILE
            marker.parent.mkdir()
            shutil.copyfile(PINS.STORE / 'migrations-down' / marker.name, marker)
            self.assertEqual(PINS.check(store), ([], [f'{forward.name} missing down.sql, sha384']))


class MigrationPins(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.store = Path(temporary.name)
        self.migrations = self.store / 'migrations'
        self.down = self.store / 'migrations-down'
        self.migrations.mkdir()
        shutil.copytree(FIXTURE, self.down)
        marker = PINS.READER.FIRST_VERSION_FILE
        shutil.copyfile(PINS.STORE / 'migrations-down' / marker, self.down / marker)
        self.first = PINS.READER.first_source_version(self.store)
        for version, path in PINS.forward_files(PINS.STORE).items():
            if version < self.first:
                shutil.copyfile(path, self.migrations / path.name)

    def clear_companions(self):
        for path in self.down.iterdir():
            if path.name != PINS.READER.FIRST_VERSION_FILE:
                path.unlink()

    def write_step(self, forward, inverse, guards=None):
        stem = f'{self.first:04d}_example'
        path = self.migrations / (stem + '.sql')
        path.write_text(forward)
        (self.down / (stem + '.down.sql')).write_text(inverse)
        if guards is not None:
            (self.down / (stem + '.guards.json')).write_text(json.dumps(guards))
        PINS.generate(self.store, [path.name])

    def test_worked_example_round_trip_and_exact_sqlx_pin(self):
        path = self.down / '0128_ledger_run_plans.sha384'
        checked_in = path.read_bytes()
        table = json.loads(PINS.generate(self.store, [MIGRATION]))
        self.assertEqual(path.read_bytes(), checked_in)
        self.assertEqual(table, {MIGRATION: checked_in.decode().strip()})
        legacy = sorted(PINS.forward_files(self.store).keys() - {128})
        self.assertEqual(PINS.check(self.store), (legacy, []))
        with tempfile.TemporaryDirectory() as work:
            db = sqlite3.connect(Path(work) / 'fixture.sqlite3')
            try:
                before = db.execute('SELECT name, sql FROM sqlite_schema').fetchall()
                db.execute((self.migrations / MIGRATION).read_text())
                self.assertEqual(db.execute('SELECT 1 FROM ledger_run_plans').fetchall(), [])
                db.execute((self.down / '0128_ledger_run_plans.down.sql').read_text())
                self.assertEqual(db.execute('SELECT name, sql FROM sqlite_schema').fetchall(), before)
            finally:
                db.close()
        migration = self.migrations / MIGRATION
        migration.write_bytes(migration.read_bytes().replace(b'\n', b'\r\n'))
        self.assertIn('SHA-384', PINS.check(self.store)[1][0])

    def test_legacy_warns_and_covered_requires_exact_companions(self):
        self.clear_companions()
        self.assertEqual(self.first, 136)
        if 135 not in PINS.forward_files(self.store):
            (self.migrations / '0135_example.sql').write_text('CREATE TABLE legacy_example (x);')
        legacy = sorted(PINS.forward_files(self.store))
        self.assertLessEqual({131, 132, 133, 134, 135}, set(legacy))
        self.assertEqual(PINS.check(self.store), (legacy, []))
        stem = f'{self.first:04d}_example'
        forward = self.migrations / (stem + '.sql')
        forward.write_bytes(b'CREATE TABLE example (x);\n')
        self.assertIn('missing down.sql, sha384', PINS.check(self.store)[1][0])
        (self.down / (stem + '.down.sql')).write_bytes(b'DROP TABLE example;\n')
        self.assertIn('missing sha384', PINS.check(self.store)[1][0])
        PINS.generate(self.store, [forward.name])
        self.assertIn('guard_targets', PINS.check(self.store)[1][0])
        (self.down / (stem + '.guards.json')).write_text('{"must_be_empty": ["example"]}')
        self.assertEqual(PINS.check(self.store), (legacy, []))
        (self.down / f'{self.first:04d}_other.down.sql').write_bytes(b'DROP TABLE other;\n')
        self.assertIn('no exact forward migration match', PINS.check(self.store)[1][0])
        (self.migrations / f'{self.first:04d}_other.sql').touch()
        with self.assertRaisesRegex(ValueError, 'duplicate migration version'):
            PINS.check(self.store)

    def test_refuses_empty_comment_only_and_unrelated_inverses(self):
        self.clear_companions()
        for inverse, reason in (
            ('', 'sql_statements'),
            ('-- DROP TABLE example;\n/* Review pending. */', 'sql_statements'),
            ('DROP TABLE owners;', 'inverse_targets'),
        ):
            with self.subTest(inverse=inverse):
                self.write_step('CREATE TABLE example (x);', inverse, {'must_be_empty': ['example']})
                self.assertIn(reason, PINS.check(self.store)[1][0])

    def test_requires_exact_guards_for_added_columns(self):
        self.clear_companions()
        forward = 'ALTER TABLE owners ADD COLUMN example TEXT;'
        inverse = 'ALTER TABLE owners DROP COLUMN example;'
        self.write_step(forward, inverse)
        self.assertIn('guard_targets', PINS.check(self.store)[1][0])
        self.write_step(forward, inverse, {'must_be_null': [['owners', 'example']]})
        self.assertEqual(PINS.check(self.store)[1], [])

    def test_rehearses_index_inverse_against_real_legacy_schema(self):
        self.clear_companions()
        forward = 'CREATE INDEX example ON owners(username);'
        self.write_step(forward, 'DROP INDEX IF EXISTS unrelated;')
        self.assertIn('round_trip', PINS.check(self.store)[1][0])
        self.write_step(forward, 'DROP INDEX example;')
        self.assertEqual(PINS.check(self.store)[1], [])
