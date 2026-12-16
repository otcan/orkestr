#!/usr/bin/env python3
"""Ask another thread of the same owner, from a running V2 turn ("ask thread X").

Uses only this conversation's thread-ask grant (never owner credentials, the
V1 CLI or browser pairing) against the V2 API:

  targets
  directory [--after UUID] [--limit N]
  brief TARGET
  ask TARGET (--text TEXT | --text-file PATH) [--request-key KEY] [--wait SECONDS]
  handoff TARGET --task UUID --task-revision N --result TEXT (--text TEXT | --text-file PATH)
  handoff-read ASK_ID [--check-at ISO-TIME --timezone ZONE]
  handoff-accept ASK_ID --revision N --task UUID --task-revision N
  handoff-decline ASK_ID --revision N --reason TEXT
  status ASK_ID
  wait ASK_ID [--timeout SECONDS]

TARGET is a conversation UUID or an exact (case-insensitive) name from
`targets`. `ask` records the request in the target thread; Orkestr starts the
target's own turn and returns its final answer exactly once: to the asking turn
if it is still running and collects it (`--wait` or `wait`; that turn may
collect again), otherwise as a new message in this thread. Requests that are
not answered within the window lifetime ceiling fail as `expired`. A request that is only `sent` has NOT been processed.

Exit status: 0 answered (or sent, without --wait), 3 not answered yet when the
wait ended, 4 the target did not answer, 2 refused or failed.
The grant comes from --grant-file, ORKESTR_V2_THREAD_ASK_GRANT, or the
provisioned file ORKESTR_V2_THREAD_ASK_GRANT_DIR/<conversation>.grant (see
thread_ask_provision.py); it is never printed. `instructions` prints the short
agent rules.
"""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import stat
import sys
import time
from urllib import error, parse, request
import uuid

GRANT_HEADER = 'X-Orkestr-Thread-Ask-Grant'
TERMINAL = ('answered', 'failed')
PENDING_EXIT, FAILED_EXIT, ERROR_EXIT = 3, 4, 2


class AskError(RuntimeError):
    def __init__(self, status, code):
        super().__init__(f'{status}:{code}')
        self.status, self.code = status, code


AGENT_INSTRUCTIONS = """Asking another thread (Orkestr thread asks)

Inspect the small permission-filtered directory first, then read only a relevant
thread's brief. These reads do not send a message, start work or grant permission.
Suggest a better thread when useful; continue independent work here.

  thread_ask.py directory --limit 20
  thread_ask.py brief "<thread name>"

Only when the owner asked you, in this conversation, to get something from or
done by another of his threads. Never on your own initiative, never for a
group member, a timer or another thread's request (Orkestr refuses those).

  thread_ask.py targets                          # the threads you may ask
  thread_ask.py ask "<thread name>" --text "<what the owner wants>" --wait 240

Write the request so the other agent can act on it without this chat. With
--wait you get its answer here if it comes in time. Keep routine receipts
internal. When the owner needs a status update, distinguish a sent request
from accepted or completed work using the actual receipt. A later answer
arrives in this thread as a new message, and you continue from there.

For a real task handoff, use `handoff` with the canonical source task and its
revision, the desired result and existing evidence IDs. The source retains
responsibility until a `handoff-read` receipt says accepted. A sent request,
running turn or prose answer alone never transfers responsibility. The receiver
must read the handoff and explicitly `handoff-accept` into a canonical task linked
to its current turn, or `handoff-decline`. Acceptance grants no external action,
does not satisfy owner approvals and never extends budgets. Exact retries reuse
the original receipt. A declined proposal permits a fresh target; an unanswered
or accepted proposal keeps that task revision reserved.

Receiver task completion has no automatic event wake for this source thread.
When its later result is needed, record a meaningful timed fallback after the
acceptance with `handoff-read ASK_ID --check-at ISO-TIME --timezone ZONE`.
This uses this source's separate ledger grant and existing task.wait, preserving
Stop, owner controls and continuation limits. It first checks the source task's
existing wait and never replaces one. Verify the printed timed_check receipt;
not_scheduled means no new wake exists. Never invent a cross-thread dependency
producer or schedule unchanged checks in a loop. On the next turn, read the
canonical receiver task outcome and continue useful permitted work.
"""


