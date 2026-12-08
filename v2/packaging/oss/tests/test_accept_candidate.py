"""Exact-candidate acceptance runner: identity, guards and refusals without a
Docker daemon (synthetic `docker save` archives; Docker calls are recorded)."""
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import accept_candidate as runner  # noqa: E402

SOURCE = 'a' * 40


def save_archive(path, arch='amd64', env=None, images=1, manifest=True, oci=False, oci_config=None, big_manifest=False):
    """A minimal `docker save` archive; returns (sha256 of the file, image id).
    With `oci`, also index.json and an OCI manifest blob (as Docker 25+ writes)."""
    config = json.dumps({'os': 'linux', 'architecture': arch,
                         'config': {'Env': env or ['PATH=/usr/bin']}}).encode()
    image_id = 'sha256:' + hashlib.sha256(config).hexdigest()
    with tarfile.open(path, 'w') as archive:
        def add(name, data):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
        add('blobs/sha256/' + image_id[7:], config)
        add('blobs/sha256/' + 'b' * 64, b'layer')
        if manifest:
            entry = {'Config': 'blobs/sha256/' + image_id[7:], 'RepoTags': None, 'Layers': ['blobs/sha256/' + 'b' * 64]}
            data = json.dumps([entry] * images).encode()
            add('manifest.json', data + (b' ' * (1024 * 1024) if big_manifest else b''))
        if oci:
            oci_manifest = json.dumps({'mediaType': 'application/vnd.oci.image.manifest.v1+json',
                                       'config': {'digest': oci_config or image_id}}).encode()
            digest = 'sha256:' + hashlib.sha256(oci_manifest).hexdigest()
            add('blobs/sha256/' + digest[7:], oci_manifest)
            add('index.json', json.dumps({'manifests': [{'digest': digest}]}).encode())
            save_archive.manifest_digest = digest
    return hashlib.sha256(Path(path).read_bytes()).hexdigest(), image_id


