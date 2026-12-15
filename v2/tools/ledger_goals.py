"""Goal commands and snapshot output for the installed ledger tool."""
import argparse
import json

ACTIONS = ('goal-update', 'goal-propose', 'goal-event', 'goal-iteration-result', 'goal-iteration-decide')

DECISION_EXAMPLES = """Examples for --decision (pass one JSON object in single quotes):
  '{"state":"continue","action":"Verify the clean sample","reason":"Its manifest matches","alternatives":[{"action":"Reuse the damaged sample","reason":"Checksum failed"}]}'
  '{"state":"wait","actor":"Reviewer","condition":"Review is recorded","reason":"The sample needs review","dependency_key":"review-ready"}'
  '{"state":"owner_request","request_id":"00000000-0000-0000-0000-000000000001"}'
  '{"state":"stop","reason":"The follow-up limit was reached"}'
  '{"state":"complete","expected_goal_revision":4}'
Use a live task dependency key or an existing structured task wait for a wait decision.
The request ID must identify a blocking request on this task, which may be staged in the current turn.
A complete decision requires completion already verified by Core.
"""

INSTRUCTIONS = """
Goals and continuous work
- Reuse relevant recorded goals. Preserve the owner's accepted objective and done condition. Use goal-update for changed progress, specific blockers and next recommendation, and goal-propose for a proposed objective change. Reuse an existing pending decision.
- goal-event records a verified run or tool outcome; it does not prove the goal is complete. Keep routine checks internal and distinguish useful output or learning from a measured goal outcome.
- At a meaningful work boundary, when a linked standing task has continuous work enabled, checkpoint the result and next step. Record work-progress for the task with checkpoint evidence citing the applied task-checkpoint event sequence.
- Run goal-iteration-result GOAL_ID EVIDENCE_ID --expected-goal-revision REV --expected-task-revision REV --expected-policy-revision REV --outcome OUTCOME. Choose progress, negative or inconclusive from the actual evidence. Use work.evidence_id and work.revision from the progress receipt and the current scoped goal and policy revisions.
- Run goal-iteration-decide GOAL_ID EVIDENCE_ID --decision JSON. A planning recovery records only a decision and never repeats the work that produced the result.
""" + DECISION_EXAMPLES.replace("{", "{{").replace("}", "}}")

HINTS = {
    'ledger_goals_disabled': 'Goals are off for this conversation.',
    'ledger_goal_owner_authored': 'The owner sets the title, objective and status. Update progress, blockers or the next step.',
    'ledger_goal_paused': 'The goal is paused. Record progress without changing its status.',
    'ledger_goal_invalid_as_of': 'Use a current observation time for changed facts.',
    'ledger_goal_decision_pending': 'The owner already has an open decision for this goal.',
    'ledger_goal_run_result_unverified': 'Core has no matching terminal run result in this conversation.',
    'ledger_goal_tool_run_mismatch': 'Tool observations must belong to this authenticated run.',
    'continuous_result_requires_checkpoint_evidence': 'Use work.evidence_id from a progress receipt for this task. Reported checkpoint evidence must cite this turn’s applied task-checkpoint event.',
    'continuous_budget_exhausted': 'The owner-authorized follow-up budget is spent. Record a stop or exact wait.',
    'continuous_iteration_stale': 'The goal, task, permission or Stop boundary changed. Read snapshot before acting.',
    'ledger_goal_limit': 'This conversation has reached the goal limit.',
}


