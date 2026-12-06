"""Opt-in REAL Docker installer acceptance on an approved disposable native Apple Silicon runner."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import socket
import subprocess
import time
import urllib.request
import urllib.error

SOURCE = 'f1def0d3318065ca63c9675eefbe99fded343db0'
INSTALLER_HASH = 'c7fdea5cdfe8be9bd143392f532b46851eb5db02b5bc8780227aea760d8d1788'
IMAGE = 'ghcr.io/otcan/orkestr:v2.0.0-beta.6'
APP_SOURCE = '114a49fbefc97449e74b3cf74be27c3deebfa135'
VOLUMES = ['orkestr-credentials', 'orkestr-state']


class Refusal(Exception):
    pass


class NoHealthRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, request, response, code, message, headers, new_url):
        # Return the original response as an HTTPError, which health() closes.
        # The fixed local health endpoint must never lead to a second URL.
        return None


def child_environment():
    # Preflight pins the validated Docker endpoint for every later child.
    # Never source inherited shell files.
    return {key: value for key, value in os.environ.items() if key not in ('BASH_ENV', 'ENV')}


def command(args, timeout=30):
    try:
        value = subprocess.run(args, env=child_environment(), text=True,
                               capture_output=True, timeout=timeout)
    except (OSError, subprocess.TimeoutExpired):
        raise Refusal('command_unavailable_or_timed_out') from None
    if value.returncode:
        raise Refusal('command_failed')
    return value.stdout.strip()


def docker(*args):
    return command(['docker', *args], timeout=60)


def pin_local_engine():
    # Match Docker's precedence without contacting the selected engine. Context
    # inspection reads local CLI metadata; every engine call follows this guard.
    context = os.environ.get('DOCKER_CONTEXT', '')
    endpoint = os.environ.get('DOCKER_HOST', '')
    if context:
        endpoint = docker('context', 'inspect', context, '--format', '{{.Endpoints.docker.Host}}')
    elif not endpoint:
        endpoint = docker('context', 'inspect', '--format', '{{.Endpoints.docker.Host}}')
    tcp = re.fullmatch(r'tcp://(?:127[.]0[.]0[.]1|localhost):([1-9][0-9]{0,4})', endpoint)
    unix = endpoint.startswith('unix:///') and not any(char in endpoint for char in '\x00\r\n')
    if not unix and not (tcp and int(tcp.group(1)) <= 65535):
        raise Refusal('local_docker_endpoint_required')
    # A context switch during installation must not redirect inspection or
    # cleanup to a different engine. DOCKER_CONTEXT would override DOCKER_HOST.
    os.environ['DOCKER_HOST'] = endpoint
    os.environ.pop('DOCKER_CONTEXT', None)


def port_free():
    try:
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 19822))
        return True
    except OSError:
        return False


def preflight(approved):
    if not approved:
        raise Refusal('approved_disposable_runner_required')
    if platform.system() != 'Darwin' or platform.machine() != 'arm64':
        raise Refusal('native_apple_silicon_runner_required')
    bash_version = command(['/bin/bash', '--noprofile', '--norc', '--version'])
    if not re.search(r'version 3\.2\.', bash_version):
        raise Refusal('system_bash_32_required')
    # DOCKER_DEFAULT_PLATFORM silently makes the installer's pull and run use
    # another architecture; the engine would still report arm64.
    if os.environ.get('DOCKER_DEFAULT_PLATFORM', '') not in ('', 'linux/arm64', 'linux/arm64/v8'):
        raise Refusal('non_native_default_platform')
    pin_local_engine()
    if docker('info', '--format', '{{.OSType}}|{{.Architecture}}') not in (
            'linux|arm64', 'linux|aarch64'):
        raise Refusal('unsupported_engine_platform')
    # Never infer disposability from having Docker access. These checks are
    # additional constraints on the caller's explicit runner authorization.
    if docker('container', 'ls', '--all', '--quiet'):
        raise Refusal('engine_has_existing_containers')
    if docker('volume', 'ls', '--quiet'):
        raise Refusal('engine_has_existing_volumes')
    if not port_free():
        raise Refusal('loopback_port_19822_in_use')


def health():
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoHealthRedirect())
    deadline = time.monotonic() + 90
    while time.monotonic() < deadline:
        try:
            with opener.open('http://127.0.0.1:19822/api/v2/health', timeout=3) as response:
                value = json.loads(response.read(65536))
            if value.get('status') == 'ok' and value.get('build', {}).get('source_commit') == APP_SOURCE:
                return
        except urllib.error.HTTPError as error:
            error.close()
            if 300 <= error.code < 400:
                raise Refusal('health_redirect_refused') from None
        except (OSError, ValueError):
            pass
        time.sleep(1)
    raise Refusal('exact_release_health_not_observed')


def installer(source):
    try:
        return subprocess.run(['/bin/bash', '--noprofile', '--norc', str(source)],
                              env=child_environment(), capture_output=True, text=True, timeout=1200)
    except (OSError, subprocess.TimeoutExpired):
        raise Refusal('installer_unavailable_or_timed_out') from None


def validate_mounts(mounts):
    expected = {'orkestr-state': '/state', 'orkestr-credentials': '/credentials'}
    if not isinstance(mounts, list) or len(mounts) != len(expected):
        raise Refusal('unexpected_mount_inventory')
    seen = set()
    for mount in mounts:
        if not isinstance(mount, dict):
            raise Refusal('unexpected_mount_inventory')
        name = mount.get('Name')
        if (not isinstance(name, str) or name not in expected or name in seen
                or mount.get('Type') != 'volume' or mount.get('Destination') != expected[name]
                or mount.get('RW') is not True):
            raise Refusal('unexpected_mount_inventory')
        seen.add(name)


def run(approved=False, check_only=False):
    source = Path(__file__).with_name('install-local.sh')
    if hashlib.sha256(source.read_bytes()).hexdigest() != INSTALLER_HASH:
        raise Refusal('frozen_installer_hash_mismatch')
    preflight(approved)
    report = {'installer_commit': SOURCE, 'installer_sha256': INSTALLER_HASH,
              'image': IMAGE, 'expected_application_source': APP_SOURCE,
              'actual_os': platform.system(), 'actual_arch': platform.machine(),
              'installer_shell': '/bin/bash 3.2',
              'provider_calls': 0, 'real_accounts': 0, 'checks': []}
    if check_only:
        report.update(state='eligible_not_run', passed=False)
        return report
    first = installer(source)
    if first.returncode != 0:
        # A failed start may already have created state. Preserve it for review;
        # never reset or retry automatically based on a missing acknowledgement.
        raise Refusal('first_install_failed_or_uncertain_state_preserved')
    cid = docker('container', 'inspect', '--format', '{{.Id}}', 'orkestr')
    if not re.fullmatch('[a-f0-9]{64}', cid):
        raise Refusal('unexpected_container_identity')
    if docker('container', 'inspect', '--format', '{{.Config.Image}}', cid) != IMAGE:
        raise Refusal('unexpected_image')
    mounts = json.loads(docker('container', 'inspect', '--format', '{{json .Mounts}}', cid))
    validate_mounts(mounts)
    ports = json.loads(docker('container', 'inspect', '--format', '{{json .NetworkSettings.Ports}}', cid))
    if ports.get('19823/tcp') != [{'HostIp': '127.0.0.1', 'HostPort': '19822'}]:
        raise Refusal('unexpected_port_binding')
    # The tag is multi-arch and the health check cannot tell the architectures
    # apart: require that the container really runs the native arm64 image.
    image_id = docker('container', 'inspect', '--format', '{{.Image}}', cid)
    if not re.fullmatch('sha256:[a-f0-9]{64}', image_id):
        raise Refusal('unexpected_image_identity')
    if docker('image', 'inspect', '--format', '{{.Os}}|{{.Architecture}}', image_id) != 'linux|arm64':
        raise Refusal('native_arm64_image_required')
    report['image_platform'] = 'linux/arm64'
    health()
    report['checks'].append('first_install_exact_release_health_and_isolated_mounts')
    report['image_digests'] = json.loads(docker('image', 'inspect', '--format', '{{json .RepoDigests}}', IMAGE))
    marker = '/state/.oss-disposable-acceptance-marker'
    docker('exec', '--user', '0:0', cid, '/usr/bin/python3', '-I', '-S', '-B', '-c',
           "from pathlib import Path; Path('" + marker + "').write_text('synthetic-install-marker')")
    second = installer(source)
    if second.returncode != 2 or 'already exists' not in second.stderr:
        raise Refusal('repeat_did_not_refuse_existing_installation')
    if docker('container', 'inspect', '--format', '{{.Id}}', 'orkestr') != cid:
        raise Refusal('repeat_replaced_container')
    report['checks'].append('repeat_refuses_existing_installation_and_preserves_identity')
    docker('restart', '--time', '20', cid)
    health()
    docker('exec', '--user', '0:0', cid, '/usr/bin/python3', '-I', '-S', '-B', '-c',
           "from pathlib import Path; assert Path('" + marker + "').read_text() == 'synthetic-install-marker'")
    if docker('container', 'inspect', '--format', '{{.Id}}', 'orkestr') != cid:
        raise Refusal('restart_changed_container_identity')
    report['checks'].append('restart_preserves_identity_marker_and_exact_release_health')
    report['container_identity_sha256'] = hashlib.sha256(cid.encode()).hexdigest()
    # Only after successful ownership checks on an explicitly exclusive runner.
    # Failures above preserve their state; no prune/down or host-service action.
    docker('rm', '--force', cid)
    docker('volume', 'rm', *VOLUMES)
    if docker('container', 'ls', '--all', '--quiet') or docker('volume', 'ls', '--quiet'):
        raise Refusal('runner_cleanup_not_empty')
    report['checks'].append('owned_resources_removed_without_global_cleanup')
    report.update(state='completed', passed=True)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--approved-disposable-runner', action='store_true')
    parser.add_argument('--check-only', action='store_true')
    parser.add_argument('--report', type=Path, default=Path('real-docker-results.json'))
    args = parser.parse_args()
    try:
        report = run(args.approved_disposable_runner, args.check_only)
        code = 0
    except Refusal as error:
        report = {'state': 'refused_or_failed', 'passed': False, 'reason': str(error),
                  'installer_commit': SOURCE, 'no_automatic_retry': True}
        code = 2
    except Exception:
        report = {'state': 'failed', 'passed': False, 'reason': 'unexpected_error_details_withheld',
                  'installer_commit': SOURCE, 'no_automatic_retry': True}
        code = 2
    try:
        args.report.write_text(json.dumps(report, indent=2) + '\n')
    except OSError:
        report = {'state': 'failed', 'passed': False, 'reason': 'report_write_failed_details_withheld',
                  'installer_commit': SOURCE, 'no_automatic_retry': True}
        code = 2
    print(json.dumps(report))
    return code


if __name__ == '__main__':
    raise SystemExit(main())
