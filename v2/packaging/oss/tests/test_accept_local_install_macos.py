"""Validate opt-in/refusal boundaries without a daemon or a real installer run."""
import io
import contextlib
import json
import os
import tempfile
import unittest
import sys
from pathlib import Path
import urllib.error
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import accept_local_install_macos as runner


class Guards(unittest.TestCase):
    def setUp(self):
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


if __name__ == '__main__':
    unittest.main()