class Base(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.dir = Path(self.temp.name)
        self.archive = self.dir / 'candidate.tar'
        self.archive_sha, self.image_id = save_archive(self.archive)
        # A Linux x86_64 host named "disposable", no production markers.
        for name, value in (('system', 'Linux'), ('machine', 'x86_64')):
            mock = patch.object(runner.platform, name, return_value=value)
            mock.start()
            self.addCleanup(mock.stop)
        host = patch.object(runner.socket, 'gethostname', return_value='disposable')
        host.start()
        self.addCleanup(host.stop)
        markers = patch.object(runner, 'PRODUCTION_MARKERS', (str(self.dir / 'no-such-marker'),))
        markers.start()
        self.addCleanup(markers.stop)
        environment = patch.dict(os.environ, {'DOCKER_HOST': 'unix:///synthetic-docker.sock', 'DOCKER_CONTEXT': '',
                                              'DOCKER_DEFAULT_PLATFORM': ''})
        environment.start()
        self.addCleanup(environment.stop)
        port = patch.object(runner.mac, 'port_free', return_value=True)
        port.start()
        self.addCleanup(port.stop)
        quiet = patch.object(runner, 'print', create=True)
        quiet.start()
        self.addCleanup(quiet.stop)

    def args(self, mode='preflight', **changes):
        values = ['--source', SOURCE, '--image-archive', str(self.archive), '--archive-sha256', self.archive_sha,
                  '--image-id', self.image_id, '--platform', 'linux/amd64', '--approved-disposable-host', 'disposable',
                  '--report', str(self.dir / 'report.json')]
        for key, value in changes.items():
            flag = '--' + key.replace('_', '-')
            if flag in values:
                values[values.index(flag) + 1] = value
            else:
                values += [flag, value]
        return [mode, *values]

    def report(self):
        return json.loads((self.dir / 'report.json').read_text())

    def engine(self, answers=None, calls=None):
        """A fake `docker` that records calls and answers by command prefix."""
        answers = {'info': 'linux|x86_64', **(answers or {})}
        recorded = calls if calls is not None else []

        def docker(*args):
            recorded.append(args)
            for prefix, value in answers.items():
                if ' '.join(args).startswith(prefix):
                    return value(args) if callable(value) else value
            return ''
        return patch.object(runner.mac, 'docker', side_effect=docker), recorded


class ArchiveIdentity(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.dir = Path(self.temp.name)

    def test_a_matching_archive_is_accepted_without_docker(self):
        sha, image = save_archive(self.dir / 'a.tar')
        self.assertEqual(runner.check_archive(self.dir / 'a.tar', sha, image, 'linux/amd64')['image_id'], image)

    def test_the_image_workflows_gzip_archive_is_accepted(self):
        # v2-image.yml: docker save ... | gzip -1 > orkestr-oss-test-<arch>.tar.gz
        import gzip
        sha, image = save_archive(self.dir / 'a.tar', arch='arm64')
        (self.dir / 'a.tar.gz').write_bytes(gzip.compress((self.dir / 'a.tar').read_bytes(), compresslevel=1))
        gz_sha = hashlib.sha256((self.dir / 'a.tar.gz').read_bytes()).hexdigest()
        self.assertEqual(runner.check_archive(self.dir / 'a.tar.gz', gz_sha, image, 'linux/arm64')['image_id'], image)
        with self.assertRaisesRegex(runner.Refusal, 'archive_sha256_mismatch'):
            runner.check_archive(self.dir / 'a.tar.gz', sha, image, 'linux/arm64')

    def test_containerd_store_ids_are_accepted_only_for_a_verified_manifest_of_this_image(self):
        sha, image = save_archive(self.dir / 'o.tar', oci=True)
        manifest = save_archive.manifest_digest
        self.assertEqual(runner.check_archive(self.dir / 'o.tar', sha, image, 'linux/amd64')['accepted_loaded_ids'],
                         sorted([image, manifest]))
        # A manifest for another config is not accepted.
        other_sha, other_image = save_archive(self.dir / 'x.tar', oci=True, oci_config='sha256:' + 'c' * 64)
        self.assertEqual(runner.check_archive(self.dir / 'x.tar', other_sha, other_image, 'linux/amd64')['accepted_loaded_ids'],
                         [other_image])

    def test_an_oversized_manifest_is_refused_unread(self):
        sha, image = save_archive(self.dir / 'big.tar', big_manifest=True)
        with self.assertRaisesRegex(runner.Refusal, 'archive_format_unsupported'):
            runner.check_archive(self.dir / 'big.tar', sha, image, 'linux/amd64')

    def test_identity_platform_secret_and_format_refusals(self):
        sha, image = save_archive(self.dir / 'a.tar')
        cases = [
            (lambda: runner.check_archive(self.dir / 'a.tar', 'f' * 64, image, 'linux/amd64'), 'archive_sha256_mismatch'),
            (lambda: runner.check_archive(self.dir / 'a.tar', sha, 'sha256:' + 'c' * 64, 'linux/amd64'), 'archive_image_identity_mismatch'),
            (lambda: runner.check_archive(self.dir / 'a.tar', sha, image, 'linux/arm64'), 'archive_platform_mismatch'),
        ]
        secret_sha, secret_image = save_archive(self.dir / 's.tar', env=['PATH=/x', 'OPENAI_API_KEY=synthetic'])
        cases.append((lambda: runner.check_archive(self.dir / 's.tar', secret_sha, secret_image, 'linux/amd64'),
                      'archive_contains_secret_environment'))
        two_sha, two_image = save_archive(self.dir / 't.tar', images=2)
        cases.append((lambda: runner.check_archive(self.dir / 't.tar', two_sha, two_image, 'linux/amd64'),
                      'archive_must_hold_exactly_one_image'))
        bare_sha, bare_image = save_archive(self.dir / 'm.tar', manifest=False)
        cases.append((lambda: runner.check_archive(self.dir / 'm.tar', bare_sha, bare_image, 'linux/amd64'),
                      'archive_format_unsupported'))
        (self.dir / 'junk.tar').write_bytes(b'not a tar')
        junk = hashlib.sha256(b'not a tar').hexdigest()
        cases.append((lambda: runner.check_archive(self.dir / 'junk.tar', junk, image, 'linux/amd64'), 'archive_format_unsupported'))
        for call, reason in cases:
            with self.assertRaisesRegex(runner.Refusal, reason):
                call()


class Modes(Base):
    def test_archive_check_needs_no_host_approval_or_docker(self):
        docker, calls = self.engine()
        with docker:
            self.assertEqual(runner.main(self.args('archive-check', approved_disposable_host='')), 0)
        self.assertEqual(calls, [])
        report = self.report()
        self.assertEqual((report['state'], report['image_id'], report['provider_calls']), ('archive_verified', self.image_id, 0))
        self.assertEqual(set(report['tools_sha256']), {'accept_candidate.py', 'fresh_install.py', 'accept_local_install_macos.py'})

    def test_input_refusals_happen_before_any_docker_call(self):
        docker, calls = self.engine()
        with docker:
            for changes, reason in [
                ({'source': 'main'}, 'exact_source_sha_required'),
                ({'source': 'A' * 40}, 'exact_source_sha_required'),
                ({'archive_sha256': 'abc'}, 'archive_sha256_required'),
                ({'image_id': 'orkestr:beta'}, 'image_id_required'),
                ({'platform': 'linux/386'}, 'platform_must_be_linux_amd64_or_linux_arm64'),
                ({'image_archive': str(self.dir / 'missing.tar')}, 'image_archive_not_a_regular_file'),
            ]:
                self.assertEqual(runner.main(self.args(**changes)), 2, reason)
                self.assertEqual(self.report()['reason'], reason)
        self.assertEqual(calls, [])

    def test_host_guards_refuse_before_docker(self):
        docker, calls = self.engine()
        marker = self.dir / 'opt-orkestr'
        with docker:
            self.assertEqual(runner.main(self.args(approved_disposable_host='')), 2)
            self.assertEqual(self.report()['reason'], 'approved_disposable_host_required')
            self.assertEqual(runner.main(self.args(approved_disposable_host='prod-host')), 2)
            self.assertEqual(self.report()['reason'], 'approved_host_mismatch')
            marker.mkdir()
            with patch.object(runner, 'PRODUCTION_MARKERS', (str(marker),)):
                self.assertEqual(runner.main(self.args()), 2)
            self.assertEqual(self.report()['reason'], 'production_or_shared_host_refused')
            with patch.dict(os.environ, {'DOCKER_DEFAULT_PLATFORM': 'linux/arm64'}):
                self.assertEqual(runner.main(self.args()), 2)
            self.assertEqual(self.report()['reason'], 'non_native_default_platform')
        self.assertEqual(calls, [])

    def test_platform_distinction_mac_and_linux_native_only(self):
        arm_sha, arm_image = save_archive(self.dir / 'arm.tar', arch='arm64')
        docker, _ = self.engine({'info': 'linux|aarch64'})
        with docker:
            # The amd64 host cannot take an arm64 candidate (no emulation).
            self.assertEqual(runner.main(self.args(image_archive=str(self.dir / 'arm.tar'), archive_sha256=arm_sha,
                                                   image_id=arm_image, platform='linux/arm64')), 2)
            self.assertEqual(self.report()['reason'], 'platform_mismatch_no_emulation')
            with patch.object(runner.platform, 'system', return_value='Darwin'), \
                    patch.object(runner.platform, 'machine', return_value='arm64'):
                self.assertEqual(runner.main(self.args(image_archive=str(self.dir / 'arm.tar'), archive_sha256=arm_sha,
                                                       image_id=arm_image, platform='linux/arm64')), 0)
                self.assertEqual((self.report()['host_kind'], self.report()['state']), ('mac', 'eligible_not_run'))
                # An Intel Mac is not a supported host.
                with patch.object(runner.platform, 'machine', return_value='x86_64'):
                    self.assertEqual(runner.main(self.args()), 2)
                self.assertEqual(self.report()['reason'], 'unsupported_host_platform')

    def test_engine_guards(self):
        for answers, reason in [
            ({'info': 'linux|aarch64'}, 'unsupported_engine_platform'),
            ({'container ls': 'abc'}, 'engine_has_existing_containers'),
            ({'volume ls': 'orkestr-state'}, 'engine_has_existing_volumes'),
            ({'image ls': 'sha256:' + 'd' * 64}, 'engine_has_existing_images'),
        ]:
            docker, _ = self.engine(answers)
            with docker:
                self.assertEqual(runner.main(self.args()), 2, reason)
            self.assertEqual(self.report()['reason'], reason)
        with patch.dict(os.environ, {'DOCKER_HOST': 'tcp://10.0.0.5:2375'}):
            docker, _ = self.engine()
            with docker:
                self.assertEqual(runner.main(self.args()), 2)
            self.assertEqual(self.report()['reason'], 'local_docker_endpoint_required')
        docker, _ = self.engine()
        with docker, patch.object(runner.mac, 'port_free', return_value=False):
            self.assertEqual(runner.main(self.args()), 2)
        self.assertEqual(self.report()['reason'], 'loopback_port_19822_in_use')

    def test_preflight_passes_on_an_empty_native_engine_and_loads_nothing(self):
        docker, calls = self.engine()
        with docker:
            self.assertEqual(runner.main(self.args()), 0)
        self.assertEqual(self.report()['state'], 'eligible_not_run')
        self.assertFalse(any(call[0] in ('load', 'run', 'rm', 'volume') and call[:2] != ('volume', 'ls') for call in calls))

    def test_a_loaded_image_that_is_not_the_archive_image_is_refused_and_kept(self):
        loads = []
        docker, calls = self.engine({'image ls --all --quiet --no-trunc': 'sha256:' + 'e' * 64})
        with docker, patch.object(runner.mac, 'command', side_effect=lambda args, timeout=30: loads.append(args) or ''):
            self.assertEqual(runner.main(self.args('synthetic')), 2)
        self.assertEqual(self.report()['reason'], 'loaded_image_identity_mismatch_state_preserved')
        self.assertEqual(loads[0][:3], ['docker', 'load', '--input'])
        self.assertFalse(any(call[:2] == ('image', 'rm') for call in calls), 'nothing removed')

    def synthetic_run(self, fresh_report, returncode=0):
        state = {'loaded': False}

        def image_ls(args):
            if '--no-trunc' in args:
                return self.image_id
            return self.image_id if state['loaded'] and not state.get('removed') else ''

        def image_rm(args):
            state['removed'] = True
            return ''
        docker, calls = self.engine({'image ls': image_ls, 'image rm': image_rm})

        def command(args, timeout=30):
            state['loaded'] = True
            return ''

        def fake_fresh(cmd, **kwargs):
            report_path = Path(cmd[cmd.index('--report') + 1])
            report_path.write_text(json.dumps(fresh_report))
            self.assertIn('--keep-on-failure', cmd)
            self.assertEqual(cmd[cmd.index('--image') + 1], self.image_id)
            self.assertEqual(cmd[cmd.index('--source') + 1], SOURCE)
            return type('Result', (), {'returncode': returncode})()
        with docker, patch.object(runner.mac, 'command', side_effect=command), \
                patch.object(runner.subprocess, 'run', side_effect=fake_fresh):
            code = runner.main(self.args('synthetic'))
        return code, calls

    def test_synthetic_success_removes_only_the_loaded_image(self):
        code, calls = self.synthetic_run({'passed': True, 'checks': ['x']})
        self.assertEqual(code, 0)
        self.assertEqual(self.report()['state'], 'completed')
        removals = [call for call in calls if 'rm' in call]
        self.assertEqual(removals, [('image', 'rm', self.image_id)])

    def test_synthetic_failure_keeps_everything(self):
        code, calls = self.synthetic_run({'passed': False, 'preserved': {'container': 'orkestr-fresh-x', 'volumes': []}}, returncode=1)
        self.assertEqual(code, 2)
        self.assertEqual(self.report()['reason'], 'synthetic_fresh_install_failed_state_preserved')
        self.assertFalse(any('rm' in call for call in calls))

    def handoff(self, mounts=None, ports=None, health=None):
        names = {}

        def volume_create(args):
            names.setdefault('volumes', []).append(args[-1])
            return args[-1]

        def run(args):
            names['container'] = args[args.index('--name') + 1]
            names['args'] = args
            return 'f' * 64

        def inspect(args):
            name = names['container']
            if '{{json .Mounts}}' in args:
                return json.dumps(mounts(name) if mounts else [
                    {'Name': name + '-state', 'Type': 'volume', 'Destination': '/state', 'RW': True},
                    {'Name': name + '-credentials', 'Type': 'volume', 'Destination': '/credentials', 'RW': True}])
            return json.dumps(ports or {'19823/tcp': [{'HostIp': '127.0.0.1', 'HostPort': '19822'}]})
        docker, calls = self.engine({'image ls --all --quiet --no-trunc': self.image_id, 'volume create': volume_create,
                                     'run': run, 'container inspect': inspect})
        with docker, patch.object(runner.mac, 'command', return_value=''), \
                patch.object(runner, 'health_exact', side_effect=health or (lambda source: None)):
            code = runner.main(self.args('owner-handoff'))
        return code, calls, names

    def test_owner_handoff_starts_loopback_only_and_hands_over_without_secrets(self):
        code, calls, names = self.handoff()
        self.assertEqual(code, 0)
        report = self.report()
        self.assertEqual((report['state'], report['provider_calls'], report['real_accounts']), ('awaiting_owner', 0, 0))
        self.assertIn('127.0.0.1:19822:19823', names['args'])
        self.assertIn('SYS_PTRACE', names['args'])
        self.assertTrue(all(f'orkestr.acceptance.run={report["run_id"]}' in call for call in calls
                            if call[:2] == ('volume', 'create')))
        text = json.dumps(report)
        self.assertNotRegex(text, r'(?i)token["\']?\s*[:=]\s*["\'][A-Za-z0-9]')
        self.assertTrue(any('never a public URL' in line for line in report['owner_checklist']))
        self.assertTrue(any('the runner never reads it' in line for line in report['owner_checklist']))
        self.assertFalse(any(call[0] == 'rm' for call in calls), 'the instance stays for the owner')

    def test_owner_handoff_refusals_keep_state(self):
        for kwargs, reason in [
            ({'mounts': lambda name: [{'Name': name + '-state', 'Type': 'bind', 'Destination': '/state', 'RW': True}]},
             'unexpected_mount_inventory_state_preserved'),
            ({'ports': {'19823/tcp': [{'HostIp': '0.0.0.0', 'HostPort': '19822'}]}}, 'unexpected_port_binding_state_preserved'),
            ({'health': lambda source: (_ for _ in ()).throw(runner.Refusal('exact_source_health_not_observed_state_preserved'))},
             'exact_source_health_not_observed_state_preserved'),
        ]:
            code, calls, _ = self.handoff(**kwargs)
            self.assertEqual(code, 2, reason)
            self.assertEqual(self.report()['reason'], reason)
            self.assertFalse(any(call[0] == 'rm' or call[:2] in (('volume', 'rm'), ('image', 'rm')) for call in calls))

    def test_cleanup_removes_only_resources_labelled_for_the_run(self):
        run_id = 'abcdef012345'
        removed = {}

        def ls(args):
            if '--filter' in args:
                assert args[args.index('--filter') + 1] == f'label=orkestr.acceptance.run={run_id}'
                return 'c1' if args[0] == 'container' else 'v1\nv2'
            return '' if removed.get('done') else 'x'

        def image_rm(args):
            removed['done'] = True
            return ''
        docker, calls = self.engine({'container ls': ls, 'volume ls': ls,
                                     'image ls': lambda args: '' if removed.get('done') else self.image_id, 'image rm': image_rm})
        with docker:
            self.assertEqual(runner.main(self.args('cleanup', run_id=run_id)), 0)
        self.assertIn(('rm', '--force', 'c1'), calls)
        self.assertIn(('volume', 'rm', 'v1', 'v2'), calls)
        self.assertIn(('image', 'rm', self.image_id), calls)
        self.assertEqual(self.report()['state'], 'cleaned')

    def test_cleanup_refuses_without_an_exact_owned_set(self):
        docker, calls = self.engine({'container ls': 'c1\nc2', 'volume ls': 'v1\nv2'})
        with docker:
            self.assertEqual(runner.main(self.args('cleanup', run_id='abcdef012345')), 2)
            self.assertEqual(self.report()['reason'], 'owned_resources_not_found_exactly')
            self.assertEqual(runner.main(self.args('cleanup', run_id='../x')), 2)
            self.assertEqual(self.report()['reason'], 'run_id_required')
        self.assertFalse(any('rm' in call for call in calls))

    def test_unexpected_errors_withhold_details(self):
        with patch.object(runner, 'check_archive', side_effect=RuntimeError('/secret/path token=abc')):
            self.assertEqual(runner.main(self.args('archive-check')), 2)
        report = self.report()
        self.assertEqual(report['reason'], 'unexpected_error_details_withheld')
        self.assertNotIn('secret', json.dumps(report))


class FreshInstallKeepOnFailure(unittest.TestCase):
    def test_flag_is_opt_in_and_only_skips_cleanup_on_failure(self):
        source = (Path(__file__).resolve().parents[1] / 'fresh_install.py').read_text()
        self.assertIn("p.add_argument('--keep-on-failure', action='store_true'", source)
        self.assertIn("if report['passed'] or not a.keep_on_failure:", source)
        self.assertIn("report['preserved'] = {'container': name, 'volumes': created}", source)


if __name__ == '__main__':
    unittest.main()


class Fixes(Base):
    def test_load_accepts_the_containerd_manifest_digest_and_refuses_anything_else(self):
        self.archive_sha, self.image_id = save_archive(self.archive, oci=True)
        manifest = save_archive.manifest_digest
        for loaded, code in [(manifest, 0), (self.image_id, 0), ('sha256:' + 'e' * 64, 2), (manifest + '\n' + self.image_id, 2)]:
            docker, calls = self.engine({'image ls --all --quiet --no-trunc': loaded})
            with docker, patch.object(runner.mac, 'command', return_value=''), \
                    patch.object(runner, 'start_for_owner',
                                 side_effect=lambda args, report, used, run_id, name: report.update(state='awaiting_owner', used=used, passed=True) or report):
                self.assertEqual(runner.main(self.args('owner-handoff')), code, loaded)
            if code == 0:
                self.assertEqual(self.report()['used'], loaded, 'the container uses the id Docker reports')
            else:
                self.assertEqual(self.report()['reason'], 'loaded_image_identity_mismatch_state_preserved')

    def test_a_fresh_install_timeout_names_what_it_left_and_keeps_it(self):
        state = {'loaded': False}

        def image_ls(args):
            return self.image_id if state['loaded'] else ''

        def command(args, timeout=30):
            state['loaded'] = True
            return ''
        docker, calls = self.engine({'image ls': image_ls, 'container ls --all --format': 'orkestr-fresh-0a1b2c',
                                     'volume ls --format': 'orkestr-fresh-0a1b2c-state\norkestr-fresh-0a1b2c-credentials'})
        with docker, patch.object(runner.mac, 'command', side_effect=command), \
                patch.object(runner.subprocess, 'run', side_effect=runner.subprocess.TimeoutExpired('fresh_install.py', 1800)):
            self.assertEqual(runner.main(self.args('synthetic')), 2)
        report = self.report()
        self.assertEqual(report['reason'], 'synthetic_fresh_install_timed_out_state_preserved')
        self.assertEqual(report['preserved'], {'containers': ['orkestr-fresh-0a1b2c'],
                                               'volumes': ['orkestr-fresh-0a1b2c-state', 'orkestr-fresh-0a1b2c-credentials'],
                                               'images': [self.image_id]})
        self.assertFalse(any('rm' in call for call in calls))

    def test_a_partly_failed_handoff_reports_its_run_id_and_cleanup_removes_what_exists(self):
        names = {}

        def volume_create(args):
            names['volumes'] = names.get('volumes', []) + [args[-1]]
            return args[-1]
        docker, calls = self.engine({'image ls --all --quiet --no-trunc': self.image_id, 'volume create': volume_create,
                                     'run': lambda args: (_ for _ in ()).throw(runner.Refusal('command_failed'))})
        with docker, patch.object(runner.mac, 'command', return_value=''):
            self.assertEqual(runner.main(self.args('owner-handoff')), 2)
        report = self.report()
        self.assertEqual(report['reason'], 'command_failed')
        run_id = report['run_id']
        self.assertTrue(report['container'].endswith(run_id))
        self.assertFalse(any('rm' in call for call in calls), 'kept for review')
        # cleanup: no container, two labelled volumes, the loaded image.
        removed = {}

        def ls(args):
            if '--filter' in args:
                return '' if args[0] == 'container' else 'v1\nv2'
            return '' if removed.get('done') else 'x'
        docker, calls = self.engine({'container ls': ls, 'volume ls': ls, 'image rm': lambda args: removed.update(done=True) or '',
                                     'image ls': lambda args: '' if removed.get('done') else self.image_id})
        with docker:
            self.assertEqual(runner.main(self.args('cleanup', run_id=run_id)), 0)
        self.assertIn(('volume', 'rm', 'v1', 'v2'), calls)
        self.assertFalse(any(call[:2] == ('rm', '--force') for call in calls))
        self.assertIn(('image', 'rm', self.image_id), calls)