def grant_path(conversation, environ=os.environ):
    root = environ.get('ORKESTR_V2_THREAD_ASK_GRANT_DIR', '').strip()
    return Path(root) / f'{conversation}.grant' if root else None


def read_grant(path=None, environ=os.environ):
    if path:
        path = Path(path)
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_uid != os.getuid():
            raise AskError(0, 'grant_file_must_be_private')
        value = path.read_text().strip()
    else:
        value = environ.get('ORKESTR_V2_THREAD_ASK_GRANT', '').strip()
    if len(value) != 64 or any(c not in '0123456789abcdef' for c in value):
        raise AskError(0, 'grant_missing_or_invalid')
    return value


def default_key(target, text, handoff=None):
    """Stable for the same target and text, so a retried call is one request.

    Core scopes a key to the asking run: the same key from a later turn is a
    new request, never an old answered or failed one."""
    scope = '' if handoff is None else '\n' + json.dumps(handoff, sort_keys=True)
    return 'ask-' + hashlib.sha256(f'{target}\n{text}{scope}'.encode()).hexdigest()[:40]


class Client:
    def __init__(self, base_url, conversation, grant, timeout=30):
        parsed = parse.urlsplit(base_url)
        if parsed.scheme not in {'http', 'https'} or not parsed.netloc or parsed.path not in {'', '/'}:
            raise AskError(0, 'invalid_base_url')
        try:
            uuid.UUID(conversation)
        except ValueError:
            raise AskError(0, 'invalid_conversation') from None
        self.base = f'{parsed.scheme}://{parsed.netloc}/api/v2/conversations/{conversation}'
        self.grant, self.timeout = grant, timeout

    def call(self, method, path, body=None):
        data = None if body is None else json.dumps(body).encode()
        headers = {'Accept': 'application/json', GRANT_HEADER: self.grant}
        if data is not None:
            headers['Content-Type'] = 'application/json'
        req = request.Request(self.base + path, data=data, method=method, headers=headers)
        try:
            with request.urlopen(req, timeout=self.timeout) as response:
                raw = response.read()
        except error.HTTPError as failure:
            try:
                code = str(json.loads(failure.read()).get('code') or 'http_error')[:64]
            except (ValueError, AttributeError):
                code = 'http_error'
            finally:
                failure.close()
            raise AskError(failure.code, code) from None
        except (error.URLError, OSError):
            raise AskError(0, 'unreachable') from None
        return json.loads(raw) if raw else None

    def targets(self):
        return self.call('GET', '/thread-asks/targets')['targets']

    def directory(self, after=None, limit=20):
        query = {'limit': limit}
        if after is not None:
            query['after'] = str(uuid.UUID(after))
        return self.call('GET', '/thread-asks/directory?' + parse.urlencode(query))

    def brief(self, target):
        return self.call('GET', f'/thread-asks/targets/{self.resolve(target)}/work')

    def handoff(self, ask):
        return self.call('GET', f'/thread-asks/{uuid.UUID(ask)}/handoff')

    def respond_handoff(self, ask, revision, response, request_key=None):
        ask = str(uuid.UUID(ask))
        body = {'expected_revision': revision, 'response': response}
        body['request_key'] = request_key or 'handoff-' + hashlib.sha256(
            f'{ask}\n{json.dumps(body, sort_keys=True)}'.encode()).hexdigest()[:40]
        return self.call('POST', f'/thread-asks/{ask}/handoff', body)

    def resolve(self, target):
        try:
            return str(uuid.UUID(target))
        except ValueError:
            pass
        matches = [t for t in self.targets() if t['name'].casefold() == target.casefold()]
        if len(matches) != 1:
            raise AskError(0, 'target_ambiguous' if matches else 'target_unknown')
        return matches[0]['conversation_id']

    def ask(self, target, text, request_key=None, handoff=None):
        target = self.resolve(target)
        body = {'request_key': request_key or default_key(target, text, handoff),
                'target_conversation_id': target, 'text': text}
        if handoff is not None:
            body['handoff'] = handoff
        return self.call('POST', '/thread-asks', body)['ask']

    def status(self, ask):
        return self.call('GET', f'/thread-asks/{parse.quote(ask)}')

    def collect(self, ask):
        return self.call('POST', f'/thread-asks/{parse.quote(ask)}/collect', {})


