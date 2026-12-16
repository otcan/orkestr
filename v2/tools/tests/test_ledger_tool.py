"""Offline checks for the agent-side Task Ledger tool."""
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

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('ledger', ROOT / 'ledger.py')
LEDGER = importlib.util.module_from_spec(spec)
spec.loader.exec_module(LEDGER)

GRANT = 'ab' * 32
CONVERSATION = '00000000-0000-4000-8000-00000000000a'
TASK = '00000000-0000-4000-8000-0000000000a1'
REQUEST = '00000000-0000-4000-8000-0000000000b1'
MESSAGE = '00000000-0000-4000-8000-0000000000c1'
DIGEST = 'cd' * 32
SHA = 'ef' * 32
PREFIX = f'/api/v2/conversations/{CONVERSATION}/ledger'


def snapshot():
    return {'conversation_id': CONVERSATION, 'enrolled': True, 'snapshot_sequence': 7, 'tasks': [{
        'id': TASK, 'short_ref': 'T-1', 'task_key': 'report', 'title': 'Write report', 'outcome': 'A report',
        'acceptance': 'Published', 'display': 'working', 'revision': 3, 'priority': 1, 'open_requests': 1,
        'checkpoint': 'Draft done', 'next_step': 'Publish'}], 'requests': [{
        'id': REQUEST, 'short_ref': 'R-4', 'request_key': 'addr', 'kind': 'information', 'state': 'open',
        'question': 'Which address?', 'blocking': True, 'revision': 2, 'task_id': TASK, 'options': []}]}


def receipt(**extra):
    base = {'command_id': 'x', 'kind': 'task.create', 'applied': True, 'duplicate': False, 'event_sequence': 8}
    base.update(extra)
    return base


REQ_REF = {'id': REQUEST, 'short_ref': 'R-4', 'revision': 1, 'state': 'open'}
TASK_REF = {'id': TASK, 'short_ref': 'T-1', 'revision': 1, 'lifecycle': 'active', 'control': 'enabled'}


class FakeV2(http.server.BaseHTTPRequestHandler):
    calls = []
    answer = (201, receipt(task=TASK_REF))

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
        assert self.headers.get('Origin') is None and self.headers.get('Authorization') is None
        assert self.headers.get('Cookie') is None
        if self.headers.get('X-Orkestr-Agent-Timer-Grant') != GRANT:
            return self._reply(401, {'code': 'unauthorized'})
        FakeV2.calls.append((self.command, self.path, body))
        if self.path == PREFIX + '/snapshot' and self.command == 'GET':
            return self._reply(200, snapshot())
        if self.path == PREFIX + '/work?task=' + TASK and self.command == 'GET':
            return self._reply(200, {'tasks': [{'id': TASK}], 'run_id': MESSAGE})
        if self.path == PREFIX + '/commands' and self.command == 'POST':
            return self._reply(*FakeV2.answer)
        return self._reply(404, {'code': 'ledger_not_found'})

    do_GET = _handle
    do_POST = _handle


