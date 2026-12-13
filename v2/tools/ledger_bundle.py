#!/usr/bin/env python3
"""Stage or verify the ledger CLI and its companion modules from one release."""

import argparse
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def module_paths(directory):
    return [directory / "ledger.py", *sorted(directory.glob("ledger_*.py"))]


def verify_bundle(source, destination):
    expected = module_paths(source)
    expected_names = {path.name for path in expected}
    for path in module_paths(destination):
        if path.name not in expected_names:
            raise ValueError(f"unexpected ledger module: {path.name}")
    for path in expected:
        installed = destination / path.name
        if not installed.is_file() or installed.is_symlink():
            raise ValueError(f"missing regular ledger module: {path.name}")
        if installed.read_bytes() != path.read_bytes():
            raise ValueError(f"ledger module differs from release: {path.name}")

    result = subprocess.run(
        [sys.executable, "-I", "-S", "-B", str(destination / "ledger.py"),
         "turn-disposition", "--help"],
        capture_output=True, text=True, timeout=15, check=True,
    )
    if "--from-file" not in result.stdout:
        raise ValueError("turn-disposition help is missing --from-file")


def stage_bundle(source, destination):
    if destination.exists() or destination.is_symlink():
        raise ValueError("staging destination already exists")
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        staged = Path(temp) / "ledger"
        staged.mkdir(mode=0o755)
        for path in module_paths(source):
            target = staged / path.name
            shutil.copyfile(path, target)
            target.chmod(0o444)
        verify_bundle(source, staged)
        staged.rename(destination)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("stage", "check"))
    parser.add_argument("directory", type=Path)
    parser.add_argument(
        "--source-dir", type=Path, default=Path(__file__).resolve().parent,
        help="trusted tools directory from the exact selected release",
    )
    args = parser.parse_args(argv)
    try:
        action = stage_bundle if args.action == "stage" else verify_bundle
        action(args.source_dir.absolute(), args.directory.absolute())
    except subprocess.CalledProcessError as error:
        parser.exit(1, f"ledger bundle: turn-disposition help failed: {error.stderr.strip()}\n")
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"ledger bundle: {error}\n")
    print("Ledger bundle matches the release and turn-disposition help passed.")


if __name__ == "__main__":
    main()
