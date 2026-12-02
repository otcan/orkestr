# Runtime offline slice (candidate, not M1 acceptance)

The `orkestr-runtime` crate is a test-fixture adapter and bounded supervisor
boundary. It has no database, external effect dispatcher, authentication,
credentials, inference or fallback provider selection. `FakeProvider` requires
explicit fixture selection and labels itself synthetic. It is not a production
runtime. Provider completion proposes evidence; it cannot mark a task succeeded.

## Verification

From the repository root, use the assigned host cargo wrapper and lane-specific
`CARGO_TARGET_DIR` and `ORKESTR_V2_HOME`:

```sh
$V2_CARGO test --manifest-path v2/Cargo.toml -p orkestr-runtime
$V2_CARGO clippy --manifest-path v2/Cargo.toml -p orkestr-runtime --all-targets -- -D warnings
$V2_CARGO fmt --manifest-path v2/Cargo.toml -p orkestr-runtime -- --check
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s v2/tools/tests -v
python3 v2/tools/probe_codex.py --scratch-parent "$ORKESTR_V2_HOME/probes"
```

Local run on 2026-10-18: 12 tests passed, zero ignored; crate clippy passed.
Tests cover explicit fixture selection, independent fast/deep/worker progress,
exclusive native session use, stale generation rejection, bounded queues,
stop priority, unsupported operations, protocol identity/status validation,
admission before provider start, explicit started evidence and cancellation
fence before interruption. Ordering tests use a spy, not a durable store.

Four additional Python tests pass with all subprocess calls mocked: the probe
sends only initialize, excludes credential variables and existing profile paths,
refuses version mismatch before launch, kills/reaps its child on timeout, and
does not print raw metadata or RPC errors. These tests launch no provider and
add no Cargo dependencies. They do not change the provider evidence level.

Codex 0.163.0: isolated stdio `initialize` RPC returned successfully. Printed
only version, success and response field names (`codexHome`, `platformFamily`,
`platformOs`, `userAgent`); actual paths and user agent are not retained here.
The probe sends only initialize, then EOF, with fresh temporary HOME/CODEX_HOME
and no inherited credential variables. No thread, turn, auth or model request.
Reference: [official app-server protocol](https://developers.openai.com/codex/app-server/).
Installed behavior takes precedence over newer documentation.

Codex 0.173.0 (2026-12-02, pinned upgrade): `probe_codex.py` behaviour is
unchanged (initialize returns the same four field names). The app-server JSON
schemas of 0.163.0 and 0.173.0 (`codex app-server generate-json-schema`) were
compared: no method, notification, server request or definition was removed.
The request shapes the runtime and broker send (initialize, thread
start/resume, turn start/steer/interrupt), their response and notification
envelopes, `TurnError`, agent-message deltas and dynamic tool calls are
unchanged. `ThreadItem`, which turn responses and item and turn notifications
embed, gained additive fields: optional timing and, on agent messages, a
`moderation` instruction. Other changes are additive as well:
`ItemCompleted.contentTokenCount`, account `userId`, two new `PlanType` values
in rate-limit updates (not parsed), new typed error kinds and UI-only methods.
A completed final answer whose `moderation.display.mode` is `hide` or `block`
(or whose instruction is malformed or missing while `moderated` is true) must
not be shown: the broker drops that item and ends the turn `failed` with the
closed class `policy`. Runtime records `FailedWith(Policy)`, and the adapter
sends its provider-policy notice in the chat's language, so the owner sees why
there is no answer and can resend. Codex sends `item/started` before any delta,
and with that lifecycle Runtime delivers an answer only from its completed
item, so no streamed text of such an answer becomes a message.
One authenticated exchange in the runtime's frame shapes (initialize,
`model/list`, an ephemeral `thread/start`, one `turn/start` on `gpt-6.2-sol`)
ended `turn/completed` with status `completed`. Every name in `FAST_DISABLED_FEATURES` and
`HOST_DISABLED_FEATURES` is still accepted; `worktrees` is now a removed
compatibility flag without effect (its worktree tools are TUI dynamic tools
the broker never registers). Unlike 0.163.0, 0.173.0 can drop the
initialize reply when stdin closes while that request is in flight (1 of 10
runs), so the probe retries only that case, up to three times, each in a
fresh child with the same bounds; the broker keeps stdin open for the whole
session.

Claude Code 2.1.295: version/help only, with `CLAUDE_CONFIG_DIR` unset. Help
advertises stream-json input/output, resume, session ID and fork support.
No structured process, inference, account or auth check was attempted.

Both JSONL fixture sets contain invented IDs and synthetic output. Codex shapes
follow documented notifications; Claude shapes are candidate fixtures, not a
captured or verified live exchange. Neither fixture is proof of compatibility.