class LedgerCli(unittest.TestCase):
    def setUp(self):
        FakeV2.calls = []
        FakeV2.answer = (201, receipt(task=TASK_REF))
        self.server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), FakeV2)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.url = f'http://127.0.0.1:{self.server.server_address[1]}'
        env = unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT': GRANT})
        env.start()
        self.addCleanup(env.stop)

    def run_cli(self, *argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = LEDGER.main(['--v2-url', self.url, '--conversation', CONVERSATION, *argv])
        return code, out.getvalue(), err.getvalue()

    def sent(self):
        self.assertEqual(len(FakeV2.calls), 1)
        method, path, body = FakeV2.calls[0]
        self.assertEqual((method, path), ('POST', PREFIX + '/commands'))
        return body

    def test_work_read_focus_and_atomic_commit_use_the_scoped_agent_api(self):
        code, result, _ = self.run_cli('work-read', '--task', TASK)
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(result)['tasks'], [{'id': TASK}])
        self.assertEqual(FakeV2.calls, [('GET', PREFIX + '/work?task=' + TASK, None)])

        FakeV2.calls = []
        FakeV2.answer = (201, receipt(kind='work.commit'))
        payload = {'source_run_id': MESSAGE, 'expected_work_revision': {'ledger': 7},
                   'changes': [{'kind': 'brief', 'approach': 'Check the sample data.'}]}
        with unittest.mock.patch('sys.stdin', io.StringIO(json.dumps(payload))):
            code, result, _ = self.run_cli('work-commit', '--command-id', 'stable-commit')
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(result)['kind'], 'work.commit')
        self.assertEqual(self.sent(), {'command_id': 'stable-commit',
                                      'command': {'kind': 'work.commit', **payload}})

    def test_goal_iteration_uses_exact_evidence_and_scoped_command(self):
        FakeV2.answer = (200, receipt(kind='goal.iteration_result', applied=False,
                                      note='continuous_result_already_recorded'))
        code, _, err = self.run_cli('goal-iteration-result', TASK, MESSAGE,
                                    '--expected-goal-revision', '2', '--expected-task-revision', '3',
                                    '--expected-policy-revision', '4', '--outcome', 'negative',
                                    '--command-id', 'stable-result')
        self.assertEqual(code, 0)
        self.assertIn('Already recorded', err)
        self.assertEqual(self.sent(), {'command_id': 'stable-result', 'command': {
            'kind': 'goal.iteration_result', 'goal_id': TASK, 'evidence_id': MESSAGE,
            'expected_goal_revision': 2, 'expected_task_revision': 3,
            'expected_policy_revision': 4, 'outcome': 'negative',
        }})

    def test_audit_agent_tool_accepts_optional_notes_and_sends_action_gate(self):
        note = {'text': 'Optional sample note'}
        command = {'kind': 'goal.update', 'goal_id': TASK, 'blockers': [note]}
        FakeV2.answer = (201, receipt(kind='goal.update'))
        code, _, _ = self.run_cli('goal-update', TASK, '--blockers', json.dumps([note]))
        self.assertEqual(code, 0)
        self.assertEqual(self.sent()['command'], command)

        gate = {'blocked_action': 'Reuse the damaged sample', 'failed_action': 'Verify its checksum'}
        FakeV2.calls.clear()
        FakeV2.answer = (201, receipt(kind='work.fields.update'))
        code, _, _ = self.run_cli('work-fields', 'goal', TASK, '--expected-revision', '1',
                                  '--gates', json.dumps([gate]))
        self.assertEqual(code, 0)
        self.assertEqual(self.sent()['command']['gates'], [gate])

        scoped = dict(snapshot(), goals_enabled=True, goals=[{
            'id': REQUEST, 'title': 'Verify the sample', 'status': 'active', 'owner': 'owner',
            'blockers': [note], 'linked_task_ids': [], 'work_fields': {'gates': [gate]},
        }])
        snapshot_text = '\n'.join(LEDGER.snapshot_text(scoped))
        self.assertIn(note['text'], snapshot_text)
        self.assertIn(gate['blocked_action'], snapshot_text)

    def test_unassigned_uses_original_source_key_and_scoped_readback(self):
        state = {'run_id': TASK, 'source_message_id': MESSAGE, 'source_sequence': 8, 'declared_ms': 1000,
                 'next_action': 'Verify the synthetic task link'}
        FakeV2.answer = (201, receipt(kind='work.unassigned', unassigned_work=state))
        code, _, err = self.run_cli('work-unassigned', '--run', TASK, '--source-message', MESSAGE,
                                    '--next-action', state['next_action'])
        self.assertEqual(code, 0)
        self.assertIn('thread agent owns reconciliation', err)
        self.assertEqual(self.sent(), {
            'command_id': f'unassigned-work:{MESSAGE}',
            'command': {'kind': 'work.unassigned', 'run_id': TASK, 'source_message_id': MESSAGE,
                        'next_action': state['next_action']},
        })
        scoped = dict(snapshot(), run_id=TASK, input_message_id=MESSAGE,
                      current_work={'state': 'available', 'unassigned_work': [state]})
        self.assertIn(f'Unassigned work (input {MESSAGE}): {state["next_action"]}',
                      LEDGER.snapshot_text(scoped))

    def test_staged_question_reuses_explicit_transport_key_and_prints_exact_line(self):
        FakeV2.answer = (201, receipt(kind='request.stage', applied=False, note='already_staged',
                                      staged_question={'number': 4, 'draft': {'question': 'Which format?'}}))
        args = ['request-open', '--in-thread', '--task', TASK, '--key', 'synthetic-format',
                '--kind', 'information', '--question', 'Which format?', '--context', 'Either is valid',
                '--after-answer', 'Continue the report']
        code, _, err = self.run_cli(*args, '--command-id', 'stable-stage-transport')
        self.assertEqual(code, 0)
        self.assertIn('R-4 Which format?', err)
        self.assertEqual(self.sent()['command_id'], 'stable-stage-transport')
        self.assertEqual(self.sent()['command']['kind'], 'request.stage')
        FakeV2.calls = []
        self.assertEqual(self.run_cli(*args)[0], 0)
        first = self.sent()['command_id']
        FakeV2.calls = []
        self.assertEqual(self.run_cli(*args)[0], 0)
        self.assertNotEqual(first, self.sent()['command_id'])

    def test_historical_adoption_submits_provenance_without_delivery_prompt(self):
        FakeV2.answer = (201, receipt(kind='request.adopt_question', request=REQ_REF))
        code, _, err = self.run_cli(
            'request-adopt-question', TASK, '--goal', REQUEST, '--goal-revision', '2',
            '--task-revision', '3', '--source-event', MESSAGE, '--source-sequence', '7',
            '--question', 'Which format?', '--context', 'The report needs a format',
            '--after-answer', 'Render the report', '--command-id', 'stable-adoption')
        self.assertEqual(code, 0)
        self.assertIn('Do not repeat it.', err)
        self.assertNotIn('Include R-4', err)
        sent = self.sent()
        self.assertEqual(sent['command_id'], 'stable-adoption')
        self.assertEqual(sent['command'], {
            'kind': 'request.adopt_question', 'task_id': TASK, 'goal_id': REQUEST,
            'expected_task_revision': 3, 'expected_goal_revision': 2,
            'source': {'completion_event_id': MESSAGE, 'acceptance_sequence': 7},
            'question': 'Which format?', 'context': 'The report needs a format',
            'after_answer': 'Render the report'})

    def test_goal_commands_forward_only_sparse_fields_and_reuse_explicit_ids(self):
        for argv, kind, expected in (
            (['goal-update', TASK, '--blockers', '[]', '--next-step', 'Verify the sample'],
             'goal.update', {'blockers': [], 'next_step': 'Verify the sample'}),
            (['goal-propose', TASK, '--objective', 'Sample scope', '--next-recommendation', 'Review'],
             'goal.propose', {'objective': 'Sample scope', 'next_recommendation': 'Review'}),
            (['goal-event', TASK, '--event-kind', 'failed', '--run-id', MESSAGE,
              '--reason-code', 'sample_unavailable'],
             'goal.event', {'event_kind': 'failed', 'run_id': MESSAGE, 'reason_code': 'sample_unavailable'}),
        ):
            with self.subTest(kind=kind):
                FakeV2.calls = []
                FakeV2.answer = (201, receipt(kind=kind, applied=False, note='unchanged'))
                code, out, _ = self.run_cli(*argv, '--command-id', 'stable-goal-command')
                self.assertEqual(code, 0)
                self.assertFalse(json.loads(out)['applied'])
                self.assertEqual(self.sent(), {'command_id': 'stable-goal-command',
                                               'command': {'kind': kind, 'goal_id': TASK, **expected}})

    def test_goal_snapshot_has_explicit_unknown_state(self):
        value = snapshot()
        value.update(goals_enabled=True, goals_total=1, goals=[
            {'id': TASK, 'title': 'Synthetic coverage', 'status': 'unknown', 'owner': 'unknown'},
        ])
        rendered = '\n'.join(LEDGER.snapshot_text(value))
        self.assertIn('Goals: 1 (enabled)', rendered)
        self.assertIn('Synthetic coverage [unknown]', rendered)
        self.assertIn('objective: unknown', rendered)

    def test_command_bodies(self):
        cases = [
            (['task-create', '--key', 'report', '--title', 'T', '--outcome', 'O', '--acceptance', 'A'],
             {'kind': 'task.create', 'task_key': 'report', 'title': 'T', 'outcome': 'O', 'acceptance': 'A'}),
            (['task-create', '--key', 'k', '--title', 'T', '--outcome', 'O', '--acceptance', 'A', '--priority', '3',
              '--deadline', '2026-12-24T12:00:00+01:00', '--timezone', 'Europe/Berlin', '--planned'],
             {'kind': 'task.create', 'task_key': 'k', 'title': 'T', 'outcome': 'O', 'acceptance': 'A',
              'priority': 3, 'deadline_ms': 1798110000000, 'deadline_timezone': 'Europe/Berlin',
              'lifecycle': 'planned'}),
            (['task-checkpoint', TASK, '--checkpoint', 'C'],
             {'kind': 'task.checkpoint', 'task_id': TASK, 'checkpoint': 'C'}),
            (['task-checkpoint', TASK, '--checkpoint', 'C', '--next-step', 'N', '--expected-revision', '3'],
             {'kind': 'task.checkpoint', 'task_id': TASK, 'expected_revision': 3, 'checkpoint': 'C',
              'next_step': 'N'}),
            (['task-complete', TASK, '--summary', 'S', '--evidence', 'test:suite one:passed',
              '--evidence', f'link:https://example.org/x:opened:{SHA}', '--expected-revision', '2'],
             {'kind': 'task.complete', 'task_id': TASK, 'expected_revision': 2, 'summary': 'S', 'evidence': [
                 {'kind': 'test', 'reference': 'suite one', 'validation': 'passed'},
                 {'kind': 'link', 'reference': 'https://example.org/x', 'validation': 'opened', 'sha256': SHA}]}),
            (['request-open', '--key', 'addr', '--kind', 'information', '--question', 'Q', '--after-answer', 'A'],
             {'kind': 'request.open', 'request_key': 'addr', 'request_kind': 'information', 'question': 'Q',
              'after_answer': 'A'}),
            (['request-open', '--key', 'c', '--task', TASK, '--kind', 'choice', '--question', 'Q', '--context', 'X',
              '--option', 'a=Benchmark', '--option', 'b=Robust = fast', '--recommended', 'a', '--after-answer', 'A',
              '--non-blocking', '--expires', '2026-12-25T00:00:00Z'],
             {'kind': 'request.open', 'request_key': 'c', 'task_id': TASK, 'request_kind': 'choice', 'question': 'Q',
              'after_answer': 'A', 'context': 'X', 'recommended': 'a', 'blocking': False,
              'options': [{'key': 'a', 'label': 'Benchmark'}, {'key': 'b', 'label': 'Robust = fast'}],
              'expires_ms': 1798156800000}),
            (['request-open', '--key', 'ap', '--kind', 'approval', '--question', 'Q', '--after-answer', 'A',
              '--action-digest', DIGEST, '--action-summary', 'Send v3'],
             {'kind': 'request.open', 'request_key': 'ap', 'request_kind': 'approval', 'question': 'Q',
              'after_answer': 'A', 'action': {'digest': DIGEST, 'summary': 'Send v3'}}),
            (['request-publish', '--key', 'addr', '--kind', 'information', '--question', 'Q', '--after-answer', 'A'],
             {'kind': 'request.publish', 'request': {'request_key': 'addr', 'request_kind': 'information',
              'question': 'Q', 'after_answer': 'A'}}),
            (['request-publish', '--key', 'adopt', '--kind', 'information', '--question', 'Q', '--after-answer', 'A',
              '--source-kind', 'post', '--source-id', MESSAGE],
             {'kind': 'request.publish', 'request': {'request_key': 'adopt', 'request_kind': 'information',
              'question': 'Q', 'after_answer': 'A'}, 'source': {'kind': 'post', 'id': MESSAGE}}),
            (['request-attach-source', REQUEST, '--revision', '2', '--source-kind', 'result', '--source-id', MESSAGE, '--task', TASK],
             {'kind': 'request.attach_source', 'request_id': REQUEST, 'expected_request_revision': 2,
              'source': {'kind': 'result', 'id': MESSAGE}, 'task_id': TASK}),
            (['request-cancel', REQUEST], {'kind': 'request.cancel', 'request_id': REQUEST}),
            (['request-cancel', REQUEST, '--reason', 'moot'],
             {'kind': 'request.cancel', 'request_id': REQUEST, 'reason': 'moot'}),
            (['bind', REQUEST, '--revision', '2', '--message', MESSAGE],
             {'kind': 'request.bind_message', 'request_id': REQUEST, 'expected_request_revision': 2,
              'source_message_id': MESSAGE, 'response': {'kind': 'text', 'text': LEDGER.OWNER_TEXT_PLACEHOLDER}}),
            (['bind', REQUEST, '--revision', '2', '--message', MESSAGE, '--choice', 'b', '--note', 'n'],
             {'kind': 'request.bind_message', 'request_id': REQUEST, 'expected_request_revision': 2,
              'source_message_id': MESSAGE, 'response': {'kind': 'choice', 'option': 'b', 'note': 'n'}}),
            (['pause', TASK, '--until', '2026-12-10T08:00:00Z', '--reason', 'wait', '--source-message', MESSAGE,
              '--expected-revision', '4'],
             {'kind': 'task.control', 'task_id': TASK, 'expected_revision': 4, 'operation': 'pause',
              'until_ms': 1796889600000, 'reason': 'wait', 'source_message_id': MESSAGE}),
            (['resume', TASK], {'kind': 'task.control', 'task_id': TASK, 'operation': 'resume'}),
            (['cancel', TASK, '--reason', 'obsolete'],
             {'kind': 'task.control', 'task_id': TASK, 'operation': 'cancel', 'reason': 'obsolete'}),
        ]
        for argv, command in cases:
            with self.subTest(argv=argv[0]):
                FakeV2.calls = []
                code, _, _ = self.run_cli(*argv)
                body = self.sent()
                self.assertEqual(body['command'], command)
                self.assertEqual(set(body), {'command_id', 'command'})
                self.assertEqual(code, 0)

    def test_times_are_epoch_milliseconds(self):
        self.run_cli('pause', TASK, '--until', '2026-12-10T08:00:00+01:00')
        self.assertEqual(self.sent()['command']['until_ms'], 1796886000000)

    def test_command_id_is_deterministic_and_overridable(self):
        argv = ('task-checkpoint', TASK, '--checkpoint', 'C')
        _, _, err1 = self.run_cli(*argv)
        _, _, err2 = self.run_cli(*argv)
        self.run_cli('task-checkpoint', TASK, '--checkpoint', 'other')
        ids = [call[2]['command_id'] for call in FakeV2.calls]
        self.assertEqual(ids[0], ids[1])
        self.assertNotEqual(ids[0], ids[2])
        self.assertRegex(ids[0], r'^agent-[0-9a-f]{40}$')
        self.assertEqual(json.loads(err1.splitlines()[0]), {'command_id': ids[0]})
        self.assertEqual(err1.splitlines()[0], err2.splitlines()[0])
        FakeV2.calls = []
        self.run_cli(*argv, '--command-id', 'agent-mine')
        self.assertEqual(self.sent()['command_id'], 'agent-mine')

    def test_headers_never_expose_owner_credentials(self):
        code, out, err = self.run_cli('snapshot', '--json')
        self.assertEqual(code, 0)
        self.assertEqual(FakeV2.calls[0][:2], ('GET', PREFIX + '/snapshot'))
        self.assertEqual(json.loads(out)['snapshot_sequence'], 7)
        self.assertNotIn(GRANT, out + err)

    def test_snapshot_summary(self):
        code, out, _ = self.run_cli('snapshot')
        self.assertEqual(code, 0)
        for text in ('T-1 [working] Write report', TASK, 'R-4 [open, information, blocking] Which address?',
                     'checkpoint: Draft done', 'next step: Publish'):
            self.assertIn(text, out)

    def test_request_open_prints_reference_and_reply_reminder(self):
        FakeV2.answer = (201, receipt(kind='request.open', request=REQ_REF,
                                      continuation={'id': 'c', 'state': 'carried'}))
        code, out, err = self.run_cli('request-open', '--key', 'a', '--kind', 'information',
                                      '--question', 'Q', '--after-answer', 'A')
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)['request']['short_ref'], 'R-4')
        self.assertIn('Request R-4', err)
        self.assertIn('Include R-4 and the question in your reply', err)
        self.assertIn('only delivery', err)

    def test_receipt_wording_and_exit_codes(self):
        cases = [
            (receipt(response={'id': 'r', 'validation': 'accepted'}, continuation={'id': 'c', 'state': 'queued'}),
             'Recorded. The next step is queued.', 0),
            (receipt(response={'id': 'r', 'validation': 'accepted'}, remaining_blockers=['R-2', 'R-3']),
             'Recorded. This still waits for R-2, R-3.', 0),
            (receipt(response={'id': 'r', 'validation': 'accepted'},
                     continuation={'id': 'c', 'state': 'held', 'hold': 'paused'}),
             'The answer is saved. The task is paused.', 0),
            (receipt(response={'id': 'r', 'validation': 'accepted'},
                     continuation={'id': 'c', 'state': 'held', 'hold': 'no_source_run'}),
             'The answer is saved. Execution is waiting for no_source_run.', 0),
            (receipt(response={'id': 'r', 'validation': 'accepted'}, continuation={'id': 'c', 'state': 'carried'}),
             'Recorded with the owner message.', 0),
            (receipt(note='unchanged'), 'Already recorded; nothing new was started.', 0),
            (receipt(response={'id': 'r', 'validation': 'duplicate'}), 'Already recorded; nothing new was started.', 0),
            (receipt(duplicate=True, applied=False, note='task_cancelled'),
             'earlier result of the same command; run snapshot', 2),
            (receipt(duplicate=True, applied=False, note='task_cancelled'), 'Not applied (task_cancelled)', 2),
            (receipt(duplicate=True, response={'id': 'r', 'validation': 'accepted'},
                     continuation={'id': 'c', 'state': 'queued'}),
             'earlier result of the same command', 0),
            (receipt(applied=False, response={'id': 'r', 'validation': 'conflict'}, note='request_already_answered'),
             'was already answered differently; the answer is kept but not applied', 2),
            (receipt(applied=False, response={'id': 'r', 'validation': 'stale'}, note='request_revised'),
             'Not applied (request_revised). Run snapshot', 2),
            (receipt(applied=False, note='task_cancelled'), 'Not applied (task_cancelled)', 2),
        ]
        for answer, wording, expected in cases:
            with self.subTest(wording=wording):
                FakeV2.answer = (200 if answer['duplicate'] else 201, answer)
                code, out, err = self.run_cli('resume', TASK)
                self.assertEqual(code, expected)
                self.assertIn(wording, err)
                self.assertEqual(json.loads(out)['ok'], True)
                self.assertNotIn('resumed', err.lower().replace('task_cancelled', ''))

    def test_errors_map_to_secret_free_json_with_rerun_hint(self):
        for status, code_name in ((404, 'ledger_not_found'), (409, 'ledger_revision_conflict'),
                                  (409, 'ledger_owner_paused'), (503, 'ledger_unavailable'),
                                  (400, 'ledger_invalid')):
            with self.subTest(code=code_name):
                FakeV2.answer = (status, {'code': code_name, 'message': 'secret ' + GRANT})
                code, out, err = self.run_cli('cancel', TASK)
                self.assertEqual((code, out), (1, ''))
                lines = err.strip().splitlines()
                self.assertEqual(len(lines), 2)
                failure = json.loads(lines[1])
                self.assertEqual((failure['ok'], failure['status'], failure['code']), (False, status, code_name))
                self.assertEqual(failure['command_id'], json.loads(lines[0])['command_id'])
                if status >= 500:
                    self.assertEqual(failure['retry'],
                                     f'rerun the same command with --command-id {failure["command_id"]}')
                else:
                    self.assertNotIn('retry', failure)
                self.assertNotIn(GRANT, err)

    def test_unauthorized_and_unreachable(self):
        with unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT': 'cd' * 32}):
            code, _, err = self.run_cli('snapshot')
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(err)['code'], 'unauthorized')
        self.assertIn('grant was refused', err)
        self.assertNotIn('cd' * 32, err)
        self.server.shutdown()
        self.server.server_close()
        code, _, err = self.run_cli('resume', TASK)
        self.assertEqual(code, 1)
        failure = json.loads(err.splitlines()[1])
        self.assertEqual(failure['code'], 'unreachable')
        self.assertIn('--command-id', failure['retry'])

    def test_evidence_and_argument_errors_send_nothing(self):
        base = ['task-complete', TASK, '--summary', 'S']
        for bad in ('bogus:ref:ok', 'test', 'test:onlyone', 'test::ok', f'test:ref:{SHA}', 'link:ref:'):
            with self.subTest(evidence=bad):
                code, _, err = self.run_cli(*base, '--evidence', bad)
                self.assertEqual(code, 1)
                self.assertEqual(json.loads(err)['code'], 'invalid_evidence')
        for argv, expected in (
                (['task-checkpoint', 'T-1', '--checkpoint', 'C'], 'invalid_task_id'),
                (['request-cancel', 'R-4'], 'invalid_request_id'),
                (['bind', REQUEST, '--revision', '1', '--message', 'm'], 'invalid_message_id'),
                (['bind', REQUEST, '--revision', '1', '--message', MESSAGE, '--note', 'n'], 'note_needs_choice'),
                (['task-create', '--key', 'k', '--title', 'T', '--outcome', 'O', '--acceptance', 'A',
                  '--deadline', '2026-12-24T12:00:00Z'], 'deadline_needs_timezone'),
                (['pause', TASK, '--until', '2026-12-24T12:00:00'], 'time_needs_offset'),
                (['request-open', '--key', 'k', '--kind', 'choice', '--question', 'Q', '--after-answer', 'A',
                  '--option', 'nolabel'], 'invalid_option'),
                (['request-open', '--key', 'k', '--kind', 'approval', '--question', 'Q', '--after-answer', 'A',
                  '--action-digest', DIGEST], 'action_needs_digest_and_summary')):
            with self.subTest(argv=argv[0], expected=expected):
                code, _, err = self.run_cli(*argv)
                self.assertEqual((code, json.loads(err)['code']), (1, expected))
        self.assertEqual(FakeV2.calls, [])

    def test_usage_errors_exit_1(self):
        for argv in (['task-complete', TASK, '--summary', 'S'],
                     ['bind', REQUEST, '--revision', '1', '--message', MESSAGE, '--approve', DIGEST],
                     ['bind', REQUEST, '--revision', '1', '--message', MESSAGE, '--text', 't'], ['bogus']):
            with self.subTest(argv=argv[0]), contextlib.redirect_stderr(io.StringIO()) as err, \
                    self.assertRaises(SystemExit) as caught:
                LEDGER.main(['--v2-url', self.url, '--conversation', CONVERSATION, *argv])
            self.assertEqual(caught.exception.code, 1)
            self.assertIn('error:', err.getvalue())
        self.assertEqual(FakeV2.calls, [])

    def test_hints_exist_for_store_refusals(self):
        for code in ('ledger_no_running_turn', 'ledger_source_not_current', 'ledger_source_too_old',
                     'ledger_binding_unsupported', 'ledger_approval_needs_owner_form', 'ledger_task_key_conflict',
                     'ledger_request_task_changed', 'ledger_conversation_unavailable'):
            self.assertIn(code, LEDGER.HINTS)

    def test_file_stays_small(self):
        self.assertLess(len((ROOT / 'ledger.py').read_text().splitlines()), 500)

    def test_task_registration_uses_core_confirmation_and_write_commands(self):
        confirmation = "Task T-1 registered: Sample -> No goal. Reply 'Not a task' to undo."
        FakeV2.answer = (201, dict(receipt(task=TASK_REF), registration_confirmation=confirmation))
        code, _, err = self.run_cli('task-create', '--register', '--key', 'sample', '--title', 'Sample',
                                    '--outcome', 'Checked', '--acceptance', 'Recorded',
                                    '--source-message', MESSAGE, '--goal-id', REQUEST)
        self.assertEqual(code, 0)
        self.assertIn(confirmation, err.splitlines())
        self.assertEqual(self.sent()['command']['registration'],
                         {'source_message_id': MESSAGE, 'goal_id': REQUEST})
        for action, args, suffix in (
            ('task-not-a-task', ['--source-message', MESSAGE], {'source_message_id': MESSAGE}),
            ('task-link-message', ['--message', MESSAGE], {'message_id': MESSAGE}),
            ('task-set-goal', [], {'goal_id': None}),
        ):
            FakeV2.calls = []
            self.assertEqual(self.run_cli(action, TASK, '--expected-revision', '2', *args)[0], 0)
            self.assertEqual(self.sent()['command'],
                             {'kind': 'task.' + action.removeprefix('task-').replace('-', '_'),
                              'task_id': TASK, 'expected_revision': 2, **suffix})

    def test_instruction_revision_is_available_without_scope_or_network(self):
        version = io.StringIO()
        with contextlib.redirect_stdout(version):
            self.assertEqual(LEDGER.main(['instructions', '--version']), 0)
        revision = version.getvalue().strip()
        self.assertRegex(revision, r'^[0-9a-f]{12}$')
        guide = io.StringIO()
        with contextlib.redirect_stdout(guide):
            self.assertEqual(LEDGER.main(['--v2-url', self.url, '--conversation', CONVERSATION,
                                         'instructions']), 0)
        self.assertTrue(guide.getvalue().startswith(f'Ledger instructions v{revision}\n'))
        self.assertIn('task-create --register', guide.getvalue())
        self.assertEqual(FakeV2.calls, [])

    def test_instructions_and_help_text(self):
        self.assertIn('never ask it again', LEDGER.AGENT_INSTRUCTIONS)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(LEDGER.main(['--v2-url', 'http://x', '--conversation', CONVERSATION,
                                          'instructions']), 0)
        self.assertRegex(out.getvalue(), r'^Ledger instructions v[0-9a-f]{12}\n')
        flat = ' '.join(out.getvalue().split())
        for text in ('task-create --register', 'task-not-a-task',
                     'task-link-message', 'R-4', 'Never claim an owner approval',
                     'only with evidence', 'A successful run is not a completed task',
                     'Approvals belong to the owner only', 'R-<n> approve|decline', 'serving in this turn',
                     'replays the earlier result; add --expected-revision or --command-id for a new attempt',
                     f'python3 -I -S -B {ROOT / "ledger.py"} --v2-url http://x --conversation {CONVERSATION} '
                     'snapshot', 'ORKESTR_V2_AGENT_TIMER_GRANT_DIR='):
            self.assertIn(text, flat)
        self.assertNotIn('Start your reply with the registration_confirmation', flat)
        self.assertNotIn('after any task registration line', flat)
        self.assertNotIn('Task Center', flat)
        self.assertIn('Exit status: 0 applied', LEDGER.__doc__)
        bind_help = LEDGER.parser()._subparsers._group_actions[0].choices['bind'].format_help()
        self.assertIn("never answers on the owner's behalf", ' '.join(bind_help.split()))


