"""Offline safety checks: no provider is launched. main() runs against a mocked
Popen; handshake() runs against small Python children over real pipes."""
import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import MagicMock, patch

SPEC = importlib.util.spec_from_file_location(
    "probe_codex", Path(__file__).resolve().parents[1] / "probe_codex.py"
)
PROBE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PROBE)

REQUEST = {"id": 1, "method": "initialize", "params": {}}


class MetadataProbeTests(unittest.TestCase):
    def run_probe(self, version="codex-cli 0.173.0", reply=None):
        process = MagicMock()
        process.returncode = 0
        process.stdout = iter([json.dumps(reply if reply is not None else {
            "id": 1, "result": {"codexHome": "PRIVATE_PATH", "userAgent": "PRIVATE_HOST"}
        }) + "\n"])
        output = io.StringIO()
        with tempfile.TemporaryDirectory(prefix="orkestr-offline-probe-test-") as parent:
            with patch.object(PROBE.shutil, "which", return_value="/fixture/codex"), \
                    patch.object(PROBE.subprocess, "run") as version_run, \
                    patch.object(PROBE.subprocess, "Popen", return_value=process) as launch, \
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
                    return exc, process, launch, version_run, output.getvalue()
        return None, process, launch, version_run, output.getvalue()

    def test_only_initialize_is_sent_and_existing_profile_credentials_are_not_inherited(self):
        error, process, launch, version_run, output = self.run_probe()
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
        process.stdin.close.assert_called_once_with()
        process.kill.assert_not_called()
        self.assertNotIn("PRIVATE_PATH", output)
        self.assertNotIn("PRIVATE_HOST", output)
        self.assertEqual(json.loads(output)["inference"], "not_attempted")

    def test_version_mismatch_stops_before_app_server_launch(self):
        error, _, launch, _, output = self.run_probe(version="codex-cli 0.0.0")
        self.assertIsInstance(error, SystemExit)
        launch.assert_not_called()
        self.assertEqual(output, "")

    def test_rpc_error_does_not_emit_raw_provider_metadata(self):
        error, _, _, _, output = self.run_probe(reply={"id": 1, "error": {"message": "PRIVATE_DATA"}})
        self.assertIn("no initialize result", str(error))
        self.assertEqual(output, "")


# Each child reads the request line first. REPLY is a valid initialize reply.
REPLY = 'sys.stdout.write(json.dumps({"id": 1, "result": {"userAgent": "x"}}) + "\\n"); sys.stdout.flush()'
CHILDREN = {
    # Exits 3 when stdin reaches EOF before its reply was written (no second
    # line is ever sent, so readable stdin here means EOF).
    "patient": "import select\n"
               "if select.select([sys.stdin], [], [], 0.3)[0]: sys.exit(3)\n" + REPLY + "\nsys.stdin.read()",
    "silent": "time.sleep(30)",
    "chatty_shutdown": REPLY + "\nsys.stdin.read()\n"
                       "[print(json.dumps({'method': 'x', 'n': i})) for i in range(600)]",
    "oversized": "sys.stdout.write('{\"id\": 2, \"pad\": \"' + 'x' * 70000 + '\"}\\n'); sys.stdout.flush(); time.sleep(30)",
    "invalid": "print('PRIVATE_DATA not json', flush=True); time.sleep(30)",
    "nested": "print('[' * 50000, flush=True); time.sleep(30)",
    "descendant": "import subprocess; subprocess.Popen(['sleep', '5'])\n" + REPLY + "\nsys.stdin.read()",
    "slow_exit": REPLY + "\nsys.stdin.read(); time.sleep(30)",
}


class HandshakeTests(unittest.TestCase):
    def handshake(self, child, limit=2):
        prelude = "import json, sys, time\nsys.stdin.readline()\n"
        process = subprocess.Popen([sys.executable, "-I", "-S", "-B", "-c", prelude + CHILDREN[child]],
                                   stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.DEVNULL, text=True)
        if child != "descendant":  # closing waits for a reader the grandchild still feeds
            self.addCleanup(process.stdout.close)
        started = time.monotonic()
        with patch.object(PROBE, "LIMIT_SECONDS", limit):
            reply, outcome = PROBE.handshake(process, REQUEST)
        elapsed = time.monotonic() - started
        self.assertIsNotNone(process.returncode, "child not reaped")
        self.assertLess(elapsed, limit + 1)
        return reply, outcome, process

    def test_stdin_closes_only_after_the_reply(self):
        reply, outcome, process = self.handshake("patient")
        self.assertEqual((reply["id"], outcome, process.returncode), (1, "ok", 0))

    def test_silent_child_times_out_and_is_reaped(self):
        reply, outcome, _ = self.handshake("silent", limit=0.5)
        self.assertEqual((reply, outcome), (None, "timeout"))

    def test_shutdown_output_is_drained(self):
        reply, outcome, process = self.handshake("chatty_shutdown")
        self.assertEqual((reply["id"], outcome, process.returncode), (1, "ok", 0))

    def test_oversized_output_is_refused(self):
        self.assertEqual(self.handshake("oversized")[1], "oversized")

    def test_invalid_and_pathological_lines_are_refused(self):
        for child in ("invalid", "nested"):
            with self.subTest(child=child):
                self.assertEqual(self.handshake(child)[:2], (None, "invalid"))

    def test_descendant_holding_stdout_does_not_block(self):
        reply, outcome, process = self.handshake("descendant", limit=1)
        self.assertEqual((reply["id"], outcome, process.returncode), (1, "ok", 0))

    def test_one_deadline_covers_reply_and_exit(self):
        reply, outcome, _ = self.handshake("slow_exit", limit=1)
        self.assertEqual((reply["id"], outcome), (1, "timeout"))


if __name__ == "__main__":
    unittest.main()
