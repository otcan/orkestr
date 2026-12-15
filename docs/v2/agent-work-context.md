# Agent current-work orientation

An eligible primary Deep dispatch captures a versioned observation of the current
conversation's ledger in the same transaction that consumes the dispatch. Codex
and Claude use the same renderer for fresh and resumed turns. A consumed Codex
steer captures new state before its immutable delivery is issued; it does not
reuse the initial turn's older observation.

The authenticated agent snapshot endpoint and dispatch use the same canonical
snapshot queries and typed CurrentWork facts. One native projection adds
role boundaries, turn dispositions, existing work fields, verified progress and
the Task Center dependency projection. It performs no task, goal, request or
scheduling mutations and changes no grant.

## Shared thread operating policy

The renderer also supplies one versioned operating policy to eligible primary
Deep turns. The policy is outside the recorded-state JSON and uses the same
native path for direct and compatibility-adapter inputs. It asks the agent to
maintain accepted objectives, outcome tasks, specific blockers, evidence and a
next disposition quietly; to reconsider ineffective work; and to inspect
existing threads and triggers before arranging more work. Simple questions do
not require task registration. Routine registration receipts stay internal.

The ledger helper exposes `instructions --version` without a grant or server
read. Injected guidance requires checking that revision before relying on a
cached guide, then reading the guide when unread or changed. These instructions
use existing scoped commands. They add no permission, continuation admission,
natural-answer binding or new work facade.

The web UI is read-only for creating, editing, reordering and undoing goals and
tasks. Use the [agent ledger helper](../../v2/tools/ledger.py) for scoped changes
through `POST /api/v2/conversations/{id}/ledger/commands`. Authorized integrations
can use `POST /api/v2/ledger/commands` for supported owner commands and
`GET /api/v2/ledger/tasks` to read tasks. To relay an owner’s “Not a task” undo,
use the helper’s `task-not-a-task` command with the current task revision and
verified owner input.

## Included state

The bounded context contains conversation, run and input identities, sample time,
snapshot sequence, role, goals with their recorded success condition, open tasks
with acceptance/checkpoints/next steps, unresolved and recent requests, task and
goal revisions, structured responsibility and waits, verified progress and the
recorded completion check explaining when no single successor was selected.
These observations appear only when available from the canonical snapshot.
Reported checkpoint text stays labelled reported. Missing evidence or
success conditions remain unknown.

Only canonical message, run and continuation links select the current tasks.
Task priority and similar wording do not establish that relationship. A turn
without such links is explicitly unassigned. Tasks linked to the current input
are placed first, followed by the snapshot's existing priority order. At most
eight tasks receive additional work metadata. Snapshot pages, metadata limits,
text excerpts and omitted entries are disclosed.

An explicit `work-unassigned` declaration identifies substantial work whose
association with a task still needs resolution. It retains the original verified
owner input and a concrete next action. Scoped context and the thread directory
show it as agent-owned work with a read-only link to that exact source. A later
canonical task association or explicit owner classification removes it from the
unresolved projection while preserving its receipt. The declaration creates no
task, goal or request and does not settle the turn's disposition. A taskless work
turn still records an explicit unreconciled reason instead of claiming no change.

Task membership is recorded in the canonical task-to-goal relationship. Native
context, goal task lists, linked-task pauses, goal blockers and resolved-blocker
progress attribution read that relationship. An explicit task goal change through
`work.fields.update` uses the same owner-link protection as `task.set_goal` and
the command's expected task revision. Later owner reassignment or unlinking takes
precedence over older work-field metadata. Reads leave stored historical data
and authored goal revisions unchanged.

The legacy `goal.update linked_task_ids` list remains reported metadata. It has
no task revision check and cannot create, replace or remove authoritative task
assignments. When a supplied list differs from current membership, its receipt
directs the agent to `task.set_goal` with the current task revision. No legacy
list is promoted or backfilled into a grant or an assignment. A request opened
directly for a goal proposal retains its explicit goal relationship.

