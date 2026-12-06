"""Own the stoppable Root fixture even if the HTTP harness is terminated."""
import ctypes
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import time
from contextlib import suppress


def direct_children():
    return (Path("/proc/self/task") / str(os.getpid()) / "children").read_text().split()


def drain_adopted():
    # Root has exited. This subreaper now owns its remaining descendants.
    # Killing or reaping one generation can expose another, so keep checking
    # until the kernel reports that there are no children left.
    deadline = time.monotonic() + 8
    while True:
        try:
            while os.waitpid(-1, os.WNOHANG)[0]:
                pass
        except ChildProcessError:
            return
        assert time.monotonic() < deadline, "fixture guardian could not reap its children"
        for pid_text in direct_children():
            pid = int(pid_text)
            with suppress(FileNotFoundError, ProcessLookupError):
                fd = os.pidfd_open(pid)
                try:
                    status = (Path("/proc") / pid_text / "stat").read_text().rsplit(") ", 1)[1]
                    if int(status.split()[1]) == os.getpid():
                        signal.pidfd_send_signal(fd, signal.SIGKILL)
                finally:
                    os.close(fd)
        time.sleep(0.02)


def supervise(package, manifest, owner_fd, drained):
    assert package == package.resolve() and package.parent.parent == Path("/")
    assert package.name == "service-package" and package.parent.name.startswith("selected-codex-test-")
    assert drained.parent == package.parent
    assert ctypes.CDLL(None).prctl(36, 1, 0, 0, 0) == 0  # PR_SET_CHILD_SUBREAPER
    owner = select.poll()
    owner.register(owner_fd, select.POLLIN)
    stopping = False

    def stop(_signal, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    child = None
    status = 1
    try:
        if not owner.poll(0):
            child = subprocess.Popen(
                [sys.executable, "-I", "-S", "-B", str(Path(__file__).with_name("root_stall_manager.py")),
                 str(package), manifest],
                stdin=subprocess.DEVNULL,
            )
            while child.poll() is None and not stopping and not owner.poll(100):
                pass
            if child.poll() is None:
                # A SIGTERM alone cannot wake a SIGSTOPed manager.
                child.send_signal(signal.SIGTERM)
                child.send_signal(signal.SIGCONT)
                try:
                    status = child.wait(timeout=42)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait(timeout=5)
            else:
                status = child.returncode
    finally:
        if child is not None and child.poll() is None:
            child.kill()
            child.wait(timeout=5)
        drain_adopted()
        if owner.poll(0):
            shutil.rmtree(package.parent)
        else:
            drained.touch(mode=0o600, exist_ok=False)
    return 0 if status == 0 else 1


if __name__ == "__main__":
    raise SystemExit(supervise(Path(sys.argv[1]), sys.argv[2], int(sys.argv[3]), Path(sys.argv[4])))
