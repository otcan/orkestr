# Thread-autonomy preservation audit

This is an offline, read-only evidence tool for the thread-based work contract
and lighter Task Center. It extends `v2/migration/migrate.py`; it does not add a
scheduler, dispatcher, migration writer, or management interface.

## What it proves

Each audit reads an explicitly supplied Core SQLite copy in one read transaction
with `mode=ro` and `PRAGMA query_only=ON`. It verifies the complete successful
SQLx migration history and SHA-384 checksums against this checkout, checks foreign
keys, and fingerprints canonical rows and schema objects. Supported schema heads
are 0129 through 0134, including the existing version-number gaps.

The private artifact keeps exact canonical IDs, revisions, statuses, numeric
limits, pause times, Stop cuts, timer generations, source/delivery identities,
and queue/run associations. Free text, structured goal/result records, and
credential values are fingerprinted instead of copied. Continuous usage is the
existing lifetime count of distinct admitted planning/execution continuations;
policy edits and replacement tasks do not reset it.

Open requests, pending/conflicting responses, waiting dependencies, unresolved
turns and goal iterations, queued inputs/windows, running work and unreturned
thread asks remain explicit unresolved records. An unresolved record is retained
evidence, not a new task, a completion decision, or an approval request. A paused
task or a held input stays in its recorded state.

An unchanged comparison means these inspected records were preserved between
the two copies. It does not prove provider behavior, external effect delivery,
transport-database state, deployment readiness, or owner authorization. The
source commit is an explicit operator assertion, not a detected running build.
Every report sets `dispatch_allowed`, `rollback_authorized`, and
`live_cutover_proven` to false.

## Prepare the boundary

Use the release train's existing snapshot/quiescence procedure and retain its
private operator receipt. Use SQLite's consistent backup API or another reviewed
database-aware snapshot process. Do not copy only a live main database file while
WAL writes continue. The audit never creates a database backup or contacts Core.

Keep source copies and outputs outside the public repository in a private
directory. Supply absolute paths without symlink aliases. Output parents must
already exist. Output files are fresh, atomically written, mode 0600 artifacts;
the tool refuses to overwrite them. A report is not an encrypted backup. The
64 MiB artifact limit fails explicitly rather than dropping history.

Use the exact reviewed source checkout with all expected migration files. Verify
the deployed commit separately through the release workflow. Protect the copied
database and preserve the original backup before any other tool transforms a
scratch copy.

## Shadow comparison

Take a baseline copy, run the intended read-only shadow or catch-up inspection
through the authorized environment, then take a second consistent copy. Keep
unrelated writers quiescent if the intended assertion is zero mutation. If work
continues between copies, legitimate changes will appear and require review.

```sh
python3 -B v2/migration/migrate.py autonomy-snapshot \
  /private/audit/before.sqlite /private/audit/before.json \
  --source-revision 1111111111111111111111111111111111111111
python3 -B v2/migration/migrate.py autonomy-snapshot \
  /private/audit/after.sqlite /private/audit/after.json \
  --source-revision 2222222222222222222222222222222222222222
python3 -B v2/migration/migrate.py autonomy-compare \
  /private/audit/before.json /private/audit/after.json \
  /private/audit/shadow-report.json
```

The commits above are placeholders. Stdout contains counts and snapshot IDs,
without thread IDs, message text, or file paths. The private comparison names
the exact row identities and changed columns. Exit 0 means no unexplained
canonical difference; exit 3 means review is required; exit 2 means the audit
could not establish a valid comparison.

Changes to enrollment, request/response identity, approval state, action digest,
task revision/control, allowance/usage, Stop holds, timer generation/cadence,
or queue/run state are never silently classified as harmless migration work.
New nonempty tables, removed history, and changed opaque payload fingerprints
also require review. The tool does not resolve these differences itself.

## Rollback comparison

Use the central guarded rollback tooling to prepare a separate disposable copy,
only when that tool's exact checksum/schema checks and zero-loss guards permit
the operation. This audit does not run or replace those guards. Keep the current
source copy, every canonical history row, and the original backup intact.

Snapshot the independently prepared older-schema copy, then compare it against
the current-schema snapshot:

```sh
python3 -B v2/migration/migrate.py autonomy-snapshot \
  /private/audit/rollback-copy.sqlite /private/audit/rollback.json \
  --source-revision 1111111111111111111111111111111111111111
python3 -B v2/migration/migrate.py autonomy-compare \
  /private/audit/after.json /private/audit/rollback.json \
  /private/audit/rollback-report.json --mode rollback --rollback-target 129
```

The target must equal the older copy's actual migration head. Known additive
empty tables, unused nullable presentation columns, the three work-read indexes,
and the versioned timer-instruction foreign-key definition are reported as
schema changes. Their before/after schema-object fingerprints stay in the report
for the guarded rollback's separate exact-schema verification. Occupied removed
tables or non-null removed columns are data loss and keep the comparison failed.
Existing rows and canonical unresolved history must remain identical.

Never delete a request, held result, timer supersession, handoff, or work-contract
record to make a rollback comparison pass. Preserve the current database and use
the release workflow's recovery decision when the target cannot retain it.

## Executable fixture evidence and remaining live gate

```sh
python3 -B -m unittest discover -s v2/migration/tests -p test_autonomy_audit.py -v
```

Tests use real repository migrations and synthetic SQLite records: an open exact
approval with its publication receipt, a paused task, cap 7 with 2 lifetime wakes,
a Stop-held timer occurrence, queued work, and a running provider row. They check
read-only bytes, stable identities, preservation through additive schema changes,
used-metadata loss refusal, changed authority/control state, checksum failures,
private output, and tamper detection. They do not execute a live cutover or prove
protected operator access. Live acceptance remains outstanding until an operator
records the authorized environment's snapshot, guarded rollback and release
evidence through the existing release train.
