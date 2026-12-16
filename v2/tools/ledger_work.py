"""Arguments and guidance for the canonical thread work helper."""
import datetime as dt
import json
import sys

INSTRUCTIONS = """

Current thread work (primary Deep agent):
Read bounded current work, or focus with --task, --goal or --request:
  ORKESTR_V2_AGENT_TIMER_GRANT_DIR={grant_dir} PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B {tool} --v2-url {url} --conversation {conversation} work-read
Commit related facts and an optional next disposition together:
  ORKESTR_V2_AGENT_TIMER_GRANT_DIR={grant_dir} PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B {tool} --v2-url {url} --conversation {conversation} work-commit --command-id STABLE_ID --file COMMIT.json
The JSON payload contains source_run_id, expected_work_revision, at most eight
typed changes, and optional next. Copy run_id and the complete work_revision
from work-read; omitted fields stay unchanged. input_message_id and
work_revision.scope_message_id identify the acknowledged steering scope.
Use run_input_message_id for next.input_message_id and run_id for next.run_id;
next.expected_revision is work_revision.run_disposition. Task revisions in
next describe the tasks after preceding changes. A full snapshot supplies the
original input on older servers that omit run_input_message_id.
After a lost response, retry the same payload with the same command ID. After
a revision conflict, reread the affected work and use a new command ID for the
revised batch. A refused timed continuation can retain valid results with a
ledger_system_continuations_off note; inspect the receipt, never claim that a
held step started. Validation and scope conflicts roll back the batch.
Follow-on tasks keep agent authorship. An owner source is checked provenance,
not approval for new methods, spending, outreach or permission changes.
Keep routine receipts internal. Snapshot and individual commands remain
fallbacks; there is no need to create a task for an informational exchange.
Attention is communication state on the exact request revision. After an
optional suggestion is shown and ignored, keep it dormant. Silence is neither
approval nor rejection; the affected action still needs its existing authority.
An attention change can use presentation={{"state":"dormant"}}. Resurfacing
requires state=resurface, a short reason, and a newer scoped receipt under
basis.kind=new_evidence or changed_circumstance, or a direct trusted owner
message under basis.kind=owner_request. A renamed task or tool is no new need.
An existing_request, existing_request_decision or existing_exact_action_decision
receipt points to the canonical question or decision. Inspect the request state
and recorded answer; a declined action stays unapproved. Do not repeat the
question or completed effect. Destination, amount, version and scope stay fixed.
"""

ACTIONS = ('work-fields', 'work-evidence', 'work-progress', 'work-unassigned', 'work-commit')
EVIDENCE_KINDS = ('message', 'run', 'pull_request', 'task', 'request', 'dependency', 'thread_ask', 'receipt')
PROGRESS_KINDS = ('checkpoint', 'deliverable', 'blocker_resolution')
HINTS = {
    'ledger_unassigned_source_mismatch': 'Use the current primary run and its original owner input.',
    'ledger_unassigned_source_unverified': 'The original owner input could not be verified.',
    'ledger_unassigned_existing_work': 'This work already has a task or an explicit owner disposition.',
}


def add_read_parser(sub):
    p = sub.add_parser('work-read', help='read current thread work or focus on a scoped item')
    focus = p.add_mutually_exclusive_group()
    focus.add_argument('--task')
    focus.add_argument('--goal')
    focus.add_argument('--request')


def add_parsers(mutation, blocker_list):
    for action in ACTIONS:
        parser = mutation(action)
        if action == 'work-commit':
            parser.add_argument('--file', default='-',
                                help='JSON payload for work.commit (default stdin)')
            continue
        if action == 'work-unassigned':
            parser.add_argument('--run', required=True, metavar='RUN_ID')
            parser.add_argument('--source-message', required=True, metavar='MESSAGE_ID')
            parser.add_argument('--next-action', required=True, help='one short step to reconcile the missing task')
            continue
        parser.add_argument('subject_kind', choices=('task', 'goal'))
        parser.add_argument('subject_id')
        parser.add_argument('--expected-revision', required=True, type=int)
        if action == 'work-fields':
            parser.add_argument('--responsible', metavar='UNKNOWN|OWNER|AGENT:ID|THREAD:ID|EXTERNAL:LABEL')
            parser.add_argument('--goal', metavar='UUID|UNKNOWN', help='link a task to an existing goal')
            parser.add_argument('--next-check', metavar='DATE|UNKNOWN|NO_CHECK_NEEDED')
            parser.add_argument('--timezone', help='IANA timezone for an advisory date')
            parser.add_argument('--check-note')
            parser.add_argument('--wait', metavar='UNKNOWN|NO_BLOCKER', choices=('unknown', 'no_blocker'))
            parser.add_argument('--blockers', type=blocker_list, metavar='JSON_ARRAY', help='optional task notes')
            parser.add_argument('--gates', type=json.loads, metavar='JSON_ARRAY',
                                help='action gates with blocked_action and failed_action or owner_policy')
            parser.add_argument('--condition', help='replace the entire condition list with this condition')
            parser.add_argument('--condition-actor', metavar='UNKNOWN|OWNER|AGENT:ID|THREAD:ID|EXTERNAL:LABEL')
            parser.add_argument('--condition-reason')
            parser.add_argument('--condition-evidence', action='append', metavar='EVIDENCE_ID', default=[])
            continue
        parser.add_argument('--evidence-kind', required=True, choices=EVIDENCE_KINDS)
        parser.add_argument('--source-id', required=True)
        parser.add_argument('--source-time', required=True, help='ISO 8601 timestamp with an offset')
        parser.add_argument('--reason', required=True)
        if action == 'work-progress':
            parser.add_argument('--progress-kind', required=True, choices=PROGRESS_KINDS)
            parser.add_argument('--summary', required=True)


