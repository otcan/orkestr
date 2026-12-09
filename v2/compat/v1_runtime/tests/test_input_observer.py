import subprocess
import threading
import unittest
from unittest.mock import Mock, patch

from v2.compat.v1_runtime import input_observer


class InputObserverTests(unittest.TestCase):
    def test_unset_and_relative_paths_do_not_start_observer(self):
        for env in ({}, {"ORKESTR_V2_INPUT_OBSERVER": "relative/observer"}):
            with patch.dict("os.environ", env, clear=True), patch.object(input_observer.threading, "Thread") as thread:
                self.assertIsNone(input_observer.start(threading.Event()))
                thread.assert_not_called()

    def test_stop_reaps_child(self):
        stop = threading.Event()
        child = Mock()
        child.poll.return_value = None

        def spawn(*args, **kwargs):
            stop.set()
            return child

        with patch.object(input_observer.subprocess, "Popen", side_effect=spawn) as popen:
            input_observer.run(stop, "/opt/test/observer")
        self.assertEqual(popen.call_args.args[0], ["/opt/test/observer"])
        self.assertEqual(popen.call_args.kwargs["env"], {"PATH": "/usr/bin:/bin"})
        child.terminate.assert_called_once_with()
        child.wait.assert_called_once_with(timeout=input_observer.STOP_TIMEOUT_S)

    def test_spawn_failure_is_isolated_and_paced(self):
        stop = Mock()
        stop.is_set.side_effect = [False, False, True]
        with patch.object(input_observer.subprocess, "Popen", side_effect=OSError):
            input_observer.run(stop, "/opt/test/observer")
        stop.wait.assert_called_once_with(input_observer.RESTART_DELAY_S)

    def test_stubborn_child_is_killed(self):
        stop = threading.Event()
        child = Mock()
        child.poll.return_value = None
        child.wait.side_effect = [subprocess.TimeoutExpired("observer", 2), 0]

        def spawn(*args, **kwargs):
            stop.set()
            return child

        with patch.object(input_observer.subprocess, "Popen", side_effect=spawn):
            input_observer.run(stop, "/opt/test/observer")
        child.kill.assert_called_once_with()
        self.assertEqual(child.wait.call_count, 2)
