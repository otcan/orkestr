"""Observe committed WhatsApp group consumption in the adapter background."""
import argparse
from collections import defaultdict, OrderedDict
from contextlib import closing
from dataclasses import dataclass
import http.client
from itertools import islice
import os
from pathlib import Path
import sqlite3
import sys
import threading
import time

from . import config
from .read_receipt_proofs import LOOKBACK, RECENT_INPUTS, collect, readonly, uuid_id, verify_routed_sequences
from .read_receipt_transport import GROUP_ID, MAX_INPUTS, Transport

POLL_S = 5
CONFIG_POLL_S = 30
ENV = 'ORKESTR_V2_WA_READ_RECEIPTS_CONFIG'
DEFAULT_CONFIG = '/etc/orkestr-wa-seen/read-receipts.json'
BACKOFF_S = (30, 120, 600, 3600)
BACKOFF_STATUSES = {'unavailable', 'unread:0', 'uncertain'}
MAX_TRACKED_CHATS = 2 * RECENT_INPUTS  # One bounded batch from each proof source.
REQUIRED = {'core_db', 'transport_db', 'relay_db', 'watch_db', 'worker_socket', 'worker_env', 'adapter_config'}
OPTIONAL = {'v1_threads_db', 'only_chats'}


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
    paths = {key: Path(value) for key, value in values.items() if key != 'only_chats'}
    if any(not path.is_absolute() or '..' in path.parts for path in paths.values()):
        raise ValueError('read_receipts_config_paths')
    config.private_directory(paths['watch_db'].parent)
    if 'only_chats' in values:
        chats = values['only_chats']
        if not isinstance(chats, list) or not all(isinstance(chat, str) and GROUP_ID.fullmatch(chat) for chat in chats):
            raise ValueError('read_receipts_config_only_chats')
        paths['only_chats'] = frozenset(chats)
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


@dataclass(frozen=True)
class Attempt:
    evidence: frozenset[str]
    at: float
    retry_at: float
    failures: int


class Receipts:
    """Coalesce proof sets and back off independently of any dispatch thread."""
    def __init__(self):
        self.attempted = OrderedDict()

    def send(self, transport, proofs, *, now=time.monotonic, allowed=lambda chat: True, log_attempts=False):
        due = []
        at = now()
        for chat, proof in proofs.items():
            previous = self.attempted.get(chat)
            evidence = frozenset(proof)
            if previous is None:
                due.append((-1, chat, evidence, 0))
                continue
            # Keep state through temporary gaps in the proof journal and prefer
            # evicting chats that are absent from the current proof batch.
            self.attempted.move_to_end(chat)
            new_evidence = not evidence.issubset(previous.evidence)
            if at - previous.at >= POLL_S and (new_evidence or at >= previous.retry_at):
                due.append((previous.at, chat, evidence if new_evidence else previous.evidence,
                            0 if new_evidence else previous.failures))
        due.sort(key=lambda entry: entry[0])
        eligible = (entry for entry in due if allowed(entry[1]))
        for _, chat, evidence, failures in islice(eligible, 8):
            at = now()
            try:
                status = transport.seen(chat, consumed=proofs[chat])
            except (OSError, ValueError, http.client.HTTPException):
                status = 'unavailable'
            if log_attempts:
                print(f'orkestr-v2-wa-adapter read_receipts_attempt status={status}', file=sys.stderr, flush=True)
            delay = float('inf')  # Seen or blocked by an unproven unread tail.
            if status in BACKOFF_STATUSES:
                delay = BACKOFF_S[failures]
                failures = min(failures + 1, len(BACKOFF_S) - 1)
            elif status == 'rate_limited':
                delay = POLL_S
            self.attempted[chat] = Attempt(evidence, at, now() + delay, failures)
            self.attempted.move_to_end(chat)
            if len(self.attempted) > MAX_TRACKED_CHATS:
                self.attempted.popitem(last=False)


def observe(stop, registry, settings, receipts, confirmed, client):
    only_chats = settings.get('only_chats')
    values = registry.receipt_bindings()
    proofs = collect(settings, values, recorded_reads(settings['watch_db']), confirmed)
    # Recheck paused/revoked/opted-out adapter bindings before worker I/O.
    adapter_chats = {b.config['chat_id']: b for b in values if b.state == 'enabled'}

    def allowed(chat):
        if stop.is_set() or (only_chats is not None and chat not in only_chats):
            return False
        current = tuple(b for b in registry.receipt_bindings() if b.config['chat_id'] == chat and b.state == 'enabled')
        original = adapter_chats.get(chat)
        if original is None:
            return not current
        return current == (original,) and original.config['read_receipts']

    receipts.send(client, proofs, now=time.monotonic, allowed=allowed, log_attempts=bool(only_chats))


def run(stop, registry, path):
    receipts = Receipts()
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
                    confirmed, client = set(), Transport(settings)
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
        chat = manual_group(settings, args.target)
        only_chats = settings.get('only_chats')
        if only_chats is not None and chat not in only_chats:
            raise ValueError('read_receipts_chat_outside_allowlist')
        status = Transport(settings).seen(chat, operator=True)
        print(status)
        return 0 if status in ('seen', 'unread:0') else 1
    except (OSError, ValueError, TypeError, KeyError, sqlite3.Error, http.client.HTTPException):
        parser.exit(1, 'read receipts operation failed\n')


if __name__ == '__main__':
    sys.exit(main())