def party(value, uuid_arg, error):
    if value in ('owner', 'unknown'):
        return {'kind': value}
    kind, _, reference = value.partition(':')
    if kind in ('agent', 'thread'):
        return {'kind': kind, 'conversation_id': uuid_arg(reference, 'invalid_conversation_id')}
    if kind == 'external' and reference.strip():
        return {'kind': kind, 'label': reference}
    raise error(0, 'invalid_responsible_party')


def fields(args, uuid_arg, error):
    values = {}
    if args.responsible is not None:
        values['responsible'] = party(args.responsible, uuid_arg, error)
    if args.goal is not None:
        if args.subject_kind != 'task':
            raise error(0, 'goal_link_requires_task')
        values['goal'] = {'kind': 'unknown'} if args.goal == 'unknown' else {
            'kind': 'linked', 'goal_id': uuid_arg(args.goal, 'invalid_goal_id')}
    if args.next_check in (None, 'unknown', 'no_check_needed'):
        if args.timezone is not None or args.check_note is not None:
            raise error(0, 'check_details_require_date')
        if args.next_check is not None:
            values['next_check'] = {'kind': args.next_check}
    else:
        try:
            date = dt.date.fromisoformat(args.next_check).isoformat()
        except ValueError:
            raise error(0, 'invalid_check_date') from None
        if not args.timezone or date != args.next_check:
            raise error(0, 'check_requires_date_and_timezone')
        values['next_check'] = {'kind': 'date', 'date': date, 'timezone': args.timezone}
        if args.check_note is not None:
            values['next_check']['note'] = args.check_note
    if args.wait is not None:
        values['wait'] = {'kind': args.wait}
    if args.blockers is not None:
        values['blockers'] = args.blockers
    if args.gates is not None:
        values['gates'] = args.gates
    if args.condition is not None:
        if args.wait is not None or not args.condition_reason:
            raise error(0, 'condition_requires_reason_and_no_wait_override')
        values['wait'] = {'kind': 'conditions', 'conditions': [{
            'condition': args.condition, 'reason': args.condition_reason,
            'actor': party(args.condition_actor or 'unknown', uuid_arg, error),
            'evidence_ids': [uuid_arg(value, 'invalid_evidence_id') for value in args.condition_evidence],
        }]}
    elif args.condition_actor is not None or args.condition_reason is not None or args.condition_evidence:
        raise error(0, 'condition_details_require_condition')
    if not values:
        raise error(0, 'work_fields_empty')
    return values


def build(args, uuid_arg, instant_ms, error):
    if args.action == 'work-commit':
        return commit_payload(args.file, error)
    if args.action == 'work-unassigned':
        return {'kind': 'work.unassigned', 'run_id': uuid_arg(args.run, 'invalid_run_id'),
                'source_message_id': uuid_arg(args.source_message, 'invalid_message_id'),
                'next_action': args.next_action}
    if args.expected_revision <= 0:
        raise error(0, 'invalid_expected_revision')
    command = {'subject': {'kind': args.subject_kind, 'id': uuid_arg(args.subject_id, 'invalid_subject_id')},
               'expected_revision': args.expected_revision}
    if args.action == 'work-fields':
        return {'kind': 'work.fields.update', **command, **fields(args, uuid_arg, error)}
    source = args.source_id
    if args.evidence_kind not in ('pull_request', 'receipt'):
        source = uuid_arg(source, 'invalid_source_id')
    command['evidence'] = {'kind': args.evidence_kind, 'source_id': source,
                           'source_ms': instant_ms(args.source_time), 'reason': args.reason,
                           'verification': {'kind': 'reported'}}
    if args.action == 'work-evidence':
        return {'kind': 'work.evidence.record', **command}
    return {'kind': 'work.progress.record', **command, 'progress_kind': args.progress_kind,
            'summary': args.summary}


def commit_payload(path, error):
    try:
        if path == '-':
            raw = sys.stdin.read(65537)
        else:
            with open(path, encoding='utf-8') as source:
                raw = source.read(65537)
        if len(raw.encode('utf-8')) > 65536:
            raise ValueError()
        payload = json.loads(raw)
        if not isinstance(payload, dict) or 'kind' in payload:
            raise ValueError()
    except (OSError, ValueError, RecursionError):
        raise error(0, 'invalid_work_commit_json') from None
    return {'kind': 'work.commit', **payload}
