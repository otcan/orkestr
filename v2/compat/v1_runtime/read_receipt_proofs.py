"""Match sender relay receipts to committed Core input or watcher evidence."""
from collections import defaultdict
from contextlib import closing
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import sqlite3
import uuid

from .read_receipt_transport import GROUP_ID, MAX_INPUTS, inbound_id

RECENT_INPUTS = 4096
LOOKBACK = timedelta(days=7)

CORE_INPUT = """
SELECT m.sequence, i.state,
       EXISTS (
         SELECT 1 FROM production_runs r
         WHERE r.owner_id=m.owner_id AND r.conversation_id=m.conversation_id
           AND r.role IN ('deep','fast')
           AND ((i.state='consumed' AND r.id=i.admitted_run_id) OR (r.message_id=m.id AND r.event_id=e.id))
           AND EXISTS (
             SELECT 1 FROM production_observations o WHERE o.run_id=r.id
               AND o.kind IN ('started','completed_proposal')
           )
       ) AS dispatched,
       EXISTS (
         SELECT 1 FROM production_steering s
         WHERE s.message_id=m.id AND s.event_id=e.id AND s.owner_id=m.owner_id
           AND s.conversation_id=m.conversation_id AND s.state='acknowledged'
       ) AS steered,
       EXISTS (
         SELECT 1 FROM owner_input_retirements a
         JOIN production_runs r ON r.message_id=a.message_id AND r.event_id=a.event_id
           AND r.owner_id=a.owner_id AND r.conversation_id=a.conversation_id
         JOIN production_acceptances t ON t.run_id=r.id AND t.owner_id=r.owner_id
           AND t.conversation_id=r.conversation_id
         WHERE a.message_id=m.id AND a.event_id=e.id
           AND a.owner_id=m.owner_id AND a.conversation_id=m.conversation_id
           AND r.state='succeeded'
       ) AS retired_answered
FROM messages m
JOIN events e ON e.message_id=m.id AND e.conversation_id=m.conversation_id
  AND e.owner_id=m.owner_id AND e.kind='message_accepted'
LEFT JOIN reasoning_inbox i ON i.message_id=m.id AND i.event_id=e.id
  AND i.conversation_id=m.conversation_id
WHERE m.conversation_id=? AND m.id=? AND e.id=? AND m.actor_kind='owner'
"""


def uuid_id(value):
    try:
        return isinstance(value, str) and str(uuid.UUID(value)) == value
    except ValueError:
        return False


def readonly(path):
    return sqlite3.connect(path.as_uri() + '?mode=ro', uri=True, timeout=1)


def exact_input(core, conversation, data, read_sequences):
    """The intake tuple links the public message to the exact Core input."""
    attempts = [data.get('intake')]
    for key in ('steer', 'steered'):
        if isinstance(data.get(key), dict):
            attempts.append(data[key].get('receipt'))
    history = [*(data.get('readmissions') or ()), data.get('readmitted')]
    attempts.extend(old.get('previous') for old in history if isinstance(old, dict))
    for attempt in attempts:
        if not attempt or not uuid_id(attempt.get('message_id')) or not uuid_id(attempt.get('event_id')):
            continue
        row = core.execute(CORE_INPUT, (conversation, attempt['message_id'], attempt['event_id'])).fetchone()
        if row is None:
            continue
        seq, state, dispatched, steered, retired_answered = row
        if seq in read_sequences or steered or dispatched or (state == 'retired' and retired_answered):
            return True
    return False


def ledger_input(core, ledger, binding, public_id, read_sequences):
    row = ledger.execute('SELECT data FROM inputs WHERE public_id=?', (public_id,)).fetchone()
    if row is None:
        return False
    data = json.loads(row[0])
    if not whatsapp_input(data, binding):
        return False
    # A committed adapter answer is evidence even when no Core run was needed.
    if (data.get('command') or {}).get('state') == 'answered':
        return True
    conversation = binding['conversation_id']
    if exact_input(core, conversation, data, read_sequences):
        return True
    if not data.get('absorbed_into'):
        return False
    head = ledger.execute('SELECT data FROM inputs WHERE remote_id=?', (data['absorbed_into'],)).fetchone()
    if head is None:
        return False
    head = json.loads(head[0])
    if not whatsapp_input(head, binding):
        return False
    remote = data['remote_id']
    if remote in (head.get('burst') or ()):
        return exact_input(core, conversation, head, read_sequences)
    # A release-held input was folded into only the continuation. Proof of the
    # stopped turn or its earlier reads cannot acknowledge this later message.
    carried = head.get('held_carry') or {}
    if remote in (carried.get('inputs') or ()) and carried.get('run_id') == (data.get('held_carry_of') or {}).get('run_id'):
        return exact_input(core, conversation, {'intake': head.get('intake')}, read_sequences)
    # Core can group a source before the adapter commits its own intake receipt.
    # The adapter's checked fold pins that exact Deep run on both ledger rows.
    group = head.get('deep_group') or {}
    run = group.get('run_id')
    if run and remote in (group.get('inputs') or ()) and run == (data.get('deep_group_of') or {}).get('run_id'):
        return started_group_run(core, binding, run)
    return False


