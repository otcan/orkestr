"""A busy ledger delays custody housekeeping; it no longer stops the service.

main() used to end the service with exit 2 and no logged cause for any manager
failure, a busy ledger included. A launch handle left behind by a reconciled
window made every later close unclean (exit 2) as well. Under load the
single control loop answered one request per housekeeping pass and walked the
owned process trees with buffered reads, so short stalls passed every window's
5 s control deadline.
Synthetic objects only; no account, provider or network.
"""
import contextlib
import io
import json
import os
from pathlib import Path
import socket
import sqlite3
import tempfile
import threading
from types import SimpleNamespace
import unittest
import unittest.mock

from codex_service import manager as manager_module
from codex_service.contract import Refused
from codex_service.ledger import Ledger
from codex_bounded import trust
from codex_service.manager import CONTROL_BATCH, Manager, TICK_BUSY_GRACE_S
from codex_service.manager_launch_release import (
    forget_window, prune as prune_launch_releases, released as launch_released)
from test_codex_service_ledger import Clock, uid


def busy():
    return sqlite3.OperationalError("database is locked")


class GuardedTickTests(unittest.TestCase):
    def manager(self, *outcomes):
        manager = Manager.__new__(Manager)
        calls = iter(outcomes)

        def tick():
            outcome = next(calls)
            if outcome is not None:
                raise outcome
        manager.tick = tick
        return manager

    def run_tick(self, manager, now):
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            manager.guarded_tick(now)
        return stderr.getvalue()

    def test_busy_ledger_is_deferred_logged_once_and_recovers(self):
        manager = self.manager(busy(), busy(), None)
        first = self.run_tick(manager, 100.0)
        self.assertIn("manager tick deferred (ledger busy): OperationalError: database is locked", first)
        self.assertIn("Traceback", first)
        self.assertEqual(self.run_tick(manager, 100.25), "", "a continuing busy spell is logged once")
        recovered = self.run_tick(manager, 100.5)
        self.assertIn("manager tick recovered: ledger busy for 0.5s over 2 passes", recovered)
        self.assertIsNone(manager.tick_busy_since)

    def test_busy_ledger_past_the_grace_stops_as_before(self):
        manager = self.manager(busy(), busy())
        self.run_tick(manager, 100.0)
        with self.assertRaises(sqlite3.OperationalError):
            self.run_tick(manager, 100.0 + TICK_BUSY_GRACE_S)

    def test_a_new_busy_spell_gets_a_fresh_grace(self):
        manager = self.manager(busy(), None, busy(), None)
        self.run_tick(manager, 100.0)
        self.run_tick(manager, 101.0)
        self.run_tick(manager, 100.0 + TICK_BUSY_GRACE_S + 5)  # Not 35 s since the first spell's start.
        self.run_tick(manager, 100.0 + TICK_BUSY_GRACE_S + 6)

    def test_unexpected_server_exit_is_never_tolerated(self):
        manager = self.manager(Refused("unexpected_server_exit"))
        with self.assertRaisesRegex(Refused, "unexpected_server_exit"):
            self.run_tick(manager, 100.0)

    def test_other_errors_are_never_tolerated(self):
        manager = self.manager(OSError("proc walk"))
        with self.assertRaises(OSError):
            self.run_tick(manager, 100.0)


class MainReportsTheCauseTests(unittest.TestCase):
    def test_an_unplanned_stop_logs_the_exception_and_exits_2(self):
        class Failing:
            def __init__(self, root, expected):
                pass

            def start(self):
                pass

            def once(self):
                raise sqlite3.OperationalError("database is locked")

            def close(self):
                return False

        stderr, stdout = io.StringIO(), io.StringIO()
        with unittest.mock.patch.object(manager_module, "Manager", Failing), \
                contextlib.redirect_stderr(stderr), contextlib.redirect_stdout(stdout):
            self.assertEqual(manager_module.main("root", "expected"), 2)
        self.assertIn("manager stopping after: OperationalError: database is locked", stderr.getvalue())
        self.assertIn("Traceback", stderr.getvalue())
        self.assertIn('"clean_shutdown": false', stdout.getvalue())


