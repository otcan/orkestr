"""Waits, dependencies and automatic continuations for `ledger.py` (ORK-896).

`ledger.py` loads this file by its path (the tool runs as `python3 -I -S -B`,
so its directory is not importable). It holds the agent rules text, the
subcommands `wait`, `dependency-record` and `dependency-satisfy`, and the
wording of the system continuations they schedule.
"""
import datetime as dt

AGENT_INSTRUCTIONS = """Task ledger of this thread (Orkestr ledger tool)

Record durable tasks and the questions you need the owner to answer. Full
command line form (use it for every subcommand; read the state first):
  ORKESTR_V2_AGENT_TIMER_GRANT_DIR={grant_dir} python3 -I -S -B {tool} \
    --v2-url {url} --conversation {conversation} snapshot

Rules
- One task per concrete outcome with checkable acceptance criteria.
- Checkpoint accepted progress and the next step (task-checkpoint); never put
  reasoning traces or secrets into it.
- Open a request only when existing information and authority do not settle
  the question: state the exact missing thing, why, and what you do after the
  answer. Choices need 2-8 --option KEY=LABEL; an approval needs
  --action-digest and --action-summary.
- If a question you already asked the owner in this chat (before the ledger
  or outside it) is still unanswered, do not open a request for it and
  never ask it again. Handle the owner's answer as before when it comes.
  Open requests only for new questions.
- request-open prints a reference such as R-4. Your reply is the ONLY delivery
  to WhatsApp: include that reference and the question in your reply text.
- Never claim an owner approval or answer. Approvals belong to the owner only:
  in the web app or with the WhatsApp form `R-<n> approve|decline`; you can
  never bind one. The ledger records numbered replies to a Needs you footer
  automatically. For other forms, use `bind` only for the owner's own
  message you are serving in this turn, when it clearly answers the
  request. It must name the R-n unless it is the only open request. The
  server records the owner's words. For a choice request add --choice KEY.
  An unanswered request stays open.
- Complete a task only with evidence (task-complete --evidence
  KIND:REFERENCE:VALIDATION[:SHA256]). A successful run is not a completed
  task: complete it only when its acceptance criteria are met and shown.
- Report exactly what the tool printed; if refused, say so and do not retry
  in a loop. grant_file_missing: tell the owner in one line that ledger
  access is not set up. After a lost answer, rerun the same command with the
  printed --command-id. An identical command in a later turn replays the
  earlier result; add --expected-revision or --command-id for a new attempt.

Waits, dependencies and automatic continuations
- When a task waits for a time (an expected reply, a date, a scheduled
  check), record it: wait TASK_ID --until ISO-TIME --timezone ZONE --reason
  TEXT. The system then continues the task once, in a turn that starts with
  "[Automatic continuation by the system, not an owner message]".
- dependency-record TASK_ID --key KEY --kind task_outcome --upstream TASK_ID
  (or --kind fact) --description TEXT records what a task waits for;
  dependency-satisfy TASK_ID --key KEY --evidence KIND:REFERENCE:VALIDATION
  --reason TEXT marks it met. When nothing else blocks the task, the system
  continues it. Only tasks of this conversation; never invent evidence.
- An automatic continuation has the standing authority of this chat's
  scheduled timers and its rules, nothing more. It is never the owner's
  message: it answers no request, approves nothing and relays no owner
  instruction. Sends or outreach to third parties, money, production
  changes, credentials and deletions still need an owner approval request
  for the exact action (request-open --kind approval with its action
  digest), then the owner's answer.
- Automatic continuations without the owner stop after 3 in a row (the
  owner's own setting may differ); the owner is then asked for direction. If a check finds nothing new, record a later wait or
  reply NO_REPLY; do not schedule checks in a loop.
"""

ACTIONS = ('wait', 'dependency-record', 'dependency-satisfy')
DEPENDENCY_KINDS = ('task_outcome', 'fact')

HINTS = {
    'ledger_wait_out_of_range': 'The wait must be in the future and at most 90 days ahead.',
    'ledger_dependency_key_conflict': 'That dependency key is already used for a different condition.',
    'ledger_dependency_cycle': 'That dependency would let tasks keep unblocking each other; it was refused.',
    'ledger_dependency_is_wait': 'A wait is met by the system when its time comes, never by a command.',
    'ledger_dependency_closed': 'That dependency was replaced or cancelled.',
    'ledger_upstream_not_completed': 'The task this depends on is not completed yet.',
    'ledger_run_budget_spent': 'This turn already caused 3 automatic continuations; report instead of adding more.',
    'upstream_needs_task_outcome': 'Use --upstream exactly with --kind task_outcome.',
    'ledger_system_continuations_off': 'The owner turned automatic continuations off in this conversation: '
                                       'a wait cannot continue the task. Ask the owner instead.',
}

