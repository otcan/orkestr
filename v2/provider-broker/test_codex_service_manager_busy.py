"""A busy ledger delays custody housekeeping; it no longer stops the service.

main() used to end the service with exit 2 and no logged cause for any manager
failure, a busy ledger included. A launch handle left behind by a reconciled
window made every later close unclean (exit 2) as well.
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
from codex_service.manager import Manager, TICK_BUSY_GRACE_S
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
