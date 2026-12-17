"""Read and rehearse reviewed SQLite down steps.

Keep the protected release train's copy of this module byte-for-byte identical.
"""
from contextlib import closing, contextmanager
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import time
from typing import NamedTuple

MAX_INPUT = 48 * 1024  # Also bounds the snapshot binding passed as a subprocess argument.
FIRST_VERSION_FILE = 'first-source-version'
NAME = r'[a-z][a-z0-9_]*'
COMMENTS = re.compile(r'(?:\s|--[^\n]*(?:\n|$)|/\*.*?\*/)*', re.S)
CREATE_TABLE = re.compile(rf'CREATE\s+TABLE\s+({NAME})\s*\(', re.I)
ADD_COLUMN = re.compile(rf'ALTER\s+TABLE\s+({NAME})\s+ADD\s+(?:COLUMN\s+)?({NAME})\s+', re.I)
DROP_TABLE = re.compile(rf'DROP\s+TABLE\s+({NAME})', re.I)
DROP_COLUMN = re.compile(rf'ALTER\s+TABLE\s+({NAME})\s+DROP\s+COLUMN\s+({NAME})', re.I)
OTHER_DDL = re.compile(rf'(?:CREATE\s+(?:UNIQUE\s+)?INDEX|CREATE\s+(?:VIEW|TRIGGER)|'
                       rf'DROP\s+(?:INDEX|VIEW|TRIGGER))\s+(?:IF\s+(?:NOT\s+)?EXISTS\s+)?'
                       rf'({NAME})(?=\s|$)', re.I)


class Step(NamedTuple):
    forward: tuple
    inverse: tuple
    tables: tuple
    columns: tuple
    zero_use: tuple


def require(condition, reason):
    if not condition:
        raise ValueError('schema_down_source_' + reason)


def unique_pairs(items):
    result = dict(items)
    require(len(items) == len(result), 'duplicate_guard_key')
    return result


def read_text(path):
    require(path.is_file() and not path.is_symlink() and path.stat().st_size <= MAX_INPUT, 'file')
    return path.read_bytes().decode('utf-8')


def first_source_version(store):
    down = store / 'migrations-down'
    require(not down.is_symlink(), 'directory')
    version = read_text(down / FIRST_VERSION_FILE)
    require(re.fullmatch(r'[1-9][0-9]*\n', version), 'first_version')
    return int(version)


def load(store, pending):
    """Read only migration data from the supplied SQLite store source tree."""
    down = store / 'migrations-down'
    require(not down.is_symlink() and not (store / 'migrations').is_symlink(), 'directory')
    records = {}
    for version, checksum in pending:
        paths = list((store / 'migrations').glob(f'{version:04d}_*.sql'))
        require(len(paths) == 1 and re.fullmatch(r'[0-9]{4,}_[a-z0-9_]+\.sql', paths[0].name), 'forward_file')
        forward = paths[0]
        stem = forward.stem
        require(read_text(down / (stem + '.sha384')) == checksum + '\n', 'pin')
        inverse = read_text(down / (stem + '.down.sql'))
        guards = down / (stem + '.guards.json')
        records[str(version)] = {
            'forward': read_text(forward),
            'inverse': inverse,
            'guards': (json.loads(read_text(guards), object_pairs_hook=unique_pairs)
                       if guards.exists() or guards.is_symlink() else {}),
        }
    return records


def statements(script):
    """Split at SQLite statement boundaries, including CREATE TRIGGER bodies."""
    result = []
    start = 0
    for end, char in enumerate(script):
        if char == ';' and sqlite3.complete_statement(script[start:end + 1]):
            sql = script[COMMENTS.match(script, start).end():end].strip()
            if sql:
                result.append(sql)
            start = end + 1
    require(COMMENTS.fullmatch(script[start:]) and result, 'sql_statements')
    return tuple(result)


def ddl(statements, *, inverse):
    tables, columns = [], []
    for sql in statements:
        table = DROP_TABLE.fullmatch(sql) if inverse else CREATE_TABLE.match(sql)
        column = DROP_COLUMN.fullmatch(sql) if inverse else ADD_COLUMN.match(sql)
        if table:
            tables.append(table[1].lower())
        elif column:
            columns.append(tuple(name.lower() for name in column.groups()))
        else:
            require(OTHER_DDL.match(sql), 'ddl_only')
    return tuple(tables), tuple(columns)


def identifier(name):
    return type(name) is str and re.fullmatch(NAME, name) and not name.startswith('sqlite_')


def parse(records, pending):
    require(type(records) is dict and set(records) == {str(version) for version, _ in pending}, 'inventory')
    require(len(json.dumps(records)) <= MAX_INPUT, 'size')
    result = {}
    for version, checksum in pending:
        record = records[str(version)]
        require(type(record) is dict and set(record) == {'forward', 'inverse', 'guards'}, 'record')
        forward, inverse = record['forward'], record['inverse']
        require(type(forward) is str and type(inverse) is str, 'sql_type')
        require(hashlib.sha384(forward.encode('utf-8')).hexdigest() == checksum, 'pin')
        forward, inverse = statements(forward), statements(inverse)
        tables, columns = ddl(forward, inverse=False)
        drops, drop_columns = ddl(inverse, inverse=True)
        require(all(identifier(name) for name in tables) and
                all(identifier(name) for pair in columns for name in pair), 'identifier')
        guards = record['guards']
        require(type(guards) is dict and not set(guards) - {'must_be_empty', 'must_be_null', 'zero_use'}
                and all(type(value) is list for value in guards.values()), 'guards')
        require(sorted(tables) == sorted(drops) == sorted(set(tables)) and
                sorted(columns) == sorted(drop_columns) == sorted(set(columns)), 'inverse_targets')
        require(all(type(name) is str for name in guards.get('must_be_empty', [])) and
                sorted(guards.get('must_be_empty', [])) == sorted(tables) and
                all(type(pair) is list and len(pair) == 2 and all(type(name) is str for name in pair)
                    for pair in guards.get('must_be_null', [])) and
                sorted(guards.get('must_be_null', [])) == sorted([list(pair) for pair in columns]), 'guard_targets')
        queries = guards.get('zero_use', [])
        require(all(type(sql) is str and re.match(r'\s*SELECT\b', sql, re.I) for sql in queries), 'guard_query')
        result[version] = Step(forward, inverse, drops, columns, tuple(queries))
    return result


