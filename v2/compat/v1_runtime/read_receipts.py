"""Observe committed WhatsApp group consumption in the adapter background."""
import argparse
from collections import defaultdict
from contextlib import closing
import http.client
import os
from pathlib import Path
import sqlite3
import sys
import threading
import time

from . import config
from .read_receipt_proofs import LOOKBACK, collect, readonly, uuid_id, verify_routed_sequences
from .read_receipt_transport import GROUP_ID, MAX_INPUTS, Transport

POLL_S = 5
CONFIG_POLL_S = 30
ENV = 'ORKESTR_V2_WA_READ_RECEIPTS_CONFIG'
DEFAULT_CONFIG = '/etc/orkestr-wa-seen/read-receipts.json'
RETRY_S = {'rate_limited': 5, 'unavailable': 30, 'uncertain': 30, 'unconsumed': 60}
REQUIRED = {'core_db', 'transport_db', 'relay_db', 'watch_db', 'worker_socket', 'worker_env', 'adapter_config'}
OPTIONAL = {'v1_threads_db'}


def load(path, *, missing_ok=False):
    try:
        values = config.private_json(path, owner_uid=0)
    except FileNotFoundError:
        if missing_ok:
            return None
        raise
    except RecursionError:
        raise ValueError('read_receipts_config_shape') from None
    if not REQUIRED <= values.keys() <= REQUIRED | OPTIONAL:
        raise ValueError('read_receipts_config_fields')
    paths = {key: Path(value) for key, value in values.items()}
    if any(not path.is_absolute() or '..' in path.parts for path in paths.values()):
        raise ValueError('read_receipts_config_paths')
    config.private_directory(paths['watch_db'].parent)
    return paths


def record_read(settings, conversation, sequences, *, now=time.time):
    """Record exact Core sequences after a trusted reader actually read them."""
    if (not uuid_id(conversation) or not 1 <= len(sequences) <= MAX_INPUTS
            or any(type(seq) is not int or not 0 < seq < 2**63 for seq in sequences)):
        raise ValueError('invalid_read_receipt_sequences')
    adapter = config.private_json(settings['adapter_config'])
    matches = list(group_bindings(adapter, conversation))
    if len(matches) != 1:
        raise ValueError('no_unique_group_binding')
    binding, = matches
    if binding.get('ledger_path'):
        ledger = Path(binding['ledger_path'])
    else:
        ledger = Path(config.private_directory(adapter['ledger_dir'])) / (binding['remote_thread_id'] + '.sqlite3')
    verify_routed_sequences(settings, binding, ledger, sequences)
    at = int(now())
    with closing(sqlite3.connect(settings['watch_db'], timeout=1)) as db, db:
        db.execute('''CREATE TABLE IF NOT EXISTS watcher_reads (
            conversation TEXT NOT NULL, seq INTEGER NOT NULL, read_at INTEGER NOT NULL,
            PRIMARY KEY(conversation, seq)) WITHOUT ROWID''')
        db.execute('DELETE FROM watcher_reads WHERE read_at<?', (at - int(LOOKBACK.total_seconds()),))
        db.executemany('INSERT OR IGNORE INTO watcher_reads VALUES (?,?,?)',
                       ((conversation, seq, at) for seq in sequences))


def recorded_reads(path):
    if not path.exists():
        return {}
    by_conversation = defaultdict(set)
    with closing(readonly(path)) as db:
        # A first writer may have created the file but not yet committed the table.
        if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='watcher_reads'").fetchone():
            return {}
        for conversation, seq in db.execute('SELECT conversation, seq FROM watcher_reads WHERE read_at>=?',
                                            (int(time.time() - LOOKBACK.total_seconds()),)):
            by_conversation[conversation].add(seq)
    return by_conversation


class Receipts:
    """Coalesce proof sets and back off independently of any dispatch thread."""
    def __init__(self):
        self.attempted = {}

    def send(self, transport, proofs, *, now=time.monotonic, allowed=lambda chat: True):
        self.attempted = {chat: entry for chat, entry in self.attempted.items() if chat in proofs}
        order = sorted(proofs, key=lambda chat: self.attempted.get(chat, ((), -1, 0))[1])
        due = []
        for chat in order:
            proof = proofs[chat]
            previous = self.attempted.get(chat)
            if not previous or now() >= previous[2] or (proof != previous[0] and now() - previous[1] >= POLL_S):
                due.append(chat)
        for chat in due[:8]:
            if not allowed(chat):
                continue
            proof = proofs[chat]
            at = now()
            try:
                status = transport.seen(chat, consumed=proof)
            except (OSError, ValueError, http.client.HTTPException):
                status = 'unavailable'
            self.attempted[chat] = (proof, at, at + RETRY_S.get(status, float('inf')))


