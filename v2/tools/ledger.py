#!/usr/bin/env python3
"""Task Ledger of THIS conversation, from a running V2 Deep turn (ORK-887).

Uses only this conversation's agent grant (never owner credentials) against
the V2 ledger API. Subcommands: snapshot [--json], task-create, task-checkpoint,
task-complete, request-open, request-adopt-question, request-cancel, bind, pause, resume, cancel, wait,
dependency-record, dependency-satisfy, goal-update, goal-propose, goal-event,
work-fields, work-evidence, work-progress, work-unassigned, instructions (see `ledger.py SUBCOMMAND
--help`). Every change prints its
command id first, on stderr. TASK_ID, REQUEST_ID and MESSAGE_ID are the UUIDs
`snapshot` prints.

The command id defaults to a hash of the subcommand and its arguments, so a
retried call is recorded once. Goal commands default to a fresh id.
Each goal-update without --command-id is a fresh command. An update with
unchanged facts is a no-op.
After a failure or a lost response, rerun the
SAME command with --command-id ID (the id printed first).

Exit status: 0 applied (also when the task is held) or already recorded;
2 not applied (stale, conflict or rejected in the receipt); 1 error (bad
arguments, no grant, HTTP or network failure). The grant is read from
ORKESTR_V2_AGENT_TIMER_GRANT_DIR/<conversation>.grant and never printed.
"""
import argparse
import datetime as dt
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import stat
import sys
from urllib import error, parse, request
import uuid

