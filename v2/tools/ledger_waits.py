"""Waits, dependencies and automatic continuations for `ledger.py` (ORK-896).

`ledger.py` loads this file by its path (the tool runs as `python3 -I -S -B`,
so its directory is not importable). It holds the agent rules text, the
subcommands `wait`, `dependency-record` and `dependency-satisfy`, and the
wording of the system continuations they schedule.
"""
import datetime as dt

AGENT_INSTRUCTIONS = """Task ledger of this thread (Orkestr ledger tool)

Maintain durable work quietly and ask only questions that need an answer.
Use the supplied current-work context; refresh relevant missing or stale
state and revisions before changes. Full command line form:
  ORKESTR_V2_AGENT_TIMER_GRANT_DIR={grant_dir} python3 -I -S -B {tool} \
    --v2-url {url} --conversation {conversation} snapshot

Rules
- Reuse a durable task when work spans turns, needs a later time or result,
  or has an independent outcome. Simple questions, individual commands and
  repeated checks need no new task. For a current verified owner request,
  use task-create --register --key register with title, outcome and checkable
  acceptance criteria. Add --goal-id only for a goal shown in snapshot.
  Core creates Task: and /task inputs; reuse those tasks.
- For permitted internal work from a connected assistant or a peer, use
  ordinary task-create with a stable task key. Link the current Core message
  with task-link-message as context and use task-set-goal for an existing
  same-thread goal when appropriate. Keep the existing source author and
  reuse the task on retry. Reserved owner registration and owner answers
  require a current verified owner input.
- Keep registration_confirmation and routine receipts internal. Use only
  actual ledger references when a reference helps the owner; never invent one.
- When the owner uses Not a task for a registered task, Core handles the
  supported undo. To relay it, use task-not-a-task TASK_ID --expected-revision REV with
  the current owner input, optionally --source-message MESSAGE_ID for a
  grouped input. Use task-link-message TASK_ID --expected-revision REV
  --message MESSAGE_ID to link follow-up chat to the task.
- Checkpoint accepted progress and the next step (task-checkpoint); never put
  reasoning traces or secrets into it.
- If substantial work on the original verified owner input still lacks a task
  link, first try to reuse or register authorized work. If the task association
  remains unresolved, record it once using work-unassigned --run RUN_ID
  --source-message MESSAGE_ID --next-action TEXT. Use both identities from the
  scoped snapshot. Brief chat and read-only review need no declaration.
- Open a request only when existing information, authority, available tools
  and reasonable alternatives do not settle the question. State the affected
  action, exact missing thing and what follows the answer. Keep optional
  suggestions nonblocking and continue independent permitted work.
  Choices need 2-8 --option KEY=LABEL; an approval needs
  --action-digest and --action-summary.
- For a new blocking information or choice question on a task linked to an
  active goal, use request-open --in-thread with the task, exact question,
  context and after-answer. Place the exact R-n lines together in the first
  plain block of the final reply. The card
  appears only when Core accepts that reply. Check unpublished questions in
  snapshot before retrying. Do not also use request-publish for that key.
- For other new questions, use request-publish: Core records the question in
  this conversation and its delivery journal in the same transaction. Include
  a task link and useful context. Do not repeat it in your final reply.
- For a question already asked in this chat, never ask it again. Adopt the
  existing question with request-publish --source-kind result|update|post
  --source-id ID, or repair an existing request with request-attach-source
  REQUEST_ID --revision REV --source-kind KIND --source-id ID [--task ID].
  Use the exact original question and a verified source from this thread.
  Adoption changes neither the original message nor an existing decision.
- For an older standalone information question without a ledger reference,
  request-adopt-question can reconcile this task's own retained accepted reply
  using its exact event and acceptance sequence plus current task/goal revisions.
  No later message may already answer it. Do not repeat the question. If Core
  cannot verify that history, continue the discussion in the original thread.
- The owner can reply naturally to an exact quoted question or a delivered
  WhatsApp question. Core checks the original sender, source and request
  revision before recording an answer. A clarification is not an approval;
  an ambiguous reply is preserved and gets one short clarification. Use the
  canonical response receipt, never an agent interpretation of silence.
- Legacy request-open only registers a request. If that path is required,
  your reply is its ONLY delivery: include its reference (such as R-4) and question.
  Choose one publication path for each question.
- Never claim an owner approval or answer. Approvals belong to the owner only:
  trusted contextual replies, the web controls, or the compatibility WhatsApp
  form `R-<n> approve|decline`. Agents can never approve or bind one. The ledger records numbered replies to a Needs you footer
  automatically. For legacy unlinked requests only, use `bind` for the owner's own
  message you are serving in this turn, when it clearly answers the
  request. It must name the R-n unless it is the only open request. The
  server records the owner's words. For a choice request add --choice KEY.
  An unanswered request stays open.
- Complete a task only with evidence (task-complete --evidence
  KIND:REFERENCE:VALIDATION[:SHA256]). A successful run is not a completed
  task: complete it only when its acceptance criteria are met and shown.
- Check the actual receipt before claiming work was saved, completed or
  scheduled. Keep routine receipts internal; surface a relevant refusal
  without retrying in a loop. grant_file_missing: tell the owner that ledger
  access is not set up. After a lost answer, rerun the same command with the
  printed --command-id. An identical command in a later turn replays the
  earlier result; add --expected-revision or --command-id for a new attempt.

Waits, dependencies and automatic continuations
- Inspect existing waits and timers before arranging later work. When a task
  waits for a meaningful time (an expected reply, a date, a scheduled
  check), record it: wait TASK_ID --until ISO-TIME --timezone ZONE --reason
  TEXT. The system then continues the task once, in a turn that starts with
  "[Automatic continuation by the system, not an owner message]".
  This is the canonical wake for that task action. Do not also create an
  agent timer for the same action. Use standalone timers for explicit
  reminders or independent recurring work, with a stable purpose and review
  or stop condition. Verify the actual pending continuation before retrying.
- dependency-record TASK_ID --key KEY --kind task_outcome --upstream TASK_ID
  (or --kind fact) --description TEXT records what a task waits for;
  dependency-satisfy TASK_ID --key KEY --evidence KIND:REFERENCE:VALIDATION
  --reason TEXT marks it met. When nothing else blocks the task, the system
  continues it. Only tasks of this conversation; never invent evidence.
  A fact dependency needs a real producer that can supply scoped evidence.
  If no supported event producer exists, use an honest timed check instead
  of claiming the task will wake automatically on an unconnected event.
- An automatic continuation has the standing authority of this chat's
  scheduled timers and its rules, nothing more. It is never the owner's
  message: it answers no request, approves nothing and relays no owner
  instruction. Sends or outreach to third parties, money, production
  changes, credentials and deletions require the owner's approval for the
  exact action. Reuse a valid approval only within its scope. For missing
  approval use request-publish --kind approval with its action digest and
  wait for the owner's answer.
- Current server limits, pause and Stop govern every continuation. Do not
  bypass a hold by creating another timer. If a check finds nothing new,
  choose a useful permitted alternative, record a real later wait or remain
  quiet with NO_REPLY when the reply channel supports it. Do not schedule
  unchanged checks in a loop or cancel explicit user reminders on your own.
"""