def wait(client, ask, timeout, interval=5.0, clock=time.monotonic, sleep=time.sleep):
    """Poll until the outcome is final, then collect it. The collecting run may
    collect again (for example after a lost response); an outcome already
    delivered as a new message of this thread is never collected."""
    deadline = clock() + max(0.0, timeout)
    view = client.status(ask)
    while view['state'] not in TERMINAL and clock() < deadline:
        sleep(min(interval, max(0.0, deadline - clock())))
        view = client.status(ask)
    if view['state'] in TERMINAL and view.get('returned') != 'input':
        view = client.collect(ask)
    return view


def exit_status(view):
    if view['state'] == 'answered':
        return 0
    if view['state'] == 'failed':
        return FAILED_EXIT
    return PENDING_EXIT


def record_follow_up(args, handoff):
    """A timed source check, using only the existing ledger capability.

    A handoff answer wakes the source once. Later receiver task completion
    does not. Keep its timed fallback distinct and return the actual receipt.
    """
    if handoff['state'] != 'accepted':
        return {'state': 'not_scheduled', 'code': 'handoff_not_accepted'}, ERROR_EXIT
    if handoff.get('receiver_task_lifecycle') in ('completed', 'cancelled'):
        return {'state': 'not_needed', 'code': 'receiver_task_closed'}, 0
    spec = importlib.util.spec_from_file_location('handoff_ledger', Path(__file__).with_name('ledger.py'))
    ledger = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ledger)
    try:
        path = args.ledger_grant_file
        if not path and not os.environ.get('ORKESTR_V2_AGENT_TIMER_GRANT'):
            path = ledger.grant_path(args.conversation)
        client = ledger.Client(args.v2_url, args.conversation, ledger.read_grant(path))
        task_id = ledger.uuid_arg(handoff['source_task_id'], 'invalid_task_id')
        work = client.call('GET', '/work?' + parse.urlencode({'task': task_id}))
        if (not isinstance(work, dict) or work.get('state') != 'available'
                or work.get('conversation_id') != str(uuid.UUID(args.conversation))
                or not isinstance(work.get('work_revision'), dict)
                or not isinstance(work.get('tasks'), list)
                or any(not isinstance(task, dict) for task in work['tasks'])):
            raise ledger.LedgerError(0, 'work_revision_unavailable')
        task = next((task for task in work['tasks'] if task.get('id') == task_id), None)
        if task is None:
            return {'state': 'not_scheduled', 'code': 'source_task_not_in_work'}, ERROR_EXIT
        dependencies = task.get('dependencies')
        if (not isinstance(dependencies, dict) or not isinstance(dependencies.get('waiting'), list)
                or type(dependencies.get('more')) is not bool
                or any(not isinstance(item, dict) for item in dependencies['waiting'])):
            raise ledger.LedgerError(0, 'dependency_visibility_unavailable')
        timed = next((item for item in dependencies['waiting'] if item.get('kind') == 'scheduled_time'), None)
        # next_check_ms is a display projection: newer evidence may hide an
        # actual stored wait. Inspect the unfiltered dependencies as well.
        existing = task.get('next_check_ms')
        if existing is not None or timed is not None:
            return {'state': 'existing_wait', 'until_ms': existing if existing is not None else timed['until_ms'],
                    'timezone': task.get('next_check_timezone'),
                    'note': 'Existing source wait retained; no extra wake was scheduled.'}, 0
        if dependencies['more']:
            return {'state': 'not_scheduled', 'code': 'source_dependencies_incomplete'}, ERROR_EXIT
        intent = {'kind': 'task.wait', 'task_id': task_id,
                  'until_ms': ledger.instant_ms(args.check_at), 'timezone': args.timezone,
                  'reason': f'Review receiver task {handoff["receiver_task_id"]} for handoff '
                            f'{handoff["ask_id"]}; completion has no event wake.'}
        command = {'kind': 'work.commit',
                   'source_run_id': ledger.uuid_arg(work.get('run_id'), 'work_run_unavailable'),
                   'expected_work_revision': work['work_revision'],
                   'changes': [{**intent, 'kind': 'wait'}], 'next': None}
        # Keep the intent identity stable after an uncertain response. A
        # different read cannot replay a changed payload under the old ID.
        command_id = args.command_id or ledger.default_command_id('handoff-check', intent)
        print(json.dumps({'command_id': command_id}), file=sys.stderr)
        receipt = client.command(command_id, command)
        if (not isinstance(receipt, dict) or not isinstance(receipt.get('changes'), list)
                or len(receipt['changes']) != 1 or not isinstance(receipt['changes'][0], dict)
                or receipt['changes'][0].get('kind') != 'task.wait'):
            raise ledger.LedgerError(0, 'invalid_response')
        part = receipt['changes'][0]
        scheduled = part.get('system_continuation')
        recorded = (isinstance(scheduled, dict) and scheduled.get('state') == 'scheduled'
                    and scheduled.get('due_ms') == intent['until_ms']
                    and isinstance(part.get('task'), dict) and part['task'].get('id') == task_id)
        result = {'state': 'recorded' if recorded else 'not_scheduled',
                  'command_id': command_id, 'receipt': receipt,
                  'note': 'A timed source check is separate from receiver task completion.'}
        if not recorded:
            result['code'] = part.get('note') or receipt.get('note') or 'ledger_continuation_not_scheduled'
        return result, 0 if recorded else ERROR_EXIT
    except ledger.LedgerError as failure:
        return {'state': 'not_scheduled', 'status': failure.status, 'code': failure.code}, ERROR_EXIT


