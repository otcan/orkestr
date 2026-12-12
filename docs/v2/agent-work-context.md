# Agent current-work orientation

Native dispatch captures a versioned observation of the current conversation's
ledger in the same transaction that consumes the dispatch. Codex and Claude use
the same renderer for fresh and resumed turns. A consumed Codex steer captures
new state before its immutable delivery is issued; it does not reuse the initial
turn's older observation.

The authenticated agent snapshot endpoint and dispatch use the same canonical
snapshot queries. Orientation adds existing work fields, verified progress and
the Task Center dependency projection. It performs no task, goal, request or
scheduling mutations and changes no grant.

## Included state

The bounded context contains conversation, run and input identities, sample time,
snapshot sequence, role, goals with their recorded success condition, open tasks
with acceptance/checkpoints/next steps, unresolved and recent requests, task and
goal revisions, structured responsibility and waits, and verified progress when
it exists. Reported checkpoint text stays labelled reported. Missing evidence or
success conditions remain unknown.

Only canonical message, run and continuation links select the current tasks.
Task priority and similar wording do not establish that relationship. A turn
without such links is explicitly unassigned. Tasks linked to the current input
are placed first, followed by the snapshot's existing priority order. At most
eight tasks receive additional work metadata. Snapshot pages, metadata limits,
text excerpts and omitted entries are disclosed.

Fast and parallel Deep turns receive read-only context and no ledger mutation or
refresh command. Workers retain their verified delegated instructions and receive
only a delegation-scope marker, not the parent's ledger. Unenrolled conversations
remain unchanged. A failed read is unavailable, never an empty ledger.

## Input budget and refresh

The renderer reserves at most 8 KiB for orientation within the providers' existing
32 KiB input bound. It tries the bounded snapshot, a smaller projection, then an
explicit refresh-only notice. Optional house-rule hints can give way to the work
context; the Fast role boundary remains mandatory. The stored owner message and
its exact text are never shortened or rewritten.

For eligible primary Deep turns, the note advertises the configured
conversation-scoped `ledger.py snapshot --json` command. The existing grant and
running-turn checks still govern that read. Other roles receive no substitute
grant or instruction to borrow one.

At the exact provider bound, even the smallest inline notice may not fit. The
input is preserved, the renderer returns `omitted_input_budget`, and a fixed
diagnostic records conversation/run identities without message contents. Managed
initialization and `orkestr_capabilities` refresh instructions explicitly define
missing inline context as unavailable or unenrolled. The agent must use its
already advertised scoped snapshot helper when permitted, or report unavailable
context. This release does not add a separate task-state MCP endpoint;
`orkestr_capabilities` itself remains capability discovery, not a ledger read.

State is current at dispatch or steering consumption, not continuously refreshed
while the model thinks. Agents must read a new snapshot before acting on stale
state, and ledger writes retain their existing revision and authorization checks.

## Verification

Focused store tests compare the orientation with the authenticated canonical
snapshot, exercise new dispatch observations, conversation isolation, Worker
exclusion, unenrollment, missing storage and the distinction between reported
and verified progress. Renderer tests cover UTF-8 excerpts, read-only roles,
explicit refresh fallback and the exact 32 KiB input case. Managed-context tests
verify the same instructions across fresh/resumed Codex and Claude sessions.

This context feature alone does not enforce turn disposition, complete a task,
approve a request or admit a successor. Those lifecycle operations remain
separate canonical ledger commands and runtime controls.
