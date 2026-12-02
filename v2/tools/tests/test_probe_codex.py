"""Offline safety checks: subprocesses are mocked; no provider is launched."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import MagicMock, patch

SPEC = importlib.util.spec_from_file_location(
    "probe_codex", Path(__file__).resolve().parents[1] / "probe_codex.py"
)
PROBE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PROBE)


class MetadataProbeTests(unittest.TestCase):
    def run_probe(self, version="codex-cli 0.173.0", reply=None, timeout=False, lines=None):
        process = MagicMock()
        process.returncode = 0
        events = []
        process.stdin.close.side_effect = lambda: events.append("eof")
        if timeout:
            lines = []  # the child never answers; the timer expires at once below
        elif lines is None:
            lines = [json.dumps(reply if reply is not None else {
                "id": 1, "result": {"codexHome": "PRIVATE_PATH", "userAgent": "PRIVATE_HOST"}
            }) + "\n", '{"id": 9, "late": "never read"}\n']

        def stdout():
            for line in lines:
                events.append("read")
                yield line
        process.stdout = stdout()

        class Timer:
            def __init__(self, interval, function):
                self.interval, self.function = interval, function

            def start(self):
                if timeout:
                    self.function()

            def cancel(self):
                pass
        output = io.StringIO()
        with tempfile.TemporaryDirectory(prefix="orkestr-offline-probe-test-") as parent:
            with patch.object(PROBE.shutil, "which", return_value="/fixture/codex"), \
                    patch.object(PROBE.subprocess, "run") as version_run, \
                    patch.object(PROBE.subprocess, "Popen", return_value=process) as launch, \
                    patch.object(PROBE.threading, "Timer", Timer), \
                    patch.dict(PROBE.os.environ, {
                        "OPENAI_API_KEY": "FAKE_SECRET", "CODEX_HOME": "/fixture/existing-profile",
                        "CLAUDE_CONFIG_DIR": "/fixture/other-profile", "ACCESS_TOKEN": "FAKE_TOKEN"
                    }), \
                    patch("sys.argv", ["probe", "--scratch-parent", parent]), \
                    contextlib.redirect_stdout(output):
                version_run.return_value.stdout = version
                try:
                    PROBE.main()
                except SystemExit as exc:
                    return exc, process, launch, version_run, output.getvalue(), events
        return None, process, launch, version_run, output.getvalue(), events

    def test_only_initialize_is_sent_and_existing_profile_credentials_are_not_inherited(self):
        error, process, launch, version_run, output, events = self.run_probe()
        self.assertIsNone(error)
        launch.assert_called_once()
        args, kwargs = launch.call_args
        self.assertEqual(args[0], ["/fixture/codex", "app-server", "--listen", "stdio://"])
        env = kwargs["env"]
        for key in ("OPENAI_API_KEY", "ACCESS_TOKEN", "CLAUDE_CONFIG_DIR"):
            self.assertNotIn(key, env)
        self.assertEqual(env["HOME"], env["CODEX_HOME"])
        self.assertNotEqual(env["CODEX_HOME"], "/fixture/existing-profile")
        self.assertEqual(version_run.call_args.kwargs["env"], env)
        process.stdin.write.assert_called_once()
        frames = process.stdin.write.call_args.args[0].splitlines()
        self.assertEqual(len(frames), 1)
        self.assertEqual(json.loads(frames[0])["method"], "initialize")
        # EOF only after the initialize reply; nothing after it is read.
        self.assertEqual(events, ["read", "eof"])
        process.wait.assert_called_once_with(timeout=10)
        process.kill.assert_not_called()
        self.assertNotIn("PRIVATE_PATH", output)
        self.assertNotIn("PRIVATE_HOST", output)
        self.assertEqual(json.loads(output)["inference"], "not_attempted")

    def test_version_mismatch_stops_before_app_server_launch(self):
        error, _, launch, _, output, _ = self.run_probe(version="codex-cli 0.0.0")
        self.assertIsInstance(error, SystemExit)
        launch.assert_not_called()
        self.assertEqual(output, "")

    def test_timeout_kills_and_reaps_only_launched_child(self):
        error, process, _, _, output, _ = self.run_probe(timeout=True)
        self.assertIn("timed out", str(error))
        process.kill.assert_called()
        process.wait.assert_called_once_with(timeout=10)
        self.assertEqual(output, "")

    def test_oversized_output_kills_and_reaps_the_child(self):
        error, process, _, _, output, _ = self.run_probe(lines=['{"id": 2}' + " " * 70000 + "\n"])
        self.assertIn("oversized", str(error))
        process.kill.assert_called_once_with()
        process.wait.assert_called_once_with(timeout=10)
        self.assertEqual(output, "")

    def test_invalid_output_kills_and_reaps_the_child(self):
        error, process, _, _, output, _ = self.run_probe(lines=["PRIVATE_DATA not json\n"])
        self.assertIn("invalid metadata response", str(error))
        self.assertNotIn("PRIVATE_DATA", str(error))
        process.kill.assert_called_once_with()
        process.wait.assert_called_once_with(timeout=10)
        self.assertEqual(output, "")

    def test_eof_without_a_reply_is_blocked(self):
        error, process, _, _, output, events = self.run_probe(lines=[])
        self.assertIn("no initialize result", str(error))
        self.assertEqual(events, ["eof"])
        self.assertEqual(output, "")

    def test_rpc_error_does_not_emit_raw_provider_metadata(self):
        error, _, _, _, output, _ = self.run_probe(reply={"id": 1, "error": {"message": "PRIVATE_DATA"}})
        self.assertIn("no initialize result", str(error))
        self.assertEqual(output, "")


if __name__ == "__main__":
    unittest.main()
