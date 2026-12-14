# Private Overlay

The public Orkestr repo is generic product code. Real operational configuration belongs in a private overlay directory.

Start Orkestr with:

```bash
ORKESTR_OVERLAY_DIR=/path/to/private-overlay npm start
```

The public repo may contain fake examples under `examples/`. It must not contain:

- real WhatsApp IDs
- private hostnames
- browser profiles
- OAuth tokens or client secrets
- business-specific prompts
- personal timers
- deployment files for a private host
- skill-only WhatsApp account sessions, tokens, pairing codes, and phone numbers

Minimum overlay file:

```json
{
  "name": "Private Orkestr",
  "connectors": {},
  "executors": {
    "default": "noop",
    "modules": []
  },
  "agents": [],
  "timers": []
}
```

The overlay is runtime input. Public code should add generic extension points when private use cases need new behavior.

## Host coordinator CLI

The coordinator commands require the effective host user `orkestr` and an
existing coordinator worker installation. Put its configuration in
`$ORKESTR_OVERLAY_DIR/coordinator.json`. Use the same paths and identifiers as
the installed worker and its handoff scripts. The example uses fictitious values.

```json
{
  "conversationId": "33333333-3333-4333-8333-333333333333",
  "workerDir": "/path/to/installed-worker",
  "stateDir": "/path/to/worker-state",
  "claudeJobId": "example-job",
  "claudeSessionId": "11111111-1111-4111-8111-111111111111"
}
```

`workerDir` contains `cutover-to-codex.sh` and `rollback-to-claude.sh`.
`stateDir` contains `coordinator.sqlite3` and the worker lock files.
Optional absolute paths include `attachmentFile` (defaults to
`/var/lib/orkestr-coordinator/coordinator-attached.json`), `claudeConfigDir`
(defaults to the effective user's `.claude`) and `codexHome` (defaults to
that user's `.codex`). The commands use the configured Claude job's
`jobs/<job-id>/tmp` directory for the two handoff cursors.

- `orkestr attach <number>` resolves the current V2 conversation before
  choosing a session. For an attached Codex coordinator the overlay
  `conversationId` must match that exact conversation. The saved session and
  live attachment must also agree. Pending work blocks interactive handoff.
  Use `--chat` to leave the worker running and read coordinator posts directly.
  The terminal respects the message receipt and never opens a second window
  for an input Core assigned to the coordinator. Terminal inputs do not
  provide ledger approval evidence.
- `orkestr coordinator watch` follows new Codex messages, tool names and turn
  outcomes in the saved session. It leaves the worker running. Incoming
  envelopes, tool arguments, results and model reasoning stay hidden.
  Press Ctrl-C to stop watching, then reopen after a session change.
- `orkestr coordinator status --json` reads the attachment and the worker
  database. The last reply is the most recent completed Codex outbox reply
  with receipts, even when Claude is selected.
- `orkestr attach --coordinator claude` opens the configured background job.
  `orkestr attach --coordinator codex` resumes the saved session with Orkestr
  posting in dry-run mode. The worker has no standalone park command, so the
  CLI uses `sudo -n systemctl stop orkestr-codex-coordinator.service` and holds
  the worker lock while Codex is open. It starts the service on exit,
  including on termination signals it can handle, if it was active before
  attach. The host owner needs permission for those systemd operations.
  Add `--read-only` to print the local transcript without pausing the worker.
- `orkestr coordinator switch codex|claude --dry-run` prints the plan and the
  drain check. For a live switch, `--yes` confirms you have let the incumbent
  finish, kept the Claude watcher stopped, and verified the handoff cursors
  reflect the last handled inputs. The CLI checks the watcher, cursor files,
  Codex queue and unsent parts, and Claude job idleness before a Claude to
  Codex handoff. The handoff scripts handle the transition itself.

The CLI appends action outcomes to `cli-audit.jsonl` in the worker state
directory, including dry runs. Status leaves the audit log untouched.

WhatsApp deployments that use more than one phone/account should keep the
routed account configuration in private env or secret-manager state and keep
skill-only account state outside `ORKESTR_WHATSAPP_ACCOUNT_IDS`. See
[WhatsApp Account Operations](whatsapp-account-operations.md).

Deployment-specific identifier lists also live in the overlay, never in this
repo (one entry per line, `#` comments):

- `oss-denylist.txt` (or `ORKESTR_OSS_PRIVATE_DENYLIST=<file>`): your own
  desktop/thread slugs, people, client names, and hosts. `npm run
  oss:boundary-check` fails on any match and reports only file, line, and entry
  number. Prefix an entry with `re:` to use a regular expression.
- `isolation-forbidden-names.txt` (or `ORKESTR_ISOLATION_FORBIDDEN_NAMES_FILE`):
  parent desktop/thread names that `npm run audit:isolation` must not find in
  an isolated demo instance. `ORKESTR_ISOLATION_FORBIDDEN_NAMES` (CSV) replaces
  both the file and the generic defaults.
