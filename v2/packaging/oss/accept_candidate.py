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
  cleanup         Removes one owner-handoff run's resources, and nothing else.
                  Needs that run's own report (--handoff-report) matching
                  every input, and an explicit decision: --owner-result passed
                  after an attended pass, or --authorize-partial-cleanup for a
                  handoff that failed part way. Before any inventory it pins
                  and checks the local engine and its platform (no remote
                  engine or context). It refuses, removing nothing, unless
                  the engine holds only that run's exactly named and labelled
                  container/volumes and the recorded image, with at least one
                  labelled container or volume (an image digest alone is no
                  proof of ownership).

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


MAX_INDEX_BYTES = 1024 * 1024
MAX_CONFIG_BYTES = 4 * 1024 * 1024


def read_member(archive, name, limit):
    """A small regular file of the archive, or a refusal (never more than `limit`)."""
    try:
        member = archive.getmember(name)
    except KeyError:
        raise Refusal('archive_format_unsupported') from None
    if not member.isfile() or member.size > limit:
        raise Refusal('archive_format_unsupported')
    return archive.extractfile(member).read()


def manifest_ids(archive, image_id):
    """Digests Docker may report for this image after `docker load` with the
    containerd image store: OCI manifests listed in index.json (or in one
    nested index) whose own bytes hash to their digest and whose config is
    the verified image. The classic store reports the config digest itself."""
    try:
        index = json.loads(read_member(archive, 'index.json', MAX_INDEX_BYTES))
    except Refusal:
        return set()
    except ValueError:
        raise Refusal('archive_format_unsupported') from None
    accepted = set()

    def blob(digest):
        if not isinstance(digest, str) or not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
            return None
        try:
            raw = read_member(archive, 'blobs/sha256/' + digest[7:], MAX_INDEX_BYTES)
        except Refusal:
            return None
        if 'sha256:' + hashlib.sha256(raw).hexdigest() != digest:
            raise Refusal('archive_blob_digest_mismatch')
        try:
            return json.loads(raw)
        except ValueError:
            return None

    for entry in (index.get('manifests') or []) if isinstance(index, dict) else []:
        digest = entry.get('digest') if isinstance(entry, dict) else None
        value = blob(digest)
        if not isinstance(value, dict):
            continue
        if (value.get('config') or {}).get('digest') == image_id:
            accepted.add(digest)
        for nested in value.get('manifests') or []:
            inner_digest = nested.get('digest') if isinstance(nested, dict) else None
            inner = blob(inner_digest)
            if isinstance(inner, dict) and (inner.get('config') or {}).get('digest') == image_id:
                accepted.update({digest, inner_digest})
    return accepted


def check_archive(path, archive_sha256, image_id, expected_platform):
    """Identity of a `docker save` archive (plain or gzip) without Docker."""
    if sha256_file(path) != archive_sha256:
        raise Refusal('archive_sha256_mismatch')
    try:
        with tarfile.open(path, 'r') as archive:
            try:
                manifest = json.loads(read_member(archive, 'manifest.json', MAX_INDEX_BYTES))
            except ValueError:
                raise Refusal('archive_format_unsupported') from None
            if not isinstance(manifest, list) or len(manifest) != 1 or not isinstance(manifest[0], dict):
                raise Refusal('archive_must_hold_exactly_one_image')
            config_name = manifest[0].get('Config')
            if not isinstance(config_name, str):
                raise Refusal('archive_format_unsupported')
            raw = read_member(archive, config_name, MAX_CONFIG_BYTES)
            if 'sha256:' + hashlib.sha256(raw).hexdigest() != image_id:
                raise Refusal('archive_image_identity_mismatch')
            accepted = {image_id} | manifest_ids(archive, image_id)
    except (tarfile.TarError, OSError, EOFError):
        raise Refusal('archive_format_unsupported') from None
    try:
        config = json.loads(raw)
    except ValueError:
        raise Refusal('archive_format_unsupported') from None
    if f"{config.get('os')}/{config.get('architecture')}" != expected_platform:
        raise Refusal('archive_platform_mismatch')
    environment = (config.get('config') or {}).get('Env') or []
    if SECRET_ENV & {str(item).split('=', 1)[0] for item in environment}:
        raise Refusal('archive_contains_secret_environment')
    return {'archive_sha256': archive_sha256, 'image_id': image_id, 'image_platform': expected_platform,
            'accepted_loaded_ids': sorted(accepted)}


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


def pin_engine(expected_platform):
    """The local engine (no remote endpoint or context) with the native platform."""
    mac.pin_local_engine()
    if mac.docker('info', '--format', '{{.OSType}}|{{.Architecture}}') not in (
            'linux|' + arch for arch in ENGINE_ARCH[expected_platform]):
        raise Refusal('unsupported_engine_platform')