def add_parsers(mutation):
    update = mutation('goal-update', 'Record changed goal facts in an opted-in conversation.')
    update.add_argument('goal_id')
    update.add_argument('--title', help='required on the first update, then fixed')
    update.add_argument('--status', choices=('active', 'paused', 'done', 'failed', 'unknown'))
    update.add_argument('--owner', choices=('owner', 'agent', 'coordinator', 'unknown'))
    update.add_argument('--as-of-ms', type=int)
    update.add_argument('--progress')
    update.add_argument('--next-step', help='current concrete milestone for the thread goal')
    for field in ('blockers', 'evidence', 'linked-task-ids'):
        update.add_argument(f'--{field}', type=json.loads, metavar='JSON_ARRAY',
                            help='replace this list, use [] to clear it')
    propose = mutation('goal-propose', 'Ask the owner to approve a new objective or direction.')
    propose.add_argument('goal_id')
    propose.add_argument('--objective', required=True)
    propose.add_argument('--next-recommendation', required=True)
    event = mutation('goal-event', 'Record a terminal run result or current tool invocation outcome.')
    event.add_argument('goal_id')
    event.add_argument('--event-kind', required=True, choices=('completed', 'failed'))
    event.add_argument('--run-id', required=True)
    event.add_argument('--tool-ref', help='stable invocation identifier within the authenticated run')
    event.add_argument('--reason-code', required=True)

    result = mutation('goal-iteration-result', 'Record a result supported by the standing task’s scoped evidence.')
    result.add_argument('goal_id')
    result.add_argument('evidence_id')
    result.add_argument('--expected-goal-revision', required=True, type=int)
    result.add_argument('--expected-task-revision', required=True, type=int)
    result.add_argument('--expected-policy-revision', required=True, type=int)
    result.add_argument('--outcome', required=True, choices=('progress', 'negative', 'inconclusive'))
    decide = mutation('goal-iteration-decide', 'Record one decision for an existing iteration.')
    decide.add_argument('goal_id')
    decide.add_argument('evidence_id')
    decide.add_argument('--decision', required=True, type=json.loads, metavar='JSON',
                        help='one structured decision object; see examples below')
    decide.epilog = DECISION_EXAMPLES
    decide.formatter_class = argparse.RawDescriptionHelpFormatter


def build(args, uuid_arg):
    command = {'kind': args.action.replace('-', '.'), 'goal_id': uuid_arg(args.goal_id, 'invalid_goal_id')}
    if args.action in ('goal-iteration-result', 'goal-iteration-decide'):
        command['kind'] = 'goal.' + args.action.removeprefix('goal-').replace('-', '_')
        command['evidence_id'] = uuid_arg(args.evidence_id, 'invalid_evidence_id')
    fields = {
        'goal-update': ('title', 'status', 'owner', 'as_of_ms', 'progress', 'next_step', 'evidence', 'blockers', 'linked_task_ids'),
        'goal-propose': ('objective', 'next_recommendation'),
        'goal-event': ('event_kind', 'run_id', 'tool_ref', 'reason_code'),
        'goal-iteration-result': ('expected_goal_revision', 'expected_task_revision', 'expected_policy_revision', 'outcome'),
        'goal-iteration-decide': ('decision',),
    }
    for field in fields[args.action]:
        value = getattr(args, field)
        if value is not None:
            command[field] = uuid_arg(value, 'invalid_run_id') if field == 'run_id' else value
    return command


def snapshot_lines(snapshot):
    goals = snapshot.get('goals') or []
    if not goals and not snapshot.get('goals_enabled'):
        return []
    status = 'enabled' if snapshot.get('goals_enabled') else 'disabled'
    out = [f'Goals: {snapshot.get("goals_total", len(goals))} ({status})']
    if run_id := snapshot.get('run_id'):
        out.append(f'Current run: {run_id}')
    for priority, goal in enumerate(goals, 1):
        out.append(f'{goal.get("priority", priority)}. {goal["title"]} [{goal["status"]}] (goal id {goal["id"]})')
        out.append(f'    objective: {goal.get("objective") or "unknown"}')
        out.append(f'    owner: {goal["owner"]} | as_of_ms: {goal.get("as_of_ms") or "unknown"}')
        for field in ('progress', 'blockers', 'evidence', 'linked_task_ids', 'source_failure', 'next_recommendation'):
            if goal.get(field):
                out.append(f'    {field}: {json.dumps(goal[field], ensure_ascii=False)}')
        if continuous := goal.get('continuous'):
            out.append(f'    continuous: {json.dumps(continuous, ensure_ascii=False)}')
        if decision := goal.get('pending_decision'):
            out.append(f'    pending owner decision: {decision["short_ref"]} {decision.get("context", "")}')
            out.append(f'    proposed next move: {decision.get("recommended", "")}')
    return out