NOTES = {
    'still_waiting': 'The task still waits for its other dependencies or open requests.',
    'carried_by_open_continuation': 'A queued or running continuation of the task carries this; nothing new was '
                                    'scheduled.',
    'hop_limit_direction_requested': 'Automatic continuations reached their limit: the owner was asked for '
                                     'direction ({request}). Say so in your reply.',
    'system_continuations_off': 'The owner turned automatic continuations off in this conversation; nothing was '
                                'scheduled.',
}


def add_parsers(mutation):
    """Register the subcommands on ledger.py's parser (`mutation` adds --command-id)."""
    p = mutation('wait', 'The task waits until a time, its next automatic check. The system then continues it '
                 'once as a system turn (never an owner message). Replaces the task\'s open wait.')
    p.add_argument('task_id')
    p.add_argument('--until', required=True, help='ISO 8601 with an offset, at most 90 days ahead')
    p.add_argument('--timezone', required=True, help='IANA zone the time was given in')
    p.add_argument('--reason', required=True, help='what the task waits for')
    p = mutation('dependency-record', 'A typed condition the task waits on: another task\'s outcome '
                 '(--kind task_outcome --upstream TASK_ID) or a fact (--kind fact).')
    p.add_argument('task_id')
    p.add_argument('--key', required=True, help='stable key of this dependency within the task')
    p.add_argument('--kind', required=True, choices=DEPENDENCY_KINDS)
    p.add_argument('--upstream', metavar='TASK_ID', help='the task whose outcome this waits for')
    p.add_argument('--description', required=True)
    p = mutation('dependency-satisfy', 'Mark a recorded dependency met, with evidence and the reason. When '
                 'nothing else blocks the task, the system continues it.')
    p.add_argument('task_id')
    p.add_argument('--key', required=True)
    p.add_argument('--evidence', action='append', required=True, metavar='KIND:REFERENCE:VALIDATION[:SHA256]')
    p.add_argument('--reason', required=True, help='why the condition holds now')


def build(args, uuid_arg, instant_ms, parse_evidence, error):
    """The command of one of ACTIONS; the helpers and error class are ledger.py's."""
    task = uuid_arg(args.task_id, 'invalid_task_id')
    if args.action == 'wait':
        return {'kind': 'task.wait', 'task_id': task, 'until_ms': instant_ms(args.until),
                'timezone': args.timezone, 'reason': args.reason}
    if args.action == 'dependency-record':
        if (args.kind == 'task_outcome') != (args.upstream is not None):
            raise error(0, 'upstream_needs_task_outcome')
        command = {'kind': 'dependency.record', 'task_id': task, 'dependency_key': args.key,
                   'dependency_kind': args.kind, 'description': args.description}
        if args.upstream is not None:
            command['upstream_task_id'] = uuid_arg(args.upstream, 'invalid_task_id')
        return command
    return {'kind': 'dependency.satisfy', 'task_id': task, 'dependency_key': args.key,
            'evidence': [parse_evidence(spec) for spec in args.evidence], 'reason': args.reason}


def utc(ms):
    return dt.datetime.fromtimestamp(ms / 1000, dt.timezone.utc).strftime('%Y-%m-%d %H:%M UTC')


def receipt_lines(receipt):
    """What a command scheduled or why it scheduled nothing."""
    lines = []
    scheduled = receipt.get('system_continuation')
    if scheduled:
        lines.append(f'Automatic continuation scheduled for {utc(scheduled["due_ms"])} (hop {scheduled["hop"]}, '
                     f'id {scheduled["id"]}). It runs as a system turn unless the task is paused, cancelled or '
                     'stopped by the owner, or the chain needs the owner\'s direction first.')
    note = receipt.get('note')
    if receipt.get('applied') and note in NOTES:
        request = (receipt.get('request') or {}).get('short_ref', 'a direction request')
        lines.append(NOTES[note].format(request=request))
    return lines


def task_lines(task):
    """The open wait of a snapshot task."""
    until = task.get('next_check_ms')
    if not until:
        return []
    return [f'    waits until: {utc(until)} ({task.get("next_check_timezone") or "UTC"})']