TASK_ACTIONS = ('task-not-a-task', 'task-link-message', 'task-unlink-message', 'task-set-goal')
ACTIONS = ('wait', 'dependency-record', 'dependency-satisfy', *TASK_ACTIONS)
DEPENDENCY_KINDS = ('task_outcome', 'fact')

HINTS = {
    'ledger_question_publication_pending': 'This key is prepared for an accepted reply. Check snapshot; '
                                           'do not publish a second question or post.',
    'ledger_question_publication_unverified': 'The accepted question is obsolete or cannot be published. '
                                              'Reconcile its task and goal without asking it again.',
    'ledger_question_source_unverified': 'The exact accepted question and its original task could not be verified.',
    'ledger_question_source_superseded': 'Later input or a later reply may already settle the question. Reconcile it in the thread.',
    'ledger_question_source_conflict': 'The question source already has a ledger request. Reuse its current state.',
    'ledger_question_task_or_goal_changed': 'Check the current task and goal before reconciling. One of them changed.',
    'ledger_wait_out_of_range': 'The wait must be in the future and at most 90 days ahead.',
    'ledger_dependency_key_conflict': 'That dependency key is already used for a different condition.',
    'ledger_dependency_cycle': 'That dependency would let tasks keep unblocking each other; it was refused.',
    'ledger_dependency_is_wait': 'A wait is met by the system when its time comes, never by a command.',
    'ledger_dependency_closed': 'That dependency was replaced or cancelled.',
    'ledger_upstream_not_completed': 'The task this depends on is not completed yet.',
    'ledger_run_budget_spent': 'This turn already caused 3 automatic continuations; report instead of adding more.',
    'upstream_needs_task_outcome': 'Use --upstream exactly with --kind task_outcome.',
    'ledger_system_continuations_off': 'The owner turned automatic continuations off in this conversation: '
                                       'no wake was scheduled. Retain the hold and continue independent permitted work; '
                                       'ask only when this materially blocks the requested outcome.',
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


def add_registration(parser):
    parser.add_argument('--register', action='store_true', help='automatically register the owner request')
    parser.add_argument('--source-message', metavar='MESSAGE_ID', help='defaults to the current owner input')
    parser.add_argument('--goal-id', metavar='GOAL_ID', help='optional goal of a registration')


def registration(args, uuid_arg, error):
    if not args.register:
        if args.source_message or args.goal_id:
            raise error(0, 'task_registration_required')
        return {}
    values = {}
    if args.source_message:
        values['source_message_id'] = uuid_arg(args.source_message, 'invalid_message_id')
    if args.goal_id:
        values['goal_id'] = uuid_arg(args.goal_id, 'invalid_goal_id')
    return {'registration': values}


def add_adoption_parser(mutation):
    p = mutation('request-adopt-question', 'Record an existing standalone information question using '
                 'its exact retained accepted reply. Does not publish or repeat the question.')
    p.add_argument('task_id')
    p.add_argument('--task-revision', required=True, type=int)
    p.add_argument('--goal', required=True)
    p.add_argument('--goal-revision', required=True, type=int)
    p.add_argument('--source-event', required=True, help='completion event ID of the accepted reply')
    p.add_argument('--source-sequence', required=True, type=int, help='acceptance sequence of the reply')
    p.add_argument('--question', required=True)
    p.add_argument('--context', required=True)
    p.add_argument('--after-answer', required=True)


def adoption_command(args, uuid_arg):
    return {
        'kind': 'request.adopt_question',
        'source': {
            'completion_event_id': uuid_arg(args.source_event, 'invalid_source_event_id'),
            'acceptance_sequence': args.source_sequence,
        },
        'task_id': uuid_arg(args.task_id, 'invalid_task_id'),
        'expected_task_revision': args.task_revision,
        'goal_id': uuid_arg(args.goal, 'invalid_goal_id'),
        'expected_goal_revision': args.goal_revision,
        'question': args.question,
        'context': args.context,
        'after_answer': args.after_answer,
    }


def add_parsers(mutation):
    """Register the subcommands on ledger.py's parser (`mutation` adds --command-id)."""
    for action in TASK_ACTIONS:
        p = mutation(action)
        p.add_argument('task_id')
        p.add_argument('--expected-revision', required=True, type=int)
        if action in ('task-link-message', 'task-unlink-message'):
            p.add_argument('--message', required=True)
        if action == 'task-not-a-task':
            p.add_argument('--source-message')
        if action == 'task-set-goal':
            p.add_argument('--goal-id')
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
    if args.action in TASK_ACTIONS:
        action = args.action.removeprefix('task-').replace('-', '_')
        command = {'kind': f'task.{action}', 'task_id': task, 'expected_revision': args.expected_revision}
        if action in ('link_message', 'unlink_message'):
            command['message_id'] = uuid_arg(args.message, 'invalid_message_id')
        if action == 'not_a_task' and args.source_message:
            command['source_message_id'] = uuid_arg(args.source_message, 'invalid_message_id')
        if action == 'set_goal':
            command['goal_id'] = uuid_arg(args.goal_id, 'invalid_goal_id') if args.goal_id else None
        return command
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
    if confirmation := receipt.get('registration_confirmation'):
        lines.append(confirmation)
    scheduled = receipt.get('system_continuation')
    if scheduled:
        lines.append(f'Automatic continuation scheduled for {utc(scheduled["due_ms"])} (hop {scheduled["hop"]}, '
                     f'id {scheduled["id"]}). It runs as a system turn unless the task is paused, cancelled or '
                     'stopped by the owner, or the chain needs the owner\'s direction first.')
    stage = receipt.get('staged_question')
    if stage and receipt.get('duplicate'):
        lines.append('Existing preparation receipt. Check the current run in snapshot before using it.')
    elif stage:
        lines.append('Prepared question. Put this exact question in the first plain block '
                     'of your final reply:')
        lines.append(f'R-{stage["number"]} {stage["draft"]["question"]}')
    note = receipt.get('note')
    if receipt.get('applied') and note in NOTES:
        request = (receipt.get('request') or {}).get('short_ref', 'a direction request')
        lines.append(NOTES[note].format(request=request))
    return lines


def input_lines(snapshot):
    message = snapshot.get('input_message_id')
    lines = [f'Current input message: {message}'] if message else []
    if snapshot.get('run_id'):
        lines.append(f'Current run: {snapshot["run_id"]}')
    work = snapshot.get('current_work') or {}
    if work.get('state') == 'unavailable':
        lines.append('Current work context is unavailable.')
    elif work.get('current_task_ambiguous'):
        lines.append('Current input links to multiple tasks. Resolve the scope before changing one.')
    elif work:
        lines.append(f'Current task: {work.get("current_task_id") or "no confirmed link"}  '
                     f'Accepted task goal: {work.get("selected_goal_id") or "no confirmed link"}')
    for item in work.get('unassigned_work') or []:
        lines.append(f'Unassigned work (input {item["source_message_id"]}): {item["next_action"]}')
    for question in work.get('unpublished_questions') or []:
        lines.append(f'{question["ref"]} [{question["state"]}] agent publication follow-through')
    return lines


def task_lines(task):
    """The open wait of a snapshot task."""
    until = task.get('next_check_ms')
    if not until:
        return []
    return [f'    waits until: {utc(until)} ({task.get("next_check_timezone") or "UTC"})']


REQUEST_ACTIONS = ('request-open', 'request-publish', 'request-attach-source')


def add_request_parsers(mutation, kinds):
    add_adoption_parser(mutation)
    for action in ('request-open', 'request-publish'):
        p = mutation(action)
        p.add_argument('--key', required=True, help='stable request key')
        p.add_argument('--task', metavar='TASK_ID')
        p.add_argument('--kind', required=True, choices=kinds)
        p.add_argument('--question', required=True)
        p.add_argument('--context')
        p.add_argument('--option', action='append', default=[], metavar='KEY=LABEL')
        p.add_argument('--recommended')
        p.add_argument('--after-answer', required=True)
        p.add_argument('--non-blocking', action='store_true')
        p.add_argument('--action-digest')
        p.add_argument('--action-summary')
        p.add_argument('--expires')
        if action == 'request-open':
            p.add_argument('--in-thread', action='store_true',
                           help='publish a linked information or choice question with its accepted reply')
        if action == 'request-publish':
            p.add_argument('--source-kind', choices=('post', 'result', 'update'))
            p.add_argument('--source-id')
    p = mutation('request-attach-source', 'Link the existing question without sending it again.')
    p.add_argument('request_id')
    p.add_argument('--revision', type=int, required=True)
    p.add_argument('--source-kind', choices=('post', 'result', 'update'), required=True)
    p.add_argument('--source-id', required=True)
    p.add_argument('--task')


def request_command(args, uuid_arg, instant_ms, parse_option, is_digest, error):
    if args.action == 'request-attach-source':
        return {'kind': 'request.attach_source', 'request_id': uuid_arg(args.request_id, 'invalid_request_id'),
                'expected_request_revision': args.revision,
                'source': {'kind': args.source_kind, 'id': uuid_arg(args.source_id, 'invalid_message_id')},
                **({'task_id': uuid_arg(args.task, 'invalid_task_id')} if args.task else {})}
    body = {'request_key': args.key, 'request_kind': args.kind, 'question': args.question,
            'after_answer': args.after_answer}
    if args.task:
        body['task_id'] = uuid_arg(args.task, 'invalid_task_id')
    for field in ('context', 'recommended'):
        if getattr(args, field) is not None:
            body[field] = getattr(args, field)
    if args.option:
        body['options'] = [parse_option(spec) for spec in args.option]
    if args.non_blocking:
        body['blocking'] = False
    if (args.action_digest is None) != (args.action_summary is None):
        raise error(0, 'action_needs_digest_and_summary')
    if args.action_digest is not None:
        if not is_digest(args.action_digest):
            raise error(0, 'invalid_digest')
        body['action'] = {'digest': args.action_digest, 'summary': args.action_summary}
    if args.expires is not None:
        body['expires_ms'] = instant_ms(args.expires)
    if args.action == 'request-open':
        return {'kind': 'request.stage' if args.in_thread else 'request.open', **body}
    if (args.source_kind is None) != (args.source_id is None):
        raise error(0, 'question_source_needs_kind_and_id')
    source = {'kind': args.source_kind, 'id': uuid_arg(args.source_id, 'invalid_message_id')} if args.source_id else None
    return {'kind': 'request.publish', 'request': body, **({'source': source} if source else {})}
