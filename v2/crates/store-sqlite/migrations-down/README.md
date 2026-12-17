# Reviewed SQLite down steps

Starting with migration **0136**, submit these files together in the migration PR.
The `first-source-version` file sets this cutoff for both lint and the release train.

| Path under `crates/store-sqlite/` | Contents |
| --- | --- |
| `migrations/NNNN_name.sql` | Forward migration consumed by SQLx |
| `migrations-down/NNNN_name.down.sql` | Reviewed inverse DDL in execution order |
| `migrations-down/NNNN_name.sha384` | Generated lowercase SHA-384 of the exact forward file bytes, followed by LF |
| `migrations-down/NNNN_name.guards.json` | Rollback preconditions, required for new tables or columns |

Run these commands from the repository root after writing the inverse.

```sh
python3 -B -I -S v2/tools/migration_pins.py generate NNNN_name.sql
python3 -B -I -S v2/tools/migration_pins.py check
```

The generator writes one pin per migration and prints the generated pin table
as JSON. Regenerate after every forward edit, including whitespace or newline
changes. Keep all companions out of the SQLx migrations directory. The existing
V2 lint job requires a matching inverse and pin from 0136 onward and warns about
missing companions for earlier versions. Lint uses the train's parser and
rehearses the exact schema round trip against the preceding migrations.

Write an exact SQL inverse using persistent SQLite DDL. Keep data changes,
transaction control, PRAGMAs and attachment commands out of both directions.
For a down step that drops newly created tables, drop children before their
parents and name every new table in `must_be_empty`. List each nullable added
column as a `[table, column]` pair in `must_be_null`. Use `zero_use` for
read-only SELECTs that return a row when existing history makes rollback unsafe.
Omit unused keys. The sidecar may be omitted when all three lists would be empty.

```json
{
  "must_be_empty": ["example_child", "example_parent"],
  "must_be_null": [["existing_table", "example_column"]],
  "zero_use": ["SELECT 1 FROM history WHERE kind = 'example_used' LIMIT 1"]
}
```

Use lowercase unquoted identifiers for guarded tables and columns. For the
initial release-train reader, create tables with ordinary `CREATE TABLE`, add
columns with `ALTER TABLE ... ADD [COLUMN]`, and use exact `DROP TABLE` and
`ALTER TABLE ... DROP COLUMN` inverses for those additions. Indexes, views and
triggers may have reviewed CREATE/DROP inverses. A migration needing a rebuild
or data rewrite requires explicit rollback review and release handling.

A human reviews both directions and the guards, including where the application
records use of the new feature. The checksum proves byte identity. The release
train separately verifies rollback safety against the checkpoint and live
database. The worked [0128 fixture](
../../../tools/tests/fixtures/migration_pins/0128_ledger_run_plans.down.sql)
uses an empty-table guard and stays outside the release inventory.
