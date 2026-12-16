"""Read-only canonical thread snapshots. This module has no apply/dispatch path."""
import json
import re
import sqlite3
from pathlib import Path
from urllib.parse import quote
from autonomy_schema import TABLES, migration_receipt, table_snapshot, unresolved, continuous_usage
from ledger_io import atomic_write, checked_output, locked
from snapshot import Invalid, canonical, need, sha, strict_object

FORMAT = 'orkestr-thread-autonomy-audit'
MAX_BYTES = 64 * 1024 * 1024


def snapshot_database(database, source_revision):
    need(bool(re.fullmatch('[0-9a-f]{40}', source_revision)), 'autonomy_source_revision')
    database = Path(database).absolute()
    need(database.is_file() and database.resolve() == database and not database.is_symlink(),
         'autonomy_database_copy_required')
    try:
        connection = sqlite3.connect(f'file:{quote(str(database))}?mode=ro', uri=True,
                                     timeout=10, isolation_level=None)
    except sqlite3.Error as error:
        raise Invalid('autonomy_sqlite_read_failed') from error
    try:
        connection.execute('PRAGMA query_only=ON')
        connection.execute('BEGIN')
        migrations, introduced = migration_receipt(connection)
        latest = migrations[-1]['version']
        tables = {name: table_snapshot(connection, name)
                  for name in sorted(TABLES) if introduced[name] <= latest}
        violations = connection.execute('PRAGMA foreign_key_check').fetchall()
        need(not violations, 'autonomy_foreign_key_violation')
        pending = []
        for name, table in tables.items():
            for record in table['rows']:
                state = unresolved(name, record['values'])
                if state is not None:
                    pending.append({'table': name, 'identity': record['identity'], 'state': state})
        body = {'format': FORMAT, 'version': 1, 'read_only': True,
                'dispatch_allowed': False, 'source_revision': source_revision,
                'source_revision_evidence': 'operator_assertion',
                'consistency': 'one_sqlite_read_transaction', 'migrations': migrations,
                'coverage': 'canonical_core_database_only', 'tables': tables,
                'continuous_usage': continuous_usage(connection), 'unresolved': pending}
        need(len(canonical(body)) <= MAX_BYTES, 'autonomy_snapshot_too_large')
        digest = sha(body)
        return {**body, 'snapshot_id': 'autonomy-' + digest[:32], 'digest': digest}
    except sqlite3.Error as error:
        raise Invalid('autonomy_sqlite_read_failed') from error
    finally:
        if connection.in_transaction:
            connection.execute('ROLLBACK')
        connection.close()


def write_private(path, value):
    """Fresh 0600 audit artifact, using the existing inert migration writer."""
    with locked(checked_output(path)) as destination:
        need(not destination.exists(), 'autonomy_output_exists')
        need(len(canonical(value)) <= MAX_BYTES, 'autonomy_snapshot_too_large')
        atomic_write(destination, value)


def read_snapshot(path):
    path = Path(path).absolute()
    need(path.is_file() and path.resolve() == path and not path.is_symlink(),
         'autonomy_snapshot_required')
    need(path.stat().st_size <= MAX_BYTES, 'autonomy_snapshot_too_large')
    def invalid_constant(_):
        raise Invalid('autonomy_nonfinite_json')
    try:
        raw = path.read_bytes()
        need(len(raw) <= MAX_BYTES, 'autonomy_snapshot_too_large')
        value = json.loads(raw, object_pairs_hook=strict_object,
                           parse_constant=invalid_constant)
    except (UnicodeError, json.JSONDecodeError) as error:
        raise Invalid('autonomy_snapshot_json') from error
    need(isinstance(value, dict), 'autonomy_snapshot_format')
    body = {key: item for key, item in value.items() if key not in {'snapshot_id', 'digest'}}
    digest = sha(body)
    need(value.get('format') == FORMAT and value.get('version') == 1,
         'autonomy_snapshot_format')
    need(value.get('digest') == digest and value.get('snapshot_id') == 'autonomy-' + digest[:32],
         'autonomy_snapshot_digest')
    need(value.get('read_only') is True and value.get('dispatch_allowed') is False,
         'autonomy_snapshot_boundary')
    return value


def snapshot_to_file(database, output, source_revision):
    value = snapshot_database(database, source_revision)
    write_private(output, value)
    return {'snapshot_id': value['snapshot_id'], 'schema_version': value['migrations'][-1]['version'],
            'tables': len(value['tables']), 'rows': sum(len(t['rows']) for t in value['tables'].values()),
            'unresolved': len(value['unresolved']), 'live_cutover_proven': False}
