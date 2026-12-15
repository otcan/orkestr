"""Offline receipt tests through the registry and on-disk fixture journals."""
from contextlib import closing, redirect_stderr
import io
import json
import os
from pathlib import Path
import sqlite3
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
import uuid

from v2.compat.v1_runtime import config, provisioning, read_receipts, read_receipt_proofs as proof
from v2.compat.v1_runtime.read_receipt_transport import Transport
from v2.compat.v1_runtime.registry import Registry
from v2.compat.v1_runtime.tests.test_ledger_server import OWNER, binding_doc, private_write

CHAT = '120000000001@g.us'
OTHER = '120000000002@g.us'
MID = str(uuid.UUID(int=2))
EID = str(uuid.UUID(int=3))
SEQUENCE = 42
WA = f'false_{CHAT}_owner_15550000001@lid'
WA2 = f'false_{CHAT}_member_15550000002@lid'
V1_WA = f'false_{OTHER}_member_15550000002@lid'


class ProofTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.settings = {key + '_db': self.root / (key + '.sqlite')
                         for key in ('core', 'relay', 'transport', 'watch', 'v1_threads')}
        self.settings.update(adapter_config=self.root / 'adapter.json', worker_socket=self.root / 'worker.sock',
                             worker_env=self.root / 'worker.env')
        private_write(self.settings['adapter_config'], {'expected_owner': OWNER, 'bindings_dir': str(self.root),
                                                        'ledger_dir': str(self.root)})
        self.doc = binding_doc(1, chat_id=CHAT)
        self.conversation = self.doc['conversation_id']
        self.binding_path = self.root / (self.doc['remote_thread_id'] + '.json')
        self.registry = Registry({'expected_owner': OWNER, 'bindings_dir': self.root, 'ledger_dir': self.root},
                                 lambda _: None, workers=False)
        self.load_binding()
        self.db('core', '''
          CREATE TABLE messages(id, owner_id, conversation_id, sequence, actor_kind);
          CREATE TABLE events(id, message_id, owner_id, conversation_id, kind);
          CREATE TABLE reasoning_inbox(message_id, event_id, conversation_id, state, admitted_run_id);
          CREATE TABLE production_runs(id, owner_id, conversation_id, role, message_id, event_id, state);
          CREATE TABLE production_observations(run_id, kind);
          CREATE TABLE production_steering(owner_id, conversation_id, message_id, event_id, state);
          CREATE TABLE owner_input_retirements(message_id, event_id, owner_id, conversation_id);
          CREATE TABLE production_acceptances(run_id, owner_id, conversation_id);
        ''')
        self.sql('core', 'INSERT INTO messages VALUES (?,?,?,?,?)', (MID, OWNER, self.conversation, SEQUENCE, 'owner'))
        self.sql('core', 'INSERT INTO events VALUES (?,?,?,?,?)', (EID, MID, OWNER, self.conversation, 'message_accepted'))
        self.sql('core', 'INSERT INTO reasoning_inbox VALUES (?,?,?,?,?)', (MID, EID, self.conversation, 'queued', None))
        self.db('relay', '''CREATE TABLE routed(id PRIMARY KEY, thread_id, message_id, completed);
            CREATE TABLE group_read_receipts(id PRIMARY KEY, chat_id, thread_id, message_id);''')
        self.db('transport', 'CREATE TABLE group_input(id PRIMARY KEY, chat_id, created_at);')
        self.db('v1_threads', 'CREATE TABLE orkestr_threads(id PRIMARY KEY, data);')
        self.confirmed = set()

    def load_binding(self, **overrides):
        private_write(self.binding_path, dict(self.doc, **overrides))
        self.registry.reload()
        self.binding = self.registry.get(self.doc['remote_thread_id'])

    def db(self, name, script):
        with closing(sqlite3.connect(self.settings[name + '_db'])) as db, db:
            db.executescript(script)

    def sql(self, name, statement, params=()):
        with closing(sqlite3.connect(self.settings[name + '_db'])) as db, db:
            return db.execute(statement, params).fetchall()

    def route(self, wa=WA, public='public-1', chat=CHAT, thread='thread-1'):
        self.sql('transport', "INSERT INTO group_input VALUES (?, ?, strftime('%Y-%m-%dT%H:%M:%fZ','now'))", (wa, chat))
        self.sql('relay', 'INSERT INTO routed VALUES (?,?,?,?)', (wa, thread, public, 0))

    def intake(self, public='public-1', role='owner', **extra):
        ledger = self.binding.ledger
        data, _ = ledger.enqueue({'publicMessageId': public, 'publicThreadId': 'thread-1', 'chatId': CHAT,
                                  'accountId': self.doc['account_id'], 'text': 'fixture'},
                                 {'role': role, 'id': role})
        data.update(extra)
        ledger.save(data)
        return data

    def collect(self):
        return proof.collect(self.settings, self.registry.receipt_bindings(),
                             read_receipts.recorded_reads(self.settings['watch_db']), self.confirmed)

    def reserve_run(self, state='consumed'):
        self.sql('core', 'UPDATE reasoning_inbox SET state=?, admitted_run_id=?', (state, 'run'))
        self.sql('core', 'INSERT INTO production_runs VALUES (?,?,?,?,?,?,?)',
                 ('run', OWNER, self.conversation, 'deep', MID, EID, 'starting'))

    def test_primary_relay_owner_requires_core_dispatch_not_arrival_claim_or_reservation(self):
        self.route()
        self.assertEqual(self.collect(), {})
        self.intake(intake={'message_id': MID, 'event_id': EID})
        self.assertEqual(self.collect(), {})
        self.sql('core', "UPDATE reasoning_inbox SET state='claimed'")
        self.assertEqual(self.collect(), {})
        self.reserve_run()
        self.assertEqual(self.collect(), {})
        self.sql('core', "INSERT INTO production_observations VALUES ('run','started')")
        self.assertEqual(self.collect(), {CHAT: (WA,)})

    def test_primary_relay_verified_member_and_silent_completed_proposal(self):
        self.route(WA2)
        self.intake(role='member', intake={'message_id': MID, 'event_id': EID})
        self.reserve_run()
        self.sql('core', "INSERT INTO production_observations VALUES ('run','completed_proposal')")
        self.assertEqual(self.collect(), {CHAT: (WA2,)})

    def test_retirement_requires_accepted_processing_and_answered_adapter_command_qualifies(self):
        self.route()
        self.intake(intake={'message_id': MID, 'event_id': EID})
        self.sql('core', "UPDATE reasoning_inbox SET state='retired'")
        self.sql('core', 'INSERT INTO owner_input_retirements VALUES (?,?,?,?)', (MID, EID, OWNER, self.conversation))
        self.assertEqual(self.collect(), {})
        self.sql('core', 'INSERT INTO production_runs VALUES (?,?,?,?,?,?,?)',
                 ('run', OWNER, self.conversation, 'fast', MID, EID, 'succeeded'))
        self.assertEqual(self.collect(), {})
        self.sql('core', 'INSERT INTO production_acceptances VALUES (?,?,?)', ('run', OWNER, self.conversation))
        self.assertEqual(self.collect(), {CHAT: (WA,)})
        self.route(WA2, 'public-2')
        self.intake('public-2', command={'state': 'queued'})
        self.assertEqual(self.collect(), {CHAT: (WA,)})
        self.intake('public-2', command={'state': 'answered'})
        self.assertEqual(self.collect(), {CHAT: tuple(sorted((WA, WA2)))})

    def test_steer_and_burst_require_durable_exact_proof(self):
        self.route()
        self.route(WA2, 'public-2')
        head = self.intake(steer={'receipt': {'message_id': MID, 'event_id': EID}})
        child = self.intake('public-2', absorbed_into=head['remote_id'])
        self.sql('core', 'INSERT INTO production_steering VALUES (?,?,?,?,?)', (OWNER, self.conversation, MID, EID, 'reserved'))
        self.assertEqual(self.collect(), {})
        self.sql('core', "UPDATE production_steering SET state='acknowledged'")
        self.assertEqual(self.collect(), {CHAT: (WA,)})
        head['burst'] = [child['remote_id']]
        self.binding.ledger.save(head)
        self.assertEqual(self.collect(), {CHAT: tuple(sorted((WA, WA2)))})

    def test_grouped_and_release_carried_inputs_require_their_actual_run(self):
        self.route()
        self.route(WA2, 'public-2')
        head = self.intake(intake={'message_id': MID, 'event_id': EID})
        child = self.intake('public-2', absorbed_into=head['remote_id'])
        self.reserve_run()
        head['deep_group'] = {'run_id': 'run', 'inputs': [child['remote_id']]}
        child['deep_group_of'] = {'run_id': 'run'}
        self.binding.ledger.save(head)
        self.binding.ledger.save(child)
        self.assertEqual(self.collect(), {})
        self.sql('core', "INSERT INTO production_observations VALUES ('run','started')")
        self.assertEqual(self.collect(), {CHAT: tuple(sorted((WA, WA2)))})
        self.confirmed.clear()
        del head['deep_group']
        head['held_carry'] = {'run_id': 'run', 'inputs': [child['remote_id']]}
        child['held_carry_of'] = {'run_id': 'run'}
        del child['deep_group_of']
        original = head.pop('intake')
        head['readmitted'] = {'previous': original}
        self.binding.ledger.save(head)
        self.binding.ledger.save(child)
        self.assertEqual(self.collect(), {CHAT: (WA,)})
        head['intake'] = original  # Only the continuation's current intake is consulted for its carry.
        self.binding.ledger.save(head)
        self.assertEqual(self.collect(), {CHAT: tuple(sorted((WA, WA2)))})

    def test_provisioning_without_override_enables_receipts(self):
        doc = binding_doc(2, chat_id=OTHER)
        result, _ = provisioning.create(self.registry, self.registry.service, doc['remote_thread_id'], doc)
        self.assertEqual(result, 200)
        self.assertTrue(self.registry.get(doc['remote_thread_id']).config['read_receipts'])

    def write_settings(self, path, **extra):
        private_write(path, {key: str(value) for key, value in self.settings.items()} | extra)

    def run_observer(self, steps, *, override=False, owner=0, status='seen'):
        default = self.root / 'read-receipts.json'
        alternate = self.root / 'override.json'
        elapsed = 0
        stop = threading.Event()
        original_lstat = Path.lstat
        stderr = io.StringIO()
        waits = []
        updates = iter(steps)

        def lstat(path, *args, **kwargs):
            info = original_lstat(path, *args, **kwargs)
            if path in (default, alternate):
                return SimpleNamespace(st_mode=info.st_mode, st_uid=owner)
            return info

        def wait(delay):
            nonlocal elapsed
            elapsed += delay
            waits.append(delay)
            update = next(updates, stop.set)
            update()

        self.assertEqual(read_receipts.DEFAULT_CONFIG, '/etc/orkestr-wa-seen/read-receipts.json')
        with (patch.dict(os.environ), patch.object(read_receipts, 'DEFAULT_CONFIG', str(default)),
              patch.object(Path, 'lstat', lstat), patch.object(stop, 'wait', side_effect=wait),
              patch.object(read_receipts, 'time', SimpleNamespace(monotonic=lambda: elapsed, time=time.time)),
              patch.object(read_receipts, 'Transport') as transport,
              patch.object(read_receipts, 'collect', wraps=proof.collect) as collect,
              patch.object(threading, 'excepthook') as crashed, redirect_stderr(stderr)):
            transport.return_value.seen.return_value = status
            os.environ.pop(read_receipts.ENV, None)
            if override:
                os.environ[read_receipts.ENV] = str(alternate)
            observer = read_receipts.start(stop, self.registry)
            observer.join(2)
            stop.set()
            self.assertFalse(observer.is_alive())
            crashed.assert_not_called()
        return waits, stderr.getvalue(), transport, collect

    def test_missing_default_is_inert_and_silent(self):
        waits, stderr, transport, collect = self.run_observer([lambda: None])
        self.assertEqual(waits, [30, 30])
        self.assertEqual(stderr, '')
        transport.assert_not_called()
        collect.assert_not_called()

    def test_default_appears_then_disappears_or_becomes_invalid(self):
        self.route()
        self.intake(intake={'message_id': MID, 'event_id': EID})
        read_receipts.record_read(self.settings, self.conversation, [SEQUENCE])
        path = self.root / 'read-receipts.json'
        for invalidate in (path.unlink, lambda: path.chmod(0o622)):
            with self.subTest(invalidate=invalidate):
                waits, stderr, transport, collect = self.run_observer(
                    [lambda: self.write_settings(path), invalidate, *([lambda: None] * 5)],
                )
                self.assertEqual(waits, [30, *([5] * 6), 30])
                transport.assert_called_once_with(self.settings)
                transport.return_value.seen.assert_called_once_with(CHAT, consumed=(WA,))
                self.assertEqual(collect.call_count, 6)
                self.assertEqual(bool(stderr), path.exists())
                path.unlink(missing_ok=True)

    def test_invalid_settings_are_inert_and_log_one_fixed_warning(self):
        path = self.root / 'read-receipts.json'
        for owner in (0, 123):
            with self.subTest(owner=owner):
                if owner == 0:
                    path.write_text('invalid settings contents')
                    path.chmod(0o600)
                else:
                    self.write_settings(path)
                waits, stderr, transport, collect = self.run_observer([lambda: None], owner=owner)
                self.assertEqual(waits, [30, 30])
                self.assertEqual(stderr, 'orkestr-v2-wa-adapter read_receipts_config_invalid\n')
                transport.assert_not_called()
                collect.assert_not_called()

    def test_config_reload_keeps_unchanged_unconsumed_proof_suppressed(self):
        self.route()
        self.intake(command={'state': 'answered'})
        path = self.root / 'read-receipts.json'
        self.write_settings(path, only_chats=[CHAT])
        steps = [path.unlink, *([lambda: None] * 5), lambda: self.write_settings(path, only_chats=[CHAT])]
        _, stderr, client, _ = self.run_observer(steps, status='unconsumed')
        self.assertEqual(client.call_count, 2)
        client.return_value.seen.assert_called_once_with(CHAT, consumed=(WA,))
        self.assertEqual(stderr.count('read_receipts_attempt status=unconsumed'), 1)

    def test_override_uses_only_selected_path_and_respects_binding_opt_out(self):
        self.route()
        self.intake(intake={'message_id': MID, 'event_id': EID})
        read_receipts.record_read(self.settings, self.conversation, [SEQUENCE])
        self.write_settings(self.root / 'read-receipts.json')
        waits, stderr, transport, collect = self.run_observer([], override=True)
        self.assertEqual(waits, [30])
        self.assertEqual(stderr, '')
        transport.assert_not_called()
        collect.assert_not_called()
        self.write_settings(self.root / 'override.json')
        self.load_binding(read_receipts=False)
        waits, stderr, transport, collect = self.run_observer([self.load_binding], override=True)
        self.assertEqual(waits, [5, 5])
        self.assertEqual(stderr, '')
        self.assertEqual(collect.call_count, 2)
        transport.return_value.seen.assert_called_once_with(CHAT, consumed=(WA,))

    def test_only_chats_filters_both_proof_sources_before_the_query_limit(self):
        self.route()
        self.intake(command={'state': 'answered'})
        self.route(V1_WA, 'v1-message', OTHER, 'local-v1')
        self.sql('relay', 'INSERT INTO group_read_receipts VALUES (?,?,?,?)', (V1_WA, OTHER, 'local-v1', 'v1-message'))
        self.sql('v1_threads', 'INSERT INTO orkestr_threads VALUES (?,?)',
                 ('local-v1', json.dumps({'binding': {'chatId': OTHER, 'enabled': True}})))
        path = self.root / 'read-receipts.json'
        self.assertEqual(self.collect(), {CHAT: (WA,), OTHER: (V1_WA,)})
        self.write_settings(path)
        _, _, client, _ = self.run_observer([])
        self.assertEqual({call.args[0] for call in client.return_value.seen.call_args_list}, {CHAT, OTHER})
        self.write_settings(path, only_chats=[])
        _, _, client, _ = self.run_observer([])
        client.assert_called_once_with(self.settings | {'only_chats': frozenset()})
        client.return_value.seen.assert_not_called()
        self.settings['only_chats'] = frozenset()
        self.assertEqual(self.collect(), {})
        del self.settings['only_chats']
        with patch.object(proof, 'RECENT_INPUTS', 1):
            self.write_settings(path, only_chats=[CHAT])
            _, stderr, client, _ = self.run_observer([])
            client.return_value.seen.assert_called_once_with(CHAT, consumed=(WA,))
            self.assertIn('read_receipts_attempt status=seen', stderr)
            newer = f'false_{CHAT}_newer'
            self.route(newer, 'public-newer')
            self.sql('relay', 'INSERT INTO group_read_receipts VALUES (?,?,?,?)',
                     (newer, CHAT, 'thread-1', 'public-newer'))
            self.write_settings(path, only_chats=[OTHER])
            _, _, client, _ = self.run_observer([])
            client.return_value.seen.assert_called_once_with(OTHER, consumed=(V1_WA,))

    def test_only_chats_rejects_malformed_config(self):
        path = self.root / 'read-receipts.json'
        for value in (None, CHAT, {}, [17], ['15550000001@c.us'], [CHAT + '\n'],
                      ['١٢٠٠@g.us'], ['1200--42@g.us'], [CHAT, 'invalid']):
            with self.subTest(value=value):
                self.write_settings(path, only_chats=value)
                waits, stderr, client, collect = self.run_observer([])
                self.assertEqual(waits, [30])
                self.assertIn('read_receipts_config_invalid', stderr)
                client.assert_not_called()
                collect.assert_not_called()

    def test_allowlist_is_rechecked_before_io_and_applies_to_manual_command(self):
        for chats in (frozenset({CHAT}), frozenset()):
            with self.subTest(chats=chats):
                settings = self.settings | {'only_chats': chats}
                client = Mock()
                with patch.object(read_receipts, 'collect', return_value={OTHER: (V1_WA,)}):
                    read_receipts.observe(threading.Event(), self.registry, settings,
                                          read_receipts.Receipts(), set(), client)
                client.seen.assert_not_called()
                with (patch.object(read_receipts, 'os', Mock(geteuid=lambda: 0)),
                      patch.object(read_receipts, 'load', return_value=settings),
                      patch.object(read_receipts, 'Transport') as transport, redirect_stderr(io.StringIO())):
                    with self.assertRaises(SystemExit) as failure:
                        read_receipts.main(['--config', 'fixture.json', 'manual', OTHER])
                    self.assertEqual(failure.exception.code, 1)
                    transport.assert_not_called()

    def test_record_command_rejects_unknown_sequences_before_journaling(self):
        self.intake(intake={'message_id': MID, 'event_id': EID})
        watch_db = self.settings['watch_db']
        args = ['--config', 'fixture.json', 'record', self.conversation]
        with (patch.object(read_receipts, 'os', Mock(geteuid=lambda: 0)),
              patch.object(read_receipts, 'load', return_value=self.settings), redirect_stderr(io.StringIO())):
            with self.assertRaises(SystemExit) as unrouted:
                read_receipts.main([*args, str(SEQUENCE)])
            self.assertEqual(unrouted.exception.code, 1)
            self.assertFalse(watch_db.exists())
            self.route()
            with self.assertRaises(SystemExit) as mixed:
                read_receipts.main([*args, str(SEQUENCE), str(SEQUENCE + 1)])
            self.assertEqual(mixed.exception.code, 1)
            self.assertFalse(watch_db.exists())
            self.assertEqual(read_receipts.main([*args, str(SEQUENCE), str(SEQUENCE)]), 0)
        self.assertEqual(read_receipts.recorded_reads(watch_db), {self.conversation: {SEQUENCE}})
        self.assertEqual(self.collect(), {CHAT: (WA,)})
        self.load_binding(read_receipts=False)
        self.assertEqual(self.collect(), {})
        self.load_binding()
        self.assertEqual(self.collect(), {CHAT: (WA,)})

    def test_record_accepts_out_of_order_reads_from_current_and_prior_intake(self):
        prior_message, prior_event = (str(uuid.UUID(int=i)) for i in (4, 5))
        prior = {'message_id': prior_message, 'event_id': prior_event}
        self.sql('core', 'INSERT INTO messages VALUES (?,?,?,?,?)',
                 (prior_message, OWNER, self.conversation, SEQUENCE - 1, 'owner'))
        self.sql('core', 'INSERT INTO events VALUES (?,?,?,?,?)',
                 (prior_event, prior_message, OWNER, self.conversation, 'message_accepted'))
        self.route()
        self.intake(intake={'message_id': MID, 'event_id': EID}, readmissions=[{'previous': prior}])
        for seq in (SEQUENCE, SEQUENCE - 1):
            read_receipts.record_read(self.settings, self.conversation, [seq])
        self.assertEqual(read_receipts.recorded_reads(self.settings['watch_db']),
                         {self.conversation: {SEQUENCE - 1, SEQUENCE}})

    def test_record_rejects_non_whatsapp_inputs_and_other_conversation_sequences(self):
        self.route()
        self.intake(intake={'message_id': MID, 'event_id': EID}, origin='timer')
        with self.assertRaisesRegex(ValueError, 'unknown_routed_read_sequence'):
            read_receipts.record_read(self.settings, self.conversation, [SEQUENCE])
        self.intake(intake={'message_id': MID, 'event_id': EID}, origin=None)
        other = binding_doc(2, chat_id=OTHER)['conversation_id']
        self.sql('core', 'UPDATE messages SET conversation_id=?', (other,))
        self.sql('core', 'UPDATE events SET conversation_id=?', (other,))
        with self.assertRaisesRegex(ValueError, 'unknown_routed_read_sequence'):
            read_receipts.record_read(self.settings, self.conversation, [SEQUENCE])
        self.assertFalse(self.settings['watch_db'].exists())

    def test_local_v1_route_requires_exact_relay_proof_and_live_binding_policy(self):
        self.route(V1_WA, 'v1-message', OTHER, 'local-v1')
        self.sql('relay', 'UPDATE routed SET completed=1')
        local = {'chatId': OTHER, 'enabled': True}
        self.sql('v1_threads', 'INSERT INTO orkestr_threads VALUES (?,?)', ('local-v1', json.dumps({'binding': local})))
        self.assertEqual(self.collect(), {})
        self.sql('relay', 'INSERT INTO group_read_receipts VALUES (?,?,?,?)', (V1_WA, OTHER, 'local-v1', 'wrong'))
        self.assertEqual(self.collect(), {})
        self.sql('relay', "UPDATE group_read_receipts SET message_id='v1-message'")
        self.assertEqual(self.collect(), {OTHER: (V1_WA,)})
        for update in ({'read_receipts': False}, {'remoteThreadId': 'v2'}, {'enabled': False}):
            self.sql('v1_threads', 'UPDATE orkestr_threads SET data=?', (json.dumps({'binding': local | update}),))
            self.assertEqual(self.collect(), {})