READ_ACTIONS = {sqlite3.SQLITE_READ, sqlite3.SQLITE_SELECT, sqlite3.SQLITE_FUNCTION, sqlite3.SQLITE_RECURSIVE}
DDL_ACTIONS = {
    sqlite3.SQLITE_CREATE_TABLE, sqlite3.SQLITE_CREATE_INDEX, sqlite3.SQLITE_CREATE_TRIGGER,
    sqlite3.SQLITE_CREATE_VIEW, sqlite3.SQLITE_DROP_TABLE, sqlite3.SQLITE_DROP_INDEX,
    sqlite3.SQLITE_DROP_TRIGGER, sqlite3.SQLITE_DROP_VIEW, sqlite3.SQLITE_ALTER_TABLE, sqlite3.SQLITE_REINDEX,
}
CATALOG = {'sqlite_master', 'sqlite_temp_master', 'sqlite_schema', 'sqlite_temp_schema'}


@contextmanager
def restricted(db, drop=None, *, read_only=False):
    def authorize(action, first, second, database, trigger):
        if action in READ_ACTIONS and not (action == sqlite3.SQLITE_FUNCTION and second == 'load_extension'):
            return sqlite3.SQLITE_OK
        if not read_only and trigger is None:
            if second == '_sqlx_migrations':
                if action == sqlite3.SQLITE_CREATE_TRIGGER:
                    return sqlite3.SQLITE_DENY
                # SQLite reserves this prefix for the indexes it builds from table constraints.
                if action == sqlite3.SQLITE_CREATE_INDEX and not first.startswith('sqlite_autoindex_'):
                    return sqlite3.SQLITE_DENY
            if action in DDL_ACTIONS:
                return sqlite3.SQLITE_OK
            if action in (sqlite3.SQLITE_INSERT, sqlite3.SQLITE_UPDATE, sqlite3.SQLITE_DELETE) and first in CATALOG:
                return sqlite3.SQLITE_OK
            if (action == sqlite3.SQLITE_DELETE and drop
                    and first.casefold() in (drop, 'sqlite_sequence', 'sqlite_stat1', 'sqlite_stat4')):
                return sqlite3.SQLITE_OK
        return sqlite3.SQLITE_DENY

    db.set_authorizer(authorize)
    try:
        yield
    finally:
        db.set_authorizer(None)


def run_ddl(db, sql):
    drop = DROP_TABLE.fullmatch(sql)
    with restricted(db, drop[1].lower() if drop else None):
        db.execute(sql)


def history_used(db, sql):
    with restricted(db, read_only=True):
        return db.execute(sql).fetchone() is not None


def objects(db):
    return db.execute('SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name').fetchall()


def rehearse(old_objects, steps):
    """Derive each expected live schema and prove each inverse on an empty schema copy."""
    with closing(sqlite3.connect(':memory:', cached_statements=0)) as db:
        deadline = time.monotonic() + 10
        db.set_progress_handler(lambda: int(time.monotonic() >= deadline), 1000)
        db.execute('PRAGMA foreign_keys=ON')
        # Internal tables and automatic indexes are recreated by SQLite.
        for kind in ('table', 'index', 'view', 'trigger'):
            for row_kind, name, _, sql in old_objects:
                if row_kind == kind and sql and not name.startswith('sqlite_'):
                    run_ddl(db, sql)
        require(objects(db) == old_objects, 'checkpoint_schema_copy')
        positions = {name: (version, offset) for version, step in steps.items()
                      for offset, name in enumerate(step.tables)}
        expected = {}
        for version, step in steps.items():
            previous = objects(db)
            db.execute('SAVEPOINT forward')
            for sql in step.forward:
                run_ddl(db, sql)
            expected[version] = objects(db)
            require(expected[version] != previous, 'forward_schema_unchanged')
            for name in step.tables:
                for ref in db.execute(f'PRAGMA foreign_key_list("{name}")'):
                    parent = ref[2].lower()
                    if parent in positions and parent != name:
                        require(positions[parent][0] < version or
                                version == positions[parent][0] and positions[name][1] < positions[parent][1],
                                'drop_order')
            for name, column in step.columns:
                info = {row[1].lower(): row for row in db.execute(f'PRAGMA table_xinfo("{name}")')}
                require(column in info and info[column][3] == info[column][6] == 0, 'nullable_added_column')
            for sql in step.zero_use:
                with restricted(db, read_only=True):
                    db.execute('EXPLAIN ' + sql)
            db.execute('SAVEPOINT inverse')
            for sql in step.inverse:
                run_ddl(db, sql)
            require(objects(db) == previous, 'round_trip')
            db.execute('ROLLBACK TO inverse')
            db.execute('RELEASE inverse')
            db.execute('RELEASE forward')
        return expected