class LedgerWaits(unittest.TestCase):
    """Waits, dependencies and automatic continuations (ORK-896)."""
    setUp, run_cli, sent = LedgerCli.setUp, LedgerCli.run_cli, LedgerCli.sent

    def test_command_bodies(self):
        cases = [
            (['wait', TASK, '--until', '2026-12-10T08:00:00Z', '--timezone', 'Europe/Berlin', '--reason', 'Buyer'],
             {'kind': 'task.wait', 'task_id': TASK, 'until_ms': 1796889600000, 'timezone': 'Europe/Berlin',
              'reason': 'Buyer'}),
            (['dependency-record', TASK, '--key', 'draft', '--kind', 'task_outcome', '--upstream', REQUEST,
              '--description', 'The draft task is done'],
             {'kind': 'dependency.record', 'task_id': TASK, 'dependency_key': 'draft', 'dependency_kind': 'task_outcome',
              'upstream_task_id': REQUEST, 'description': 'The draft task is done'}),
            (['dependency-record', TASK, '--key', 'price', '--kind', 'fact', '--description', 'The price is known'],
             {'kind': 'dependency.record', 'task_id': TASK, 'dependency_key': 'price', 'dependency_kind': 'fact',
              'description': 'The price is known'}),
            (['dependency-satisfy', TASK, '--key', 'price', '--evidence', 'link:https://example.org/p:read',
              '--reason', 'Published today'],
             {'kind': 'dependency.satisfy', 'task_id': TASK, 'dependency_key': 'price', 'reason': 'Published today',
              'evidence': [{'kind': 'link', 'reference': 'https://example.org/p', 'validation': 'read'}]}),
        ]
        for argv, command in cases:
            with self.subTest(argv=argv[0]):
                FakeV2.calls = []
                code, _, _ = self.run_cli(*argv)
                self.assertEqual(self.sent()['command'], command)
                self.assertEqual(code, 0)

    def test_upstream_goes_with_task_outcome_only(self):
        for argv in (['dependency-record', TASK, '--key', 'k', '--kind', 'fact', '--upstream', REQUEST,
                      '--description', 'D'],
                     ['dependency-record', TASK, '--key', 'k', '--kind', 'task_outcome', '--description', 'D']):
            with self.subTest(argv=argv):
                code, _, err = self.run_cli(*argv)
                self.assertEqual(code, 1)
                self.assertIn('upstream_needs_task_outcome', err)
        self.assertEqual(FakeV2.calls, [])

    def test_scheduled_and_hop_limit_wording(self):
        scheduled = {'id': REQUEST, 'state': 'scheduled', 'due_ms': 1796889600000, 'hop': 1}
        FakeV2.answer = (201, receipt(kind='dependency.satisfy', task=TASK_REF, system_continuation=scheduled))
        code, _, err = self.run_cli('dependency-satisfy', TASK, '--key', 'k', '--evidence', 'test:t:passed',
                                    '--reason', 'R')
        self.assertEqual(code, 0)
        self.assertIn('Automatic continuation scheduled for 2026-12-10 08:00 UTC (hop 1,', err)
        FakeV2.answer = (201, receipt(kind='dependency.satisfy', task=TASK_REF, request=REQ_REF,
                                      note='hop_limit_direction_requested'))
        code, _, err = self.run_cli('dependency-satisfy', TASK, '--key', 'k2', '--evidence', 'test:t:passed',
                                    '--reason', 'R')
        self.assertEqual(code, 0)
        self.assertIn('the owner was asked for direction (R-4)', err)

    def test_snapshot_shows_the_open_wait(self):
        task = snapshot()['tasks'][0]
        lines = LEDGER.WAITS.task_lines(dict(task, next_check_ms=1796889600000, next_check_timezone='Europe/Berlin'))
        self.assertEqual(lines, ['    waits until: 2026-12-10 08:00 UTC (Europe/Berlin)'])
        self.assertEqual(LEDGER.WAITS.task_lines(task), [])

    def test_rules_say_what_a_system_turn_may_not_do(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            LEDGER.main(['--v2-url', 'http://x', '--conversation', CONVERSATION, 'instructions'])
        flat = ' '.join(out.getvalue().split())
        for text in ('[Automatic continuation by the system, not an owner message]',
                     "standing authority of this chat's scheduled timers", 'approves nothing',
                     'Sends or outreach to third parties, money, production changes, credentials and deletions',
                     'request-publish --kind approval', 'Current server limits, pause and Stop',
                     'never invent evidence'):
            self.assertIn(text, flat)
        for code in ('ledger_wait_out_of_range', 'ledger_dependency_cycle', 'ledger_run_budget_spent',
                     'ledger_upstream_not_completed', 'ledger_dependency_is_wait'):
            self.assertIn(code, LEDGER.HINTS)
        self.assertLess(len((ROOT / 'ledger_waits.py').read_text().splitlines()), 500)


class LedgerGrant(unittest.TestCase):
    def test_grant_file_lookup_never_prints_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / f'{CONVERSATION}.grant'
            path.write_text(GRANT)
            path.chmod(0o600)
            env = {'ORKESTR_V2_AGENT_TIMER_GRANT_DIR': tmp}
            self.assertEqual(LEDGER.grant_path(CONVERSATION, env), path)
            self.assertEqual(LEDGER.read_grant(path), GRANT)
            path.chmod(0o640)
            with self.assertRaises(LEDGER.LedgerError) as caught:
                LEDGER.read_grant(path)
            self.assertEqual(caught.exception.code, 'grant_file_must_be_private')
            self.assertNotIn(GRANT, str(caught.exception))
            with self.assertRaises(LEDGER.LedgerError) as caught:
                LEDGER.read_grant(Path(tmp) / 'absent.grant')
            self.assertEqual(caught.exception.code, 'grant_file_missing')

    def test_missing_grant_is_reported_without_sending(self):
        err = io.StringIO()
        with tempfile.TemporaryDirectory() as tmp, \
                unittest.mock.patch.dict(os.environ, {'ORKESTR_V2_AGENT_TIMER_GRANT_DIR': tmp}), \
                contextlib.redirect_stderr(err):
            os.environ.pop('ORKESTR_V2_AGENT_TIMER_GRANT', None)
            code = LEDGER.main(['--v2-url', 'http://127.0.0.1:1', '--conversation', CONVERSATION, 'snapshot'])
        self.assertEqual(code, 1)
        self.assertEqual(json.loads(err.getvalue())['code'], 'grant_file_missing')


class WorkCommands(unittest.TestCase):
    def command(self, *args):
        return LEDGER.build_command(LEDGER.parser().parse_args(args))

    def test_patch_distinguishes_omission_unknown_and_no_check(self):
        target = ('task', TASK, '--expected-revision', '2')
        payload = self.command('work-fields', *target, '--goal', 'unknown',
                               '--responsible', f'thread:{CONVERSATION}',
                               '--next-check', 'no_check_needed')
        self.assertEqual(payload, {
            'kind': 'work.fields.update', 'subject': {'kind': 'task', 'id': TASK},
            'expected_revision': 2, 'goal': {'kind': 'unknown'},
            'responsible': {'kind': 'thread', 'conversation_id': CONVERSATION},
            'next_check': {'kind': 'no_check_needed'},
        })
        dated = self.command('work-fields', *target, '--next-check', '2028-02-29',
                             '--timezone', 'Europe/Berlin', '--check-note', 'Check the report')
        self.assertEqual(dated['next_check'], {'kind': 'date', 'date': '2028-02-29',
                                              'timezone': 'Europe/Berlin', 'note': 'Check the report'})

    def test_evidence_and_progress_are_always_reported(self):
        evidence = ('--evidence-kind', 'thread_ask', '--source-id', REQUEST,
                    '--source-time', '2027-01-01T00:00:00Z', '--reason', 'The test ask receipt')
        target = ('goal', TASK, '--expected-revision', '2')
        entry = self.command('work-evidence', *target, *evidence)
        self.assertEqual(entry['kind'], 'work.evidence.record')
        self.assertEqual(entry['evidence']['source_id'], REQUEST)
        self.assertEqual(entry['evidence']['verification'], {'kind': 'reported'})
        progress = self.command('work-progress', *target, *evidence,
                                '--progress-kind', 'checkpoint', '--summary', 'Draft ready')
        self.assertEqual(progress['kind'], 'work.progress.record')
        self.assertEqual(progress['evidence'], entry['evidence'])

    def test_condition_and_advisory_date_validation(self):
        target = ('task', TASK, '--expected-revision', '2')
        command = self.command('work-fields', *target, '--condition', 'Await sample file',
                               '--condition-reason', 'Needed to verify output',
                               '--condition-evidence', MESSAGE)
        self.assertEqual(command['wait']['conditions'][0]['evidence_ids'], [MESSAGE])
        with self.assertRaisesRegex(LEDGER.LedgerError, 'check_requires_date_and_timezone'):
            self.command('work-fields', *target, '--next-check', '2028-02-29')
        with self.assertRaisesRegex(LEDGER.LedgerError, 'condition_requires_reason'):
            self.command('work-fields', *target, '--condition', 'Await sample file')

    def test_work_fields_help_explains_condition_replacement(self):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), self.assertRaises(SystemExit) as caught:
            LEDGER.parser().parse_args(['work-fields', '--help'])
        self.assertEqual(caught.exception.code, 0)
        self.assertIn('replace the entire condition list', ' '.join(output.getvalue().split()))


if __name__ == '__main__':
    unittest.main()