def check_engine(expected_platform):
    pin_engine(expected_platform)
    if mac.docker('container', 'ls', '--all', '--quiet'):
        raise Refusal('engine_has_existing_containers')
    if mac.docker('volume', 'ls', '--quiet'):
        raise Refusal('engine_has_existing_volumes')
    if mac.docker('image', 'ls', '--all', '--quiet'):
        raise Refusal('engine_has_existing_images')
    if not mac.port_free():
        raise Refusal('loopback_port_19822_in_use')


def loaded_images():
    return sorted(set(mac.docker('image', 'ls', '--all', '--quiet', '--no-trunc').split()))


def load_exact(archive, accepted):
    """Load the archive; exactly one image, reported under the config digest
    (classic store) or a verified manifest digest (containerd store)."""
    mac.command(['docker', 'load', '--input', str(archive)], timeout=1200)
    loaded = loaded_images()
    if len(loaded) != 1 or loaded[0] not in accepted:
        raise refusal('loaded_image_identity_mismatch_state_preserved', loaded_image_ids=loaded)
    return loaded[0]


def refusal(reason, **details):
    """A Refusal that carries names/ids for the report (never secrets)."""
    error = Refusal(reason)
    error.details = details
    return error


def leftovers():
    """Everything on the engine (empty at preflight, so all of it is this run's)."""
    return {'containers': mac.docker('container', 'ls', '--all', '--format', '{{.Names}}').split(),
            'volumes': mac.docker('volume', 'ls', '--format', '{{.Name}}').split(),
            'images': loaded_images()}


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
        'After a recorded pass: accept_candidate.py cleanup --run-id %s --handoff-report <this report> --owner-result passed '
        '--approved-disposable-host %s ... (same candidate inputs); without that, everything stays.' % (run_id, approved_host),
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
    loaded = load_exact(Path(args.image_archive), set(report['accepted_loaded_ids']))
    report['loaded_image_id'] = loaded
    report['checks'].append('loaded_image_is_exactly_the_archive_image')
    if args.mode == 'synthetic':
        return synthetic(args, report, loaded)
    return owner_handoff(args, report, loaded)


def synthetic(args, report, loaded):
    fresh = args.report.with_name(args.report.stem + '-fresh-install.json')
    try:
        result = subprocess.run([sys.executable, '-I', '-B', str(HERE / 'fresh_install.py'), '--image', loaded,
                                 '--source', args.source, '--report', str(fresh), '--keep-on-failure'],
                                env=mac.child_environment(), capture_output=True, text=True, timeout=1800)
    except subprocess.TimeoutExpired:
        # fresh_install.py was stopped before its own cleanup or report: keep
        # everything and name it (the engine was empty at preflight).
        raise refusal('synthetic_fresh_install_timed_out_state_preserved', preserved=leftovers()) from None
    try:
        inner = json.loads(fresh.read_text())
    except (OSError, ValueError):
        inner = {}
    report['fresh_install'] = {key: inner.get(key) for key in ('passed', 'checks', 'preserved', 'local_setup')}
    if result.returncode != 0 or inner.get('passed') is not True:
        raise refusal('synthetic_fresh_install_failed_state_preserved', preserved=leftovers())
    report['checks'].append('fresh_install_synthetic_owner_exact_source')
    mac.docker('image', 'rm', loaded)
    if mac.docker('container', 'ls', '--all', '--quiet') or mac.docker('volume', 'ls', '--quiet') \
            or mac.docker('image', 'ls', '--all', '--quiet'):
        raise Refusal('cleanup_not_empty')
    report['checks'].append('owned_resources_removed_engine_empty')
    report.update(state='completed', passed=True)
    return report


def owner_handoff(args, report, loaded):
    run_id = secrets.token_hex(6)
    name = 'orkestr-candidate-' + run_id
    try:
        return start_for_owner(args, report, loaded, run_id, name)
    except Refusal as error:
        # Keep what was created for review; `cleanup --run-id` removes it.
        details = getattr(error, 'details', {}) or {}
        raise refusal(str(error), run_id=run_id, container=name, loaded_image_id=loaded, image_id=args.image_id,
                      archive_sha256=args.archive_sha256, **details) from None


def start_for_owner(args, report, loaded, run_id, name):
    for volume in (name + '-state', name + '-credentials'):
        mac.docker('volume', 'create', '--label', f'{LABEL}={run_id}', volume)
    cid = mac.docker('run', '--detach', '--name', name, '--label', f'{LABEL}={run_id}', '--cap-add', 'SYS_PTRACE',
                     '--publish', f'127.0.0.1:{PORT}:19823',
                     '--mount', f'type=volume,src={name}-state,dst=/state',
                     '--mount', f'type=volume,src={name}-credentials,dst=/credentials', loaded)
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


