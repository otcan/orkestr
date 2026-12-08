"""Exact-candidate acceptance of a local, tested image archive.

Runs only on an explicitly authorized DISPOSABLE Docker host: a native Apple
Silicon Mac (engine linux/arm64) or a Linux host whose engine matches its own
architecture (linux/amd64 on x86_64, linux/arm64 on aarch64). No emulation,
no remote engine, no shared or production host, no existing containers,
volumes or images on the engine.

Modes (one per call; each writes one JSON report, secrets excluded):

  archive-check   Identity of the archive only, no Docker needed: its sha256,
                  the image ID inside (the config digest of a `docker save`
                  archive), its platform, and no provider secrets in its
                  environment.
  preflight       archive-check plus the host and engine guards. Nothing is
                  loaded or started (state: eligible_not_run).
  synthetic       preflight, then `docker load`, the loaded image ID must be
                  exactly --image-id, then fresh_install.py (synthetic owner,
                  no provider login) with the exact --source. On success the
                  loaded image is removed and the engine is empty again; on
                  failure everything is kept for review.
  owner-handoff   preflight, load, then the documented one-command container
                  (loopback 127.0.0.1:19822 only, named volumes, labelled with
                  the run id) and the exact-source health. The container keeps
                  running for the owner's attended sign-in; the report holds a
                  checklist. The runner never reads the setup token, never
                  signs in, never calls a provider.
  cleanup         After the owner flow was recorded as passed: removes only the
                  container, volumes and image labelled/recorded for --run-id.

Private access to the loopback port (SSH port forward or a private HTTPS
route) is a separate, coordinator-owned step; this runner opens nothing.

Example:
  python3 accept_candidate.py preflight --source <40-hex> \\
    --image-archive orkestr-candidate-amd64.tar --archive-sha256 <64-hex> \\
    --image-id sha256:<64-hex> --platform linux/amd64 \\
    --approved-disposable-host "$(hostname)" --report candidate-preflight.json
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import secrets
import socket
import subprocess
import sys
import tarfile
import time
import urllib.error
import urllib.request

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import accept_local_install_macos as mac  # noqa: E402  (shared guards)

Refusal = mac.Refusal
PORT = 19822
SECRET_ENV = {'OPENAI_API_KEY', 'ANTHROPIC_API_KEY', 'ANTHROPIC_AUTH_TOKEN', 'CLAUDE_CODE_OAUTH_TOKEN',
              'ORKESTR_V2_BOOTSTRAP_TOKEN', 'ORKESTR_OSS_LOCAL_BOOTSTRAP'}
# Paths that mean "this is an Orkestr production or shared host": refuse.
PRODUCTION_MARKERS = ('/opt/orkestr', '/opt/orkestr-v2-pilot', '/etc/orkestr', '/var/lib/orkestr-coordinator',
                      '/var/lib/orkestr-executor-state', '/var/lib/orkestr-v2')
NATIVE = {('Darwin', 'arm64'): ('mac', 'linux/arm64'), ('Linux', 'x86_64'): ('linux', 'linux/amd64'),
          ('Linux', 'aarch64'): ('linux', 'linux/arm64'), ('Linux', 'arm64'): ('linux', 'linux/arm64')}
ENGINE_ARCH = {'linux/amd64': ('x86_64', 'amd64'), 'linux/arm64': ('arm64', 'aarch64')}
LABEL = 'orkestr.acceptance.run'


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def validate_inputs(args):
    if not re.fullmatch(r'[0-9a-f]{40}', args.source or ''):
        raise Refusal('exact_source_sha_required')
    if not re.fullmatch(r'[0-9a-f]{64}', args.archive_sha256 or ''):
        raise Refusal('archive_sha256_required')
    if not re.fullmatch(r'sha256:[0-9a-f]{64}', args.image_id or ''):
        raise Refusal('image_id_required')
    if args.platform not in ENGINE_ARCH:
        raise Refusal('platform_must_be_linux_amd64_or_linux_arm64')
    path = Path(args.image_archive or '')
    if not path.is_file() or path.is_symlink():
        raise Refusal('image_archive_not_a_regular_file')


def check_archive(path, archive_sha256, image_id, expected_platform):
    """Identity of a `docker save` archive without Docker."""
    if sha256_file(path) != archive_sha256:
        raise Refusal('archive_sha256_mismatch')
    try:
        with tarfile.open(path, 'r') as archive:
            try:
                manifest = json.load(archive.extractfile('manifest.json'))
            except (KeyError, AttributeError, ValueError):
                raise Refusal('archive_format_unsupported') from None
            if not isinstance(manifest, list) or len(manifest) != 1 or not isinstance(manifest[0], dict):
                raise Refusal('archive_must_hold_exactly_one_image')
            config_name = manifest[0].get('Config')
            member = archive.getmember(config_name) if isinstance(config_name, str) else None
            if member is None or not member.isfile() or member.size > 4 * 1024 * 1024:
                raise Refusal('archive_format_unsupported')
            raw = archive.extractfile(member).read()
    except (tarfile.TarError, OSError, KeyError):
        raise Refusal('archive_format_unsupported') from None
    if 'sha256:' + hashlib.sha256(raw).hexdigest() != image_id:
        raise Refusal('archive_image_identity_mismatch')
    try:
        config = json.loads(raw)
    except ValueError:
        raise Refusal('archive_format_unsupported') from None
    if f"{config.get('os')}/{config.get('architecture')}" != expected_platform:
        raise Refusal('archive_platform_mismatch')
    environment = (config.get('config') or {}).get('Env') or []
    if SECRET_ENV & {str(item).split('=', 1)[0] for item in environment}:
        raise Refusal('archive_contains_secret_environment')
    return {'archive_sha256': archive_sha256, 'image_id': image_id, 'image_platform': expected_platform}


def check_host(expected_platform, approved_host):
    key = (platform.system(), platform.machine())
    if key not in NATIVE:
        raise Refusal('unsupported_host_platform')
    kind, native = NATIVE[key]
    if native != expected_platform:
        raise Refusal('platform_mismatch_no_emulation')
    if not approved_host:
        raise Refusal('approved_disposable_host_required')
    if approved_host != socket.gethostname():
        raise Refusal('approved_host_mismatch')
    if any(Path(marker).exists() for marker in PRODUCTION_MARKERS):
        raise Refusal('production_or_shared_host_refused')
    if os.environ.get('DOCKER_DEFAULT_PLATFORM', '') not in ('', expected_platform, expected_platform + '/v8'):
        raise Refusal('non_native_default_platform')
    return kind


def check_engine(expected_platform):
    mac.pin_local_engine()
    if mac.docker('info', '--format', '{{.OSType}}|{{.Architecture}}') not in (
            'linux|' + arch for arch in ENGINE_ARCH[expected_platform]):
        raise Refusal('unsupported_engine_platform')
    if mac.docker('container', 'ls', '--all', '--quiet'):
        raise Refusal('engine_has_existing_containers')
    if mac.docker('volume', 'ls', '--quiet'):
        raise Refusal('engine_has_existing_volumes')
    if mac.docker('image', 'ls', '--all', '--quiet'):
        raise Refusal('engine_has_existing_images')
    if not mac.port_free():
        raise Refusal('loopback_port_19822_in_use')


def load_exact(archive, image_id):
    mac.command(['docker', 'load', '--input', str(archive)], timeout=1200)
    loaded = sorted(set(mac.docker('image', 'ls', '--all', '--quiet', '--no-trunc').split()))
    if loaded != [image_id]:
        raise Refusal('loaded_image_identity_mismatch_state_preserved')


def health_exact(source, seconds=90):
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), mac.NoHealthRedirect())
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            with opener.open(f'http://127.0.0.1:{PORT}/api/v2/health', timeout=3) as response:
                value = json.loads(response.read(65536))
            if value.get('status') == 'ok' and value.get('build', {}).get('source_commit') == source:
                return
        except urllib.error.HTTPError as error:
            error.close()
            if 300 <= error.code < 400:
                raise Refusal('health_redirect_refused') from None
        except (OSError, ValueError):
            pass
        time.sleep(1)
    raise Refusal('exact_source_health_not_observed_state_preserved')


def validate_mounts(mounts, name):
    expected = {name + '-state': '/state', name + '-credentials': '/credentials'}
    if not isinstance(mounts, list) or len(mounts) != len(expected):
        raise Refusal('unexpected_mount_inventory_state_preserved')
    seen = set()
    for mount in mounts:
        mount_name = mount.get('Name') if isinstance(mount, dict) else None
        if (mount_name not in expected or mount_name in seen or mount.get('Type') != 'volume'
                or mount.get('Destination') != expected[mount_name] or mount.get('RW') is not True):
            raise Refusal('unexpected_mount_inventory_state_preserved')
        seen.add(mount_name)


def tool_hashes():
    return {name: sha256_file(HERE / name) for name in ('accept_candidate.py', 'fresh_install.py', 'accept_local_install_macos.py')}


def checklist(name, run_id, approved_host):
    return [
        'Access: private only and set up separately by the coordinator (for example ssh -L %d:127.0.0.1:%d %s); '
        'never a public URL.' % (PORT, PORT, approved_host),
        'Owner: open http://127.0.0.1:%d through that access.' % PORT,
        'Owner: read the first-time setup token on the host yourself: docker logs %s (the runner never reads it).' % name,
        'Owner: create the owner account, choose Connect models, approve the provider sign-in on your own device, '
        'send a first message and confirm a real answer.',
        'Record the result (passed or failed) with the run id %s. On failure leave everything as it is.' % run_id,
        'After a recorded pass: accept_candidate.py cleanup --run-id %s --approved-disposable-host %s ...' % (run_id, approved_host),
    ]


def run(args):
    report = {'mode': args.mode, 'source': args.source, 'provider_calls': 0, 'real_accounts': 0, 'checks': [],
              'tools_sha256': tool_hashes(), 'passed': False}
    validate_inputs(args)
    report.update(check_archive(Path(args.image_archive), args.archive_sha256, args.image_id, args.platform))
    report['checks'].append('archive_identity_platform_and_environment')
    if args.mode == 'archive-check':
        report.update(state='archive_verified', passed=True)
        return report
    report['host_kind'] = check_host(args.platform, args.approved_disposable_host)
    if args.mode == 'cleanup':
        return cleanup(args, report)
    check_engine(args.platform)
    report['checks'].append('disposable_local_engine_native_platform_empty')
    if args.mode == 'preflight':
        report.update(state='eligible_not_run', passed=True)
        return report
    load_exact(Path(args.image_archive), args.image_id)
    report['checks'].append('loaded_image_is_exactly_the_archive_image')
    if args.mode == 'synthetic':
        return synthetic(args, report)
    return owner_handoff(args, report)


def synthetic(args, report):
    fresh = args.report.with_name(args.report.stem + '-fresh-install.json')
    result = subprocess.run([sys.executable, '-I', '-B', str(HERE / 'fresh_install.py'), '--image', args.image_id,
                             '--source', args.source, '--report', str(fresh), '--keep-on-failure'],
                            env=mac.child_environment(), capture_output=True, text=True, timeout=1800)
    try:
        inner = json.loads(fresh.read_text())
    except (OSError, ValueError):
        inner = {}
    report['fresh_install'] = {key: inner.get(key) for key in ('passed', 'checks', 'preserved', 'local_setup')}
    if result.returncode != 0 or inner.get('passed') is not True:
        raise Refusal('synthetic_fresh_install_failed_state_preserved')
    report['checks'].append('fresh_install_synthetic_owner_exact_source')
    mac.docker('image', 'rm', args.image_id)
    if mac.docker('container', 'ls', '--all', '--quiet') or mac.docker('volume', 'ls', '--quiet') \
            or mac.docker('image', 'ls', '--all', '--quiet'):
        raise Refusal('cleanup_not_empty')
    report['checks'].append('owned_resources_removed_engine_empty')
    report.update(state='completed', passed=True)
    return report


def owner_handoff(args, report):
    run_id = secrets.token_hex(6)
    name = 'orkestr-candidate-' + run_id
    for volume in (name + '-state', name + '-credentials'):
        mac.docker('volume', 'create', '--label', f'{LABEL}={run_id}', volume)
    cid = mac.docker('run', '--detach', '--name', name, '--label', f'{LABEL}={run_id}', '--cap-add', 'SYS_PTRACE',
                     '--publish', f'127.0.0.1:{PORT}:19823',
                     '--mount', f'type=volume,src={name}-state,dst=/state',
                     '--mount', f'type=volume,src={name}-credentials,dst=/credentials', args.image_id)
    if not re.fullmatch('[a-f0-9]{64}', cid):
        raise Refusal('unexpected_container_identity_state_preserved')
    validate_mounts(json.loads(mac.docker('container', 'inspect', '--format', '{{json .Mounts}}', cid)), name)
    ports = json.loads(mac.docker('container', 'inspect', '--format', '{{json .NetworkSettings.Ports}}', cid))
    if ports.get('19823/tcp') != [{'HostIp': '127.0.0.1', 'HostPort': str(PORT)}]:
        raise Refusal('unexpected_port_binding_state_preserved')
    health_exact(args.source)
    report['checks'].append('exact_source_health_loopback_only_named_volumes')
    report.update(run_id=run_id, container=name, state='awaiting_owner', passed=True,
                  owner_checklist=checklist(name, run_id, args.approved_disposable_host))
    return report


def cleanup(args, report):
    run_id = args.run_id or ''
    if not re.fullmatch('[0-9a-f]{12}', run_id):
        raise Refusal('run_id_required')
    containers = mac.docker('container', 'ls', '--all', '--quiet', '--filter', f'label={LABEL}={run_id}').split()
    volumes = mac.docker('volume', 'ls', '--quiet', '--filter', f'label={LABEL}={run_id}').split()
    if len(containers) != 1 or len(volumes) != 2:
        raise Refusal('owned_resources_not_found_exactly')
    mac.docker('rm', '--force', containers[0])
    mac.docker('volume', 'rm', *volumes)
    mac.docker('image', 'rm', args.image_id)
    if mac.docker('container', 'ls', '--all', '--quiet') or mac.docker('volume', 'ls', '--quiet') \
            or mac.docker('image', 'ls', '--all', '--quiet'):
        raise Refusal('cleanup_not_empty')
    report['checks'].append('owned_resources_removed_engine_empty')
    report.update(state='cleaned', passed=True, run_id=run_id)
    return report


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('mode', choices=['archive-check', 'preflight', 'synthetic', 'owner-handoff', 'cleanup'])
    parser.add_argument('--source', required=True)
    parser.add_argument('--image-archive', required=True)
    parser.add_argument('--archive-sha256', required=True)
    parser.add_argument('--image-id', required=True)
    parser.add_argument('--platform', required=True)
    parser.add_argument('--approved-disposable-host', default='')
    parser.add_argument('--run-id', default='')
    parser.add_argument('--report', type=Path, default=Path('candidate-acceptance.json'))
    args = parser.parse_args(argv)
    try:
        report = run(args)
        code = 0
    except Refusal as error:
        report = {'mode': args.mode, 'state': 'refused_or_failed', 'passed': False, 'reason': str(error),
                  'source': args.source, 'no_automatic_retry': True}
        code = 2
    except Exception:
        report = {'mode': args.mode, 'state': 'failed', 'passed': False, 'reason': 'unexpected_error_details_withheld',
                  'source': args.source, 'no_automatic_retry': True}
        code = 2
    try:
        args.report.write_text(json.dumps(report, indent=2) + '\n')
    except OSError:
        code = 2
    print(json.dumps(report))
    return code


if __name__ == '__main__':
    raise SystemExit(main())
