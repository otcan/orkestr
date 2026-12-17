"""Size budget for bin/orkestr-v2-server in the release bundle (ORK-918).

The host importer (orkestr-personal deployments/rust-beta3/ci_pair_import.py)
refuses any tar member above its MAX_FILE bound, which would refuse a whole
train after the build. This check fails the image job first.
"""
import argparse
from pathlib import Path, PurePosixPath
import sys
import tarfile

MiB = 1024 * 1024
# Mirror of ci_pair_import.py MAX_FILE (per-member bound, 128 MiB). If the
# importer's bound changes, change this constant in the same train.
IMPORTER_MAX_FILE = 128 * MiB
FAIL_FRACTION = 0.90   # fail above 90% of the importer bound
WARN_FRACTION = 0.50   # annotate above 50% (67 MiB at the time of writing)
MEMBER = 'bin/orkestr-v2-server'


def server_size(archive):
    """Size of the server member from tar headers only; None when absent."""
    with tarfile.open(archive, mode='r|gz') as tar:
        for item in tar:
            parts = PurePosixPath(item.name).parts
            if item.isfile() and len(parts) >= 2 and '/'.join(parts[1:]) == MEMBER:
                return item.size
    return None


def evaluate(size):
    """Return (level, message); level is 'ok', 'warning' or 'error'."""
    fail, warn = int(IMPORTER_MAX_FILE * FAIL_FRACTION), int(IMPORTER_MAX_FILE * WARN_FRACTION)
    text = (f'{MEMBER} is {size / MiB:.1f} MiB; importer per-member bound '
            f'{IMPORTER_MAX_FILE // MiB} MiB, fail above {fail / MiB:.1f} MiB, warn above {warn / MiB:.1f} MiB')
    if size > fail:
        return 'error', text
    if size > warn:
        return 'warning', text
    return 'ok', text


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('bundle', type=Path, help='directory holding the release *.tar.gz')
    args = parser.parse_args(argv)
    archives = sorted(args.bundle.glob('*.tar.gz'))
    if len(archives) != 1:
        print(f'::error::expected exactly one release tarball, found {len(archives)}')
        return 1
    size = server_size(archives[0])
    if size is None:
        print(f'::error::{MEMBER} not found in the release tarball')
        return 1
    level, text = evaluate(size)
    print(text if level == 'ok' else f'::{level} title=server binary size budget::{text}')
    return 1 if level == 'error' else 0


if __name__ == '__main__':
    sys.exit(main())