def parser():
    root = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    root.add_argument('--v2-url', default=os.environ.get('ORKESTR_V2_URL'))
    root.add_argument('--conversation', default=os.environ.get('ORKESTR_V2_CONVERSATION'))
    root.add_argument('--grant-file')
    commands = root.add_subparsers(dest='action', required=True)
    commands.add_parser('targets')
    commands.add_parser('instructions')
    directory = commands.add_parser('directory')
    directory.add_argument('--after')
    directory.add_argument('--limit', type=int, default=20, choices=range(1, 51))
    commands.add_parser('brief').add_argument('target')
    for command in ('ask', 'handoff'):
        ask = commands.add_parser(command)
        ask.add_argument('target')
        text = ask.add_mutually_exclusive_group(required=True)
        text.add_argument('--text')
        text.add_argument('--text-file')
        ask.add_argument('--request-key')
        ask.add_argument('--wait', type=float, default=0.0)
        if command == 'handoff':
            ask.add_argument('--task', required=True)
            ask.add_argument('--task-revision', type=int, required=True)
            ask.add_argument('--result', required=True)
            ask.add_argument('--evidence-id', action='append', default=[])
    reader = commands.add_parser('handoff-read')
    reader.add_argument('ask')
    reader.add_argument('--check-at', help='record a timed source task check after acceptance')
    reader.add_argument('--timezone', help='IANA display timezone for the timed check')
    reader.add_argument('--ledger-grant-file', help='separate source ledger grant; never the thread-ask grant')
    reader.add_argument('--command-id', help='reuse the printed ledger command id after a lost response')
    for command in ('handoff-accept', 'handoff-decline'):
        reply = commands.add_parser(command)
        reply.add_argument('ask')
        reply.add_argument('--revision', type=int, required=True)
        reply.add_argument('--request-key')
        if command == 'handoff-accept':
            reply.add_argument('--task', required=True)
            reply.add_argument('--task-revision', type=int, required=True)
        else:
            reply.add_argument('--reason', required=True)
    status = commands.add_parser('status')
    status.add_argument('ask')
    waiter = commands.add_parser('wait')
    waiter.add_argument('ask')
    waiter.add_argument('--timeout', type=float, default=300.0)
    return root


