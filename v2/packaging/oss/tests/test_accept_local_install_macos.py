"""Validate opt-in/refusal boundaries without a daemon or a real installer run."""
import io
import contextlib
from email.message import Message
import json
import os
import tempfile
import unittest
import sys
from pathlib import Path
import urllib.error
import urllib.response
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import accept_local_install_macos as runner


class Guards(unittest.TestCase):
    def setUp(self):
        environment = patch.dict(os.environ, {'DOCKER_HOST': 'unix:///synthetic-docker.sock',
                                            'DOCKER_CONTEXT': ''})
        environment.start()
        self.addCleanup(environment.stop)
        for name, value in (('system', 'Darwin'), ('machine', 'arm64')):
            mock = patch.object(runner.platform, name, return_value=value)
            mock.start()
            self.addCleanup(mock.stop)
        version = patch.object(runner, 'command', return_value='GNU bash, version 3.2.57(1)-release')
        version.start()
        self.addCleanup(version.stop)

    def test_explicit_disposable_confirmation_is_required_before_any_command(self):
        with patch.object(runner, 'docker') as docker, patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'approved_disposable_runner_required'):
                runner.run()
            docker.assert_not_called()
            install.assert_not_called()

    def test_linux_is_refused_before_any_command(self):
        with patch.object(runner.platform, 'system', return_value='Linux'), \
                patch.object(runner, 'docker') as docker, patch.object(runner, 'command') as command:
            with self.assertRaisesRegex(runner.Refusal, 'native_apple_silicon_runner_required'):
                runner.preflight(True)
            docker.assert_not_called()
            command.assert_not_called()

    def test_busy_container_engine_is_refused_before_install(self):
        with patch.object(runner.platform, 'system', return_value='Darwin'), \
                patch.object(runner, 'docker', side_effect=['linux|arm64', 'synthetic-existing-container']), \
                patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'engine_has_existing_containers'):
                runner.run(True)
            install.assert_not_called()

    def test_existing_volume_is_refused_before_install(self):
        with patch.object(runner.platform, 'system', return_value='Darwin'), \
                patch.object(runner, 'docker', side_effect=['linux|arm64', '', 'synthetic-existing-volume']), \
                patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'engine_has_existing_volumes'):
                runner.run(True)
            install.assert_not_called()

    def test_busy_loopback_port_is_refused(self):
        with patch.object(runner.platform, 'system', return_value='Darwin'), \
                patch.object(runner, 'docker', side_effect=['linux|aarch64', '', '']), \
                patch.object(runner, 'port_free', return_value=False), \
                patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'loopback_port_19822_in_use'):
                runner.run(True)
            install.assert_not_called()

    def test_check_only_on_empty_approved_runner_does_not_install(self):
        with patch.object(runner.platform, 'system', return_value='Darwin'), \
                patch.object(runner, 'docker', side_effect=['linux|aarch64', '', '']), \
                patch.object(runner, 'port_free', return_value=True), \
                patch.object(runner, 'installer') as install:
            result = runner.run(True, check_only=True)
            self.assertEqual(result['state'], 'eligible_not_run')
            self.assertFalse(result['passed'])
            install.assert_not_called()

    def test_changed_frozen_installer_is_refused_before_docker(self):
        with patch.object(runner, 'INSTALLER_HASH', '0' * 64), patch.object(runner, 'docker') as docker:
            with self.assertRaisesRegex(runner.Refusal, 'frozen_installer_hash_mismatch'):
                runner.run(True)
            docker.assert_not_called()

    def test_intel_or_rosetta_mac_is_refused_before_any_command(self):
        with patch.object(runner.platform, 'machine', return_value='x86_64'), \
                patch.object(runner, 'docker') as docker, patch.object(runner, 'command') as command:
            with self.assertRaisesRegex(runner.Refusal, 'native_apple_silicon_runner_required'):
                runner.preflight(True)
            command.assert_not_called()
            docker.assert_not_called()

    def test_non_system_bash_version_is_refused_before_docker(self):
        with patch.object(runner, 'command', return_value='GNU bash, version 5.2.21'), \
                patch.object(runner, 'docker') as docker:
            with self.assertRaisesRegex(runner.Refusal, 'system_bash_32_required'):
                runner.preflight(True)
            docker.assert_not_called()

    def test_emulated_amd64_engine_is_refused_before_install(self):
        with patch.object(runner, 'docker', return_value='linux|amd64'), \
                patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'unsupported_engine_platform'):
                runner.run(True)
            install.assert_not_called()

    def test_non_native_default_platform_is_refused_before_engine_access(self):
        for value in ('linux/amd64', 'linux/arm/v7', 'synthetic'):
            with self.subTest(value=value), \
                    patch.dict(os.environ, {'DOCKER_DEFAULT_PLATFORM': value}), \
                    patch.object(runner, 'docker') as docker, \
                    patch.object(runner, 'installer') as install:
                with self.assertRaisesRegex(runner.Refusal, '^non_native_default_platform$'):
                    runner.run(True)
                docker.assert_not_called()
                install.assert_not_called()

    def test_native_default_platform_values_are_allowed(self):
        for value in ('linux/arm64', 'linux/arm64/v8'):
            with self.subTest(value=value), \
                    patch.dict(os.environ, {'DOCKER_DEFAULT_PLATFORM': value}), \
                    patch.object(runner, 'docker', side_effect=['linux|arm64', '', '']), \
                    patch.object(runner, 'port_free', return_value=True):
                self.assertEqual(runner.run(True, check_only=True)['state'], 'eligible_not_run')

    def test_emulated_amd64_image_is_refused_before_health_marker_or_cleanup(self):
        mounts = [
            {'Name': 'orkestr-state', 'Type': 'volume', 'Destination': '/state', 'RW': True},
            {'Name': 'orkestr-credentials', 'Type': 'volume', 'Destination': '/credentials', 'RW': True},
        ]
        for image_id, platform_value, reason in (
                ('sha256:' + 'b' * 64, 'linux|amd64', 'native_arm64_image_required'),
                ('sha256:' + 'b' * 64, 'linux|arm', 'native_arm64_image_required'),
                ('synthetic-image', 'linux|arm64', 'unexpected_image_identity')):
            with self.subTest(platform=platform_value, image=image_id):
                calls = []

                def docker(*args):
                    calls.append(args)
                    if args[:2] == ('container', 'inspect'):
                        return {'{{.Id}}': 'a' * 64, '{{.Config.Image}}': runner.IMAGE,
                                '{{.Image}}': image_id,
                                '{{json .Mounts}}': json.dumps(mounts),
                                '{{json .NetworkSettings.Ports}}': json.dumps(
                                    {'19823/tcp': [{'HostIp': '127.0.0.1', 'HostPort': '19822'}]})}[args[3]]
                    if args[:4] == ('image', 'inspect', '--format', '{{.Os}}|{{.Architecture}}'):
                        self.assertEqual(args[4], image_id)
                        return platform_value
                    raise runner.Refusal('synthetic_mutation_was_reached')

                from unittest.mock import Mock
                with patch.object(runner, 'preflight'), \
                        patch.object(runner, 'installer', return_value=Mock(returncode=0)) as install, \
                        patch.object(runner, 'docker', side_effect=docker), \
                        patch.object(runner, 'health') as health:
                    with self.assertRaisesRegex(runner.Refusal, '^' + reason + '$'):
                        runner.run(True)
                    install.assert_called_once()
                    health.assert_not_called()
                    self.assertTrue(all(call[:2] in (('container', 'inspect'), ('image', 'inspect'))
                                        for call in calls))

    def test_installer_uses_apple_system_bash(self):
        source = runner.Path('synthetic-install-local.sh')
        with patch.object(runner.subprocess, 'run') as process:
            runner.installer(source)
            self.assertEqual(process.call_args.args[0],
                             ['/bin/bash', '--noprofile', '--norc', str(source)])

    def test_installer_does_not_source_inherited_startup_file(self):
        with tempfile.TemporaryDirectory() as folder:
            root = runner.Path(folder)
            marker = root / 'startup-read'
            startup = root / 'startup.sh'
            startup.write_text('touch "' + str(marker) + '"\n')
            source = root / 'synthetic.sh'
            source.write_text('printf "synthetic-child-ok\\n"\n')
            with patch.dict(os.environ, {'BASH_ENV': str(startup), 'ENV': str(startup)}):
                result = runner.installer(source)
            self.assertEqual(result.returncode, 0)
            self.assertEqual(result.stdout.strip(), 'synthetic-child-ok')
            self.assertFalse(marker.exists())

    def test_refused_health_response_is_closed_and_never_accepted(self):
        body = io.BytesIO(b'{"synthetic":"refusal"}')
        error = urllib.error.HTTPError('http://127.0.0.1/synthetic', 422,
                                       'synthetic refusal', {}, body)
        from unittest.mock import Mock
        opener = Mock()
        opener.open.side_effect = error
        with patch.object(runner.urllib.request, 'build_opener', return_value=opener), \
                patch.object(runner.time, 'monotonic', side_effect=[0, 0, 100]), \
                patch.object(runner.time, 'sleep'):
            with self.assertRaisesRegex(runner.Refusal, 'exact_release_health_not_observed'):
                runner.health()
        self.assertTrue(body.closed)
        self.assertEqual(error.code, 422)

    def test_unwritable_report_has_structured_error_without_path_or_traceback(self):
        output, errors = io.StringIO(), io.StringIO()
        with patch.object(sys, 'argv', ['accept', '--check-only', '--report', 'synthetic-private-report']), \
                patch.object(runner, 'run', return_value={'state': 'eligible_not_run', 'passed': False}), \
                patch.object(runner.Path, 'write_text', side_effect=PermissionError('synthetic-private-path')), \
                contextlib.redirect_stdout(output), contextlib.redirect_stderr(errors):
            code = runner.main()
        self.assertEqual(code, 2)
        self.assertEqual(json.loads(output.getvalue())['reason'], 'report_write_failed_details_withheld')
        self.assertNotIn('synthetic-private', output.getvalue() + errors.getvalue())
        self.assertEqual(errors.getvalue(), '')

    def test_health_never_follows_a_redirect_or_accepts_redirected_health(self):
        url = 'http://127.0.0.1:19822/api/v2/health'
        for target in ('http://outside.example/synthetic-health',
                       'https://outside.example/synthetic-health',
                       'http://127.0.0.1:19822/synthetic-other-path'):
            for status in (301, 302, 303, 307, 308):
                with self.subTest(target=target, status=status):
                    requests, bodies = [], []

                    def response(_handler, request):
                        requests.append(request.full_url)
                        data = b'' if request.full_url == url else json.dumps(
                            {'status': 'ok', 'build': {'source_commit': runner.APP_SOURCE}}).encode()
                        body = io.BytesIO(data)
                        bodies.append(body)
                        redirected = request.full_url == url
                        headers = Message()
                        if redirected:
                            headers['Location'] = target
                        value = urllib.response.addinfourl(body, headers, request.full_url,
                                                          status if redirected else 200)
                        value.msg = 'synthetic response'
                        return value

                    # Exercise urllib's actual redirect/error machinery without
                    # ever connecting to a socket, including HTTPS redirects.
                    with patch.object(runner.urllib.request.HTTPHandler, 'http_open', response), \
                            patch.object(runner.urllib.request.HTTPSHandler, 'https_open', response), \
                            patch.object(runner.time, 'monotonic', side_effect=[0, 0, 100]), \
                            patch.object(runner.time, 'sleep'):
                        with self.assertRaisesRegex(runner.Refusal, 'health_redirect_refused'):
                            runner.health()
                    self.assertEqual(requests, [url])
                    self.assertTrue(all(body.closed for body in bodies))

    def test_invalid_mounts_stop_before_marker_health_restart_or_cleanup(self):
        valid = [
            {'Name': 'orkestr-state', 'Type': 'volume', 'Destination': '/state', 'RW': True},
            {'Name': 'orkestr-credentials', 'Type': 'volume', 'Destination': '/credentials', 'RW': True},
        ]
        bad = [None, {}, [None, valid[1]], ['synthetic-invalid', valid[1]]]
        swapped = [dict(valid[0], Destination='/credentials'), dict(valid[1], Destination='/state')]
        bad.append(swapped)
        missing_rw = dict(valid[0])
        del missing_rw['RW']
        bad.append([missing_rw, valid[1]])
        for field, value in (('RW', False), ('RW', 'true'), ('RW', 1), ('Type', 'bind'),
                             ('Name', 'synthetic-unknown'),
                             ('Destination', '/synthetic-private-path')):
            bad.append([dict(valid[0], **{field: value}), valid[1]])
        bad.append([dict(valid[0]), dict(valid[0])])
        bad.append(valid + [{'Name': 'synthetic-extra', 'Type': 'volume',
                             'Destination': '/extra', 'RW': True}])
        for mounts in bad:
            with self.subTest(mounts=mounts):
                calls = []

                def docker(*args):
                    calls.append(args)
                    if args[:2] == ('container', 'inspect'):
                        return {'{{.Id}}': 'a' * 64, '{{.Config.Image}}': runner.IMAGE,
                                '{{json .Mounts}}': json.dumps(mounts),
                                '{{json .NetworkSettings.Ports}}': json.dumps(
                                    {'19823/tcp': [{'HostIp': '127.0.0.1', 'HostPort': '19822'}]})}[args[3]]
                    if args[:2] == ('image', 'inspect'):
                        return '[]'
                    raise runner.Refusal('synthetic_mutation_was_reached')

                from unittest.mock import Mock
                with patch.object(runner, 'preflight'), \
                        patch.object(runner, 'installer', return_value=Mock(returncode=0)) as install, \
                        patch.object(runner, 'docker', side_effect=docker), \
                        patch.object(runner, 'health') as health:
                    with self.assertRaisesRegex(runner.Refusal, '^unexpected_mount_inventory$'):
                        runner.run(True)
                    install.assert_called_once()
                    health.assert_not_called()
                    self.assertTrue(all(call[:2] == ('container', 'inspect') for call in calls))

    def test_exact_writable_named_mounts_are_accepted_in_either_order(self):
        mounts = [
            {'Name': 'orkestr-state', 'Type': 'volume', 'Destination': '/state', 'RW': True},
            {'Name': 'orkestr-credentials', 'Type': 'volume', 'Destination': '/credentials', 'RW': True},
        ]
        runner.validate_mounts(mounts)
        runner.validate_mounts(list(reversed(mounts)))