def started_group_run(core, binding, run):
    return core.execute('''
        SELECT 1 FROM production_runs r JOIN production_observations o ON o.run_id=r.id
        WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND r.role='deep'
          AND o.kind IN ('started','completed_proposal') LIMIT 1
    ''', (run, binding['scope']['expected_owner'], binding['conversation_id'])).fetchone() is not None


def whatsapp_input(data, binding):
    return (not data.get('origin') and data.get('chat_id') == binding['chat_id']
            and data.get('public_thread_id') == binding['public_thread_id']
            and data.get('account_id') == binding['account_id']
            and (data.get('author') or {}).get('role') in (None, 'owner', 'member'))


def routes(relay, cutoff):
    return relay.execute('''
        SELECT g.chat_id, r.thread_id, r.id, r.message_id
        FROM routed r JOIN transport.group_input g ON g.id=r.id
        WHERE g.created_at>=? ORDER BY r.rowid DESC LIMIT ?
    ''', (cutoff, RECENT_INPUTS)).fetchall()


def v1_binding_allows(db, thread, chat):
    row = db.execute('SELECT data FROM orkestr_threads WHERE id=?', (thread,)).fetchone()
    if row is None:
        return False
    value = json.loads(row[0])
    binding = value.get('binding') or {}
    delegated = (binding.get('remoteRuntimeEnabled') is not False and binding.get('remoteRouterEnabled') is not False
                 and any(binding.get(key) for key in ('remoteThreadId', 'remoteRuntimeThreadId', 'delegatedThreadId')))
    return (binding.get('chatId') == chat and binding.get('enabled') is True
            and binding.get('read_receipts', True) is True and binding.get('routeEligible') is not False
            and not (value.get('retired') or value.get('lifecycleState') == 'retired'
                     or binding.get('retired') or binding.get('deprecated'))
            and not delegated)


def v1_proofs(relay, thread_store, cutoff, adapter_chats):
    if not thread_store or not relay.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='group_read_receipts'").fetchone():
        return {}
    proofs = defaultdict(list)
    with closing(readonly(thread_store)) as threads:
        rows = relay.execute('''
            SELECT g.chat_id, r.thread_id, r.id FROM group_read_receipts p
            JOIN routed r ON r.id=p.id AND r.thread_id=p.thread_id AND r.message_id=p.message_id
            JOIN transport.group_input g ON g.id=r.id AND g.chat_id=p.chat_id
            WHERE g.created_at>=? ORDER BY r.rowid DESC LIMIT ?
        ''', (cutoff, RECENT_INPUTS))
        allowed = {}
        for chat, thread, wa_id in rows:
            if chat in adapter_chats or not inbound_id(chat, wa_id):
                continue
            key = (thread, chat)
            if key not in allowed:
                allowed[key] = v1_binding_allows(threads, thread, chat)
            if allowed[key] and len(proofs[chat]) < MAX_INPUTS:
                proofs[chat].append(wa_id)
    return proofs


def adapter_proofs(core, by_route, routed, read_sequences, confirmed):
    grouped = defaultdict(list)
    for chat, thread, wa_id, public_id in routed:
        if (chat, thread) in by_route and inbound_id(chat, wa_id):
            grouped[chat, thread].append((wa_id, public_id))
    keys = set()
    proofs = {}
    for route, rows in grouped.items():
        binding, path = by_route[route]
        identity = (route, binding['conversation_id'], binding['remote_thread_id'])
        reads = read_sequences.get(binding['conversation_id'], ())
        consumed = []
        try:
            with closing(readonly(path)) as ledger:
                for wa_id, public_id in rows:
                    key = (identity, wa_id, public_id)
                    if key in confirmed or ledger_input(core, ledger, binding, public_id, reads):
                        keys.add(key)
                        consumed.append(wa_id)
                        if len(consumed) == MAX_INPUTS:
                            break
        except (OSError, sqlite3.Error, ValueError):
            continue  # Another binding's unavailable ledger cannot stop receipts.
        if consumed:
            proofs[route[0]] = consumed
    confirmed.intersection_update(keys)
    confirmed.update(keys)
    return proofs


def collect(settings, bindings, read_sequences, confirmed, *, now=None):
    cutoff = ((now or datetime.now(timezone.utc)) - LOOKBACK).isoformat(timespec='milliseconds').replace('+00:00', 'Z')
    adapter_chats = {b.config['chat_id'] for b in bindings if b.state == 'enabled'}
    by_route = {(b.config['chat_id'], b.config['public_thread_id']): (b.config, Path(b.ledger.path))
                for b in bindings if b.state == 'enabled' and b.config['read_receipts']
                and GROUP_ID.fullmatch(b.config['chat_id'])}
    proofs = {}
    with closing(readonly(settings['relay_db'])) as relay:
        relay.execute('ATTACH DATABASE ? AS transport', (settings['transport_db'].as_uri() + '?mode=ro',))
        if by_route:
            with closing(readonly(settings['core_db'])) as core:
                proofs = adapter_proofs(core, by_route, routes(relay, cutoff), read_sequences, confirmed)
        else:
            confirmed.clear()
        try:
            proofs.update(v1_proofs(relay, settings.get('v1_threads_db'), cutoff, adapter_chats))
        except (OSError, sqlite3.Error, ValueError):
            pass  # The optional local V1 store does not block the adapter route.
    return {chat: tuple(sorted(ids)) for chat, ids in proofs.items()}
