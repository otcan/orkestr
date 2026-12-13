"""Offline checks for the Worker desktop-lease client against a fake V2 API."""
import contextlib
import http.server
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import threading
import unittest
import unittest.mock

SPEC = importlib.util.spec_from_file_location(
    "desktop_lease", Path(__file__).resolve().parents[1] / "desktop_lease.py")
LEASE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(LEASE)

GRANT = 'ab' * 32
CONVERSATION = '00000000-0000-4000-8000-000000000001'
TOKEN = 'fence-aaaa-aaaa-0001'


class FakeV2(http.server.BaseHTTPRequestHandler):
    calls = []
    lose_after = None

    def log_message(self, *_):
        pass

    def _reply(self, status, body):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def _handle(self):
        length = int(self.headers.get('Content-Length') or 0)
        body = json.loads(self.rfile.read(length)) if length else None
        assert self.headers.get('Origin') is None and self.headers.get('Authorization') is None
        if self.headers.get('X-Orkestr-Desktop-Grant') != GRANT:
            return self._reply(401, {'code': 'unauthorized'})
        prefix = f'/api/v2/conversations/{CONVERSATION}'
        path = self.path[len(prefix):]
        FakeV2.calls.append((self.command, path, body))
        lease = {'v1_thread_id': 'v1-parent', 'fencing_version': 3, 'state': 'active'}
        if path == '/desktops/sales-nav/reservation':
            return self._reply(200, {'reservation': {'mine': True, 'kind': 'task', 'since_ms': 123}})
        if path == '/desktops/sales-nav/watch-refresh':
            return self._reply(200, {'verdict': 'allowed'})
        if path == '/desktops/sales-nav/acquire':
            if body.get('purpose') == 'paused' and not body.get('resume_since_ms'):
                return self._reply(409, {'code': 'desk_handed_to_owner', 'holder': {
                    'mine': True, 'kind': 'owner_handoff', 'since_ms': 123, 'until_ms': 253402300799999}})
            return self._reply(201, {'lease': lease, 'fencing_token': TOKEN})
        if path == '/desktops/sales-nav/heartbeat':
            beats = sum(1 for c in FakeV2.calls if c[1].endswith('heartbeat'))
            if FakeV2.lose_after is not None and beats > FakeV2.lose_after:
                return self._reply(409, {'code': 'desktop_lease_lost'})
            return self._reply(200, lease)
        if path == '/desktops/sales-nav/release':
            return self._reply(200, dict(lease, state='released'))
        if path == '/desktops':
            return self._reply(200, {'leases': []})
        return self._reply(404, {'code': 'not_found'})

    do_GET = do_POST = _handle


