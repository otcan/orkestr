# PR #819 review fixes

- WhatsApp task commands consume the source message in the same transaction as the task command. A repeat of the same command returns the receipt. A different command ID for a consumed source returns `ledger_source_already_used`. The reply binder leaves exact task commands for this route, which writes the `none` binding.
- Owner edits use the Task Center projection to recognize a round-tripped status. Timed pauses and dependency waits survive ordinary edits. Web edits admit pending continuations or wake the inbox for retired inputs only when the corresponding status transition applies.
- Intake accepts one registration confirmation anywhere in the own-reply quote. Without a quote, it looks through the parts of the latest accepted Deep reply before the owner input. It accepts repeated provider snapshots of the same confirmation, and a later Fast reply cannot hide it. Intake domain refusals roll back the Ledger work in a savepoint and preserve the owner message. The agent instructions put the confirmation on the first reply line.
- Agents can unlink their own message links. Owner-set goal links and owner, intake, and automatic message links are protected. Previously stored reserved task keys still take the idempotent path, and new plain task creates cannot use the reserved prefixes.
- The Task Center uses the shared conversation visibility check and batches goal and message link reads. It puts a task with a cross-conversation goal link in **No goal**. Each page retains the full goal group list, including empty groups. The message link cap sets the row's truncation flag independently of the page's flag.

## Migration and down-step

The bytes of `0121_ledger_task_links.sql` match the pre-fix branch. The SHA-384 remains `60e563151ced239df89992b318b92f28d42f6a1641a55bb9fbbfc206547f9795b8a3171ce34d847b13fa60b7f1a0a4c1`. The external checksum pin needs no update. Version 0120 remains reserved for PR #814.

`ROLLBACK_0121_CHECK` now counts owner-created tasks, tasks with `auto:`, `intake:` or `owner:` keys, and initial and repeat automatic-registration receipts stored as `task.create`, in addition to the existing link, event, and receipt checks. The sum is a zero/nonzero guard and may count multiple records for one action. `ROLLBACK_0121_DDL` still drops the two task relationship tables. The checksum and zero-row check are required before the down-step.

## Verification

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` and `git diff --check` | Passed |
| `cargo test --offline --locked -p orkestr-v2-store-sqlite --lib ledger:: -- --test-threads=4` | 207 passed. The same filter passed again on the final store test binary. |
| `cargo test --offline --locked -p orkestr-v2-store-sqlite --lib task_registration -- --test-threads=4` | 14 passed |
| `cargo test --offline --locked -p orkestr-v2-server --lib task_registration` | 2 passed |
| `cargo test --offline --locked -p orkestr-v2-server --lib task_center` | 7 passed |
| `cargo test --offline --locked -p orkestr-v2-contracts --features uuid/v4` | 107 passed, including both legacy JSON fixtures |
| `cargo test --offline --locked -p orkestr-runtime --lib execution::house_rules` | 11 passed |
| Clippy with `--all-targets --features uuid/v4 -- -D warnings` for the four changed Rust crates | Passed |
| `python3 -B -m unittest discover -s v2/tools/tests` | 166 passed, including the 33 ledger tool tests |

Rust commands used the shared target, disabled incremental compilation, and ran at the requested CPU and I/O priorities. The supplied shim expects the Cargo executable as its first argument. Checks used the installed Cargo proxy with the requested PATH, including a final format check through the shim. Store and server tests used fresh fixture homes. The standalone contracts suite needed `uuid/v4` for existing tests that generate UUIDs.
