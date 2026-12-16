"""The facade guide must be discoverable and invalidate resumed-session caches."""
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TOOLS = Path(__file__).resolve().parents[1]


class WorkGuide(unittest.TestCase):
    def run_guide(self, script, *args):
        result = subprocess.run(
            [sys.executable, '-I', '-S', '-B', str(script), *args],
            capture_output=True, text=True, timeout=10,
            env={'ORKESTR_V2_AGENT_TIMER_GRANT_DIR': '/missing-synthetic-grant'},
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    def test_scoped_facade_guide_changes_invalidate_its_version(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for source in TOOLS.glob('ledger*.py'):
                shutil.copyfile(source, root / source.name)
            script = root / 'ledger.py'
            version = self.run_guide(script, 'instructions', '--version')
            self.assertRegex(version, r'^[0-9a-f]{12}$')
            self.assertEqual(version, self.run_guide(script, 'instructions', '--version'))
            guide = self.run_guide(
                script, '--v2-url', 'http://127.0.0.1:1',
                '--conversation', '00000000-0000-4000-8000-000000000001', 'instructions',
            )
            self.assertTrue(guide.startswith(f'Ledger instructions v{version}'))
            for value in ('work-read', 'work-commit --command-id STABLE_ID',
                          'run_input_message_id', 'scope_message_id',
                          'ledger_system_continuations_off'):
                self.assertIn(value, guide)
            helper = root / 'ledger_work.py'
            before = helper.read_text()
            after = before.replace('Current thread work (primary Deep agent):',
                                   'Current thread work (primary Deep agent):\nSynthetic guide revision.')
            self.assertNotEqual(before, after)
            helper.write_text(after)
            self.assertNotEqual(version, self.run_guide(script, 'instructions', '--version'))


if __name__ == '__main__':
    unittest.main()