class DesktopLeaseClientTests(unittest.TestCase):
    def setUp(self):
        FakeV2.calls, FakeV2.lose_after = [], None
        self.server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), FakeV2)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f'http://127.0.0.1:{self.server.server_port}'
        self.client = LEASE.Client(self.url, CONVERSATION, GRANT)

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()

    def test_refresh_scoped_without_acquiring_or_replaying(self):
        self.assertEqual(self.client.watch_refresh('sales-nav')['verdict'], 'allowed')
        self.assertEqual(FakeV2.calls, [('GET','/desktops/sales-nav/reservation',None),
                                       ('POST','/desktops/sales-nav/watch-refresh',{'since_ms':123})])

    @unittest.mock.patch.object(LEASE.time, 'sleep', return_value=None)
    def test_handback_resumes_one_waiting_step_and_never_a_replaced_claim(self, _sleep):
        launch = unittest.mock.Mock()
        launch.return_value.wait.return_value = 0
        self.assertEqual(0, LEASE.hold(self.client,'sales-nav',600000,['synthetic'],'paused',popen=launch))
        launch.assert_called_once()
        self.assertEqual(FakeV2.calls[2][2]['resume_since_ms'],123)
        with unittest.mock.patch.object(self.client,'reservation',return_value={'reservation':None}):
            with self.assertRaisesRegex(LEASE.LeaseError, 'desktop_control_changed'):
                LEASE.hold(self.client,'sales-nav',600000,['synthetic'],'paused',popen=launch)
        launch.assert_called_once()

    def test_grant_sources_are_private_and_well_formed(self):
        self.assertEqual(LEASE.read_grant(environ={'ORKESTR_V2_DESKTOP_GRANT': GRANT}), GRANT)
        with self.assertRaises(LEASE.LeaseError):
            LEASE.read_grant(environ={'ORKESTR_V2_DESKTOP_GRANT': 'short'})
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'grant'
            path.write_text(GRANT + '\n')
            os.chmod(path, 0o644)
            with self.assertRaises(LEASE.LeaseError) as caught:
                LEASE.read_grant(path)
            self.assertEqual(caught.exception.code, 'grant_file_must_be_private')
            os.chmod(path, 0o600)
            self.assertEqual(LEASE.read_grant(path), GRANT)

    def test_hold_exports_fence_heartbeats_and_releases(self):
        seen = {}

        class Child:
            def __init__(self, command, env):
                seen.update(command=command, env=env)
                self.done = threading.Event()

            def wait(self):
                self.done.wait(0.5)
                return 7

            def terminate(self):
                self.done.set()

            def send_signal(self, _):
                self.done.set()

        status = LEASE.hold(self.client, 'sales-nav', 600000, ['browser-task'], interval=0.05, popen=Child)
        self.assertEqual(status, 7)
        env = seen['env']
        self.assertEqual((env['ORKESTR_DESKTOP_FENCING_TOKEN'], env['ORKESTR_DESKTOP_THREAD_ID'],
                          env['ORKESTR_DESKTOP_FENCING_VERSION']), (TOKEN, 'v1-parent', '3'))
        self.assertNotIn('ORKESTR_V2_DESKTOP_GRANT', env)
        paths = [c[1] for c in FakeV2.calls]
        self.assertEqual(paths[0], '/desktops/sales-nav/acquire')
        self.assertEqual(paths[-1], '/desktops/sales-nav/release')
        beats = [c[2] for c in FakeV2.calls if c[1].endswith('heartbeat')]
        self.assertTrue(beats and all(b == {'fencing_token': TOKEN, 'extend_ttl_ms': 600000} for b in beats))

    def test_lost_lease_stops_the_command_without_release(self):
        FakeV2.lose_after = 1

        class Child:
            def __init__(self, command, env):
                self.done = threading.Event()

            def wait(self):
                self.done.wait(5)
                return -15

            def terminate(self):
                self.done.set()

            def send_signal(self, _):
                self.done.set()

        status = LEASE.hold(self.client, 'sales-nav', 600000, ['browser-task'], interval=0.05, popen=Child)
        self.assertEqual(status, LEASE.LOST_EXIT)
        self.assertFalse(any(c[1].endswith('release') for c in FakeV2.calls))

    def test_cli_reports_codes_without_secrets(self):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err), \
                unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_DESKTOP_GRANT': 'cd' * 32}):
            code = LEASE.main(['--v2-url', self.url, '--conversation', CONVERSATION, 'list'])
        self.assertEqual(code, 2)
        self.assertEqual(json.loads(err.getvalue())['code'], 'unauthorized')
        self.assertNotIn('cd' * 32, err.getvalue() + out.getvalue())
        out = io.StringIO()
        with contextlib.redirect_stdout(out), \
                unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_DESKTOP_GRANT': GRANT}):
            code = LEASE.main(['--v2-url', self.url, '--conversation', CONVERSATION,
                               'acquire', 'sales-nav', '--ttl-ms', '600000'])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out.getvalue())['result']['fencing_token'], TOKEN)
        self.assertNotIn(GRANT, out.getvalue())

    def test_hold_accepts_the_documented_and_options_first_orders(self):
        seen = []
        def fake_hold(client, slug, ttl_ms, command, purpose=None, system_step=False):
            seen.append((slug, ttl_ms, command, purpose, system_step))
            return 0
        base = ['--v2-url', self.url, '--conversation', CONVERSATION, 'hold']
        with unittest.mock.patch.object(LEASE, 'hold', fake_hold), \
                unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_DESKTOP_GRANT': GRANT}):
            for argv in (['sales-nav', '--ttl-ms', '600000', '--purpose', 'x', '--', 'cmd', '--flag'],
                         ['--ttl-ms', '600000', '--purpose', 'x', 'sales-nav', '--', 'cmd', '--flag']):
                self.assertEqual(LEASE.main(base + argv), 0)
        self.assertEqual(seen, [('sales-nav', 600000, ['cmd', '--flag'], 'x', False)] * 2)
        with unittest.mock.patch.object(LEASE, 'hold', fake_hold), \
                unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_DESKTOP_GRANT': GRANT}):
            self.assertEqual(LEASE.main(base + ['sales-nav', '--ttl-ms', '600000', '--system-step', '--', 'cmd']), 0)
        self.assertEqual(seen[-1], ('sales-nav', 600000, ['cmd'], None, True))

    def test_a_system_step_says_so_only_when_asked(self):
        """A sync or renewal on a chat's desk: V2 refuses it on a reserved desk
        like any step, but it makes no reservation for the chat."""

        class Child:
            def __init__(self, command, env):
                pass

            def wait(self):
                return 0

            def terminate(self):
                pass

            def send_signal(self, _):
                pass

        self.assertEqual(LEASE.hold(self.client, 'sales-nav', 600000, ['sync'], purpose='sync',
                                    interval=60, popen=Child, system_step=True), 0)
        self.client.acquire('sales-nav', 600000, 'step')
        acquires = [c[2] for c in FakeV2.calls if c[1].endswith('/acquire')]
        self.assertEqual(acquires, [{'ttl_ms': 600000, 'purpose': 'sync', 'system_step': True},
                                    {'ttl_ms': 600000, 'purpose': 'step'}])


if __name__ == '__main__':
    sys.exit(unittest.main())