# Companion modules are installed next to this tool.
def load_sibling(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).resolve().with_name(f'{name}.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


WAITS = load_sibling('ledger_waits')
GOALS = load_sibling('ledger_goals')
WORK = load_sibling('ledger_work')

GRANT_HEADER = 'X-Orkestr-Agent-Timer-Grant'
ERROR_EXIT, NOT_APPLIED_EXIT = 1, 2
EVIDENCE_KINDS = ('artifact', 'receipt', 'test', 'config', 'decision', 'link')
REQUEST_KINDS = ('information', 'choice', 'approval', 'review', 'access', 'direction')
# RequestOpen's `kind` collides with the command's serde tag; the wire name lives here.
REQUEST_KIND_FIELD = 'request_kind'
HEX = '0123456789abcdef'
OWNER_TEXT_PLACEHOLDER = 'the owner message'  # ignored: the server stores the owner's own text

AGENT_INSTRUCTIONS = WAITS.AGENT_INSTRUCTIONS


def agent_instructions(args):
    return AGENT_INSTRUCTIONS.format(
        grant_dir=os.environ.get('ORKESTR_V2_AGENT_TIMER_GRANT_DIR') or '<grant dir>',
        tool=os.path.abspath(__file__), url=args.v2_url or '<v2 url>',
        conversation=args.conversation or '<conversation id>')


HINTS = {
    'unauthorized': 'The ledger grant was refused (no Deep run is active or the grant is wrong).',
    'ledger_not_found': 'That task, request or message is not in this conversation.',
    'ledger_not_enrolled': 'This conversation is not enrolled in the task ledger.',
    'ledger_command_conflict': 'This command id was already used for a different command.',
    'ledger_revision_conflict': 'The item changed; run snapshot and retry with its current revision.',
    'ledger_task_closed': 'The task is already closed.',
    'ledger_owner_paused': 'The owner paused this task; only the owner can resume it.',
    'ledger_source_not_owner': 'That message was not written by the owner.',
    'ledger_binding_ambiguous': 'Several open requests fit that message; nothing was bound.',
    'ledger_unavailable': 'The ledger is unavailable right now.',
    'ledger_no_running_turn': 'No Deep turn of this conversation is running, so nothing can be recorded.',
    'ledger_source_not_current': 'That owner message is not an input of your current turn.',
    'ledger_source_too_old': 'That owner message is too old to bind.',
    'ledger_binding_unsupported': 'That answer does not fit the request (a choice must name its option).',
    'ledger_approval_needs_owner_form': 'Only the owner can approve or decline: in the web app or with R-<n> approve|decline.',
    'ledger_task_key_conflict': 'That task key is already used for a different task.',
    'ledger_request_task_changed': 'The request belongs to a different task than before.',
    'ledger_conversation_unavailable': 'This conversation is not available to the ledger.',
    'ledger_unassigned_source_mismatch': 'Use the current primary run and its original owner input.',
    'ledger_unassigned_source_unverified': 'The original owner input could not be verified.',
    'ledger_unassigned_existing_work': 'This work already has a task or an explicit owner disposition.',
    **WAITS.HINTS,
    **GOALS.HINTS,
}


class LedgerError(RuntimeError):
    def __init__(self, status, code):
        super().__init__(f'{status}:{code}')
        self.status, self.code = status, code


def grant_path(conversation, environ=os.environ):
    root = environ.get('ORKESTR_V2_AGENT_TIMER_GRANT_DIR', '').strip()
    return Path(root) / f'{conversation}.grant' if root else None


def read_grant(path=None, environ=os.environ):
    if path:
        path = Path(path)
        try:
            info = path.lstat()
            if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_uid != os.getuid():
                raise LedgerError(0, 'grant_file_must_be_private')
            value = path.read_text().strip()
        except FileNotFoundError:
            raise LedgerError(0, 'grant_file_missing') from None
        except (OSError, UnicodeError):
            raise LedgerError(0, 'grant_missing_or_invalid') from None
    else:
        value = environ.get('ORKESTR_V2_AGENT_TIMER_GRANT', '').strip()
    if len(value) != 64 or any(c not in HEX for c in value):
        raise LedgerError(0, 'grant_missing_or_invalid')
    return value


def instant_ms(value):
    """ISO 8601 with an explicit offset to epoch milliseconds."""
    try:
        moment = dt.datetime.fromisoformat(value.strip().replace('Z', '+00:00'))
    except ValueError:
        raise LedgerError(0, 'invalid_time') from None
    if moment.tzinfo is None:
        raise LedgerError(0, 'time_needs_offset')
    return int(moment.timestamp() * 1000)


def uuid_arg(value, code):
    try:
        return str(uuid.UUID(value))
    except (ValueError, AttributeError, TypeError):
        raise LedgerError(0, code) from None


def is_digest(value):
    return len(value) == 64 and all(c in HEX for c in value)


def parse_evidence(spec):
    """KIND:REFERENCE:VALIDATION[:SHA256]; the reference may contain colons,
    the validation text may not."""
    kind, _, rest = spec.partition(':')
    if kind not in EVIDENCE_KINDS or not rest:
        raise LedgerError(0, 'invalid_evidence')
    head, sep, tail = rest.rpartition(':')
    digest = tail if sep and is_digest(tail) else None
    rest = head if digest else rest
    reference, sep, validation = rest.rpartition(':')
    if not sep or not reference.strip() or not validation.strip():
        raise LedgerError(0, 'invalid_evidence')
    return {'kind': kind, 'reference': reference, 'validation': validation, **({'sha256': digest} if digest else {})}


def parse_option(spec):
    key, sep, label = spec.partition('=')
    if not sep or not key or not label.strip():
        raise LedgerError(0, 'invalid_option')
    return {'key': key, 'label': label}


def default_command_id(action, command):
    body = json.dumps([action, command], sort_keys=True, separators=(',', ':'))
    return 'agent-' + hashlib.sha256(body.encode()).hexdigest()[:40]


class Client:
    def __init__(self, base_url, conversation, grant, timeout=30):
        parsed = parse.urlsplit(base_url)
        if parsed.scheme not in {'http', 'https'} or not parsed.netloc or parsed.path not in {'', '/'}:
            raise LedgerError(0, 'invalid_base_url')
        uuid_arg(conversation, 'invalid_conversation')
        self.base = f'{parsed.scheme}://{parsed.netloc}/api/v2/conversations/{conversation}/ledger'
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
            raise LedgerError(failure.code, code) from None
        except (error.URLError, OSError):
            raise LedgerError(0, 'unreachable') from None
        try:
            return json.loads(raw) if raw else None
        except ValueError:
            raise LedgerError(0, 'invalid_response') from None

    def command(self, command_id, command):
        return self.call('POST', '/commands', {'command_id': command_id, 'command': command})


def build_command(args):
    """The command object for a mutating subcommand."""
    action = args.action
    if action in WORK.ACTIONS:
        return WORK.build(args, uuid_arg, instant_ms, LedgerError)
    if action in GOALS.ACTIONS:
        return GOALS.build(args, uuid_arg)
    if action in WAITS.ACTIONS:
        return WAITS.build(args, uuid_arg, instant_ms, parse_evidence, LedgerError)
    if action == 'work-unassigned':
        return {'kind': 'work.unassigned', 'run_id': uuid_arg(args.run, 'invalid_run_id'),
                'source_message_id': uuid_arg(args.source_message, 'invalid_message_id'),
                'next_action': args.next_action}
    revision = {} if getattr(args, 'expected_revision', None) is None \
        else {'expected_revision': args.expected_revision}
    if action == 'task-create':
        command = {'kind': 'task.create', 'task_key': args.key, 'title': args.title,
                   'outcome': args.outcome, 'acceptance': args.acceptance}
        if args.priority is not None:
            command['priority'] = args.priority
        if (args.deadline is None) != (args.timezone is None):
            raise LedgerError(0, 'deadline_needs_timezone')
        if args.deadline is not None:
            command.update(deadline_ms=instant_ms(args.deadline), deadline_timezone=args.timezone)
        if args.planned:
            command['lifecycle'] = 'planned'
        command.update(WAITS.registration(args, uuid_arg, LedgerError))
        return command
    if action == 'task-checkpoint':
        command = {'kind': 'task.checkpoint', 'task_id': uuid_arg(args.task_id, 'invalid_task_id'),
                   **revision, 'checkpoint': args.checkpoint}
        if args.next_step is not None:
            command['next_step'] = args.next_step
        return command
    if action == 'task-complete':
        return {'kind': 'task.complete', 'task_id': uuid_arg(args.task_id, 'invalid_task_id'), **revision,
                'summary': args.summary, 'evidence': [parse_evidence(spec) for spec in args.evidence]}
    if action == 'request-open':
        body = {'request_key': args.key}
        if args.task:
            body['task_id'] = uuid_arg(args.task, 'invalid_task_id')
        body.update({REQUEST_KIND_FIELD: args.kind, 'question': args.question, 'after_answer': args.after_answer})
        for field in ('context', 'recommended'):
            if getattr(args, field) is not None:
                body[field] = getattr(args, field)
        if args.option:
            body['options'] = [parse_option(spec) for spec in args.option]
        if args.non_blocking:
            body['blocking'] = False
        if (args.action_digest is None) != (args.action_summary is None):
            raise LedgerError(0, 'action_needs_digest_and_summary')
        if args.action_digest is not None:
            if not is_digest(args.action_digest):
                raise LedgerError(0, 'invalid_digest')
            body['action'] = {'digest': args.action_digest, 'summary': args.action_summary}
        if args.expires is not None:
            body['expires_ms'] = instant_ms(args.expires)
        return {'kind': 'request.stage' if getattr(args, 'in_thread', False) else 'request.open', **body}
    if action == 'request-cancel':
        return {'kind': 'request.cancel', 'request_id': uuid_arg(args.request_id, 'invalid_request_id'),
                **({} if args.reason is None else {'reason': args.reason})}
    if action == 'request-adopt-question':
        return WAITS.adoption_command(args, uuid_arg)
    if action == 'bind':
        if args.choice is not None:
            response = {'kind': 'choice', 'option': args.choice}
            if args.note is not None:
                response['note'] = args.note
        elif args.note is not None:
            raise LedgerError(0, 'note_needs_choice')
        else:  # the server records the owner's own message text instead
            response = {'kind': 'text', 'text': OWNER_TEXT_PLACEHOLDER}
        return {'kind': 'request.bind_message', 'request_id': uuid_arg(args.request_id, 'invalid_request_id'),
                'expected_request_revision': args.revision, 'response': response,
                'source_message_id': uuid_arg(args.message, 'invalid_message_id')}
    command = {'kind': 'task.control', 'task_id': uuid_arg(args.task_id, 'invalid_task_id'),
               **revision, 'operation': action}
    if getattr(args, 'until', None) is not None:
        command['until_ms'] = instant_ms(args.until)
    if args.reason is not None:
        command['reason'] = args.reason
    if args.source_message is not None:
        command['source_message_id'] = uuid_arg(args.source_message, 'invalid_message_id')
    return command


def receipt_lines(receipt):
    """Plain wording of a receipt and whether the command took effect (False:
    stale, conflict, rejected or other no-op). A replayed receipt is judged by
    its stored outcome and flagged as the earlier result."""
    note = receipt.get('note')
    response = receipt.get('response') or {}
    validation = response.get('validation')
    cont = receipt.get('continuation') or {}
    blockers = receipt.get('remaining_blockers') or []
    replay = ['This is the earlier result of the same command; run snapshot for the current state.'] \
        if receipt.get('duplicate') else []
    if note in ('unchanged', 'already_staged') or validation == 'duplicate':
        return ['Already recorded; nothing new was started.'], True
    if validation == 'conflict':
        return replay + ['This request was already answered differently; the answer is kept but not applied.'], False
    if validation == 'stale' or receipt.get('applied') is False:
        what = f' ({note})' if note else ''
        return replay + [f'Not applied{what}. Run snapshot to see the current state and retry if it still applies.'], False
    if validation == 'rejected':
        return replay + ['The answer was refused by validation; the request is open again.'], False
    state, hold = cont.get('state'), cont.get('hold')
    if blockers:
        line = f'Recorded. This still waits for {", ".join(blockers)}.'
    elif state == 'held':
        line = 'The answer is saved. The task is paused.' if hold == 'paused' \
            else f'The answer is saved. Execution is waiting for {hold or "a hold"}.'
    elif state == 'carried':
        line = 'Recorded with the owner message.'
    elif state in ('pending', 'queued'):
        line = 'Recorded. The next step is queued.'
    else:
        line = 'Recorded.'
    return replay + [line], True


def reference_lines(receipt):
    task, req = receipt.get('task'), receipt.get('request')
    return ([f'Task {task["short_ref"]} (id {task["id"]}, revision {task["revision"]}, '
             f'{task["lifecycle"]}, {task["control"]}).'] if task else []) + \
        ([f'Request {req["short_ref"]} (id {req["id"]}, revision {req["revision"]}, {req["state"]}).']
         if req else [])


def summary_lines(args, receipt):
    lines, effective = receipt_lines(receipt)
    lines += reference_lines(receipt) + WAITS.receipt_lines(receipt)
    req = receipt.get('request')
    if args.action == 'request-open' and req and effective:
        lines.append(f'Include {req["short_ref"]} and the question in your reply: it is the only delivery '
                     'to the owner on WhatsApp.')
    if args.action == 'request-adopt-question' and req and effective:
        lines.append('Linked the original thread question to the web ledger. Do not repeat it.')
    if receipt.get('unassigned_work') and effective:
        lines.append('Recorded unassigned work in the scoped Task Ledger. The thread agent owns reconciliation.')
    return lines, effective


def snapshot_text(snap):
    out = [] if snap.get('enrolled') else ['This conversation is not enrolled in the task ledger.']
    tasks, requests = snap.get('tasks') or [], snap.get('requests') or []
    out.append(f'Tasks: {len(tasks)}  Requests: {len(requests)}  (ledger sequence {snap.get("snapshot_sequence")})')
    out += WAITS.input_lines(snap)
    for t in tasks:
        out.append(f'{t["short_ref"]} [{t["display"]}] {t["title"]}  (id {t["id"]}, key {t["task_key"]}, '
                   f'revision {t["revision"]}, priority {t["priority"]}, open requests {t["open_requests"]})')
        out.append(f'    outcome: {t["outcome"]}  |  acceptance: {t["acceptance"]}')
        for label, value in (('checkpoint', t.get('checkpoint')), ('next step', t.get('next_step')),
                             ('completed', (t.get('completion') or {}).get('summary'))):
            if value:
                out.append(f'    {label}: {value}')
        out += WAITS.task_lines(t)
    for r in requests:
        task = f', task {r["task_id"]}' if r.get('task_id') else ''
        out.append(f'{r["short_ref"]} [{r["state"]}, {r["kind"]}, {"blocking" if r["blocking"] else "non-blocking"}] '
                   f'{r["question"]}  (id {r["id"]}, revision {r["revision"]}, key {r["request_key"]}{task})')
        out += [f'    option {o["key"]}: {o["label"]}' for o in r.get('options') or []]
        if r.get('action'):
            out.append(f'    action digest {r["action"]["digest"]}: {r["action"]["summary"]}')
        ans = r.get('answer')
        if ans:
            out.append(f'    answer ({ans["validation"]}): {json.dumps(ans["value"], sort_keys=True)}')
    return out + GOALS.snapshot_lines(snap)


class UsageParser(argparse.ArgumentParser):
    def error(self, message):
        self.print_usage(sys.stderr)
        print(f'{self.prog}: error: {message}', file=sys.stderr)
        raise SystemExit(ERROR_EXIT)


def parser():
    root = UsageParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    root.add_argument('--v2-url', default=os.environ.get('ORKESTR_V2_URL'))
    root.add_argument('--conversation', default=os.environ.get('ORKESTR_V2_CONVERSATION'))
    root.add_argument('--grant-file')
    sub = root.add_subparsers(dest='action', required=True)

    def mutation(name, help_text=None):
        p = sub.add_parser(name, help=help_text, description=help_text)
        p.add_argument('--command-id', help='reuse the id a failed or unanswered call printed')
        return p

    sub.add_parser('snapshot').add_argument('--json', action='store_true', help='print the raw snapshot JSON')
    sub.add_parser('instructions')

    p = mutation('work-unassigned')
    p.add_argument('--run', required=True, metavar='RUN_ID')
    p.add_argument('--source-message', required=True, metavar='MESSAGE_ID')
    p.add_argument('--next-action', required=True, help='one short step to reconcile the missing task')

    p = mutation('task-create')
    p.add_argument('--key', required=True, help='stable task key (printable ASCII, no spaces)')
    p.add_argument('--title', required=True)
    p.add_argument('--outcome', required=True)
    p.add_argument('--acceptance', required=True)
    p.add_argument('--priority', type=int, choices=range(4), metavar='0-3')
    p.add_argument('--deadline', help='ISO 8601 with an offset; needs --timezone')
    p.add_argument('--timezone', help='IANA zone of the deadline')
    p.add_argument('--planned', action='store_true', help='create the task as planned, not active')
    WAITS.add_registration(p)

    p = mutation('task-checkpoint')
    p.add_argument('task_id')
    p.add_argument('--checkpoint', required=True)
    p.add_argument('--next-step')
    p.add_argument('--expected-revision', type=int)

    p = mutation('task-complete')
    p.add_argument('task_id')
    p.add_argument('--summary', required=True)
    p.add_argument('--evidence', action='append', required=True, metavar='KIND:REFERENCE:VALIDATION[:SHA256]',
                   help='repeatable; KIND is ' + '|'.join(EVIDENCE_KINDS) +
                        '; the reference may contain colons, the validation text may not')
    p.add_argument('--expected-revision', type=int)

    WAITS.add_request_parser(mutation, REQUEST_KINDS)

    p = mutation('request-cancel')
    p.add_argument('request_id')
    p.add_argument('--reason')

    p = mutation('bind', 'Bind the OWNER\'s own message (an input of this turn) to a request. It never answers '
                 'on the owner\'s behalf: the server records the owner\'s words. Approvals cannot be bound.')
    p.add_argument('request_id')
    p.add_argument('--revision', required=True, type=int, help='the request revision the message answers')
    p.add_argument('--message', required=True, metavar='MESSAGE_ID')
    p.add_argument('--choice', metavar='KEY', help='the option the owner chose (choice requests only)')
    p.add_argument('--note', help='short note, only together with --choice')

    for name in ('pause', 'resume', 'cancel'):
        p = mutation(name)
        p.add_argument('task_id')
        if name == 'pause':
            p.add_argument('--until', help='resume automatically at this ISO 8601 time')
        p.add_argument('--reason')
        p.add_argument('--source-message', metavar='MESSAGE_ID',
                       help="the owner's own message when relaying an owner instruction")
        p.add_argument('--expected-revision', type=int)
    WAITS.add_parsers(mutation)
    GOALS.add_parsers(mutation)
    WORK.add_parsers(mutation)
    return root


def fail(failure, command_id=None):
    line = {'ok': False, 'status': failure.status, 'code': failure.code}
    if failure.code in HINTS:
        line['message'] = HINTS[failure.code]
    if command_id:
        line['command_id'] = command_id
    if command_id and (failure.status >= 500 or failure.code in ('unreachable', 'invalid_response')):
        line['retry'] = f'rerun the same command with --command-id {command_id}'
    print(json.dumps(line), file=sys.stderr)
    return ERROR_EXIT


def main(argv=None):
    args = parser().parse_args(argv)
    if args.action == 'instructions':
        return print(agent_instructions(args), end='') or 0
    command_id = None
    try:
        if not args.v2_url or not args.conversation:
            raise LedgerError(0, 'v2_url_and_conversation_required')
        path = args.grant_file
        path = path or (None if os.environ.get('ORKESTR_V2_AGENT_TIMER_GRANT') else grant_path(args.conversation))
        client = Client(args.v2_url, args.conversation, read_grant(path))
        if args.action == 'snapshot':
            snap = client.call('GET', '/snapshot')
            print(json.dumps(snap, indent=2, sort_keys=True) if args.json else '\n'.join(snapshot_text(snap)))
            return 0
        command = build_command(args)
        fresh_id = args.action in GOALS.ACTIONS or getattr(args, 'register', False) or command['kind'] == 'request.stage'
        if command['kind'] == 'work.unassigned':
            command_id = args.command_id or f'unassigned-work:{command["source_message_id"]}'
        else:
            command_id = args.command_id or (f"{args.action}-{uuid.uuid4()}" if fresh_id
                                             else default_command_id(args.action, command))
        print(json.dumps({'command_id': command_id}), file=sys.stderr)
        receipt = client.command(command_id, command)
        if not isinstance(receipt, dict):
            raise LedgerError(0, 'invalid_response')
        lines, effective = summary_lines(args, receipt)
    except LedgerError as failure:
        return fail(failure, command_id)
    print(json.dumps({'ok': True, **receipt}, indent=2, sort_keys=True))
    print('\n'.join(lines), file=sys.stderr)
    return 0 if effective else NOT_APPLIED_EXIT


if __name__ == '__main__':
    raise SystemExit(main())
