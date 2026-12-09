"""Offline receipt tests through the registry and on-disk fixture journals."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3
import tempfile
import threading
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

    def test_adapter_observer_never_calls_worker_when_binding_is_opted_out(self):
        self.route()
        self.intake(intake={'message_id': MID, 'event_id': EID})
        read_receipts.record_read(self.settings['watch_db'], self.conversation, [SEQUENCE])
        with patch.object(read_receipts, 'Transport') as transport:
            for enabled in (False, True):
                self.load_binding(read_receipts=enabled)
                stop = threading.Event()
                with patch.object(stop, 'wait', side_effect=lambda _: stop.set()):
                    read_receipts.run(stop, self.registry, self.settings)
                self.assertEqual(transport.return_value.seen.call_count, int(enabled))
        transport.return_value.seen.assert_called_once_with(CHAT, consumed=(WA,))

    def test_generic_watcher_durable_out_of_order_reads_require_route_and_binding_opt_in(self):
        self.intake(intake={'message_id': MID, 'event_id': EID})
        path = self.settings['watch_db']
        read_receipts.record_read(path, self.conversation, [SEQUENCE + 1])
        read_receipts.record_read(path, str(uuid.UUID(int=123)), [SEQUENCE])
        self.route()
        self.assertEqual(self.collect(), {})
        read_receipts.record_read(path, self.conversation, [SEQUENCE, SEQUENCE])
        self.assertEqual(read_receipts.recorded_reads(path)[self.conversation], {SEQUENCE, SEQUENCE + 1})
        self.assertEqual(self.collect(), {CHAT: (WA,)})
        self.load_binding(read_receipts=False)
        self.assertFalse(self.binding.config['read_receipts'])
        self.assertEqual(self.collect(), {})
        self.load_binding()
        self.assertTrue(self.binding.config['read_receipts'])
        self.assertEqual(self.collect(), {CHAT: (WA,)})
        with self.assertRaises(ValueError):
            config.binding(dict(self.doc, read_receipts='false'), OWNER)
        with self.assertRaises(ValueError):
            read_receipts.record_read(path, self.conversation, [0])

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
    def test_receipt_coalescing_backoff_and_changed_proof(self):
        client = Mock()
        client.seen.side_effect = [OSError(), 'rate_limited', 'unconsumed', 'seen', 'unread:0']
        receipts = read_receipts.Receipts()
        now = Mock(return_value=100)
        proofs = {CHAT: (WA,)}
        for second in (100, 100, 129, 130, 135, 194, 195, 260):
            now.return_value = second
            receipts.send(client, proofs, now=now)
        self.assertEqual(client.seen.call_count, 4)
        receipts.send(client, {CHAT: (WA, WA2)}, now=now, allowed=lambda _: False)
        self.assertEqual(client.seen.call_count, 4)
        receipts.send(client, {CHAT: (WA, WA2)}, now=now)
        self.assertEqual(client.seen.call_count, 5)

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