Only a primary Deep turn with an active scoped ledger grant receives recorded
ledger facts. Fast, Worker and read-only parallel Deep turns keep their prepared
input byte-for-byte. The leading Fast role note, verified Worker assignment and
parallel Deep role context stay in their existing positions and native message
shapes. These roles receive no added orientation marker, ledger facts, mutation
or refresh command. Unenrolled conversations also remain unchanged. A failed
scoped read for an eligible primary Deep turn is explicitly unavailable, never
an empty ledger.

## Input budget and refresh

For eligible primary Deep turns, the renderer first reserves at most 8 KiB for
inline orientation within the existing 32 KiB input bound. It tries the bounded
snapshot, a smaller projection, then an explicit refresh-only notice. Compact
policy is tried before discarding useful house-rule hints. Smaller projections
shorten prose while retaining identities, revisions and explicit omission
markers. Optional house-rule hints can give way to the work context. The stored owner message and
its exact text are never shortened or rewritten.

Fast retains its existing 28 KiB consumed-input budget (`FAST_INPUT_BUDGET =
32_768 - 4_096`). The reserved 4 KiB accommodates its mandatory leading role note
within the providers' 32 KiB input bound. Current-work orientation leaves this
budget and note unchanged and adds no second text block to a Fast turn.

For eligible primary Deep turns, the note advertises the configured
conversation-scoped `ledger.py snapshot --json` command. The existing grant and
running-turn checks still govern that read. Other roles receive no substitute
grant or instruction to borrow one.

At the exact 32 KiB input bound for primary Deep, orientation uses a separate
native text block with its own 8 KiB ceiling. Codex receives two text inputs;
Claude receives two text content blocks in the same user message. The original owner block stays
byte-exact and retains the same consumed input identity. Preexisting Core-added
history notes in the consumed body also remain intact. This is one inference,
not an additional conversation or user turn. Both Rust and Python broker checks
allow only that closed pair. Core's original 32 KiB owner admission limit stays
in place; downstream validation preserves the already-consumed body, including
those trusted notes. Context-bearing frames have a 96 KiB ceiling only when
removing the observation reconstructs a legacy envelope within 64 KiB. All
other parent frames retain the 64 KiB limit. This prevents a formerly valid
input near the frame boundary from failing merely because context was added,
without admitting an oversized original input. A smaller observation or an
explicit unavailable notice is selected when escaping leaves less room. The note reserves
1 KiB for a capacity retry. A continuation after side effects replaces the
entire input array and never carries the old owner block forward.

There is no log-only context omission. Managed initialization and capability
refresh instructions describe the same separate-block delivery. This release
does not add a separate task-state MCP endpoint;
`orkestr_capabilities` itself remains capability discovery, not a ledger read.

State is current at dispatch or steering consumption, not continuously refreshed
while the model thinks. A snapshot refresh follows the latest acknowledged steer
for its work projection; the original run input still binds command authority.
Agents must read a new snapshot before acting on stale
state, and ledger writes retain their existing revision and authorization checks.

## Verification

Focused store tests compare the orientation with the authenticated canonical
snapshot, exercise new dispatch observations, conversation isolation, Worker
exclusion, unenrollment, missing storage and the distinction between reported
and verified progress. Renderer tests cover UTF-8 excerpts, unchanged Fast,
Worker and parallel Deep input, the maximum admitted Fast input with its leading
role note, eligible primary Deep unavailable notices, explicit refresh fallback,
escaped frame bounds and the exact 32 KiB primary Deep input case.
Broker tests check both native shapes, independent context/input limits and
unchanged correlation. Managed-context tests
verify the same instructions across fresh/resumed Codex and Claude sessions.

This context feature alone does not enforce turn disposition, complete a task,
approve a request or admit a successor. Those lifecycle operations remain
separate canonical ledger commands and runtime controls.
