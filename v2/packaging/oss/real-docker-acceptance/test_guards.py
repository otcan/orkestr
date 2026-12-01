"""Validate opt-in/refusal boundaries without a daemon or a real installer run."""
import unittest
from unittest.mock import patch
import accept_install as runner


class Guards(unittest.TestCase):
    def test_explicit_disposable_confirmation_is_required_before_any_command(self):
        with patch.object(runner, 'docker') as docker, patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'approved_disposable_runner_required'):
                runner.run()
            docker.assert_not_called()
            install.assert_not_called()

    def test_non_linux_is_refused_before_docker(self):
        with patch.object(runner.platform, 'system', return_value='Darwin'), \
                patch.object(runner, 'docker') as docker:
            with self.assertRaisesRegex(runner.Refusal, 'linux_runner_required'):
                runner.preflight(True)
            docker.assert_not_called()

    def test_busy_container_engine_is_refused_before_install(self):
        with patch.object(runner.platform, 'system', return_value='Linux'), \
                patch.object(runner, 'docker', side_effect=['linux|amd64', 'synthetic-existing-container']), \
                patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'engine_has_existing_containers'):
                runner.run(True)
            install.assert_not_called()

    def test_existing_volume_is_refused_before_install(self):
        with patch.object(runner.platform, 'system', return_value='Linux'), \
                patch.object(runner, 'docker', side_effect=['linux|arm64', '', 'synthetic-existing-volume']), \
                patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'engine_has_existing_volumes'):
                runner.run(True)
            install.assert_not_called()

    def test_busy_loopback_port_is_refused(self):
        with patch.object(runner.platform, 'system', return_value='Linux'), \
                patch.object(runner, 'docker', side_effect=['linux|x86_64', '', '']), \
                patch.object(runner, 'port_free', return_value=False), \
                patch.object(runner, 'installer') as install:
            with self.assertRaisesRegex(runner.Refusal, 'loopback_port_19822_in_use'):
                runner.run(True)
            install.assert_not_called()

    def test_check_only_on_empty_approved_runner_does_not_install(self):
        with patch.object(runner.platform, 'system', return_value='Linux'), \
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


if __name__ == '__main__':
    unittest.main()