## Pending gates

- Move provisional runtime ports into shared application/contracts after core
  agreement, using canonical typed IDs and owner/scope authorization.
- Implement session/run admission, fence checks and recovery in core's one
  authoritative SQLite store. No runtime-owned persistence is supplied.
- Connect the supervisor to the API/inbox. A stalled fake turn test proves only
  adapter independence, not durable ingress latency or the 30-second UI scenario.
- Verify restart/process failure, idempotent completion, lost-session handling,
  effect quarantine and durable evidence through independent acceptance tests.
- Real subscription-backed Codex/Claude turns, persistent fast/deep sessions,
  resume/fork, containment and actual cancellation remain unverified.

Unsupported resume/fork/steer return a typed blocker. `cancel` persists the
store fence before requesting interruption; interruption failure leaves a
request, never a false confirmation. Exact-head CI and independent review must
be attached to the PR before integration. This document does not claim the
runtime slice, M1 or the Rust rewrite is complete.

## Independent source review follow-up

The source-only review of initial head `0a68f50a` found two P2 races.
The candidate fix preserves queued Completed/Failed/Lost evidence when interrupt
arrives afterward: interruption returns Busy (unconfirmed), and evidence retains
its original admission/generation. No confirmed stop is fabricated.

Supervisor steps now take a caller-retained `PendingObservation`. A non-stale
store error retains the same event under the same admission for retry; success
clears it and a store StaleLease refusal explicitly discards it. A different
admission cannot relabel the retained observation. This is one volatile pending
event per supervised run, not a durable buffer or process-recovery solution.
Core's shared observation port must supply stable event keys/digest replay
checks and typed Unavailable/Fenced errors on migration.

Four regression tests were added: terminal-before-newer-cancel race, fail-once
terminal record retry, explicit stale discard, and no relabeling on retry. The
terminal cases cover Completed, Failed and Lost. Rust formatting passes. The
regression test command via v2-cargo with --locked stopped before compile because
this lane awaits the coordinator-owned lockfile. These new Rust tests are pending,
not passing acceptance. Formal review still needs a distinct reviewer identity;
the shared PR-owning account cannot formally approve its own PR.


Shared-port migration checkpoint:

- Consumed the coordinator combined candidate `aec7475b` by non-force merge.
  At that exact head, the offline locked runtime command passed 16 tests
  (10 protocol/fake, 3 ordering, 3 retry). These are not store durability tests.
- Imported core provider-event additions from `e2de7312` and replaced the
  provisional synchronous store with native asynchronous `RuntimeStore` calls.
  Runtime uses shared UUID IDs and separate lease/fence generations. Provider
  traits, parser and fake remain runtime-owned; no persistence adapter was added.
- Cancellation carries a distinct interrupt-control envelope and returns the
  persisted cancellation receipt even when interruption fails. Its new fence
  cannot become execution admission. Refused stale/fenced observations are held
  for explicit reconciliation rather than retried as newly authorized events.
- The migrated tests use ready-future spies, stable sequence/payload retries and
  typed `Unavailable`/`Fenced`/`StaleLease` errors. They remain unexecuted pending
  the coordinator-owned dependency lock update. No live inference was run.

Canonical port v1 supersedes the v0 migration above:

- Consumed core `d4cf693435378ed232d97df60727ea6e54d9b90b` and switched the
  runtime to contracts-owned `RunAdmission`, `ObservationKind` and
  `ProviderObservation`, u64 lease/dispatch authority and admission purpose.
- The start helper validates the store-returned role against the requested role
  and does not dispatch ANY provider turn until core specifies a fresh/replay
  dispatch disposition. It returns `DispatchUnconfirmed` for otherwise valid
  admission. Identical replay is not permission to start another turn.
- Cancellation uses only the core cancellation-acknowledgement token. The fake
  rejects this token on start, preserves already queued terminal evidence, and
  acknowledges Stopped only under the cancellation identity after interruption.
- Pending observations preserve their exact key and body across Unavailable.
  Keys include run, attempt, generation and local sequence. Stale/expired/owner
  refusals latch reconciliation without repolling; this remains volatile state.
- The 19 migrated tests (11 fake/parser, 5 ordering/dispatch, 3 retry) are defined
  but uncompiled pending the coordinator lock. The test-only ready-future store
  spy returns Unavailable for every unimplemented operation. Its async-trait
  dev dependency uses core's exact 0.1.89; no Tokio/executor dependency is added.
- No SQL adapter, production fallback store, real provider command or inferred
  cancellation/recovery acceptance is introduced. Earlier aec7475b tests do not
  establish correctness of this v1 migration.
