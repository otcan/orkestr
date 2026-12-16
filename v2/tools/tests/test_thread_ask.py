"""Offline checks for the thread-ask client against a fake V2 API."""
import contextlib
import http.server
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import threading
import unittest
import unittest.mock

SPEC = importlib.util.spec_from_file_location(
    "thread_ask", Path(__file__).resolve().parents[1] / "thread_ask.py")
ASK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(ASK)

GRANT = 'cd' * 32
LEDGER_GRANT = 'ef' * 32
CONVERSATION = '00000000-0000-4000-8000-00000000000a'
HOSTING = '00000000-0000-4000-8000-00000000000b'
ASK_ID = '00000000-0000-4000-8000-0000000000c1'
SOURCE_TASK = '00000000-0000-4000-8000-0000000000d1'
RECEIVER_TASK = '00000000-0000-4000-8000-0000000000e1'
SOURCE_RUN = '00000000-0000-4000-8000-0000000000f1'
SOURCE_INPUT = '00000000-0000-4000-8000-0000000000f2'


def view(state, returned=None, answer=None, text='status'):
    value = {'ask_id': ASK_ID, 'state': state, 'returned': returned, 'status_text': text,
             'target_conversation_id': HOSTING, 'target_name': 'Hosting'}
    if answer is not None:
        value['answer'] = answer
    return value


