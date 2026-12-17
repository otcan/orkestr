import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest

TOOLS = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('binary_size_budget', TOOLS / 'binary_size_budget.py')
BUDGET = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(BUDGET)
MiB = BUDGET.MiB


def bundle(directory, size, name='orkestr-v2-x/bin/orkestr-v2-server'):
    path = Path(directory) / 'orkestr-v2-x.tar.gz'
    with tarfile.open(path, 'w:gz') as tar:
        item = tarfile.TarInfo(name)
        item.size = size
        tar.addfile(item, io.BytesIO(bytes(size)))
        other = tarfile.TarInfo('orkestr-v2-x/bin/other')
        other.size = 1
        tar.addfile(other, io.BytesIO(b'x'))
    return path


class ServerBinaryBudget(unittest.TestCase):
    def test_thresholds_follow_the_importer_bound(self):
        self.assertEqual(BUDGET.IMPORTER_MAX_FILE, 128 * MiB)
        self.assertEqual(BUDGET.evaluate(67 * MiB)[0], 'warning')
        self.assertEqual(BUDGET.evaluate(64 * MiB)[0], 'ok')
        self.assertEqual(BUDGET.evaluate(int(128 * MiB * 0.9))[0], 'warning')
        self.assertEqual(BUDGET.evaluate(int(128 * MiB * 0.9) + 1)[0], 'error')
        self.assertEqual(BUDGET.evaluate(200 * MiB)[0], 'error')

    def run_main(self, size, **kw):
        with tempfile.TemporaryDirectory() as directory:
            bundle(directory, size, **kw)
            return BUDGET.main([directory])

    def test_exit_codes(self):
        self.assertEqual(self.run_main(MiB), 0)
        self.assertEqual(self.run_main(67 * MiB), 0)  # warns only
        self.assertEqual(self.run_main(116 * MiB), 1)

    def test_reads_member_size_and_over_budget_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            path = bundle(directory, 1)
            self.assertEqual(BUDGET.server_size(path), 1)
        self.assertEqual(self.run_main(120 * MiB), 1)

    def test_missing_member_or_archive_fails(self):
        self.assertEqual(self.run_main(1, name='orkestr-v2-x/bin/not-the-server'), 1)
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(BUDGET.main([directory]), 1)


if __name__ == '__main__':
    unittest.main()
