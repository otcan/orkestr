"""Generate and validate the SQLx pins shipped with reviewed SQLite down steps."""
import argparse
from contextlib import closing
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import sqlite3
import sys
import time

STORE = Path(__file__).resolve().parents[1] / 'crates/store-sqlite'
STEM = r'([0-9]{4,})_[a-z0-9_]+'
FORWARD = re.compile(STEM + r'\.sql')
COMPANION = re.compile(STEM + r'\.(down\.sql|sha384|guards\.json)')
SPEC = importlib.util.spec_from_file_location('schema_down_source', Path(__file__).with_name('schema_down_source.py'))
READER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(READER)


def migration_version(match):
    version = int(match[1])
    if match[1] != f'{version:04d}':
        raise ValueError(f'noncanonical migration version in {match[0]}')
    return version


def forward_files(store):
    files = {}
    for path in sorted((store / 'migrations').glob('*.sql')):
        match = FORWARD.fullmatch(path.name)
        if not match or path.is_symlink() or not path.is_file():
            raise ValueError(f'invalid migration file {path.name}')
        version = migration_version(match)
        if version in files:
            raise ValueError(f'duplicate migration version {version:04d}')
        files[version] = path
    if not files:
        raise ValueError('no forward migrations found')
    return files


def pin(path):
    return hashlib.sha384(path.read_bytes()).hexdigest()


def generate(store, names):
    files = {path.name: path for path in forward_files(store).values()}
    invalid = set(names) - files.keys()
    if invalid:
        raise ValueError('unknown forward migrations ' + ', '.join(sorted(invalid)))
    down = store / 'migrations-down'
    pins = {}
    for name in sorted(set(names)):
        stem = files[name].stem
        inverse, target = down / (stem + '.down.sql'), down / (stem + '.sha384')
        if inverse.is_symlink() or not inverse.is_file() or target.is_symlink():
            raise ValueError(f'{stem} requires a regular reviewed down file and pin path')
        pins[name] = pin(files[name])
        target.write_bytes((pins[name] + '\n').encode('ascii'))
    return json.dumps(pins, indent=2) + '\n'


def rehearse(files, first, steps):
    def authorize(action, first_arg, second_arg, database, trigger):
        if (action in (sqlite3.SQLITE_ATTACH, sqlite3.SQLITE_DETACH, sqlite3.SQLITE_CREATE_VTABLE)
                or (action == sqlite3.SQLITE_PRAGMA
                    and first_arg.casefold() not in {'defer_foreign_keys', 'foreign_key_check', 'quick_check'})
                or (action == sqlite3.SQLITE_FUNCTION and second_arg == 'load_extension')):
            return sqlite3.SQLITE_DENY
        return sqlite3.SQLITE_OK

    with closing(sqlite3.connect(':memory:', cached_statements=0)) as db:
        db.execute('PRAGMA foreign_keys=ON')
        db.execute("""CREATE TABLE _sqlx_migrations (
            version BIGINT PRIMARY KEY,
            description TEXT NOT NULL,
            installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
            success BOOLEAN NOT NULL,
            checksum BLOB NOT NULL,
            execution_time BIGINT NOT NULL
        )""")
        db.set_authorizer(authorize)
        deadline = time.monotonic() + 10
        db.set_progress_handler(lambda: int(time.monotonic() >= deadline), 1000)
        last = max(steps)
        for version, forward in sorted(files.items()):
            if version >= first or version > last:
                break
            if version in steps:
                READER.rehearse(READER.objects(db), {version: steps[version]})
            db.executescript(forward.read_bytes().decode('utf-8'))
        covered = {version: step for version, step in steps.items() if version >= first}
        if covered:
            READER.rehearse(READER.objects(db), covered)


def check(store):
    files = forward_files(store)
    down = store / 'migrations-down'
    if down.is_symlink() or not down.is_dir():
        raise ValueError('migrations-down must be a regular directory')
    first = READER.first_source_version(store)
    companions = {}
    errors = []
    for path in sorted(down.iterdir()):
        if path.name in {'README.md', READER.FIRST_VERSION_FILE}:
            continue
        match = COMPANION.fullmatch(path.name)
        if not match or path.is_symlink() or not path.is_file():
            errors.append(f'invalid companion file {path.name}')
            continue
        version = migration_version(match)
        forward = files.get(version)
        if forward is None or path.name != forward.stem + '.' + match[2]:
            errors.append(f'{path.name} has no exact forward migration match')
            continue
        companions.setdefault(version, {})[match[2]] = path

    legacy, steps = [], {}
    for version, forward in sorted(files.items()):
        group = companions.get(version, {})
        if version < first and not group:
            legacy.append(version)
            continue
        missing = {'down.sql', 'sha384'} - group.keys()
        if missing:
            errors.append(f'{forward.name} missing {", ".join(sorted(missing))}')
            continue
        checksum = pin(forward)
        if group['sha384'].read_bytes() != (checksum + '\n').encode('ascii'):
            errors.append(f'{group["sha384"].name} does not match the SHA-384 of {forward.name}')
            continue
        try:
            pending = [(version, checksum)]
            steps.update(READER.parse(READER.load(store, pending), pending))
        except (OSError, ValueError) as error:
            errors.append(f'{forward.name}: {error}')
    if steps and not errors:
        try:
            rehearse(files, first, steps)
        except (OSError, ValueError, sqlite3.Error) as error:
            errors.append(f'reviewed down-step rehearsal: {error}')
    return legacy, errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest='command', required=True)
    commands.add_parser('check', help='validate the checked-in rollback inventory')
    generate_command = commands.add_parser('generate', help='write pins and print their pin table')
    generate_command.add_argument('migrations', nargs='+', metavar='NNNN_name.sql')
    args = parser.parse_args()
    try:
        if args.command == 'generate':
            print(generate(STORE, args.migrations), end='')
            return 0
        legacy, errors = check(STORE)
    except (OSError, ValueError) as error:
        print(f'error: {error}', file=sys.stderr)
        return 1
    if legacy:
        print(f'warning: {len(legacy)} legacy migrations have no source down step', file=sys.stderr)
    for error in errors:
        print(f'error: {error}', file=sys.stderr)
    return int(bool(errors))


if __name__ == '__main__':
    sys.exit(main())
