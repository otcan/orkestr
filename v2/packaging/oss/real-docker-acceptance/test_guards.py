"""Validate opt-in/refusal boundaries without a daemon or a real installer run."""
import unittest
import io
import json
from email.message import Message
import urllib.error
import urllib.response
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
        bad = []
        swapped = [dict(valid[0], Destination='/credentials'), dict(valid[1], Destination='/state')]
        bad.append(swapped)
        missing_rw = dict(valid[0])
        del missing_rw['RW']
        bad.append([missing_rw, valid[1]])
        for field, value in (('RW', False), ('RW', 'true'), ('Type', 'bind'),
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


if __name__ == '__main__':
    unittest.main()
