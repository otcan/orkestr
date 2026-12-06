"""Fetch only the official pinned Linux x86_64/aarch64 CLI artifacts; never log in."""
import base64
import hashlib
import http.client
import io
from pathlib import Path
import platform
import sys
import tarfile
import time
from types import MappingProxyType
import urllib.error
import urllib.request

CODEX = 'https://github.com/openai/codex/releases/download/rust-v0.173.0/'
CLAUDE = 'https://registry.npmjs.org/@anthropic-ai/'
# Pins per Linux machine (uname -m inside the build container). Each entry is the
# official release asset for that architecture with its published digest.
ASSETS = {
    'x86_64': (
        ('codex', CODEX + 'codex-x86_64-unknown-linux-musl.tar.gz',
         'sha256', '9f2e6e3cc1979d74c262aab702db9c1140d3c7480594e7bc02955544ccd24619'),
        ('codex-code-mode-host', CODEX + 'codex-code-mode-host-x86_64-unknown-linux-musl.tar.gz',
         'sha256', '637c7ff464ad1fc2bc5f21cafb4ceef4a638f9d247f762b754d295bb10faa61d'),
        ('claude', CLAUDE + 'claude-code-linux-x64/-/claude-code-linux-x64-2.1.295.tgz',
         'sha512', base64.b64decode('nC9RZ6ZArEavyAiFdEtGK6/XPhjfE79tP2tCh+PjmRUxSO/6W3IuXv/rmo8c6u2UzHyvgKodRj1z6UcBGlbnyA==').hex()),
    ),
    'aarch64': (
        ('codex', CODEX + 'codex-aarch64-unknown-linux-musl.tar.gz',
         'sha256', 'a85c2cbc13783d191e1828c2474e86099a6d9350dddff42aa5fd88b6d07c39cc'),
        ('codex-code-mode-host', CODEX + 'codex-code-mode-host-aarch64-unknown-linux-musl.tar.gz',
         'sha256', '7cfb7a5aa5d80639a0986cb1b4efc12c73468aaf5cf8dbf381c4c1badb60305b'),
        ('claude', CLAUDE + 'claude-code-linux-arm64/-/claude-code-linux-arm64-2.1.295.tgz',
         'sha512', base64.b64decode('JgQigCZCbsTnJQMLBjzeIpx001jlw+QlSR08SsAW7p0hjUR73DczX4NpO2lq/+RPm8w48KhM8DxJqhUmAMV5+Q==').hex()),
    ),
}
# ELF e_machine of each supported architecture (little-endian, 64-bit).
ELF_MACHINE = {'x86_64': b'\x3e\x00', 'aarch64': b'\xb7\x00'}
# Exact official release assets for the unchanged URLs/digests above. The API
# route is tried first; if it fails, download() falls back to the same canonical
# URL. Both are anonymous; no token or runtime lookup is used.
GITHUB_ASSET_IDS = MappingProxyType({
    CODEX + 'codex-x86_64-unknown-linux-musl.tar.gz': 820223384,
    CODEX + 'codex-code-mode-host-x86_64-unknown-linux-musl.tar.gz': 820222930,
    CODEX + 'codex-aarch64-unknown-linux-musl.tar.gz': 820217549,
    CODEX + 'codex-code-mode-host-aarch64-unknown-linux-musl.tar.gz': 820217610,
})


def download_request(url):
    asset = GITHUB_ASSET_IDS.get(url)
    if asset is None:
        if url.startswith(CODEX):
            raise ValueError('unreviewed GitHub provider asset')
        return url
    return urllib.request.Request(
        'https://api.github.com/repos/openai/codex/releases/assets/' + str(asset),
        headers={'Accept': 'application/octet-stream',
                 'X-GitHub-Api-Version': '2022-11-28'})


def fetch(request):
    """Retry transient HTTP failures of one route."""
    for attempt in range(3):
        try:
            with urllib.request.urlopen(request, timeout=120) as response:
                return response.read(256 * 1024 * 1024 + 1)
        except urllib.error.HTTPError as error:
            error.close()
            if error.code not in (408, 429, 500, 502, 503, 504) or attempt == 2:
                raise
            time.sleep(attempt + 1)


def download(url):
    """API asset route first, then the same reviewed public link; main() checks the digest."""
    request = download_request(url)  # refuses unreviewed Codex assets before any request
    if url not in GITHUB_ASSET_IDS:
        return fetch(url)
    try:
        return fetch(request)
    except (OSError, http.client.HTTPException) as error:
        # Shared runner IPs get HTTP 403 from api.github.com for hours at a time.
        # The fallback is the reviewed canonical URL, also anonymous.
        print('GitHub API asset route failed (' + str(getattr(error, 'code', type(error).__name__)) +
              '); using the public release link', file=sys.stderr)
        return fetch(url)


def assets(machine=None):
    machine = platform.machine() if machine is None else machine
    if machine not in ASSETS:
        raise ValueError('unsupported build architecture: Linux x86_64 or aarch64 required')
    return ASSETS[machine]


def extract(raw, name, machine=None):
    with tarfile.open(fileobj=io.BytesIO(raw), mode='r:gz') as archive:
        # No extractall: select precisely one ELF, ignore license/package metadata.
        candidates = [m for m in archive.getmembers() if m.isfile()
                      and (Path(m.name).name == name or Path(m.name).name.startswith(name + '-'))]
        binaries = []
        for member in candidates:
            if member.size > 512 * 1024 * 1024:
                raise ValueError('provider artifact exceeds size cap')
            data = archive.extractfile(member).read()
            if data.startswith(b'\x7fELF') and (machine is None or data[18:20] == ELF_MACHINE[machine]):
                binaries.append(data)
        if len(binaries) != 1:
            raise ValueError('exactly one pinned native ELF required')
        return binaries[0]


def main():
    output = Path('/artifacts/providers')
    output.mkdir()
    machine = platform.machine()
    for name, url, algorithm, expected in assets(machine):
        raw = download(url)
        if len(raw) > 256 * 1024 * 1024 or hashlib.new(algorithm, raw).hexdigest() != expected:
            raise ValueError('pinned provider download checksum mismatch')
        path = output / name
        path.write_bytes(extract(raw, name, machine))
        path.chmod(0o555)


if __name__ == '__main__':
    main()