class TransportTests(unittest.TestCase):
    def test_denied_chats_do_not_use_the_poll_budget(self):
        client = Mock()
        client.seen.return_value = 'seen'
        receipts = read_receipts.Receipts()
        chats = [f'120000000{i:03}@g.us' for i in range(17)]
        denied = set(chats[:8])
        proofs = {chat: (f'false_{chat}_one',) for chat in chats}

        receipts.send(client, proofs, now=lambda: 0, allowed=lambda chat: chat not in denied)
        self.assertEqual([call.args[0] for call in client.seen.call_args_list], chats[8:16])
        self.assertTrue(denied.isdisjoint(receipts.attempted))

        receipts.send(client, proofs, now=lambda: read_receipts.POLL_S, allowed=lambda chat: chat not in denied)
        self.assertEqual([call.args[0] for call in client.seen.call_args_list], chats[8:])

    def test_per_chat_backoff_caps_and_only_new_evidence_resets_it(self):
        client = Mock()
        client.seen.side_effect = [OSError(), 'unread:0', 'unavailable', 'rate_limited', 'uncertain',
                                   'unread:0', 'unavailable', 'uncertain', 'seen', 'unavailable']
        receipts = read_receipts.Receipts()
        third = f'false_{CHAT}_third'
        for second, ids, count in (
            (100, (WA, WA2), 1), (129, (WA2, WA), 1), (130, (WA,), 2), (249, (WA,), 2),
            (250, (WA, WA2), 3), (849, (WA2,), 3), (850, (WA2,), 4), (855, (WA2,), 5),
            (4454, (WA2,), 5), (4455, (WA, WA2), 6), (8055, (WA2,), 7),
            (8060, (WA2, third), 8), (8089, (WA2, third), 8), (8090, (WA2, third), 9),
        ):
            receipts.send(client, {CHAT: ids}, now=lambda: second)
            self.assertEqual(client.seen.call_count, count, second)
        receipts.send(client, {CHAT: (WA2, third), OTHER: (V1_WA,)}, now=lambda: 20_000)
        self.assertEqual(client.seen.call_count, 10)
        client.seen.assert_called_with(OTHER, consumed=(V1_WA,))

    def test_unconsumed_suppresses_unchanged_proof_even_after_a_gap(self):
        client = Mock()
        client.seen.side_effect = ['unconsumed', 'unconsumed', 'seen']
        receipts = read_receipts.Receipts()
        receipts.send(client, {CHAT: (WA, WA2), OTHER: (V1_WA,)}, now=lambda: 0)
        for second, proofs in ((5, {CHAT: (WA2, WA)}), (3600, {}), (7200, {CHAT: (WA,)}),
                               (10_800, {CHAT: (WA, WA2), OTHER: (V1_WA,)})):
            receipts.send(client, proofs, now=lambda: second)
        self.assertEqual(client.seen.call_count, 2)
        fresh = {CHAT: (WA, WA2, f'false_{CHAT}_third')}
        receipts.send(client, fresh, now=lambda: 10_801, allowed=lambda _: False)
        self.assertEqual(client.seen.call_count, 2)
        receipts.send(client, fresh, now=lambda: 10_802)
        client.seen.assert_called_with(CHAT, consumed=fresh[CHAT])
        self.assertEqual(client.seen.call_count, 3)

    def test_attempt_history_is_bounded_and_prefers_current_chats(self):
        client = Mock()
        client.seen.return_value = 'unconsumed'
        receipts = read_receipts.Receipts()
        with patch.object(read_receipts, 'MAX_TRACKED_CHATS', 2):
            receipts.send(client, {OTHER: (V1_WA,), CHAT: (WA,)}, now=lambda: 0)
            third = '120000000003@g.us'
            receipts.send(client, {OTHER: (V1_WA,), third: (f'false_{third}_one',)}, now=lambda: 60)
            self.assertEqual(set(receipts.attempted), {OTHER, third})

    def test_worker_client_passes_only_exact_ids_and_validates_reply_scope(self):
        settings = {'worker_socket': Path('/fixture/socket'), 'worker_env': Path('/fixture/env')}
        with patch('v2.compat.v1_runtime.read_receipt_transport.UnixConnection') as connection, \
                patch('v2.compat.v1_runtime.read_receipt_transport.worker_token', return_value='fixture'):
            client = Transport(settings)
            wire = connection.return_value
            response = wire.getresponse.return_value
            response.status = 200
            response.read.return_value = json.dumps({'ok': True, 'accountId': 'sender', 'chatId': CHAT, 'status': 'seen'})
            self.assertEqual(client.seen(CHAT, consumed=(WA,)), 'seen')
            automatic = wire.request.call_args.args[3]
            self.assertEqual(automatic['X-Orkestr-Consumed-WA'], WA)
            self.assertNotIn('X-Orkestr-Operator', automatic)
            maximum_ids = tuple(f'false_{CHAT}_{i:02}'.ljust(192, 'a') for i in range(64))
            for ids in (None, (), (WA, WA), (V1_WA,), (WA + '\r\n',), maximum_ids):
                with self.assertRaises(ValueError):
                    client.seen(CHAT, consumed=ids)
            self.assertEqual(wire.request.call_count, 1)
            self.assertEqual(client.seen(CHAT, operator=True), 'seen')
            manual = wire.request.call_args.args[3]
            self.assertEqual(manual['X-Orkestr-Operator'], 'root-cli')
            self.assertNotIn('X-Orkestr-Consumed-WA', manual)
            response.read.return_value = json.dumps({'ok': True, 'accountId': 'other', 'chatId': CHAT, 'status': 'seen'})
            self.assertEqual(client.seen(CHAT, consumed=(WA,)), 'unavailable')
