import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import socket
import struct
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch
from urllib.request import Request
import uuid

from test_desktop_control import DESCRIPTOR, load


CHAT = DESCRIPTOR['conversation_id']
OTHER_CHAT = '44444444-4444-4444-8444-444444444444'
PROOF = {'ORKESTR_HOST_EXEC_SOURCE_CONVERSATION': CHAT, 'ORKESTR_HOST_EXEC_OPERATION_ID': 'operation-1'}
SLUG = 'example-login'
TARGET = {'pid': 42}
FIXTURE_VALUE = 'Az!é€'


class RfbPeer:
    def __init__(self, *, has_viewer=False):
        self.listener = socket.create_server(('127.0.0.1', 0))
        self.listener.settimeout(3)
        self.port = self.listener.getsockname()[1]
        self.has_viewer = has_viewer
        self.frames = bytearray()
        self.error = None
        self.thread = threading.Thread(target=self.serve)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.thread.join(timeout=4)
        self.listener.close()
        if self.thread.is_alive():
            raise AssertionError('RFB peer did not stop')
        if self.error:
            raise self.error

    def serve(self):
        try:
            connection, _ = self.listener.accept()
            with contextlib.ExitStack() as stack:
                stack.enter_context(connection)
                if self.has_viewer:
                    stack.enter_context(socket.create_connection(('127.0.0.1', self.port), timeout=1))
                connection.settimeout(3)
                stream = stack.enter_context(connection.makefile('rb'))
                connection.sendall(b'RFB 003.008\n')
                assert stream.read(12) == b'RFB 003.008\n'
                connection.sendall(b'\x01\x01')
                assert stream.read(1) == b'\x01'
                connection.sendall(b'\0' * 4)
                assert stream.read(1) == b'\x01'
                connection.sendall(struct.pack('>HH', 2, 1) + b'\0' * 20)
                assert len(stream.read(28)) == 28  # Pixel format and encodings
                self.frames.extend(stream.read())
        except Exception as error:
            self.error = error


