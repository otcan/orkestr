"""Entry point for the disposable split-identity Root manager process."""
from pathlib import Path
import sys


def main(root, manifest):
    # The existing split HTTP fixture bypasses the activation gate too. This
    # exception lives only here. Control, egress and custody run as packaged.
    sys.path.insert(0, str(root))
    from codex_service import manager, qualification
    from codex_service.entry import verified, write_seal
    from codex_service.package import Package

    package = Package(root, manifest)
    seal, records = verified(root, manifest)
    write_seal(package.control.parent, package.gid, root, seal, records)
    qualification.start = lambda _package: None
    return manager.main(root, manifest)


if __name__ == "__main__":
    raise SystemExit(main(Path(sys.argv[1]), sys.argv[2]))
