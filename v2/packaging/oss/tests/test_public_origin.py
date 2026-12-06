"""ORKESTR_PUBLIC_URL: one validated browser address for the Docker install."""
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parents[1]


def load(name):
    spec = importlib.util.spec_from_file_location('oss_' + name, HERE / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


origin = load('public_origin')


class PublicOriginTests(unittest.TestCase):
    def test_default_is_the_readme_address(self):
        for environ in ({}, {'ORKESTR_PUBLIC_URL': ''}):
            self.assertEqual(origin.public_origin(environ), 'http://127.0.0.1:19822')
        self.assertEqual(origin.authority(origin.DEFAULT), '127.0.0.1:19822')

    def test_accepted_addresses_are_normalized_to_the_browser_origin(self):
        for value, expected in (
                ('http://127.0.0.1:8080', 'http://127.0.0.1:8080'),
                ('http://127.0.0.1:8080/', 'http://127.0.0.1:8080'),
                ('http://127.0.0.1:65535', 'http://127.0.0.1:65535'),
                ('https://orkestr.example.test', 'https://orkestr.example.test'),
                ('https://Orkestr.Example.TEST/', 'https://orkestr.example.test'),
                ('https://orkestr.example.test:8443', 'https://orkestr.example.test:8443'),
                ('https://orkestr.example.test:443', 'https://orkestr.example.test'),
                ('https://localhost:9443', 'https://localhost:9443')):
            with self.subTest(value=value):
                self.assertEqual(origin.public_origin({'ORKESTR_PUBLIC_URL': value}), expected)

    def test_unsafe_or_ambiguous_addresses_are_refused(self):
        for value in (
                'http://orkestr.example.test',          # cleartext off loopback
                'http://192.168.1.20:19822', 'http://0.0.0.0:19822', 'http://localhost:19822',
                'http://[::1]:19822', 'http://127.0.0.1', 'http://127.0.0.1:0', 'http://127.0.0.1:080',
                'http://127.0.0.1:65536', 'http://127.0.0.1:80', 'https://orkestr.example.test:0', 'https://orkestr.example.test:99999',
                'https://orkestr.example.test/app', 'https://orkestr.example.test/?x=1',
                'https://orkestr.example.test#frag', 'https://user@orkestr.example.test',
                'https://orkestr.example.test//', 'https://-bad.example.test', 'https://exa mple.test',
                'https://exämple.test', 'ftp://orkestr.example.test', 'orkestr.example.test',
                'https://', 'https://orkestr.example.test\n', ' https://orkestr.example.test'):
            with self.subTest(value=value):
                with self.assertRaisesRegex(ValueError, '^ORKESTR_PUBLIC_URL must be'):
                    origin.public_origin({'ORKESTR_PUBLIC_URL': value})

    def test_loopback_detection(self):
        self.assertTrue(origin.is_loopback('http://127.0.0.1:8080'))
        self.assertFalse(origin.is_loopback('https://orkestr.example.test'))


class RuntimeTests(unittest.TestCase):
    def setUp(self):
        self.runtime = load('runtime')

    def test_runtime_refuses_an_invalid_address_with_a_fixed_message(self):
        with patch.dict(self.runtime.os.environ, {'ORKESTR_PUBLIC_URL': 'http://orkestr.example.test'}):
            with self.assertRaisesRegex(RuntimeError, '^ORKESTR_PUBLIC_URL must be'):
                self.runtime.browser_origin()

    def test_server_requests_carry_the_public_host(self):
        sent = []

        class Response(io.BytesIO):
            def __enter__(self):
                return self

            def __exit__(self, *_):
                return False

        def urlopen(request, timeout):
            sent.append(request)
            return Response(b'{"status": "ok"}')

        for value, host in (('', '127.0.0.1:19822'), ('http://127.0.0.1:8080', '127.0.0.1:8080'),
                            ('https://orkestr.example.test', 'orkestr.example.test')):
            with self.subTest(value=value), patch.dict(self.runtime.os.environ, {'ORKESTR_PUBLIC_URL': value}), \
                    patch.object(self.runtime.urllib.request, 'urlopen', side_effect=urlopen):
                self.runtime.request('/api/v2/browser/session', {}, {'Origin': self.runtime.browser_origin()})
                request = sent[-1]
                # The server itself stays on its loopback bind inside the container.
                self.assertEqual(request.full_url, 'http://127.0.0.1:19822/api/v2/browser/session')
                self.assertEqual(request.get_header('Host'), host)
                self.assertEqual(request.get_header('Origin'), 'http://' + host if not value.startswith('https')
                                 else value)

    def test_setup_service_receives_the_address_and_banner_names_it(self):
        with tempfile.TemporaryDirectory() as scratch, patch.object(self.runtime, 'STATE', Path(scratch)):
            (Path(scratch) / 'bootstrap.token').write_text('synthetic-bootstrap-value')
            with patch.dict(self.runtime.os.environ, {'ORKESTR_PUBLIC_URL': 'https://orkestr.example.test'}), \
                    patch('sys.stdout', new=io.StringIO()) as output:
                self.assertEqual(self.runtime.setup_environment()['ORKESTR_PUBLIC_URL'],
                                 'https://orkestr.example.test')
                self.runtime.setup_banner()
                self.assertIn('open https://orkestr.example.test, choose First-time setup', output.getvalue())
            with patch.dict(self.runtime.os.environ, {'ORKESTR_PUBLIC_URL': ''}), \
                    patch('sys.stdout', new=io.StringIO()) as output:
                self.assertNotIn('ORKESTR_PUBLIC_URL', self.runtime.setup_environment())
                self.runtime.setup_banner()
                self.assertIn('open http://127.0.0.1:19822, choose First-time setup', output.getvalue())

    def test_token_free_local_setup_requires_a_loopback_address(self):
        with patch.dict(self.runtime.os.environ, {'ORKESTR_OSS_LOCAL_SETUP': '1',
                                                  'ORKESTR_PUBLIC_URL': 'https://orkestr.example.test'}):
            with self.assertRaisesRegex(RuntimeError, 'requires an http://127.0.0.1 ORKESTR_PUBLIC_URL'):
                self.runtime.initialize()


class CreateOwnerTests(unittest.TestCase):
    def setUp(self):
        self.runtime = load('runtime')
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.state = Path(scratch.name)
        (self.state / 'bootstrap.token').write_text('synthetic-bootstrap-value')
        for target, value in (('STATE', self.state),):
            patcher = patch.object(self.runtime, target, value)
            patcher.start()
            self.addCleanup(patcher.stop)

    def test_creates_the_owner_with_the_private_token_and_exact_origin(self):
        calls = []
        with patch.dict(self.runtime.os.environ, {'ORKESTR_PUBLIC_URL': 'http://127.0.0.1:8080'}), \
                patch.object(self.runtime, 'request', side_effect=lambda *a: calls.append(a) or {}), \
                patch('sys.stdin', new=io.StringIO('synthetic-password-123\n')), \
                patch('sys.stdout', new=io.StringIO()) as output:
            self.runtime.create_owner('owner', password_stdin=True)
        self.assertEqual(calls, [('/api/v2/setup', {'username': 'owner', 'password': 'synthetic-password-123'},
                                  {'Origin': 'http://127.0.0.1:8080', 'x-orkestr-bootstrap': 'synthetic-bootstrap-value'})])
        self.assertIn('Owner account created. Open http://127.0.0.1:8080', output.getvalue())
        self.assertNotIn('synthetic-bootstrap-value', output.getvalue())
        self.assertNotIn('synthetic-password-123', output.getvalue())

    def test_password_stdin_drops_a_windows_line_ending(self):
        calls = []
        with patch.object(self.runtime, 'request', side_effect=lambda *a: calls.append(a) or {}), \
                patch('sys.stdin', new=io.StringIO('synthetic-password-123\r\n')), \
                patch('sys.stdout', new=io.StringIO()):
            self.runtime.create_owner('owner', password_stdin=True)
        self.assertEqual(calls[0][1]['password'], 'synthetic-password-123')

    def test_interactive_password_must_be_repeated(self):
        with patch('getpass.getpass', side_effect=['synthetic-password-123', 'different-password-456']), \
                patch('builtins.input', return_value='owner'), \
                patch.object(self.runtime, 'request') as request:
            with self.assertRaisesRegex(RuntimeError, '^passwords do not match; nothing was created$'):
                self.runtime.create_owner()
            request.assert_not_called()

    def test_server_refusals_become_fixed_messages_without_secrets(self):
        import urllib.error
        for status, message in ((400, '^choose a username'), (409, '^an owner account already exists'),
                                (429, '^too many attempts'), (500, r'^account creation refused \(HTTP 500\)$')):
            error = urllib.error.HTTPError('http://127.0.0.1:19822/api/v2/setup', status, 'synthetic', {},
                                           io.BytesIO(b'{"message": "synthetic-server-detail"}'))
            with self.subTest(status=status), \
                    patch.object(self.runtime, 'request', side_effect=error), \
                    patch('sys.stdin', new=io.StringIO('synthetic-password-123\n')):
                with self.assertRaisesRegex(RuntimeError, message) as caught:
                    self.runtime.create_owner('owner', password_stdin=True)
                self.assertNotIn('synthetic', str(caught.exception))

    def test_missing_token_is_refused_before_any_prompt(self):
        (self.state / 'bootstrap.token').unlink()
        with patch('builtins.input') as prompt, patch.object(self.runtime, 'request') as request:
            with self.assertRaisesRegex(RuntimeError, '^setup token missing'):
                self.runtime.create_owner()
            prompt.assert_not_called()
            request.assert_not_called()

    def test_cli_flags_belong_to_create_owner_only(self):
        for argv in (['runtime.py', 'health', '--username', 'owner'], ['runtime.py', 'configure', '--password-stdin'],
                     ['runtime.py', 'create-owner', 'codex']):
            with self.subTest(argv=argv), patch('sys.argv', argv), \
                    patch.object(self.runtime, 'set_no_new_privileges'), \
                    patch.object(self.runtime, 'request') as request, \
                    patch.object(self.runtime, 'configure') as configure, \
                    patch.object(self.runtime, 'create_owner') as create:
                with self.assertRaises(RuntimeError):
                    self.runtime.main()
                request.assert_not_called()
                configure.assert_not_called()
                create.assert_not_called()
        with patch('sys.argv', ['runtime.py', 'create-owner', '--username', 'owner', '--password-stdin']), \
                patch.object(self.runtime, 'set_no_new_privileges'), \
                patch.object(self.runtime, 'create_owner') as create:
            self.assertEqual(self.runtime.main(), 0)
            create.assert_called_once_with('owner', True)


class ServiceTests(unittest.TestCase):
    def test_setup_service_and_local_account_follow_the_address(self):
        with patch.dict('os.environ', {'ORKESTR_PUBLIC_URL': 'http://127.0.0.1:8080/'}):
            service = load('setup_service')
            local = load('local_account')
        self.assertEqual(service.ORIGIN, 'http://127.0.0.1:8080')
        self.assertEqual((local.ORIGIN, local.AUTHORITY), ('http://127.0.0.1:8080', '127.0.0.1:8080'))
        with patch.dict('os.environ', {'ORKESTR_PUBLIC_URL': ''}):
            self.assertEqual(load('setup_service').ORIGIN, 'http://127.0.0.1:19822')
            self.assertEqual(load('local_account').AUTHORITY, '127.0.0.1:19822')

    def test_local_account_refuses_the_default_host_when_another_address_is_set(self):
        with patch.dict('os.environ', {'ORKESTR_PUBLIC_URL': 'http://127.0.0.1:8080'}):
            local = load('local_account')

        class Handler:
            headers = {'Host': '127.0.0.1:19822', 'x-orkestr-local-setup': '1'}

            def reply(self, status, body):
                return status, body

        status, _ = local.account(Handler(), 'GET', 'synthetic-bootstrap', lambda *_: json.dumps({}))
        self.assertEqual(status, 403)

    def test_configured_address_rejects_the_default_origin(self):
        with patch.dict('os.environ', {'ORKESTR_PUBLIC_URL': 'http://127.0.0.1:8080'}):
            local = load('local_account')
        calls = []

        class Handler:
            headers = {'Host': '127.0.0.1:8080', 'x-orkestr-local-setup': '1',
                       'Origin': 'http://127.0.0.1:19822', 'Content-Type': 'application/json',
                       'Content-Length': '2'}

            def reply(self, status, body):
                return status, body

        for method in ('GET', 'POST'):
            with self.subTest(method=method):
                status, _ = local.account(Handler(), method, 'synthetic-bootstrap',
                                          lambda *args: calls.append(args) or {})
                self.assertEqual(status, 403)
        self.assertEqual(calls, [])


class SharedRuleTests(unittest.TestCase):
    ACCEPTED = ('http://127.0.0.1:19822', 'http://127.0.0.1:8080', 'https://orkestr.example.test',
                'https://orkestr.example.test:8443')

    def test_the_two_copies_of_the_rule_are_identical(self):
        import re as regex
        prepare_source = (HERE.parent / 'service' / 'prepare.py').read_text()
        docker_source = (HERE / 'public_origin.py').read_text()
        rule = regex.compile(r"_LOOPBACK = re\.compile.*?\n    return lowered\[:-len\(':443'\)\] if secure\.group\(2\) == '443' else lowered\n",
                             regex.S)
        copies = [rule.search(source) for source in (prepare_source, docker_source)]
        self.assertTrue(all(copies))
        self.assertEqual(copies[0].group(0), copies[1].group(0))

    def test_both_copies_accept_and_refuse_the_same_values(self):
        import sys
        sys.path.insert(0, str(HERE.parent / 'service'))
        try:
            import prepare
        finally:
            sys.path.remove(str(HERE.parent / 'service'))
        values = self.ACCEPTED + (
            'http://127.0.0.1:8080/', 'https://Orkestr.Example.TEST/', 'https://orkestr.example.test:443',
            'https://localhost:9443', 'https://10.0.0.5', 'http://orkestr.example.test', 'http://localhost:19822',
            'http://192.168.1.20:19822', 'http://[::1]:19822', 'http://0.0.0.0:19822', 'https://0.0.0.0',
            'http://127.0.0.1', 'http://127.0.0.1:80', 'http://127.0.0.1:0', 'http://127.0.0.1:080',
            'http://127.0.0.1:65536', 'https://orkestr.example.test:0', 'https://orkestr.example.test:99999',
            'https://orkestr.example.test/app', 'https://orkestr.example.test?x=1', 'https://orkestr.example.test#f',
            'https://user@orkestr.example.test', 'https://orkestr.example.test//', 'https://-bad.example.test',
            'https://*.example.test', 'https://ex\u00e4mple.test', 'ftp://orkestr.example.test', 'HTTP://127.0.0.1:8080',
            'https://orkestr.example.test\n', ' https://orkestr.example.test', 'https://' + 'a' * 300, '', None, 19822)
        for value in values:
            with self.subTest(value=value):
                self.assertEqual(origin.canonical_origin(value), prepare.canonical_origin(value))
        refused = [value for value in values if prepare.canonical_origin(value) is None]
        self.assertGreater(len(refused), 25)

    def test_docker_setting_and_service_plan_use_the_same_rule(self):
        import sys
        sys.path.insert(0, str(HERE.parent / 'service'))
        try:
            import prepare
        finally:
            sys.path.remove(str(HERE.parent / 'service'))
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            for value in self.ACCEPTED:
                with self.subTest(value=value):
                    accepted = origin.public_origin({'ORKESTR_PUBLIC_URL': value})
                    plan = prepare.settings(root / 'home', accepted, 19822, 995, root / 'package')
                    self.assertEqual(plan['environment']['ORKESTR_V2_ORIGIN'], accepted)

    def test_provider_broker_trusts_every_accepted_address(self):
        import sys
        broker = str(HERE.parents[1] / 'provider-broker')
        sys.path.insert(0, broker)
        try:
            from codex_service.package import trusted_origin
        except ImportError as error:  # the broker's own CI job covers it then
            self.skipTest('provider broker import unavailable: ' + type(error).__name__)
        finally:
            sys.path.remove(broker)
        for value in self.ACCEPTED:
            with self.subTest(value=value):
                accepted = origin.public_origin({'ORKESTR_PUBLIC_URL': value})
                self.assertEqual(trusted_origin(accepted), accepted)


if __name__ == '__main__':
    unittest.main()