class CredentialTests(unittest.TestCase):
    def setUp(self):
        cleanup = contextlib.ExitStack()
        self.addCleanup(cleanup.close)
        self.root = Path(cleanup.enter_context(tempfile.TemporaryDirectory()))
        self.config = {**DESCRIPTOR, 'state_directory': str(self.root), 'output_directory': str(self.root)}
        self.request, self.session = str(uuid.uuid4()), str(uuid.uuid4())
        self.journal = self.root / f'request-{self.request}.json'
        self.state_path = self.root / f'session-{self.session}.json'
        self.state_path.write_text(json.dumps({'session_id': self.session, 'state': 'active', 'conversation_id': CHAT,
            'desktop_slug': DESCRIPTOR['desktop_slug'], 'target': TARGET, 'fencing_token': 'fixture-fence'}))
        self.ctl = load('desktop_control')
        self.vault = load('desktop_credential')
        self.rfb = load('desktop_framebuffer')
        self.vault_index = self.root / 'index.json'
        self.write_index([CHAT])
        self.vault_config = self.root / 'bao.json'
        self.vault_config.write_text(json.dumps({'format': 'orkestr-desk-login-openbao-v1',
            'url': 'http://127.0.0.1:8200', 'role_id': str(uuid.uuid4()), 'secret_id': str(uuid.uuid4()),
            'mount': 'example', 'prefix': 'creds', 'index': str(self.vault_index)}))
        self.vault_config.chmod(0o600)
        self.vault.CONFIG = str(self.vault_config)
        self.allowed = f' {OTHER_CHAT}, {CHAT} '
        self.password = FIXTURE_VALUE
        self.vault_requests = []
        self.viewer = None
        self.verdict = 'allowed'
        self.lease_calls = []
        self.deny_heartbeat = False
        self.bao_timeout = None

        cleanup.enter_context(patch.dict(os.environ, PROOF, clear=True))
        cleanup.enter_context(patch.object(self.ctl, 'protected', side_effect=lambda path, directory=False: Path(path)))
        cleanup.enter_context(patch.object(self.ctl, 'load_protected_module',
                              side_effect={'desktop_credential': self.vault, 'desktop_framebuffer': self.rfb}.__getitem__))
        cleanup.enter_context(patch.object(self.ctl, 'framebuffer_identity', return_value=TARGET))
        cleanup.enter_context(patch.object(self.ctl, 'service_listener_identity', return_value=(42, 8, 12, '/bin/bao')))
        cleanup.enter_context(patch.object(self.ctl.Lease, '__init__', lambda lease, config: setattr(lease, 'config', config)))
        cleanup.enter_context(patch.object(self.ctl.Lease, 'binding'))
        cleanup.enter_context(patch.object(self.ctl.Lease, 'call', side_effect=self.lease_call))
        cleanup.enter_context(patch.object(self.ctl, 'openbao_http', side_effect=self.bao_opener))

    def write_index(self, allowed):
        self.vault_index.write_text(json.dumps({'format': 'orkestr-openbao-index-v1',
            'items': [{'slug': SLUG, 'allowed': allowed}]}))
        self.vault_index.chmod(0o600)

    def lease_call(self, operation, body=None, **_):
        self.lease_calls.append((operation, body))
        if operation == 'heartbeat':
            if self.deny_heartbeat is True or (self.deny_heartbeat == 'input' and 'extend_ttl_ms' not in body):
                raise ValueError('controller_lease_refused_409')
            return {}
        self.assertEqual(operation, 'reservation')
        return {'desk': DESCRIPTOR['desktop_slug'], 'owner_viewer': self.viewer, 'verdict': self.verdict}

    def bao_opener(self, check_listener):
        def open_request(request, *, timeout):
            check_listener()
            return self.bao_open(request, timeout=timeout)

        return SimpleNamespace(open=open_request)

    def bao_open(self, request, *, timeout):
        self.vault_requests.append((request.get_method(), request.full_url, request.header_items()))
        self.assertEqual(request.get_header('X-orkestr-chat'), CHAT)
        self.assertEqual(request.get_header('X-orkestr-operation'), 'operation-1')
        self.assertEqual(request.get_header('X-orkestr-tool'), 'desktop-control')
        if self.bao_timeout and request.full_url.endswith(self.bao_timeout):
            raise TimeoutError('synthetic timeout')
        if request.full_url.endswith('/approle/login'):
            self.assertEqual(set(json.loads(request.data)), {'role_id', 'secret_id'})
            answer = {'auth': {'client_token': 'fixture.reader'}}
        elif request.full_url.endswith(f'/example/data/creds/{SLUG}'):
            self.assertIsNone(request.data)
            self.assertEqual(request.get_header('X-vault-token'), 'fixture.reader')
            answer = {'data': {'metadata': {'custom_metadata': {'allowed': self.allowed, 'type': 'password'}},
                       'data': {'password': self.password, 'username': 'fixture-user'}}}
        else:
            self.assertTrue(request.full_url.endswith('/auth/token/revoke-self'))
            answer = {}
        return io.BytesIO(json.dumps(answer).encode())

    def execute(self, values=None):
        return self.ctl.execute(self.config, 'type-credential', [SLUG] if values is None else values,
                                self.session, self.request)

    def expected_frames(self, keys):
        return b''.join(struct.pack('>BBHI', 4, down, 0, key) for key in keys for down in (1, 0))

    def test_cli_types_only_vault_keys_and_records_safe_receipt(self):
        sleeps = []
        with RfbPeer() as peer, patch.object(self.rfb.time, 'sleep', side_effect=sleeps.append):
            self.config['framebuffer_port'] = peer.port
            output = io.StringIO()
            flags = SimpleNamespace(isolated=True, no_site=True, dont_write_bytecode=True)
            argv = ['desktop_control.py', '--configuration', '/fixture.json', '--request-id', self.request,
                    '--session-id', self.session, 'type-credential', SLUG, '--field', 'password']
            with patch.object(sys, 'argv', argv), patch.object(self.ctl, 'sys', SimpleNamespace(flags=flags)), \
                    patch.object(os, 'geteuid', return_value=0), patch.object(self.ctl, 'configuration', return_value=self.config), \
                    contextlib.redirect_stdout(output):
                self.ctl.main()
            result = json.loads(output.getvalue())
        self.assertEqual(peer.frames, self.expected_frames([65, 122, 33, 233, 0x010020ac]))
        self.assertEqual(sleeps, [0.020, 0.015] * len(FIXTURE_VALUE))
        self.assertEqual([x[0] for x in self.vault_requests], ['POST', 'GET', 'POST'])
        self.assertEqual(self.lease_calls[0], ('heartbeat', {'fencing_token': 'fixture-fence', 'extend_ttl_ms': 300000}))
        self.assertIn(('heartbeat', {'fencing_token': 'fixture-fence'}), self.lease_calls)
        self.assertEqual(result, {'ok': True, 'session_id': self.session, 'desktop_slug': DESCRIPTOR['desktop_slug'],
             'operation': 'type-credential', 'credential_slug': SLUG, 'field': 'password',
             'length': len(FIXTURE_VALUE), 'sha256_prefix': hashlib.sha256(FIXTURE_VALUE.encode()).hexdigest()[:2]})
        self.assertEqual(json.loads(self.journal.read_text())['result'], result)
        receipts = output.getvalue() + self.journal.read_text()
        self.assertNotIn(json.dumps(FIXTURE_VALUE)[1:-1], receipts)
        self.assertNotIn(hashlib.sha256(FIXTURE_VALUE.encode()).hexdigest(), receipts)
        self.assertNotIn('fixture.reader', receipts)
        self.assertEqual(list(self.root.glob('*.png')), [])
        self.assertEqual(self.execute(), {**result, 'duplicate': True})
        self.assertEqual(len(self.vault_requests), 3)
        with self.assertRaisesRegex(ValueError, 'controller_request_id_conflict'):
            self.execute([SLUG, 'username'])
        with patch.dict(os.environ, {}, clear=True), self.assertRaisesRegex(ValueError, 'proven_host_exec_required'):
            self.execute()

    def test_username_uses_selected_field(self):
        with RfbPeer() as peer:
            self.config['framebuffer_port'] = peer.port
            result = self.execute([SLUG, 'username'])
        self.assertEqual(peer.frames, self.expected_frames(map(ord, 'fixture-user')))
        self.assertEqual(result['field'], 'username')

    def test_mid_key_failure_releases_key_and_prevents_replay(self):
        with RfbPeer() as peer, patch.object(self.rfb.time, 'sleep', side_effect=OSError(FIXTURE_VALUE)):
            self.config['framebuffer_port'] = peer.port
            with self.assertRaises(OSError) as raised:
                self.execute()
        self.assertEqual(peer.frames, self.expected_frames([65]))
        self.assertEqual(self.ctl.failure_reason(raised.exception), 'OSError')
        self.assertEqual(json.loads(self.journal.read_text())['state'], 'intent')
        self.assertNotIn(json.dumps(FIXTURE_VALUE)[1:-1], self.journal.read_text())
        with self.assertRaisesRegex(ValueError, 'controller_action_outcome_unknown_no_retry'):
            self.execute()
        self.assertEqual(len(self.vault_requests), 3)

    def test_proof_arguments_and_fence_refuse_before_vault(self):
        with patch.dict(os.environ, {}, clear=True), self.assertRaisesRegex(ValueError, 'proven_host_exec_required'):
            self.execute()
        with patch.dict(os.environ, {'ORKESTR_HOST_EXEC_SOURCE_CONVERSATION': OTHER_CHAT}), \
                self.assertRaisesRegex(ValueError, 'conversation_mismatch'):
            self.execute()
        for values in (['../fixture'], [SLUG, 'token'], []):
            with self.subTest(values=values), self.assertRaisesRegex(ValueError, 'arguments'):
                self.execute(values)
        with patch.object(self.ctl, 'framebuffer_identity', return_value={'pid': 43}), \
                self.assertRaisesRegex(ValueError, 'session_or_target_changed'):
            self.execute()
        self.assertEqual(self.lease_calls, [])
        self.deny_heartbeat = True
        with self.assertRaisesRegex(ValueError, 'lease_refused_409'):
            self.execute()
        self.assertEqual(self.vault_requests, [])
        self.assertFalse(self.journal.exists())

    def test_refuses_missing_grant_missing_field_and_unmappable_values(self):
        self.write_index(['owner-desks', OTHER_CHAT])
        with self.assertRaisesRegex(ValueError, 'credential_unavailable_to_chat'):
            self.execute()
        self.assertEqual(self.vault_requests, [])
        self.write_index([CHAT])
        for grant in ('owner-desks', f'{OTHER_CHAT}, prefix-{CHAT}'):
            self.allowed = grant
            with self.subTest(grant=grant), self.assertRaisesRegex(ValueError, 'credential_unavailable_to_chat'):
                self.execute()
        self.allowed = CHAT
        for value, error in (('', 'credential_field_missing'), ('ok\nthen-enter', 'credential_value_unmappable'),
                             ('ok\ud800', 'credential_value_unmappable'), ('x' * 1025, 'credential_value_unmappable')):
            self.password = value
            with self.subTest(error=error), self.assertRaisesRegex(ValueError, error):
                self.execute()
        self.assertFalse(self.journal.exists())

    def test_refuses_owner_view_and_live_rfb_client(self):
        self.viewer = {'kind': 'owner_viewer'}
        with self.assertRaisesRegex(ValueError, 'viewer_active'):
            self.execute()
        self.assertEqual(self.vault_requests, [])
        self.viewer = None
        with RfbPeer(has_viewer=True) as peer:
            self.config['framebuffer_port'] = peer.port
            with self.assertRaisesRegex(ValueError, 'viewer_active'):
                self.execute()
        self.assertEqual(peer.frames, b'')
        self.assertFalse(self.journal.exists())

    def test_refuses_nonprivate_vault_configuration(self):
        self.vault_config.chmod(0o644)
        with self.assertRaisesRegex(ValueError, 'openbao_configuration_unavailable'):
            self.execute()
        self.assertEqual(self.vault_requests, [])
        self.assertFalse(self.journal.exists())

    def test_rechecks_lease_after_handshake(self):
        self.deny_heartbeat = 'input'
        with RfbPeer() as peer:
            self.config['framebuffer_port'] = peer.port
            with self.assertRaisesRegex(ValueError, 'lease_refused_409'):
                self.execute()
        self.assertEqual(peer.frames, b'')
        self.assertFalse(self.journal.exists())

    def test_stops_before_next_key_if_viewer_joins(self):
        with RfbPeer() as peer, contextlib.ExitStack() as stack:
            self.config['framebuffer_port'] = peer.port

            def sleep(seconds):
                if seconds == self.rfb.CREDENTIAL_GAP_SECONDS:
                    stack.enter_context(socket.create_connection(('127.0.0.1', peer.port), timeout=1))

            stack.enter_context(patch.object(self.rfb.time, 'sleep', side_effect=sleep))
            with self.assertRaisesRegex(ValueError, 'viewer_active'):
                self.execute()
        self.assertEqual(peer.frames, self.expected_frames([65]))
        self.assertEqual(json.loads(self.journal.read_text())['state'], 'intent')

    def test_openbao_timeout_is_sanitized_and_revoke_timeout_is_tolerated(self):
        def vault_read():
            return self.vault.read_field(self.ctl.openbao_http, self.ctl.protected, self.ctl.service_listener_identity,
                                         SLUG, 'password', CHAT, PROOF['ORKESTR_HOST_EXEC_OPERATION_ID'])

        self.bao_timeout = '/auth/approle/login'
        with self.assertRaisesRegex(ValueError, '^controller_openbao_unavailable$'):
            vault_read()
        self.bao_timeout = '/auth/token/revoke-self'
        self.assertEqual(vault_read(), FIXTURE_VALUE)

    def test_refuses_changed_openbao_listener_before_fetching_value(self):
        self.ctl.service_listener_identity.side_effect = [(41,), (41,), (42,), (42,)]
        with self.assertRaisesRegex(ValueError, 'openbao_listener_changed'):
            self.execute()
        self.assertEqual([x[0] for x in self.vault_requests], ['POST'])
        self.assertFalse(self.journal.exists())

    def test_listener_refusal_closes_tcp_before_sending_http(self):
        def refuse():
            raise ValueError('controller_openbao_listener_changed')

        opener = load('desktop_control').openbao_http(refuse)
        with socket.create_server(('127.0.0.1', 0)) as listener:
            listener.settimeout(1)
            url = f'http://127.0.0.1:{listener.getsockname()[1]}/v1/auth/approle/login'
            request = Request(url, data=b'{"fixture":true}')
            with self.assertRaisesRegex(ValueError, 'openbao_listener_changed'):
                opener.open(request, timeout=1)
            connection, _ = listener.accept()
            with connection:
                connection.settimeout(1)
                self.assertEqual(connection.recv(4096), b'')
