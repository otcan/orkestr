# Operator alerts in Task Center

Open **Alerts** at `#ledger/alerts` from the Task Center. Firing alerts appear first. Each source and alert name has one card, with the most recently seen alerts shown first within each source. **Resolved (n)** starts collapsed. The Alerts view shows exact firing action-item, firing and resolved totals. Its snapshot updates through the live channel.

The **Needs you** tab at `#ledger` lists unresolved Task Ledger requests. Its Task Center counter and the global header badge add the exact count of firing warn or crit alerts marked as action items to the exact unresolved request count. Chat badges show their own unresolved request counts. The Task Center task total still counts tasks.

## API

`POST /api/v2/operator-alerts` takes one JSON object or a JSON array containing up to 50 events. Use one `Authorization: Bearer …` header with an active service credential issued for `purpose: "alerts"`. Issue it through `POST /api/v2/browser/service-credentials` with the owner's current password, browser session, Origin and CSRF token. Omit `conversation_scope`. The alert writer refuses cookies, agent grant headers, Origin and other credential purposes. The credential cannot exchange for a service-browser cookie or use Task Ledger routes.

```json
{
  "source": "example:dev",
  "name": "capacity",
  "event_id": "notice-123",
  "severity": "warn",
  "action_item": true,
  "case_id": "#C-4",
  "title": "Sample capacity warning",
  "what": "The example queue reached its limit.",
  "impact": "New sample jobs are waiting.",
  "action": "Check the queue workers.",
  "link": "https://example.invalid/alerts/capacity",
  "occurred_at": 1767225600000
}
```

The required fields are source, name, event ID, severity, action item and title. Severity is `info`, `warn`, `crit` or `ok`. Action item accepts a JSON boolean or the integer 0 or 1. The caller chooses this value for firing events. Core clears it for every `ok` event. Optional `occurred_at` and `first_seen` are epoch milliseconds. `occurred_at` defaults to Core's receipt time. Historical imports can set `first_seen` at or before that event. Links must be absolute HTTPS URLs without embedded credentials. Case references take the form `#C-4`.

| Field | UTF-8 bytes |
| --- | ---: |
| Source, event ID | 128 each |
| Name | 192 |
| Title | 256 |
| Case ID | 32 |
| What, impact, action | 512 each |
| Link | 1024 |

Text must fit on one line. The UI renders it as text. Each owner's last hour allows 1200 new events so an initial import of roughly 600 alerts leaves room for live traffic. An oversized batch or a batch that exceeds the rate limit commits nothing. Rate limiting returns HTTP 429. A successful response contains `accepted` and `duplicates`. Reuse the same event ID on retries for the same source and name.

Repeats increment the group's count. Severity can rise while the alert is firing. An `ok` event resolves it. A later firing event reopens it without resetting the count or first sighting. Older events may update the first sighting and count. The current state and description follow the latest event. A write prunes resolved rows older than 14 days. Each owner retains at most 2000 groups, keeping firing and newer rows first. Deduplication receipts retain the key digest and receipt time for 30 days, independently of displayed rows. Writes prune older receipts. Replaying a receipt after that window can count the event again or recreate a pruned group.

`GET /api/v2/operator-alerts` requires the owner's password-backed browser session. It returns up to 300 groups, firing before resolved and newest first in each state. The response includes `totals` (`firing_action`, `firing` and `resolved`) and `truncated`. The total counts cover all retained groups. The route is watchable on the browser's existing live channel, which invalidates the snapshot after a committed change.

## Producer and rollout

`v2/tools/orkestr-alerts-push` accepts JSON on stdin or a single alert via named arguments. Its pinned loopback client reads the protected `/etc/orkestr-services/operator-alerts/client.json` and the root-owned, mode-0600 `credential.json` in the same directory. The credential file contains only `service_token`. The client accepts only the configured Core peer and the alert POST. It sends once with a three-second network deadline.

The notify integration places its own best-effort handoff on a root-owned spool after delivery and retry bookkeeping. The systemd path and service in `v2/tools/operator-alerts` drain new jobs. The companion timer checks due retries every minute. A transport failure, HTTP 429 or a server error keeps the same payload and event IDs for retry with backoff from one to 30 minutes. Jobs expire after 24 hours or 64 attempts. Success, other 4xx responses and invalid jobs are terminal. Each failed attempt logs one line. Core has no authority over notify's delivery retry queue. The import CLI `v2/tools/orkestr-alerts-import-notify` reads currently firing warn and crit records from local notify state. It uses the event log to recover the first available sighting of each current incident and reuses stable event IDs between import and retry. Its `--dry-run` prints only the number of eligible alerts.

`0116_operator_alerts.sql` creates two new tables and indexes. `0117_operator_alert_credential.sql` preserves the coordinator checks from migration 0112 and resolves the effective `purpose` from the existing coordinator discriminator or the new conversation-free alerts discriminator. The adapter exchange still requires `purpose IS NULL`. The guarded inverse SQL lives in `v2/crates/store-sqlite/src/operator_alerts/rollback.rs`. Credential rollback requires zero alert-purpose credentials, including revoked ones. Storage rollback requires both alert tables to be empty. Roll out the checksums, guarded inverses and matching Core and UI through the release train.

The alert migrations follow cut retries (0113), Task Center enrollment (0114) and ledger goals (0115). The release candidate verifies that migration prefix. For an empty rollback, apply 0117 before 0116 in the same checked transaction.

| Migration | SQLx SHA-384 |
| --- | --- |
| `0116_operator_alerts.sql` | `14f64c657893d48cfe1059bedf88f52af5e6915a4cb39382c8b78c662805c70142f1a8ec61d0a4e5ffe264cfbbccfd0d` |
| `0117_operator_alert_credential.sql` | `756f057651450677047adfb50e72c67f581fdc57eda8e6dec19af94330b9e0e4a6792469fd47c7df4314db352018ae2f` |
