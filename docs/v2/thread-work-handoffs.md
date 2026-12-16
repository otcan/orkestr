# Thread discovery and task handoffs

Threads remain the unit of work and authority. Discovery and handoffs extend
the existing thread-ask capability. They do not create a second task backlog,
change owner permissions, or start another execution system.

## Inspect before proposing a different thread

`thread_ask.py directory --limit 20` returns a small page of conversation names
and canonical purpose summaries. `--after` continues from the returned
conversation ID. The server applies the existing grant's target allowlist,
owner boundary, archive and restricted-conversation filters before the page
limit. The maximum page is 50. Listing a thread grants no permission to send a
message, modify its work or start a turn.

`thread_ask.py brief TARGET` reads only that permitted thread's canonical work
brief, up to three active goals, and up to three active or planned tasks. The
response reports whether more goals or tasks exist. Fields are bounded; no
message history, owner question contents, credentials or run transcripts are
included. Inspect a relevant existing thread before suggesting a new thread.
These reads neither enroll a thread nor create work.

The compatibility `targets` command and ordinary `ask` remain available.
Sending still requires the existing owner-commanded running turn, scoped grant,
dispatcher and existing depth, rate and cycle checks. A directory entry does
not satisfy any of those requirements.

## Explicit responsibility

Use `handoff` with the source's canonical task ID and current revision, a bounded
desired result, and optional existing evidence IDs. Each evidence ID must already
belong to that exact owner, conversation and source task. The receiver must
already be enrolled in the ledger. The proposal contains pointers to that work;
it does not clone the source backlog or automatically create a receiver task.

Sending, starting a receiver turn and returning a prose answer all leave
responsibility with the source. The receiver reads `handoff-read ASK_ID` and
records one explicit decision:

- `handoff-accept ASK_ID --revision REV --task TASK_ID --task-revision TASK_REV`
  accepts responsibility into a current canonical receiver task linked to the
  receiver's actual running turn.
- `handoff-decline ASK_ID --revision REV --reason TEXT` refuses responsibility.

The receiver must be serving the original ask or its acknowledged steering
input. It uses its own existing thread-ask grant. Receiving a scoped handoff
does not require permission to send a reverse ask, and does not expose the
source's general history. Acceptance neither completes a task nor approves an
external action or extends a budget. The source task stays canonical and open
until its own acceptance criteria are met.

Before a new decision, Core checks both task scope and revision, current grants,
conversation availability, the ask's lifetime, and owner Stop boundaries in
both threads. A revoked grant or changed source task cannot be accepted using
an old proposal. Exact repeated decisions return their immutable receipt;
different decisions cannot overwrite it.

## Retries and retargeting

Exact proposal retries, including retries from a later source turn, return the
original ask. At most one unanswered or accepted handoff can reserve a source
task revision. A declined proposal releases that reservation, so a fresh target
can be proposed without editing otherwise unchanged task content. The old
declined receipt remains available and exact retries still return it. The
database enforces this with a partial unique index. Changed work needs its own
current canonical revision; changing a request key cannot create a second
active handoff for the same task revision.

## Completion and a real later check

The work projection follows the accepted receiver task. It reports fulfilled
only when that canonical task is completed, and cancelled when the task is
cancelled. An ordinary answer never substitutes for either state. Reading the
projection does not schedule execution.

The existing ask answer can return once to the source. **A receiver task that
completes later does not automatically wake the source.** Handoff receipts
therefore report `completion_wake: "none"`. There is no fabricated event
dependency or implied cross-thread completion producer.

When the later result matters, the source records a meaningful timed fallback:

```text
thread_ask.py handoff-read ASK_ID --check-at 2030-01-15T14:00:00+00:00 --timezone UTC
```

Choose an actual future time within the existing ledger wait limit. This option
first reads the accepted handoff. It then uses the source's separately
provisioned ledger grant to inspect the source task and its stored dependencies.
It submits the existing `task.wait` through a revision-checked work commit, so
a concurrent change cannot replace a wait added since the read. Incomplete
dependency visibility refuses the check. It keeps any existing source wait
unchanged, skips a closed receiver task, and returns the actual continuation
receipt. `not_scheduled`
means no new wake was recorded, including when continuations are disabled or
access is refused. The helper never falls back to owner credentials or creates
another timer to bypass a refusal. Stop, pause and continuation budgets retain
their existing authority.

On that later turn, read the current canonical result. Do not repeat unchanged
checks in a loop. Continue independent permitted work, or remain quiet when
there is no useful next action. No handoff information needs a new web screen.

## HTTP surface

All paths are relative to `/api/v2/conversations/{source-or-receiver}` and use
only `X-Orkestr-Thread-Ask-Grant`. Mixed browser or owner authorization is refused.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/thread-asks/directory?limit=20&after=UUID` | Permission-filtered purpose page |
| GET | `/thread-asks/targets/{target}/work` | Bounded read-only work brief |
| POST | `/thread-asks` | Existing ask; optional `handoff` source pointers |
| GET | `/thread-asks/{ask}/handoff` | Current responsibility and canonical receiver state |
| POST | `/thread-asks/{ask}/handoff` | Revision-scoped explicit receiver decision |

The optional timed fallback uses the existing source ledger endpoints and its
separate `X-Orkestr-Agent-Timer-Grant`. It adds no handoff scheduling endpoint.