def observe(stop, registry, settings, receipts, confirmed, client):
    values = registry.receipt_bindings()
    proofs = collect(settings, values, recorded_reads(settings['watch_db']), confirmed)
    # Recheck paused/revoked/opted-out adapter bindings before worker I/O.
    adapter_chats = {b.config['chat_id']: b for b in values if b.state == 'enabled'}

    def allowed(chat):
        if stop.is_set():
            return False
        current = tuple(b for b in registry.receipt_bindings() if b.config['chat_id'] == chat and b.state == 'enabled')
        original = adapter_chats.get(chat)
        if original is None:
            return not current
        return current == (original,) and original.config['read_receipts']

    receipts.send(client, proofs, allowed=allowed)


def run(stop, registry, path):
    settings = None
    next_check = 0
    invalid = False
    last_error = None
    while not stop.is_set():
        if time.monotonic() >= next_check:
            next_check = time.monotonic() + CONFIG_POLL_S
            try:
                current = load(path, missing_ok=True)
                invalid = False
            except (OSError, ValueError, TypeError):
                current = None
                if not invalid:
                    print('orkestr-v2-wa-adapter read_receipts_config_invalid', file=sys.stderr, flush=True)
                invalid = True
            if current != settings:
                settings = current
                if settings is not None:
                    receipts, confirmed, client = Receipts(), set(), Transport(settings)
                last_error = None
        delay = CONFIG_POLL_S
        if settings is not None:
            try:
                observe(stop, registry, settings, receipts, confirmed, client)
                last_error = None
            except (OSError, sqlite3.Error, ValueError) as error:
                if type(error) != last_error:
                    print('orkestr-v2-wa-adapter read_receipts_observation_failed', file=sys.stderr, flush=True)
                    last_error = type(error)
            delay = POLL_S
        stop.wait(min(delay, max(0, next_check - time.monotonic())))


def start(stop, registry):
    path = os.environ.get(ENV, DEFAULT_CONFIG)
    observer = threading.Thread(target=run, args=(stop, registry, path), daemon=True, name='wa-read-receipts')
    observer.start()
    return observer


def group_bindings(adapter, conversation):
    if 'bindings_dir' not in adapter:
        value = config.pilot_binding(adapter)
        if value['conversation_id'] == conversation and GROUP_ID.fullmatch(value['chat_id']):
            yield value
        return
    service = Path(config.private_directory(adapter['bindings_dir']))
    for path in service.glob('*.json'):
        if not uuid_id(path.stem):
            continue
        try:
            document = config.private_json(path)
            if document.get('conversation_id') != conversation:
                continue
            value = config.binding(document, adapter['expected_owner'])
        except (OSError, ValueError, TypeError, KeyError):
            continue
        if value['remote_thread_id'] == path.stem and GROUP_ID.fullmatch(value['chat_id']):
            yield value


def manual_group(settings, target):
    if GROUP_ID.fullmatch(target):
        return target
    adapter = config.private_json(settings['adapter_config'])
    service = Path(config.private_directory(adapter['bindings_dir']))
    matches = []
    for path in service.glob('*.json'):
        if not uuid_id(path.stem):
            continue
        value = config.binding(config.private_json(path), adapter['expected_owner'])
        if (value['enabled'] and not value['revoked'] and value['conversation_id'] == target
                and GROUP_ID.fullmatch(value['chat_id'])):
            matches.append(value['chat_id'])
    if len(matches) != 1:
        raise ValueError('no_unique_active_binding')
    return matches[0]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--config', required=True)
    commands = parser.add_subparsers(dest='command', required=True)
    record = commands.add_parser('record', help='record Core sequences read by a trusted watcher')
    record.add_argument('conversation')
    record.add_argument('sequences', nargs='+', type=int)
    manual = commands.add_parser('manual', help='operator acknowledgement for the entire group')
    manual.add_argument('target', help='group ID or V2 conversation UUID')
    args = parser.parse_args(argv)
    if os.geteuid() != 0:
        parser.exit(1, 'read receipts CLI requires root\n')
    try:
        settings = load(args.config)
        if args.command == 'record':
            record_read(settings, args.conversation, args.sequences)
            return 0
        status = Transport(settings).seen(manual_group(settings, args.target), operator=True)
        print(status)
        return 0 if status in ('seen', 'unread:0') else 1
    except (OSError, ValueError, TypeError, KeyError, sqlite3.Error, http.client.HTTPException):
        parser.exit(1, 'read receipts operation failed\n')


if __name__ == '__main__':
    sys.exit(main())