class ReleasedWindowLaunchTests(unittest.TestCase):
    """A launch handle outlived the window that reconcile or retire removed.

    Its broker had exited, but the launcher's release check could no longer
    find the window, so the handle stayed for the manager's life and the next
    close reported managed_launch_cleanup (clean_shutdown false, exit 2)."""

    WINDOW, GENERATION = "window-a", 7

    class Children:
        def __init__(self, released=True):
            self.released, self.closed = released, False

        def released_broker(self, _broker):
            return self.released

        def close(self):
            self.closed = True

    class Exited:
        def poll(self):
            return 73

    class LiveProxy:
        def exited(self):
            return False

    def launcher(self):
        from codex_bounded.trust import process
        from codex_service.launch import Handle, Launcher
        temp = tempfile.TemporaryDirectory(prefix="synthetic-launches-")
        self.addCleanup(temp.cleanup)
        path = Path(temp.name) / "launch.json"
        path.write_text(json.dumps({"state": "spawned"}))
        ours, theirs = socket.socketpair()
        ours.setblocking(False)
        self.addCleanup(theirs.close)
        self.addCleanup(ours.close)
        launcher = Launcher.__new__(Launcher)
        launcher.children, launcher.proxies = {}, {}
        launcher.server = process(os.getpid())
        launcher.children["broker"] = Handle(self.Exited(), path, ours, self.LiveProxy(),
                                             self.WINDOW, self.GENERATION, {"pid": 1, "start": 1})
        return launcher, path

    def manager(self, launcher):
        manager = Manager.__new__(Manager)
        manager.guard = threading.RLock()
        manager.launcher = launcher
        window = SimpleNamespace(window=self.WINDOW, generation=self.GENERATION, children=self.Children())
        manager.windows = {self.WINDOW: window}
        return manager, window

    def test_a_reconciled_window_no_longer_blocks_launcher_close(self):
        launcher, path = self.launcher()
        manager, window = self.manager(launcher)
        forget_window(manager, window)
        self.assertEqual(manager.windows, {})
        self.assertTrue(window.children.closed)
        launcher.poll(lambda *handle: launch_released(manager, *handle))
        self.assertEqual(launcher.children, {})
        self.assertEqual(json.loads(path.read_text()), {"exit_code": 73, "state": "exited"})
        launcher.close()
        prune_launch_releases(manager)
        self.assertEqual(manager.released_launch_windows, set())

    def test_before_the_fix_the_handle_stayed_and_close_refused(self):
        launcher, _ = self.launcher()
        manager, window = self.manager(launcher)
        manager.windows.pop(window.window)  # The old removal kept no release proof.
        launcher.poll(lambda *handle: launch_released(manager, *handle))
        self.assertEqual(len(launcher.children), 1)
        with self.assertRaisesRegex(Refused, "managed_launch_children_not_reaped"):
            launcher.close()

    def test_a_held_window_still_needs_its_own_broker_proof(self):
        launcher, _ = self.launcher()
        manager, window = self.manager(launcher)
        window.children.released = False
        launcher.poll(lambda *handle: launch_released(manager, *handle))
        self.assertEqual(len(launcher.children), 1)
        self.assertFalse(launch_released(manager, self.WINDOW, self.GENERATION + 1, {}))

    def test_only_windows_with_remaining_handles_are_remembered(self):
        launcher, _ = self.launcher()
        manager, _ = self.manager(launcher)
        other = SimpleNamespace(window="window-b", generation=3, children=self.Children())
        manager.windows[other.window] = other
        forget_window(manager, other)
        self.assertEqual(getattr(manager, "released_launch_windows", set()), set())
        self.assertFalse(launch_released(manager, "window-b", 3, {}))
        self.assertFalse(launch_released(manager, "window-unknown", 1, {}))


class ControlBatchTests(unittest.TestCase):
    """Queued control requests are all answered before housekeeping runs again."""

    def manager(self, ticks):
        temp = tempfile.TemporaryDirectory(prefix="synthetic-control-")
        self.addCleanup(temp.cleanup)
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.addCleanup(listener.close)
        path = os.path.join(temp.name, "control.sock")
        listener.bind(path)
        listener.listen(64)
        listener.settimeout(0.05)
        manager = Manager.__new__(Manager)
        manager.control = SimpleNamespace(socket=listener)
        manager.due = lambda: True
        manager.guarded_tick = lambda: ticks.append(1)
        served = []

        def serve(connection):
            served.append(1)
            connection.close()
        manager._serve = serve
        return manager, path, served

    def connect(self, path, count):
        clients = []
        for _ in range(count):
            client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            client.connect(path)
            self.addCleanup(client.close)
            clients.append(client)
        return clients

    def test_every_queued_request_is_served_in_one_pass(self):
        ticks = []
        manager, path, served = self.manager(ticks)
        self.connect(path, 5)
        manager.once()
        self.assertEqual((len(ticks), len(served)), (1, 5))

    def test_one_pass_serves_at_most_one_batch(self):
        ticks = []
        manager, path, served = self.manager(ticks)
        self.connect(path, CONTROL_BATCH + 3)
        manager.once()
        self.assertEqual(len(served), CONTROL_BATCH)
        manager.once()
        self.assertEqual((len(ticks), len(served)), (2, CONTROL_BATCH + 3))

    def test_an_idle_pass_waits_once_then_returns(self):
        ticks = []
        manager, _, served = self.manager(ticks)
        manager.once()
        self.assertEqual((len(ticks), len(served)), (1, 0))