def main(argv=None):
    args = parser().parse_args(argv)
    if args.action == 'instructions':
        print(AGENT_INSTRUCTIONS, end='')
        return 0
    try:
        if not args.v2_url or not args.conversation:
            raise AskError(0, 'v2_url_and_conversation_required')
        path = args.grant_file
        if not path and not os.environ.get('ORKESTR_V2_THREAD_ASK_GRANT'):
            path = grant_path(args.conversation)
        client = Client(args.v2_url, args.conversation, read_grant(path))
        if args.action == 'targets':
            print(json.dumps({'ok': True, 'targets': client.targets()}, indent=2, sort_keys=True))
            return 0
        if args.action in ('directory', 'brief', 'handoff-read', 'handoff-accept', 'handoff-decline'):
            code = 0
            if args.action == 'directory':
                value = client.directory(args.after, args.limit)
            elif args.action == 'brief':
                value = client.brief(args.target)
            elif args.action == 'handoff-read':
                if bool(args.check_at) != bool(args.timezone):
                    raise AskError(0, 'handoff_check_time_and_timezone_required')
                if not args.check_at and (args.ledger_grant_file or args.command_id):
                    raise AskError(0, 'handoff_check_time_required')
                value = client.handoff(args.ask)
                if args.check_at:
                    value['timed_check'], code = record_follow_up(args, value)
            else:
                response = {'decision': 'decline', 'reason': args.reason} if args.action == 'handoff-decline' else {
                    'decision': 'accept', 'task_id': str(uuid.UUID(args.task)),
                    'expected_task_revision': args.task_revision}
                value = client.respond_handoff(args.ask, args.revision, response, args.request_key)
            print(json.dumps({'ok': True, 'result': value}, indent=2, sort_keys=True))
            return code
        if args.action in ('ask', 'handoff'):
            body = Path(args.text_file).read_text() if args.text_file else args.text
            handoff = None if args.action == 'ask' else {
                'source_task_id': str(uuid.UUID(args.task)),
                'expected_source_task_revision': args.task_revision,
                'desired_result': args.result,
                'evidence_ids': [str(uuid.UUID(value)) for value in args.evidence_id]}
            view = client.ask(args.target, body, args.request_key, handoff)
            if args.wait > 0:
                view = wait(client, view['ask_id'], args.wait)
            code = exit_status(view) if args.wait > 0 or view['state'] in TERMINAL else 0
        elif args.action == 'status':
            view = client.status(args.ask)
            code = exit_status(view) if view['state'] in TERMINAL else PENDING_EXIT
        else:
            view = wait(client, args.ask, args.timeout)
            code = exit_status(view)
    except AskError as failure:
        print(json.dumps({'ok': False, 'status': failure.status, 'code': failure.code}), file=sys.stderr)
        return ERROR_EXIT
    except (ValueError, OSError):
        print(json.dumps({'ok': False, 'code': 'invalid_thread_ask_input'}), file=sys.stderr)
        return ERROR_EXIT
    print(json.dumps({'ok': True, 'ask': view}, indent=2, sort_keys=True))
    # The honest one-liner to relay; "sent" is never reported as processed.
    print(view['status_text'], file=sys.stderr)
    return code


if __name__ == '__main__':
    raise SystemExit(main())
