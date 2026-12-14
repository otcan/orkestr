import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('ledger', ROOT / 'ledger.py')
ledger = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ledger)

class DispositionTool(unittest.TestCase):
    def test_receipt_key_is_stable_and_content_is_not_executed(self):
        payload = {'run_id':'00000000-0000-4000-8000-000000000001', 'input_message_id':'00000000-0000-4000-8000-000000000002',
                   'expected_revision':1, 'summary':'Read-only status, $(literal)', 'no_change':True, 'tasks':[]}
        with tempfile.TemporaryDirectory() as path:
            file=Path(path)/'disposition.json'; file.write_text(json.dumps(payload))
            args=ledger.parser().parse_args(['turn-disposition','--from-file',str(file)])
            value=ledger.build_command(args)
            self.assertEqual(value, {'kind':'turn.disposition',**payload})
            self.assertEqual(ledger.default_command_id(args.action,value), ledger.default_command_id(args.action,value))
    def test_file_cannot_change_command_kind(self):
        with tempfile.TemporaryDirectory() as path:
            file=Path(path)/'bad.json'; file.write_text('{"kind":"request.respond"}')
            args=ledger.parser().parse_args(['turn-disposition','--from-file',str(file)])
            with self.assertRaises(ledger.LedgerError): ledger.build_command(args)
    def test_snapshot_shows_missing_disposition_and_runtime_separately(self):
        lines=ledger.DISPOSITION.snapshot_lines({'turn_dispositions':[{'run_id':'r','status':'unreconciled','revision':2,'reason':'turn_disposition_missing','observed_run_state':'succeeded'}]})
        self.assertIn('runtime succeeded', lines[0])
        self.assertIn('Agent reconciliation needed', lines[1])
    def test_terminal_task_needs_no_invented_next_action(self):
        lines=ledger.DISPOSITION.snapshot_lines({'turn_dispositions':[{'run_id':'r','status':'recorded','revision':2,
            'record':{'tasks':[{'task_id':'t','state':'completed'}]}}]})
        self.assertEqual(lines[-1], '    task t: completed')
