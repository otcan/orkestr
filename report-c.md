# Tasks lane PR C handoff

The task-detail API exposes the latest structured agent plan from the newest
linked run. It returns an optional `agent_plan` object with the stable shape
`{"provider":"codex","items":[{"text":"Review sample","status":"in_progress"}],"updated_ms":1767225600000}`.
The provider is `codex` or `claude`. Item statuses are `pending`,
`in_progress`, and `completed`. A snapshot can clear the plan with
`"items":[]`. A newer link to a run without a snapshot omits the field.
Link ordering is `linked_ms DESC, rowid DESC`. The detail endpoint is
owner-scoped and sends `Cache-Control: no-store`.

## Files

- `v2/provider-broker/{plan_projection,protocol,claude_protocol}.py` project
  whole Codex plan updates and Claude TodoWrite calls from correlated frames.
  Projection drops malformed or oversized lists, strips control characters,
  and redacts recognized credential formats. The bounds are 32 items,
  256 UTF-8 bytes per label, and 8 KiB for the compact UTF-8 JSON array.
  The broker fixtures cover tool-only and mixed frames, invalid snapshots,
  cancellation, identity fencing, and ordinary reply output.
- `v2/provider-broker/codex_bounded/configuration.py` adds the helper to
  the closed shared inventory. The source `codex-package.json`,
  `claude-package.json`, and `worker-package.json` carry the updated file
  hashes.
- `v2/crates/orkestr-runtime/src/{agent_plan.rs,broker/channel.rs,codex_rpc/turn.rs,claude_rpc.rs}`
  decode the closed typed lists. The Codex and Claude pumps, the
  `execution/plan_evidence.rs` helper, and `supervisor.rs` coalesce updates
  per run and keep the sequence across fallback turns. Normal writes are
  spaced by at least 250 ms and skip reply-progress steps. The pump makes a
  final attempt before appending a canonical terminal. Each write attempt
  has a 25 ms budget. A write that times out at terminal time can be lost. Plans
  do not create lifecycle observations, reply payloads, or ledger events.
- `v2/crates/store-sqlite/src/production_runtime/plan_evidence.rs` authenticates
  the execution admission and observed native identity, then upserts only
  a strictly newer `source_seq`. A deferred SQLite transaction yields to a
  concurrent writer. The ledger query reads only the newest linked run,
  scoped to the task's owner and conversation.
- `v2/crates/contracts/src/ledger/{plan,view}.rs`,
  `v2/apps/server/src/ledger_http.rs`, and
  `v2/apps/ui/src/{ledger_detail,task_center_rows}.rs` expose the field.
  Only the existing task-detail view displays the plan, using escaped text.
  Open details check for plan-only changes every five seconds.
  `docs/v2/task-ledger-architecture.md` documents the contract for downstream
  consumers.

## Migration and rollback

`v2/crates/store-sqlite/migrations/0122_ledger_run_plans.sql` is provisional.
Versions 0120 and 0121 belong to other lane changes. The coordinator should
reconcile migration order, rollback constants and SQLx version checks in
the tests when renumbering. The SQLx SHA-384 of the forward SQL in this
branch is
`46988931117f9e4d57c2cab42749cd88f3e93335eaacb8555248302ffae63bc214bf6299fb32bcae811f0a7ca6acf764`.

Forward DDL creates `ledger_run_plans` with columns `owner_id`, `run_id`,
`conversation_id`, `provider`, `items`, `updated_ms`, and `source_seq`.
The primary key is `(owner_id,run_id)`. There is a run foreign key and a
composite conversation/owner foreign key. Checks limit the provider,
require a JSON array of at most 32 entries and 8,192 bytes, and require a
positive source sequence. The migration adds only this table and its
implicit primary-key index.

```sql
CREATE TABLE ledger_run_plans (
 owner_id TEXT NOT NULL,
 run_id TEXT NOT NULL REFERENCES production_runs(id),
 conversation_id TEXT NOT NULL,
 provider TEXT NOT NULL CHECK(provider IN ('codex','claude')),
 items TEXT NOT NULL CHECK(
   length(CAST(items AS BLOB)) <= 8192
   AND json_valid(items) AND json_type(items) = 'array'
   AND json_array_length(items) <= 32
 ),
 updated_ms INTEGER NOT NULL,
 source_seq INTEGER NOT NULL CHECK(source_seq > 0),
 PRIMARY KEY(owner_id,run_id),
 FOREIGN KEY(conversation_id,owner_id) REFERENCES conversations(id,owner_id)
);
```

The DDL-only inverse is in `v2/crates/store-sqlite/src/ledger/rollback.rs`.
Verify the applied migration checksum and schema. In a single
`BEGIN IMMEDIATE` transaction, run `ROLLBACK_0122_CHECK` and proceed only
if the result is zero.

```sql
SELECT count(*) FROM ledger_run_plans;
-- Continue only when the count is zero.
DROP TABLE ledger_run_plans;
DELETE FROM _sqlx_migrations WHERE version=122;
```

The historical fixture down-step runs before 0119. The Rust migration test
applies the inverse, reopens the store, and compares SQLx's restored
checksum against the forward bytes. A populated plan table requires
compatible forward recovery or an authorized checkpoint.

## Release packaging

Build the selected service artifacts from the merge candidate using the
release packager. It derives the selected manifest inventory from the
shared `BROKER` list, so the regenerated artifact must include
`broker/plan_projection.py` along with the updated protocol modules.
Validate the generated closed manifest and update the release's selected
artifact manifest pins from that build. The three source JSON inventories
are already repinned here. Pair the new Codex broker with the updated
Runtime, since an older Runtime may refuse the new notification.

## Verification

- Source broker tests ran with `python3 -B` and
  `PYTHONDONTWRITEBYTECODE=1`. The 141-test selection reported 98 passed
  and 43 skipped. All three source package inventories matched their
  SHA-256 pins.
- Rust formatting, changed-crate check, and changed-crate Clippy
  `--all-targets -- -D warnings` passed. Cargo reported the existing
  future-compatibility warning for `proc-macro-error2`.
- Contracts and UI library tests passed (103 and 17 tests). The runtime
  library rerun used a disposable `ORKESTR_V2_HOME` and passed 305 tests,
  with six ignored and eight worker-sandbox cases outside that run. The
  initial run lacked the isolated fixture home required by process tests.
- The store plan selection and historical migration suite passed. They
  cover ordering, replay, writer contention, the latest-link tie break,
  delayed links, cross-owner reads and the guarded migration round trip.
- The runtime plan unit tests passed. The owned Codex broker fixture
  persisted a native-shaped snapshot before completion and preserved its
  usual reply payload. The older broker fixture completed without a plan.
  All 14 offline runtime tests passed, including the checked-in Codex and
  Claude stream replays.
- The OSS boundary check and Git whitespace checks passed.

Live native provider sessions, installed release artifacts, the browser
render suite, and the full workspace suite were outside local verification.
The native transport continues to enforce its existing frame limits.
