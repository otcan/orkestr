# Work turn dispositions

Task completion, provider execution and the work left after a turn are separate
facts. A successful provider reply does not complete a task. A thread can own
internal implementation or review while no provider process is running.

This change adds a durable work disposition to eligible enrolled primary Deep
turns. It uses the existing conversation grant and Ledger command boundary.
Fast, worker and parallel read-only dispatches do not receive an obligation or
new mutation authority.

## Start and finish

Core records a pending disposition during the same transaction that consumes an
eligible provider dispatch. Applied agent Ledger commands track their affected
tasks. At terminal observation, exact input, acknowledged steering and continuation
links also retain work that was interrupted before a mutation. A verified
read-only receipt is exempt from that association step. The tracker does not
infer responsibility for every task in the snapshot.
It also catches work that starts after enrollment changes during a running turn.
Each snapshot and receipt exposes `affected_task_ids`, including Core follow-up
mutations, so the agent can cover the exact tasks without guessing.

Before finishing, the agent refreshes the scoped snapshot and calls
`turn-disposition --from-file FILE` through the installed Ledger helper. The
payload names the current run, original input message and current disposition
revision. The authenticated run must match; a request cannot select another
conversation's work.

A read-only or informational turn can record `no_change: true` without creating a
task. That outcome is refused after the turn applied a Ledger mutation, including
a goal, request or explicit unassigned-work mutation. Work whose task has not been
identified can record an explicit `unreconciled_reason`; it cannot pass as no change.

A task disposition names its exact current revision and one of these states:

| State | Required canonical support |
| --- | --- |
| `working_internally` | An existing open task and recorded checkpoint, concrete next action, responsible agent or thread, and no active recorded blocker |
| `waiting` | An existing blocking request, waiting dependency, or recorded structured condition or review date at the current task revision, with responsible party and continuation condition |
| `completed` | An already completed task with evidence, plus a structured next goal disposition |
| `paused` | The task is actually paused |
| `cancelled` | The task is actually cancelled |
| `unreconciled` | A truthful summary and next repair action |

An optional continuation ID must identify a real, current continuation of that
task. Recording a disposition never creates a continuation or grants authority.
Use existing request and wait records rather than asking the same question again.
Every referenced wait must still exist. Expired requests do not qualify. An open
question has the owner as responsible; a received answer has the agent or thread
as responsible for validation.

A waiting disposition can omit request and dependency references when the current
task revision already has a nonempty structured condition or a recorded review
date. Every supplied reference is still checked: valid structured metadata cannot
hide an expired request or missing dependency. A review date is advisory. It does
not create a timer, admit a turn or settle the disposition automatically. These
recorded waits also prevent a contradictory `working_internally` disposition.

A waiting disposition may reference a question prepared by this exact run with
current task and goal revisions. It stays pending until the accepted reply
publishes that question. Final validation then requires the real live request;
missing, stale or invalid publication leaves agent-owned reconciliation work.

For a completed task, `goal_next` is one of:

- `remaining_task`: current goal and successor task IDs and revisions. Both task
  links must be canonical, in the same conversation and goal. The successor must
  still be open, enabled and without a recorded blocker. A blocked successor
  requires `waiting` or an explicit unreconciled reason.
- `waiting`: the same goal and successor task references, plus an actual blocking
  request, waiting dependency, or recorded structured condition or review date of
  the successor at its current revision.
- `completed`: the current canonical goal is done and has a nonempty accepted
  objective and evidence.
- `unreconciled`: the next goal disposition cannot yet be established, with a
  reason. This leaves an explicit repair record.

These references can name a task just created under existing authority. The
record does not authorize creation, change a goal objective, approve an external
action, or complete either a task or a goal. Truly terminal work needs no invented
next action.

Core revalidates the record inside final acceptance. The reply is still accepted
when its disposition is absent or stale, but the same transaction persists an
`unreconciled` state owned by the thread's agent. Additional mutations after the
record, concurrent task or goal changes, and owner pauses cannot be overwritten by
an earlier record. Acceptance never marks a task complete.

Existing `task.work_turn_*` events remain an audit and a compatibility fallback
for historical runs without an obligation. For new runs, their display is
projected from the canonical disposition and cannot infer a competing outcome
from provider success or an older checkpoint.

The existing periodic Ledger observer also runs a bounded reconciliation pass.
It records failed, cancelled or blocked turns after interruption or restart. This pass
does not launch agents, post owner questions or create retry loops. A later
primary turn can reconcile an older record with its exact revision, after
including and validating all of that earlier turn's affected tasks. The history
retains which later run did so.

## Read models and display

The agent snapshot includes at most 20 recent/unreconciled records. The owner task
detail includes the linked records, and its work-disposition section displays the
semantic outcome separately from the last observed provider state. A Task Center
snapshot hash includes disposition events, so the existing refresh path can
notice changes. An `unreconciled` record is an agent responsibility, not an owner
approval request.

Task Center lists and counters recognize a validated `working_internally` record
after the linked run stops. The card still shows that run's observed state
separately. A missing or invalid outcome is agent reconciliation work. Existing
owner pause, live owner requests, canonical task lifecycle and real waiting
conditions keep their precedence. A task revision change prevents an old
disposition from being presented as current progress.

The backend validates references and state, but it does not prove that an agent's
summary is substantively true. Acceptance evidence and independent review remain
necessary. A recorded next action also does not by itself prove it has been
scheduled; only the separate continuation/runtime fields establish that.

## Storage and rollback

Migration 0124 adds `ledger_turn_dispositions`, `ledger_turn_affected_tasks`, and
append-only `ledger_turn_disposition_events`. Commands retain the existing
idempotency receipt and transaction semantics. Repeating an identical command ID
returns its earlier receipt; a different payload under that ID conflicts.

The protected release operator must verify the exact SQLx SHA-384, schema and
`ROLLBACK_0124_CHECK` in one `BEGIN IMMEDIATE` transaction before running the inverse.
A recorded obligation, outcome, event or command receipt blocks destructive
rollback. The code only exposes DDL and guards; it never runs the down-step.

Production activation and verification belong to the existing release train.

## Ledger helper release check

Stage the CLI and its sibling modules from the same commit as Core. From the
selected release checkout, run
`python3 -I -S -B v2/tools/ledger_bundle.py stage STAGING_DIRECTORY` with a
new staging directory. After installation, run the same tool with
`check INSTALLED_DIRECTORY`. The check compares the module set and contents
against the release and runs `ledger.py turn-disposition --help` in isolated
Python without a grant. A failed check blocks activation of the helper bundle.