class UncertainCleanupTests(unittest.TestCase):
    def test_uncertain_terminates_with_the_short_wait(self):
        waits = []
        manager = Manager.__new__(Manager)
        window = SimpleNamespace(window="window-a", generation=3)
        manager.windows = {"window-a": window}
        manager.ledger = SimpleNamespace(
            _scope=lambda request: None,
            details=lambda window_id, generation: {"conversation": "conv-a"},
            uncertain=lambda window_id, generation, reason: None,
            status=lambda conversation: {"state": "reconciliation"})
        manager._capture_orphans = lambda: None
        manager._terminate = lambda target, wait=2: waits.append((target, wait))
        answer = manager.dispatch({"operation": "uncertain", "conversation_id": "conv-a",
                                   "window_id": "window-a", "generation": 3, "reason": "runtime_refused"})
        self.assertTrue(answer["ok"])
        self.assertEqual(waits, [(window, 0.25)])


class ProcessIdentityTests(unittest.TestCase):
    """The unbuffered /proc reads return exactly what the buffered ones did."""

    @staticmethod
    def buffered(pid):
        try:
            path = Path("/proc") / str(pid)
            fields = (path / "stat").read_text().rsplit(")", 1)[1].split()
            return {"pid": pid, "ppid": int(fields[1]), "start": int(fields[19]),
                    "uid": path.stat().st_uid}
        except (OSError, ValueError, IndexError):
            return None

    def test_process_matches_the_buffered_reader(self):
        for pid in (os.getpid(), os.getppid(), 1, str(os.getpid())):
            self.assertEqual(trust.process(pid), self.buffered(pid))

    def test_a_missing_process_is_none(self):
        self.assertIsNone(trust.process(2 ** 22 + 7))

    def test_read_small_reads_a_whole_file_and_raises_like_open(self):
        temp = tempfile.TemporaryDirectory(prefix="synthetic-read-")
        self.addCleanup(temp.cleanup)
        path = os.path.join(temp.name, "children")
        body = b" ".join(str(n).encode() for n in range(40000))
        with open(path, "wb") as stream:
            stream.write(body)
        self.assertEqual(trust.read_small(path), body)
        with self.assertRaises(FileNotFoundError):
            trust.read_small(os.path.join(temp.name, "missing"))


class NativePriorityTests(unittest.TestCase):
    """Natives run below the manager; an already lower priority is kept."""

    def child_nice(self, start):
        from codex_service.launch_child import lower_native_priority
        read, write = os.pipe()
        pid = os.fork()
        if pid == 0:
            try:
                os.close(read)
                os.setpriority(os.PRIO_PROCESS, 0, start)
                lower_native_priority()
                os.write(write, str(os.getpriority(os.PRIO_PROCESS, 0)).encode())
            finally:
                os._exit(0)
        os.close(write)
        with os.fdopen(read) as stream:
            value = stream.read()
        os.waitpid(pid, 0)
        return int(value)

    def test_a_native_starts_at_the_native_nice(self):
        from codex_service.launch_child import NATIVE_NICE
        base = os.getpriority(os.PRIO_PROCESS, 0)
        self.assertEqual(self.child_nice(base), max(base, NATIVE_NICE))

    def test_a_lower_priority_is_never_raised(self):
        lower = max(os.getpriority(os.PRIO_PROCESS, 0), 15)  # a CI runner may already run niced
        self.assertEqual(self.child_nice(lower), lower)


class LedgerCommitFailureTests(unittest.TestCase):
    def test_a_failed_commit_ends_the_transaction(self):
        temp = tempfile.TemporaryDirectory(prefix="synthetic-ledger-commit-")
        self.addCleanup(temp.cleanup)
        ledger = Ledger(os.path.join(temp.name, "ledger.sqlite3"), uid(), uid(), clock=Clock())
        self.addCleanup(ledger.close)
        real = ledger.db

        class CommitFails:
            """Delegates to the real connection; its first COMMIT fails busy."""
            failed = False

            def execute(self, sql, *args):
                if sql == "COMMIT" and not self.failed:
                    self.failed = True
                    raise sqlite3.OperationalError("database is locked")
                return real.execute(sql, *args)

            def __getattr__(self, name):
                return getattr(real, name)

        ledger.db = CommitFails()
        with self.assertRaises(sqlite3.OperationalError):
            with ledger.transaction():
                real.execute("CREATE TABLE synthetic_probe (x INTEGER)")
        self.assertFalse(real.in_transaction)
        with ledger.transaction():  # The next pass starts normally.
            pass
        names = {row[0] for row in real.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        self.assertNotIn("synthetic_probe", names, "the failed commit's change is rolled back")


if __name__ == "__main__":
    unittest.main()