class LocalEngineGuards(unittest.TestCase):
    def setUp(self):
        environment = patch.dict(os.environ, {}, clear=True)
        environment.start()
        self.addCleanup(environment.stop)
        for name, value in (('system', 'Darwin'), ('machine', 'arm64')):
            mock = patch.object(runner.platform, name, return_value=value)
            mock.start()
            self.addCleanup(mock.stop)

    def test_explicit_nonlocal_or_malformed_host_refused_before_engine_access(self):
        hosts = ('ssh://outside.example', 'tcp://outside.example:2375',
                 'tcp://127.0.0.1:2375@outside.example:2375',
                 'tcp://127.0.0.1:2375/path', 'tcp://localhost:2375?query',
                 'tcp://localhost:0', 'tcp://localhost:65536',
                 'tcp://localhost:02375', 'tcp://localhost:not-a-port',
                 'tcp://localhost:2375\n', 'unix://relative.sock')
        for endpoint in hosts:
            with self.subTest(endpoint=endpoint), \
                    patch.dict(os.environ, {'DOCKER_HOST': endpoint}, clear=True), \
                    patch.object(runner, 'command', return_value='GNU bash, version 3.2.57'), \
                    patch.object(runner, 'docker') as docker:
                with self.assertRaisesRegex(runner.Refusal, '^local_docker_endpoint_required$'):
                    runner.preflight(True)
                docker.assert_not_called()

    def test_nonlocal_explicit_or_selected_context_refused_before_engine_access(self):
        for context in ('synthetic-selected-context', ''):
            calls = []

            def docker(*args):
                calls.append(args)
                if args[:2] == ('context', 'inspect'):
                    return 'tcp://outside.example:2375'
                self.fail('engine was contacted before endpoint refusal')

            with self.subTest(context=context), patch.dict(os.environ, {
                    'DOCKER_CONTEXT': context,
                    'DOCKER_HOST': 'unix:///synthetic-local.sock' if context else ''}, clear=True), \
                    patch.object(runner, 'command', return_value='GNU bash, version 3.2.57'), \
                    patch.object(runner, 'docker', side_effect=docker):
                with self.assertRaisesRegex(runner.Refusal, '^local_docker_endpoint_required$'):
                    runner.preflight(True)
                self.assertEqual(len(calls), 1)
                self.assertEqual(calls[0][:2], ('context', 'inspect'))
                self.assertEqual(calls[0][2:-2], (context,) if context else ())

    def test_validated_endpoint_pins_engine_and_installer_children_after_context_switch(self):
        # Exercise the actual command()/child_environment() boundary. Only the
        # process transport is synthetic; no Docker daemon or shell is started.
        for endpoint in ('unix:///synthetic-docker.sock', 'tcp://127.0.0.1:1',
                         'tcp://localhost:65535'):
            for mode in ('host', 'explicit-context', 'selected-context'):
                calls, selected = [], [endpoint]
                environment = {'BASH_ENV': 'synthetic-startup', 'ENV': 'synthetic-startup'}
                if mode == 'host':
                    environment['DOCKER_HOST'] = endpoint
                elif mode == 'explicit-context':
                    environment.update(DOCKER_CONTEXT='synthetic-context',
                                       DOCKER_HOST='tcp://outside.example:2375')

                def process(args, **kwargs):
                    calls.append(args)
                    output = ''
                    if args[0] == 'docker' and args[1:3] == ['context', 'inspect']:
                        output = selected[0]
                    elif args[:4] == ['/bin/bash', '--noprofile', '--norc', '--version']:
                        output = 'GNU bash, version 3.2.57'
                    else:
                        self.assertEqual(kwargs['env'].get('DOCKER_HOST'), endpoint)
                        self.assertNotIn('DOCKER_CONTEXT', kwargs['env'])
                        self.assertNotIn('BASH_ENV', kwargs['env'])
                        self.assertNotIn('ENV', kwargs['env'])
                        # A concurrent context-file change must not redirect a
                        # later engine command, installer, or owned cleanup.
                        selected[0] = 'tcp://outside.example:2375'
                        if args[:2] == ['docker', 'info']:
                            output = 'linux|arm64'
                    return runner.subprocess.CompletedProcess(args, 0, stdout=output, stderr='')

                with self.subTest(endpoint=endpoint, mode=mode), \
                        patch.dict(os.environ, environment, clear=True), \
                        patch.object(runner.subprocess, 'run', side_effect=process), \
                        patch.object(runner, 'port_free', return_value=True):
                    runner.preflight(True)
                    runner.installer(Path('synthetic-installer.sh'))
                    runner.docker('rm', '--force', 'synthetic-owned-id')
                    inspections = [call for call in calls if call[:3] == ['docker', 'context', 'inspect']]
                    self.assertEqual(len(inspections), 0 if mode == 'host' else 1)
                    if mode == 'explicit-context':
                        self.assertEqual(inspections[0][3], 'synthetic-context')

    def test_cli_endpoint_refusal_does_not_expose_host_context_or_traceback(self):
        output, errors = io.StringIO(), io.StringIO()
        with tempfile.TemporaryDirectory() as folder, \
                patch.dict(os.environ, {'DOCKER_HOST': 'ssh://synthetic-private-host'}, clear=True), \
                patch.object(runner, 'command', return_value='GNU bash, version 3.2.57'), \
                patch.object(runner, 'docker') as docker, \
                patch.object(sys, 'argv', ['accept', '--approved-disposable-runner', '--check-only',
                                          '--report', str(Path(folder) / 'result.json')]), \
                contextlib.redirect_stdout(output), contextlib.redirect_stderr(errors):
            code = runner.main()
            self.assertEqual(code, 2)
            self.assertEqual(json.loads(output.getvalue())['reason'], 'local_docker_endpoint_required')
            docker.assert_not_called()
        self.assertNotIn('synthetic-private-host', output.getvalue() + errors.getvalue())
        self.assertEqual(errors.getvalue(), '')


if __name__ == '__main__':
    unittest.main()