def cleanup_authority(args, report):
    """The handoff run this cleanup may remove, from that run's own report;
    refuses (nothing touched, no Docker call) unless it matches every input
    and the decision to clean up is explicit."""
    run_id = args.run_id or ''
    if not re.fullmatch('[0-9a-f]{12}', run_id):
        raise Refusal('run_id_required')
    if not args.handoff_report:
        raise Refusal('handoff_report_required')
    try:
        handoff = json.loads(Path(args.handoff_report).read_text())
    except (OSError, ValueError):
        raise Refusal('handoff_report_unreadable') from None
    container = 'orkestr-candidate-' + run_id
    if (not isinstance(handoff, dict) or handoff.get('mode') != 'owner-handoff' or handoff.get('run_id') != run_id
            or handoff.get('container') != container or handoff.get('source') != args.source
            or handoff.get('image_id') != args.image_id or handoff.get('archive_sha256') != args.archive_sha256
            or handoff.get('loaded_image_id') not in set(report['accepted_loaded_ids'])):
        raise Refusal('handoff_report_does_not_match_this_run')
    if handoff.get('state') == 'awaiting_owner':
        if args.owner_result != 'passed':
            raise Refusal('cleanup_not_authorized_state_preserved')
    elif handoff.get('state') == 'refused_or_failed':
        if not args.authorize_partial_cleanup:
            raise Refusal('cleanup_not_authorized_state_preserved')
    else:
        raise Refusal('handoff_report_does_not_match_this_run')
    return run_id, container, handoff['loaded_image_id']


def labelled(kind):
    """(name, run label) of every container or volume on the engine."""
    if kind == 'container':
        raw = mac.docker('container', 'ls', '--all', '--no-trunc', '--format', '{{.Names}}|{{.Label "%s"}}' % LABEL)
    else:
        raw = mac.docker('volume', 'ls', '--format', '{{.Name}}|{{.Label "%s"}}' % LABEL)
    return [tuple(line.split('|', 1)) if '|' in line else (line, '') for line in raw.splitlines() if line.strip()]


def cleanup(args, report):
    run_id, container, image = cleanup_authority(args, report)
    pin_engine(args.platform)
    report['checks'].append('local_engine_native_platform')
    # The complete inventory, before anything is removed: only this run's
    # exactly named and labelled resources and its recorded image.
    containers = labelled('container')
    volumes = labelled('volume')
    images = loaded_images()
    owned_volumes = {container + '-state', container + '-credentials'}
    unrelated = ([name for name, label in containers if name != container or label != run_id]
                 + [name for name, label in volumes if name not in owned_volumes or label != run_id]
                 + [found for found in images if found != image])
    if unrelated:
        raise refusal('unrelated_resources_on_engine_nothing_removed', unrelated_count=len(unrelated))
    if not containers and not volumes:
        raise Refusal('no_run_labelled_resources_nothing_removed')
    for name, _ in containers:
        mac.docker('rm', '--force', name)
    if volumes:
        mac.docker('volume', 'rm', *[name for name, _ in volumes])
    for found in images:
        mac.docker('image', 'rm', found)
    if mac.docker('container', 'ls', '--all', '--quiet') or mac.docker('volume', 'ls', '--quiet') \
            or mac.docker('image', 'ls', '--all', '--quiet'):
        raise Refusal('cleanup_not_empty')
    report['checks'].append('owned_resources_removed_engine_empty')
    report.update(state='cleaned', passed=True, run_id=run_id,
                  removed={'containers': len(containers), 'volumes': len(volumes), 'images': len(images)})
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
    parser.add_argument('--handoff-report', default='', help='cleanup: the owner-handoff run\'s own report')
    parser.add_argument('--owner-result', choices=['passed', 'failed'], default=None,
                        help='cleanup: the attended owner result for a running handoff')
    parser.add_argument('--authorize-partial-cleanup', action='store_true',
                        help='cleanup: remove a handoff that failed part way')
    parser.add_argument('--report', type=Path, default=Path('candidate-acceptance.json'))
    args = parser.parse_args(argv)
    try:
        report = run(args)
        code = 0
    except Refusal as error:
        report = {'mode': args.mode, 'state': 'refused_or_failed', 'passed': False, 'reason': str(error),
                  'source': args.source, 'no_automatic_retry': True, **(getattr(error, 'details', None) or {})}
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
