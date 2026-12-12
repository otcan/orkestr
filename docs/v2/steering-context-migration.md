# Steering context offset migration

Migration 0126 widens only `production_steering.written_bytes` from 65,536 to 98,305
bytes. The larger value records transport progress for a validated native work
context frame of up to 98,304 bytes plus its newline delimiter. It does not change
owner input limits or grant new authority.
Migration 0034 remains unchanged.

The forward migration copies every steering column and its original rowid,
including negative rowids and gaps. It preserves the foreign keys, uniqueness
constraints, state and hash checks, and the partial unique
`production_steering_one_pending` index. It does not rebuild or modify
`production_steering_turns` or any other existing table.

## Protected inverse

The release operator must stop writers and perform all checks and the inverse
inside one `BEGIN IMMEDIATE` transaction. Verify migration 126 is the latest
successful migration, its stored SQLx checksum matches the compiled migration,
and the table and index schema match that migration. Undo any later migration
first. The expected SHA-384 is:

```
3e9b2998c8c6841864856038c229739b71698c5c48c9b23385ffb77c77b9a329fdf7dfe767e62f80fde69615a9e8a314
```

`steering_rollback::ROLLBACK_0126_CHECK` must return zero. Any recorded offset over
65,536 bytes requires a forward repair. Do not truncate offsets or delete rows to
make this check pass.

Only then execute `steering_rollback::ROLLBACK_0126_DDL`, backed by
`src/steering_context_down.sql`. It first validates and copies every row and
rowid into a temporary backup with the original bound. It then recreates
`production_steering` and its pending index with the exact original migration
0034 SQL, copies the rows and rowids back, and removes the backup and only
migration 126's SQLx history entry. It does not rename the backup into place:
SQLite would quote the renamed table's schema SQL, which historical preflight
correctly rejects. The original CHECK independently rejects an oversized copy
before the source table is dropped. Verify row identity, exact raw table/index
SQL and `PRAGMA foreign_key_check` before committing. Roll back the whole
transaction on any failure.

The test-only `downgrade_steering_context_limit` verifies the version, checksum
and oversized-row guard. Historical fixtures call it before migration 0125's
inverse. Production code exposes only the guard and DDL; it never invokes a
downgrade automatically.