class FakeV2(http.server.BaseHTTPRequestHandler):
    calls = []
    states = []
    collected = False
    collects = 0
    handoff_state = 'proposed'
    receiver_lifecycle = 'active'
    next_check_ms = None
    ledger_refusal = None
    ledger_sequence = 4
    dependencies = []
    more_dependencies = False
    racing_wait_ms = None
    missing_continuation = False

    @classmethod
    def work_revision(cls):
        return {'ledger': cls.ledger_sequence, 'goals': 0, 'turns': 0,
                'run_disposition': 1, 'brief': 0, 'owner_input': 1,
                'scope_message_id': SOURCE_INPUT}

    def log_message(self, *_):
        pass

    def _reply(self, status, body):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def _handle(self):
        length = int(self.headers.get('Content-Length') or 0)
        body = json.loads(self.rfile.read(length)) if length else None
        # Never an owner credential, cookie or browser origin.
        assert self.headers.get('Origin') is None and self.headers.get('Authorization') is None
        assert self.headers.get('Cookie') is None
        prefix = f'/api/v2/conversations/{CONVERSATION}'
        path = self.path[len(prefix):]
        if path.startswith('/ledger/'):
            assert self.headers.get('X-Orkestr-Thread-Ask-Grant') is None
            if self.headers.get('X-Orkestr-Agent-Timer-Grant') != LEDGER_GRANT:
                return self._reply(401, {'code': 'unauthorized'})
            FakeV2.calls.append((self.command, path, body))
            if path == f'/ledger/work?task={SOURCE_TASK}' and self.command == 'GET':
                return self._reply(200, {'state': 'available', 'conversation_id': CONVERSATION,
                    'run_id': SOURCE_RUN, 'work_revision': self.work_revision(), 'more_rows': True,
                    'tasks': [{'id': SOURCE_TASK, 'next_check_ms': FakeV2.next_check_ms,
                               'dependencies': {'waiting': FakeV2.dependencies,
                                                'more': FakeV2.more_dependencies}}]})
            if path != '/ledger/commands' or self.command != 'POST':
                return self._reply(404, {'code': 'not_found'})
            command = body['command']
            assert command['kind'] == 'work.commit' and command['source_run_id'] == SOURCE_RUN
            assert command['next'] is None and len(command['changes']) == 1
            change = command['changes'][0]
            assert change['kind'] == 'wait' and change['task_id'] == SOURCE_TASK
            if FakeV2.racing_wait_ms is not None:
                FakeV2.next_check_ms = FakeV2.racing_wait_ms
                FakeV2.dependencies = [{'kind': 'scheduled_time', 'until_ms': FakeV2.next_check_ms}]
                FakeV2.ledger_sequence += 2
                FakeV2.racing_wait_ms = None
            if command['expected_work_revision'] != self.work_revision():
                return self._reply(409, {'code': 'ledger_revision_conflict'})
            part = {'kind': 'task.wait', 'applied': False, 'task': {'id': SOURCE_TASK, 'revision': 2}}
            if FakeV2.ledger_refusal == 'ledger_system_continuations_off':
                part['note'] = FakeV2.ledger_refusal
                return self._reply(200, {'kind': 'work.commit', 'applied': False,
                                        'note': part['note'], 'changes': [part]})
            if FakeV2.ledger_refusal:
                return self._reply(409, {'code': FakeV2.ledger_refusal})
            if not FakeV2.missing_continuation:
                FakeV2.next_check_ms = change['until_ms']
                FakeV2.dependencies = [{'kind': 'scheduled_time', 'until_ms': FakeV2.next_check_ms}]
                FakeV2.ledger_sequence += 2
                part.update(applied=True, system_continuation={
                    'id': ASK_ID, 'state': 'scheduled', 'due_ms': FakeV2.next_check_ms, 'hop': 0})
            return self._reply(200, {'kind': 'work.commit', 'applied': part['applied'], 'changes': [part]})
        if self.headers.get('X-Orkestr-Thread-Ask-Grant') != GRANT:
            return self._reply(401, {'code': 'unauthorized'})
        FakeV2.calls.append((self.command, path, body))
        if path == '/thread-asks/targets':
            return self._reply(200, {'targets': [{'conversation_id': HOSTING, 'name': 'Hosting'},
                                                 {'conversation_id': CONVERSATION[:-1] + 'd', 'name': 'Design'}]})
        if path.startswith('/thread-asks/directory?'):
            return self._reply(200, {'threads': [{'conversation_id': HOSTING, 'name': 'Hosting', 'purpose': 'Run the sample service'}], 'next_after': None})
        if path == f'/thread-asks/targets/{HOSTING}/work':
            return self._reply(200, {'conversation_id': HOSTING, 'name': 'Hosting', 'goals': [], 'tasks': [], 'more_tasks': False})
        if path == f'/thread-asks/{ASK_ID}/handoff':
            decision = body['response']['decision'] if body else None
            return self._reply(200, {'ask_id': ASK_ID, 'revision': 2 if body else 1,
                                    'state': {'accept': 'accepted', 'decline': 'declined'}.get(decision, FakeV2.handoff_state),
                                    'source_task_id': SOURCE_TASK, 'receiver_task_id': RECEIVER_TASK,
                                    'receiver_task_lifecycle': FakeV2.receiver_lifecycle, 'completion_wake': 'none'})
        if path == '/thread-asks' and self.command == 'POST':
            if body['target_conversation_id'] != HOSTING:
                return self._reply(404, {'code': 'thread_ask_target_not_found'})
            return self._reply(202, {'created': True, 'ask': view('sent', text='Sent, not processed yet')})
        if path == f'/thread-asks/{ASK_ID}':
            state = FakeV2.states.pop(0) if len(FakeV2.states) > 1 else FakeV2.states[0]
            return self._reply(200, view(state, 'tool_result' if FakeV2.collected else None))
        if path == f'/thread-asks/{ASK_ID}/collect':
            FakeV2.collected = True
            FakeV2.collects += 1
            return self._reply(200, view('answered', 'tool_result', 'eu-central-1'))
        return self._reply(404, {'code': 'not_found'})

    do_GET = _handle
    do_POST = _handle


