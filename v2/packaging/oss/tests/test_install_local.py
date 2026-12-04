"""Offline installer boundaries: fake CLIs, no daemon, network or accounts."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / 'install-local.sh'
FAKE = '''import json,os,sys,time
from pathlib import Path
state_file=Path(os.environ['SYNTHETIC_INSTALL_STATE'])
state=json.loads(state_file.read_text())
kind=Path(sys.argv[0]).name
args=sys.argv[1:]
state.setdefault('calls',[]).append([kind]+args)
if kind=='docker':
    step=args[0]
    if step=='container': step='containers'
    if step=='volume': step='volumes'
    if step!='context':
        host=os.environ.get('DOCKER_HOST')
        context=os.environ.get('DOCKER_CONTEXT')
        endpoint=state.get('endpoint','unix:///synthetic/docker.sock') if context or not host else host
        state.setdefault('engine_calls',[]).append({'step':step,'host':host,'context':context,'endpoint':endpoint})
elif kind=='curl': step='page'
else: step='host'
if state.get('hang')==step:
    state['hung_pid']=os.getpid()
    state_file.write_text(json.dumps(state))
    time.sleep(30)
if step=='pull' and state.get('volume_during_pull'):
    state['existing_volume']=state['volume_during_pull']
if step=='pull' and state.get('context_during_pull'):
    state['endpoint']=state['context_during_pull']
state_file.write_text(json.dumps(state))
print('synthetic-private-diagnostic',file=sys.stderr)
if state.get('fail')==step: sys.exit(7)
if kind=='uname': print(state.get('host','Linux'))
elif kind=='curl': sys.exit(0)
elif args[0]=='context': print(state.get('endpoint','unix:///synthetic/docker.sock'))
elif args[0]=='info': print(state.get('platform','linux|x86_64'))
elif args[0]=='container':
    if state.get('existing_container'): print('orkestr')
    for name in state.get('other_containers',[]): print(name)
elif args[0]=='volume':
    if state.get('existing_volume') and any(state['existing_volume'] in arg for arg in args):
        print(state['existing_volume'])
    for name in state.get('other_volumes',[]): print(name)
elif args[0]=='run': print('synthetic-container-id')
elif args[0]!='pull': sys.exit(99)
'''


class LocalInstaller(unittest.TestCase):
    def run_install(self, state, *args, overrides=None, timeout=7):
        with tempfile.TemporaryDirectory(prefix='synthetic local install ') as folder:
            root = Path(folder)
            state_file = root / 'state.json'
            state_file.write_text(json.dumps(state))
            for name in ('docker', 'curl', 'uname'):
                path = root / name
                path.write_text('#!' + sys.executable + '\n' + FAKE)
                path.chmod(0o755)
            env = dict(os.environ, PATH=str(root) + os.pathsep + os.environ['PATH'],
                       SYNTHETIC_INSTALL_STATE=str(state_file))
            for name in ('DOCKER_HOST', 'DOCKER_CONTEXT'):
                env.pop(name, None)
            env.update(overrides or {})
            result = subprocess.run(['bash', str(SCRIPT), *args], env=env,
                                    capture_output=True, text=True, timeout=timeout)
            after = json.loads(state_file.read_text())
            self.assertNotIn('synthetic-private-diagnostic', result.stdout + result.stderr)
            # No path may stop/remove objects, create accounts or alter settings.
            for call in after.get('calls', []):
                if call[0] == 'docker':
                    self.assertIn(call[1], ('context', 'info', 'container', 'volume', 'pull', 'run'))
                    if call[1] in ('context', 'container', 'volume'):
                        self.assertEqual(call[2], 'inspect' if call[1] == 'context' else 'ls')
            return result, after

    def mutations(self, state):
        return [c for c in state.get('calls', []) if c[:2] in (['docker', 'pull'], ['docker', 'run'])]

    def test_linux_and_mac_use_engine_os_and_architecture_aliases(self):
        for host, platform in [('Darwin', 'linux|aarch64'), ('Darwin', 'linux|arm64'),
                               ('Linux', 'linux|amd64'), ('Linux', 'linux|x86_64')]:
            with self.subTest(host=host, platform=platform):
                result, state = self.run_install({'host': host, 'platform': platform})
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('Setup page answered', result.stdout)
                self.assertIn('First-time setup', result.stdout)
                actions = self.mutations(state)
                self.assertEqual([x[1] for x in actions], ['pull', 'run'])
                self.assertEqual(actions[0][-1], 'ghcr.io/otcan/orkestr:v2.0.0-beta.6')
                run = actions[1]
                self.assertEqual(run[run.index('-p') + 1], '127.0.0.1:19822:19823')
                self.assertEqual([run[i + 1] for i, arg in enumerate(run) if arg == '-v'],
                                 ['orkestr-state:/state', 'orkestr-credentials:/credentials'])
                self.assertNotIn('--privileged', run)
                self.assertNotIn('-e', run)  # No unreleased password-only flag on beta.6.
                page = next(c for c in state['calls'] if c[0] == 'curl')
                self.assertEqual(page[1], '--disable')
                self.assertIn('--noproxy', page)

    def test_similarly_named_objects_do_not_block_a_fresh_install(self):
        result, state = self.run_install({'other_containers': ['other-orkestr', 'orkestr-backup'],
                                         'other_volumes': ['orkestr-state-copy', 'orkestr-credentials-copy']})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([x[1] for x in self.mutations(state)], ['pull', 'run'])

    def test_remote_endpoint_and_context_override_are_refused_before_info(self):
        for overrides in ({}, {'DOCKER_HOST': 'unix:///synthetic/local.sock',
                               'DOCKER_CONTEXT': 'synthetic-remote'},
                          {'DOCKER_HOST': 'ssh://synthetic.example'}):
            result, state = self.run_install({'endpoint': 'ssh://synthetic.example'}, overrides=overrides)
            self.assertEqual(result.returncode, 2)
            self.assertFalse(any(c[:2] == ['docker', 'info'] for c in state.get('calls', [])))
            self.assertEqual(self.mutations(state), [])

    def test_tcp_authority_and_port_must_be_exact_before_engine_contact(self):
        endpoints = (
            'tcp://127.0.0.1:2375@remote.example:2375',
            'tcp://localhost:2375@remote.example:2375',
            'tcp://127.0.0.1:2375/path', 'tcp://localhost:2375?host=remote.example',
            'tcp://127.0.0.1:0', 'tcp://localhost:65536',
            'tcp://localhost:00080', 'tcp://127.0.0.1:not-a-port',
            'unix://relative.sock',
        )
        for endpoint in endpoints:
            for overrides in ({}, {'DOCKER_HOST': endpoint}):
                with self.subTest(endpoint=endpoint, overrides=overrides):
                    result, state = self.run_install({'endpoint': endpoint}, '--dry-run',
                                                     overrides=overrides)
                    self.assertEqual(result.returncode, 2)
                    self.assertEqual(state.get('engine_calls', []), [])
                    self.assertEqual(self.mutations(state), [])

    def test_valid_local_endpoint_is_pinned_before_info(self):
        for endpoint in ('unix:///synthetic/docker.sock', 'tcp://127.0.0.1:1',
                         'tcp://localhost:65535'):
            with self.subTest(endpoint=endpoint):
                result, state = self.run_install({'endpoint': endpoint}, '--dry-run')
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(state['engine_calls'])
                for call in state['engine_calls']:
                    self.assertEqual(call['host'], endpoint)
                    self.assertIsNone(call['context'])

    def test_context_switch_during_pull_cannot_change_target_engine(self):
        for overrides in ({}, {'DOCKER_CONTEXT': 'synthetic-selected',
                               'DOCKER_HOST': 'ssh://unselected.example'}):
            with self.subTest(overrides=overrides):
                endpoint = 'unix:///synthetic/original.sock'
                result, state = self.run_install(
                    {'endpoint': endpoint, 'context_during_pull': 'ssh://remote.example'},
                    overrides=overrides)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(state['endpoint'], 'ssh://remote.example')
                self.assertEqual([x[1] for x in self.mutations(state)], ['pull', 'run'])
                for call in state['engine_calls']:
                    self.assertEqual(call['endpoint'], endpoint)
                    self.assertEqual(call['host'], endpoint)
                    self.assertIsNone(call['context'])

    def test_existing_container_or_either_volume_is_preserved(self):
        for state in ({'existing_container': True}, {'existing_volume': 'orkestr-state'},
                      {'existing_volume': 'orkestr-credentials'}):
            with self.subTest(state=state):
                result, after = self.run_install(state)
                self.assertEqual(result.returncode, 2)
                self.assertIn('already exist', result.stderr)
                self.assertEqual(self.mutations(after), [])

    def test_read_failures_and_unsupported_platform_do_not_install(self):
        for state in ({'fail': 'context'}, {'fail': 'info'}, {'fail': 'containers'},
                      {'fail': 'volumes'}, {'platform': 'darwin|arm64'},
                      {'platform': 'linux|unknown'}, {'host': 'OtherOS'}):
            with self.subTest(state=state):
                result, after = self.run_install(state)
                self.assertEqual(result.returncode, 2)
                self.assertEqual(self.mutations(after), [])

    def test_dry_run_never_pulls_starts_or_reads_page(self):
        result, state = self.run_install({}, '--dry-run')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('Dry run:', result.stdout)
        self.assertIn('docker run', result.stdout)
        self.assertEqual(self.mutations(state), [])
        self.assertFalse(any(c[0] == 'curl' for c in state['calls']))

    def test_pull_failure_never_starts_a_container(self):
        result, state = self.run_install({'fail': 'pull'})
        self.assertEqual(result.returncode, 2)
        self.assertEqual([c[1] for c in self.mutations(state)], ['pull'])
        self.assertNotIn('Setup page answered', result.stdout)

    def test_existing_volume_is_rechecked_after_a_slow_download(self):
        result, state = self.run_install({'volume_during_pull': 'orkestr-state'})
        self.assertEqual(result.returncode, 2)
        self.assertEqual([c[1] for c in self.mutations(state)], ['pull'])
        self.assertIn('already exist', result.stderr)

    def test_start_uncertainty_never_retries_or_removes_resources(self):
        result, state = self.run_install({'fail': 'run'})
        self.assertEqual(result.returncode, 2)
        self.assertEqual([c[1] for c in self.mutations(state)], ['pull', 'run'])
        self.assertIn('before retrying', result.stderr)
        self.assertNotIn('Setup page answered', result.stdout)

    def test_page_failure_keeps_installation_and_does_not_claim_readiness(self):
        result, state = self.run_install({'fail': 'page'}, '--timeout', '1')
        self.assertEqual(result.returncode, 2)
        self.assertIn('Keep the container and volumes', result.stderr)
        self.assertEqual([c[1] for c in self.mutations(state)], ['pull', 'run'])
        self.assertNotIn('Setup page answered', result.stdout)

    def test_hung_context_engine_pull_and_start_are_bounded_and_reaped(self):
        for step in ('context', 'info', 'pull', 'run'):
            with self.subTest(step=step):
                started = time.monotonic()
                result, state = self.run_install({'hang': step}, '--timeout', '1')
                self.assertEqual(result.returncode, 2)
                self.assertLess(time.monotonic() - started, 5)
                with self.assertRaises(ProcessLookupError):
                    os.kill(state['hung_pid'], 0)
                self.assertNotIn('Setup page answered', result.stdout)

    def test_invalid_args_and_help_never_call_any_cli(self):
        for args in (('--timeout', '0'), ('--timeout', '901'), ('--timeout', '01'),
                     ('--timeout',), ('--image', 'other'), ('--help',)):
            with self.subTest(args=args):
                result, state = self.run_install({}, *args)
                self.assertEqual(result.returncode, 0 if args == ('--help',) else 2)
                self.assertEqual(state.get('calls', []), [])

    def test_missing_docker_is_actionable(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / 'uname').write_text('#!/bin/sh\necho Linux\n')
            (root / 'uname').chmod(0o755)
            result = subprocess.run([shutil.which('bash'), str(SCRIPT)], env={'PATH': folder},
                                    text=True, capture_output=True)
            self.assertEqual(result.returncode, 2)
            self.assertIn('Docker CLI missing', result.stderr)


if __name__ == '__main__':
    unittest.main()
