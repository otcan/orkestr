from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


TOOLS = Path(__file__).resolve().parents[1]


class LedgerBundleTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.destination = Path(scratch.name) / "ledger"

    def run_bundle(self, action):
        return subprocess.run(
            [sys.executable, "-I", "-S", "-B", str(TOOLS / "ledger_bundle.py"),
             action, str(self.destination)],
            text=True, capture_output=True, check=False,
        )

    def stage(self):
        staged = self.run_bundle("stage")
        self.assertEqual(staged.returncode, 0, staged.stderr)

    def test_staged_cli_loads_companions_in_isolated_mode(self):
        self.stage()
        checked = self.run_bundle("check")
        self.assertEqual(checked.returncode, 0, checked.stderr)
        self.assertIn("turn-disposition help passed", checked.stdout)

    def test_check_rejects_missing_disposition_module(self):
        self.stage()
        (self.destination / "ledger_disposition.py").unlink()
        checked = self.run_bundle("check")
        self.assertEqual(checked.returncode, 1)
        self.assertIn("missing regular ledger module: ledger_disposition.py", checked.stderr)

    def test_check_rejects_stale_entry_point(self):
        self.stage()
        entry_point = self.destination / "ledger.py"
        entry_point.unlink()
        entry_point.write_text("# stale entry point\n", encoding="utf-8")
        checked = self.run_bundle("check")
        self.assertEqual(checked.returncode, 1)
        self.assertIn("ledger module differs from release: ledger.py", checked.stderr)