class ThreadAskClient(unittest.TestCase):
    def setUp(self):
        FakeV2.calls, FakeV2.states, FakeV2.collected, FakeV2.collects = [], ['sent'], False, 0
        FakeV2.handoff_state, FakeV2.receiver_lifecycle = 'proposed', 'active'
        FakeV2.next_check_ms, FakeV2.ledger_refusal = None, None
        FakeV2.ledger_sequence, FakeV2.dependencies, FakeV2.more_dependencies = 4, [], False
        FakeV2.racing_wait_ms, FakeV2.missing_continuation = None, False
        self.server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), FakeV2)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f'http://127.0.0.1:{self.server.server_address[1]}'
        self.env = unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_THREAD_ASK_GRANT': GRANT})
        self.env.start()

    def tearDown(self):
        self.env.stop()
        self.server.shutdown()
        self.server.server_close()

    def run_cli(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = ASK.main(['--v2-url', self.url, '--conversation', CONVERSATION, *argv])
        return code, out.getvalue(), err.getvalue()

    def test_ask_by_name_uses_a_stable_key_and_reports_sent_honestly(self):
        code, out, err = self.run_cli('ask', 'hosting', '--text', 'Bedrock access?')
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)['ask']['state'], 'sent')
        self.assertIn('not processed yet', err)
        self.assertNotIn(GRANT, out + err)
        posted = [c for c in FakeV2.calls if c[0] == 'POST'][0][2]
        self.assertEqual(posted['target_conversation_id'], HOSTING)
        self.assertEqual(posted['request_key'], ASK.default_key(HOSTING, 'Bedrock access?'))
        # A retried call sends the same idempotency key.
        self.run_cli('ask', HOSTING, '--text', 'Bedrock access?')
        keys = {c[2]['request_key'] for c in FakeV2.calls if c[0] == 'POST'}
        self.assertEqual(len(keys), 1)

    def test_wait_collects_and_the_same_turn_may_collect_again(self):
        FakeV2.states = ['sent', 'running', 'answered']
        client = ASK.Client(self.url, CONVERSATION, GRANT)
        result = ASK.wait(client, ASK_ID, timeout=60, interval=0, sleep=lambda _s: None)
        self.assertEqual(result['answer'], 'eu-central-1')
        collects = [c for c in FakeV2.calls if c[1].endswith('/collect')]
        self.assertEqual(len(collects), 1)
        # A lost response: the collecting turn collects again (Core decides
        # which run may), and gets the same answer.
        again = ASK.wait(client, ASK_ID, timeout=0, interval=0, sleep=lambda _s: None)
        self.assertEqual(again['answer'], 'eu-central-1')
        self.assertEqual(FakeV2.collects, 2)

    def test_outcome_returned_as_input_is_never_collected(self):
        FakeV2.states = ['answered']
        client = ASK.Client(self.url, CONVERSATION, GRANT)
        original = view
        try:
            globals()['view'] = lambda state, returned=None, answer=None, text='s': original(state, 'input')
            result = ASK.wait(client, ASK_ID, timeout=0, interval=0, sleep=lambda _s: None)
        finally:
            globals()['view'] = original
        self.assertEqual(result['returned'], 'input')
        self.assertEqual(FakeV2.collects, 0)

    def test_wait_timeout_is_pending_not_success(self):
        FakeV2.states = ['running']
        code, out, _ = self.run_cli('wait', ASK_ID, '--timeout', '0')
        self.assertEqual(code, ASK.PENDING_EXIT)
        self.assertEqual(json.loads(out)['ask']['state'], 'running')
        self.assertFalse(any(c[1].endswith('/collect') for c in FakeV2.calls))

    def test_instructions_and_provisioned_grant_file(self):
        code, out, _ = self.run_cli('instructions')
        self.assertEqual(code, 0)
        self.assertIn('Only when the owner asked you', out)
        self.assertIn('thread_ask.py ask', out)
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / f'{CONVERSATION}.grant'
            path.write_text(GRANT)
            path.chmod(0o600)
            env = {'ORKESTR_V2_THREAD_ASK_GRANT_DIR': root}
            with unittest.mock.patch.dict(os.environ, env):
                os.environ.pop('ORKESTR_V2_THREAD_ASK_GRANT', None)
                code, out, _ = self.run_cli('targets')
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)['targets'][0]['name'], 'Hosting')

    def test_refusals_and_bad_grants(self):
        code, _, err = self.run_cli('ask', 'nobody', '--text', 'x')
        self.assertEqual((code, json.loads(err)['code']), (ASK.ERROR_EXIT, 'target_unknown'))
        code, _, err = self.run_cli('ask', CONVERSATION[:-1] + 'f', '--text', 'x')
        self.assertEqual(json.loads(err)['code'], 'thread_ask_target_not_found')
        with unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_THREAD_ASK_GRANT': 'short'}):
            code, _, err = self.run_cli('targets')
        self.assertEqual((code, json.loads(err)['code']), (ASK.ERROR_EXIT, 'grant_missing_or_invalid'))
        with tempfile.TemporaryDirectory() as root:
            loose = Path(root) / 'grant'
            loose.write_text(GRANT)
            loose.chmod(0o644)
            with self.assertRaises(ASK.AskError):
                ASK.read_grant(loose)
            loose.chmod(0o600)
            self.assertEqual(ASK.read_grant(loose), GRANT)

    def test_inspection_is_read_only_and_paged_before_any_send(self):
        code, out, err = self.run_cli('directory', '--limit', '1')
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)['result']['threads'][0]['purpose'], 'Run the sample service')
        self.assertEqual(FakeV2.calls[0][:2], ('GET', '/thread-asks/directory?limit=1'))
        code, out, _ = self.run_cli('brief', HOSTING)
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)['result']['conversation_id'], HOSTING)
        self.assertTrue(all(call[0] == 'GET' for call in FakeV2.calls))
        self.assertNotIn(GRANT, out + err)

    def test_handoff_identity_includes_task_revision_and_result(self):
        args = ['handoff', HOSTING, '--task', ASK_ID, '--task-revision', '2',
                '--result', 'Working sample', '--text', 'Please take this task']
        code, _, _ = self.run_cli(*args)
        self.assertEqual(code, 0)
        first = FakeV2.calls[-1][2]
        self.assertEqual(first['handoff'], {'source_task_id': ASK_ID,
                         'expected_source_task_revision': 2, 'desired_result': 'Working sample', 'evidence_ids': []})
        self.run_cli(*args)
        self.assertEqual(first['request_key'], FakeV2.calls[-1][2]['request_key'])
        args[args.index('Working sample')] = 'Different result'
        self.run_cli(*args)
        self.assertNotEqual(first['request_key'], FakeV2.calls[-1][2]['request_key'])

    def test_receiving_a_handoff_requires_an_explicit_revision_scoped_decision(self):
        code, out, _ = self.run_cli('handoff-read', ASK_ID)
        self.assertEqual((code, json.loads(out)['result']['state']), (0, 'proposed'))
        self.assertEqual(FakeV2.calls[-1][0], 'GET')
        args = ['handoff-accept', ASK_ID, '--revision', '1', '--task', HOSTING, '--task-revision', '3']
        code, out, err = self.run_cli(*args)
        self.assertEqual((code, json.loads(out)['result']['state']), (0, 'accepted'))
        first = FakeV2.calls[-1][2]
        self.assertEqual(first['response'], {'decision': 'accept', 'task_id': HOSTING, 'expected_task_revision': 3})
        self.run_cli(*args)
        self.assertEqual(first, FakeV2.calls[-1][2])
        code, out, _ = self.run_cli('handoff-decline', ASK_ID, '--revision', '1', '--reason', 'No capability')
        self.assertEqual((code, json.loads(out)['result']['state']), (0, 'declined'))
        self.assertNotIn(GRANT, out + err)

    def test_accepted_handoff_has_no_event_wake_and_records_one_timed_fallback(self):
        FakeV2.handoff_state = 'accepted'
        code, out, _ = self.run_cli('handoff-read', ASK_ID)
        self.assertEqual((code, json.loads(out)['result']['completion_wake']), (0, 'none'))
        self.assertTrue(all(call[0] == 'GET' for call in FakeV2.calls))
        args = ['handoff-read', ASK_ID, '--check-at', '2090-01-02T12:00:00+00:00', '--timezone', 'UTC']
        with unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT': LEDGER_GRANT}):
            code, out, err = self.run_cli(*args)
            self.assertEqual((code, json.loads(out)['result']['timed_check']['state']), (0, 'recorded'))
            command = [call[2]['command'] for call in FakeV2.calls if call[1] == '/ledger/commands'][0]
            self.assertEqual(command['kind'], 'work.commit')
            self.assertEqual(command['source_run_id'], SOURCE_RUN)
            self.assertEqual(command['expected_work_revision']['ledger'], 4)
            change = command['changes'][0]
            self.assertEqual((change['kind'], change['task_id']), ('wait', SOURCE_TASK))
            self.assertIn(RECEIVER_TASK, change['reason'])
            self.assertIn('no event wake', change['reason'])
            code, out, _ = self.run_cli(*args)
        self.assertEqual(json.loads(out)['result']['timed_check']['state'], 'existing_wait')
        self.assertEqual(len([call for call in FakeV2.calls if call[1] == '/ledger/commands']), 1)
        self.assertNotIn(LEDGER_GRANT, out + err)
        self.assertNotIn(GRANT, out + err)
        self.assertTrue(any(call[1] == f'/ledger/work?task={SOURCE_TASK}' for call in FakeV2.calls))
        self.assertFalse(any(call[1] == '/ledger/snapshot' for call in FakeV2.calls))

    def test_handoff_timed_fallback_preserves_a_continuation_refusal(self):
        FakeV2.handoff_state = 'accepted'
        FakeV2.ledger_refusal = 'ledger_system_continuations_off'
        with unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT': LEDGER_GRANT}):
            code, out, _ = self.run_cli('handoff-read', ASK_ID, '--check-at', '2090-01-02T12:00:00Z', '--timezone', 'UTC')
        check = json.loads(out)['result']['timed_check']
        self.assertEqual(code, ASK.ERROR_EXIT)
        self.assertEqual((check['state'], check['code']), ('not_scheduled', 'ledger_system_continuations_off'))
        self.assertEqual(check['receipt']['changes'][0]['note'], 'ledger_system_continuations_off')
        self.assertIsNone(FakeV2.next_check_ms)

    def test_timed_fallback_cas_cannot_replace_a_wait_created_after_the_read(self):
        FakeV2.handoff_state, FakeV2.racing_wait_ms = 'accepted', 3786955200000
        with unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT': LEDGER_GRANT}):
            code, out, _ = self.run_cli('handoff-read', ASK_ID, '--check-at', '2090-01-02T12:00:00Z', '--timezone', 'UTC')
        check = json.loads(out)['result']['timed_check']
        self.assertEqual(code, ASK.ERROR_EXIT)
        self.assertEqual((check['state'], check['code']), ('not_scheduled', 'ledger_revision_conflict'))
        self.assertEqual(FakeV2.next_check_ms, 3786955200000)
        self.assertEqual(len([call for call in FakeV2.calls if call[0] == 'POST']), 1)

    def test_timed_fallback_retains_a_stored_wait_hidden_by_newer_outcome_evidence(self):
        FakeV2.handoff_state = 'accepted'
        FakeV2.dependencies = [{'kind': 'scheduled_time', 'until_ms': 3786955200000}]
        with unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT': LEDGER_GRANT}):
            code, out, _ = self.run_cli('handoff-read', ASK_ID, '--check-at', '2090-01-02T12:00:00Z', '--timezone', 'UTC')
        check = json.loads(out)['result']['timed_check']
        self.assertEqual((code, check['state'], check['until_ms']), (0, 'existing_wait', 3786955200000))
        self.assertTrue(all(call[0] == 'GET' for call in FakeV2.calls))

    def test_timed_fallback_refuses_incomplete_wait_visibility(self):
        FakeV2.handoff_state, FakeV2.more_dependencies = 'accepted', True
        FakeV2.dependencies = [{'kind': 'fact', 'until_ms': None} for _ in range(3)]
        with unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT': LEDGER_GRANT}):
            code, out, _ = self.run_cli('handoff-read', ASK_ID, '--check-at', '2090-01-02T12:00:00Z', '--timezone', 'UTC')
        check = json.loads(out)['result']['timed_check']
        self.assertEqual(code, ASK.ERROR_EXIT)
        self.assertEqual((check['state'], check['code']), ('not_scheduled', 'source_dependencies_incomplete'))
        self.assertTrue(all(call[0] == 'GET' for call in FakeV2.calls))

    def test_timed_fallback_needs_a_nested_scheduled_receipt_for_this_task_and_time(self):
        FakeV2.handoff_state, FakeV2.missing_continuation = 'accepted', True
        with unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT': LEDGER_GRANT}):
            code, out, _ = self.run_cli('handoff-read', ASK_ID, '--check-at', '2090-01-02T12:00:00Z', '--timezone', 'UTC')
        check = json.loads(out)['result']['timed_check']
        self.assertEqual(code, ASK.ERROR_EXIT)
        self.assertEqual((check['state'], check['code']), ('not_scheduled', 'ledger_continuation_not_scheduled'))
        self.assertIsNone(FakeV2.next_check_ms)

    def test_handoff_timed_check_requires_acceptance_and_skips_closed_receiver_tasks(self):
        args = ['handoff-read', ASK_ID, '--check-at', '2090-01-02T12:00:00Z', '--timezone', 'UTC']
        code, out, _ = self.run_cli(*args)
        self.assertEqual(code, ASK.ERROR_EXIT)
        self.assertEqual(json.loads(out)['result']['timed_check']['code'], 'handoff_not_accepted')
        FakeV2.handoff_state, FakeV2.receiver_lifecycle = 'accepted', 'completed'
        code, out, _ = self.run_cli(*args)
        self.assertEqual((code, json.loads(out)['result']['timed_check']['state']), (0, 'not_needed'))
        self.assertTrue(all(call[1].endswith('/handoff') for call in FakeV2.calls))


if __name__ == '__main__':
    unittest.main()
