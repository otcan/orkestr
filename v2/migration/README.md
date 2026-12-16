# Inert migration tools

Python standard library only; no installation, Cargo or network required.
See `docs/v2/migration-audit/implementation.md` for the proposed adapter edge,
source mappings, executed evidence and exact Core dependencies.

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s v2/migration/tests -v
PYTHONDONTWRITEBYTECODE=1 python3 v2/migration/migrate.py validate v2/fixtures/migration-audit/snapshot-v1
```

Commands require explicit paths:

- `validate SNAPSHOT_DIRECTORY`: manifest, record and artifact validation.
- `plan SNAPSHOT_DIRECTORY PRIVATE_LEDGER_FILE`: locked, atomic inert planning;
  reruns deduplicate and changed identities quarantine. Never applies to Core.
- `bundle-export SOURCE_DIRECTORY FRESH_DIRECTORY`: validated inert bundle copy.
- `bundle-restore SOURCE_DIRECTORY FRESH_DIRECTORY`: same fresh-copy boundary.
- `ledger-export LEDGER_FILE FRESH_ARCHIVE_FILE`: self-digested ledger recovery.
- `ledger-restore ARCHIVE_FILE FRESH_LEDGER_FILE`: fresh inert ledger recovery.

Create private output parents yourself. No home discovery, live database access,
credential transfer, runtime admission, effect dispatch or product restore is
implemented. Runs/timers/routes/approvals remain PAUSED plan entries. Unknown or
conflicting records retain exact source evidence and quarantine reasons. Structural
exclusions are not a secret scanner. Producer consistency receipts are not verified
by contacting a source; real snapshot/export/apply requires Core's reviewed ports.

## Thread-autonomy preservation audit

`migrate.py autonomy-snapshot COPIED_DATABASE FRESH_AUDIT_FILE --source-revision FULL_COMMIT`
reads one explicit Core SQLite copy using `mode=ro`, `query_only`, and one read
transaction. `autonomy-compare BEFORE_AUDIT AFTER_AUDIT FRESH_REPORT` compares
canonical identities, revisions, control state, limits, pauses, Stop boundaries,
timer histories, requests/responses, and queued/running work. Use
`--mode rollback --rollback-target VERSION` to inspect an independently prepared
older-schema copy. No command applies migrations, changes a database, performs
cutover, or grants rollback permission. Known schema versions are 0129 through
0134; migration checksums must match the reviewed source. Reports are private
0600 files; stdout contains counts only. Exit 3 means differences need review.

See [the operator runbook](../../docs/v2/thread-autonomy-audit.md) for the snapshot
boundary, read-only shadow procedure, preservation criteria and limitations.

## Per-thread history moves

`thread_history.py` is the separate, explicitly writing workflow for moving one
V1 thread's history into a V2 conversation as archived history and for rolling
V2-era messages back onto the V1 thread. Dry-run is the default; `--apply` is
required to write. See `docs/v2/thread-history-import.md` for semantics and
operator commands. Tests use synthetic homes only:

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s v2/migration/tests -v
python3 -B v2/acceptance/thread_history_e2e.py PATH/TO/orkestr-v2-server
```

## Worker sub-threads

`thread_workers.py` maps a moved parent's V1 worker sub-threads onto the
parent's V2 conversation (archived history, finish in V1 or recreate in V2,
single-writer worktree transfer). Dry-run by default; see
`docs/v2/conversation-resources.md`.

## Unattended credentials

Remote commands in `thread_history.py`, `thread_timers.py` (including calendar
commands) and `thread_workers.py` accept a private 0600 `{service_token}` file
through `--credentials-file`. Service mode additionally requires
`--expected-owner OWNER_UUID --expected-source FULL_DEPLOYED_COMMIT`, the
Root-published `--peer-descriptor` path, an HTTP loopback `--v2-url`, and the
correct public `--origin`. Run the pinned scripts
with `PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B`.

The shared service client verifies the actual connected Core process and exact
server build before exchanging the key, checks the owner, rechecks the peer and
session/build before mutations, sends CSRF headers
for writes, and logs out on close. It never falls back to human credentials on a
service failure or retries an uncertain write. Legacy `{username,password}`
files remain accepted. Provisioning and live migration are separate steps; see
[credential lifecycle](../../docs/v2/owner-credential-lifecycle.md).
