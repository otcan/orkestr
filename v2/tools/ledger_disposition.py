"""Durable end-of-turn work disposition for the existing ledger tool."""
import json
from pathlib import Path

ACTION = 'turn-disposition'
INSTRUCTIONS = """
Work turn disposition
- Before ending an enrolled primary work turn, refresh snapshot and record
  turn-disposition --from-file FILE. The JSON file contains run_id,
  input_message_id, expected_revision (from turn_dispositions), summary,
  no_change, tasks and optional reconciles. Use the current run/input only.
  affected_task_ids lists the exact coverage required, including Core follow-ups.
- An informational reply may use no_change=true and tasks=[] without creating
  a task or inventing progress. Include every task you actually changed,
  not every task present in the snapshot. Keep routine disposition receipts
  internal; the owner does not need to maintain this bookkeeping.
- Each task has task_id, expected_revision, state, summary, next_action and
  responsible. States: working_internally, waiting, completed, paused,
  cancelled, unreconciled. responsible uses the existing work-fields format.
- Record checkpoint/next step first for working_internally. This means the
  agent owns the next action; it does not claim a provider process is running.
- Waiting names an existing open blocking request_id or waiting dependency_key;
  use the existing request rather than asking it again. next_action says what
  event/check resumes the work. A structured work-fields condition or advisory
  review date on the exact current task revision can also support waiting
  without either reference. A review date does not schedule an automatic check.
  Record turn-disposition explicitly; work-fields does not settle the turn.
  An exact request.stage ID for this turn can be
  recorded as waiting, but the disposition remains pending until the accepted
  question is published. A failed publication leaves reconciliation for the agent.
  Complete only via task-complete with evidence,
  then include a structured goal_next: remaining_task, waiting or completed
  with current goal/task IDs and revisions, or unreconciled with a reason.
  If a linked task has an available next step, choose remaining_task even
  when a different task on the goal has a hold.
  A terminal task needs no invented next_action. Substantial work with no
  identified task must set no_change=false and unreconciled_reason.
  work-unassigned records the missing association to an original owner input;
  after that declaration, still record this explicit unreconciled disposition.
- A known continuation_id is optional but must name a real current continuation.
  The disposition neither queues work nor grants new authority.
- Reconcile an earlier unreconciled run only after checking its affected work;
  include all those tasks and its run_id/expected_revision in reconciles.
- Core preserves an agent-owned unreconciled record if the disposition is
  missing, stale, or the run fails. Do not retry in a loop or invent an update
  to make the check pass. Your final reply is still delivered.
"""
HINTS = {
    'ledger_turn_changed': 'This turn changed work; record its outcome or an explicit unreconciled reason.',
    'ledger_turn_not_current': 'Use the current snapshot run and input message IDs.',
    'ledger_turn_tasks_missing': 'Include each changed task and link a material request to its task.',
    'ledger_turn_completion_unverified': 'Complete the task with acceptance evidence first.',
    'ledger_turn_checkpoint_missing': 'Record the actual checkpoint before reporting internal work.',
    'ledger_turn_internal_owner_required': 'Internal work needs the responsible agent or thread.',
    'ledger_turn_internal_blocked': 'The task has a recorded blocker. Use waiting, resolve it, or split independently runnable work into its own authorized task.',
    'ledger_turn_successor_blocked': 'The next task has a blocker. Choose another available task, or record the precise wait if none is available.',
    'ledger_turn_goal_work_remaining': 'A different linked task has an available next step. Refresh the goal and choose it as remaining_task.',
    'ledger_turn_wait_unrecorded': 'Use a live task request, waiting dependency, or recorded structured condition/review date on the current task revision.',
    'ledger_turn_wait_owner_mismatch': 'An unanswered request needs the owner; a received answer needs the agent to validate it.',
    'ledger_turn_continuation_missing': 'The named continuation is not currently recorded for this task.',
    'ledger_turn_not_unreconciled': 'The earlier turn is not awaiting reconciliation.',
    'ledger_turn_repair_incomplete': 'Resolve the current task and goal dispositions before clearing an earlier repair record.',
}

def add_parser(mutation):
    p = mutation(ACTION, 'Record the work disposition of the current primary turn; never completes or starts work.')
    p.add_argument('--from-file', required=True, help='JSON object with run/input/revision, summary and task dispositions')

def build(args, error):
    try:
        raw = Path(args.from_file).read_bytes()
        if len(raw) > 131072:
            raise error(0, 'disposition_too_large')
        value = json.loads(raw)
    except (OSError, UnicodeError, ValueError):
        raise error(0, 'invalid_disposition_file') from None
    if not isinstance(value, dict) or 'kind' in value:
        raise error(0, 'invalid_disposition_file')
    return {'kind': 'turn.disposition', **value}

def snapshot_lines(snapshot):
    lines = []
    for turn in snapshot.get('turn_dispositions') or []:
        lines.append(f'Turn {turn["run_id"]} [{turn["status"]}] revision {turn["revision"]}; '
                     f'runtime {turn.get("observed_run_state") or "not observed"}')
        if turn.get('reason'):
            lines.append(f'    Agent reconciliation needed: {turn["reason"]}.')
        if turn.get('affected_task_ids'):
            lines.append('    Affected tasks: ' + ', '.join(turn['affected_task_ids']))
        for task in (turn.get('record') or {}).get('tasks') or []:
            next_action = task.get('next_action')
            suffix = f'; next: {next_action}' if next_action else ''
            lines.append(f'    task {task["task_id"]}: {task["state"]}{suffix}')
    return lines
