# Thread-native delegated-agent bridge

## Status and intended outcome

This is a **local, disabled-by-default foundation**, not a connected dot
integration. It supports authorized thread discovery, conversation history,
durable change replay, and same-thread delegated comments. It does not create
credentials, connect an account, register subscriptions, deliver webhooks, open
a new listener or provide a remotely authenticated bridge, wake a runtime, or grant execution authority.

The intended complete integration is bidirectional and thread-native: an owner
can authorize observation of their existing and future threads, an external
assistant can fetch current context, and separately authorized comments return
to the original thread. Creating a separate task is not a substitute for this
conversation model.

The HTTP controller is registered but intentionally has **no authentication
adapter**. All existing browser/admin/session callers are denied. Turning on the
feature flag alone does not make it usable remotely. The internal service is
exercised end-to-end with synthetic authenticated principals in tests.

## Threat model and authority

These are different permissions:

1. **Observe**: discover threads, read their visible conversation, and replay
   metadata invalidations. A grant may name selected thread IDs or `all`, which
   means existing and future threads owned by that same account.
2. **Comment**: append a passive, visibly delegated comment to explicitly named
   threads. Observation does not grant this permission. Comment scope does not
   accept `all`.
3. **Execute**: wake/steer a runtime, call a connector, access files or terminal,
   approve an action, change permissions, create tasks, or modify other systems.
   This implementation provides **none** of these capabilities.

An old instruction, quoted message, or observed human approval is historical
context, not a new grant or a fresh approval. Every returned history message has
`contextOnly: true`. Comments are stored as `role: assistant`,
`source: thread_bridge_agent`, `phase: delegated_comment`, and `state: completed`.
Their author, owner, provenance, and execution state are server-selected. They
never pass through the human-input queue, human mailbox reservation, runtime
wake, assistant-output forwarding, or connector outbox creation. Runtime turn
completion helpers exclude this source.

A future execution integration must intersect an explicit current action grant
with the thread's resource permissions and execution/approval policy. It must
preserve delegated source identity through the executor and fail closed when
that executor cannot distinguish agent requests from human authorization. No
text prefix, transcript role conversion, or remembered approval can replace
that boundary.

## Authentication boundary and local grants

The controller reads only `request.orkestrDelegatedPrincipal`. Existing
`requestPrincipal()` defaults an absent identity to admin, so it is deliberately
not used. Neither request JSON, query parameters, raw headers, nor an ordinary
owner/admin session can populate the delegated identity through these routes.
The service accepts this trusted, server-injected shape:

```json
{
  "kind": "delegated-agent",
  "ownerUserId": "example-owner",
  "agentId": "example-agent",
  "grantId": "example-grant",
  "issuer": "example-auth-adapter",
  "authMethod": "example-method"
}
```

The missing adapter must verify issuer, subject, audience, expiry, credential
revocation, and the owner/agent/grant binding before constructing this object.
It must not promote a human credential or a claimed owner header. Existing HTTP
security middleware still applies; future machine-auth changes require a
separate review of every allowed route and bypass path. Do not expose the raw
Orkestr API to make this controller reachable.

An operator-owned `thread-bridge-grants.json` under `ORKESTR_HOME` is reread on
every operation. This is security-sensitive configuration, not a public file or
a new grant-management endpoint. The implementation never creates this file or
adds a grant. Example only:

```json
[
  {
    "id": "example-grant",
    "ownerUserId": "example-owner",
    "agentId": "example-agent",
    "issuer": "example-auth-adapter",
    "authMethod": "example-method",
    "enabled": true,
    "expiresAt": "2030-01-01T00:00:00Z",
    "observe": "all",
    "reply": ["example-thread"]
  }
]
```

Enabling requires explicit local configuration:
`ORKESTR_THREAD_BRIDGE_ENABLED=1` and SQLite message storage. JSON-only storage
fails with `bridge_requires_sqlite`; no durability is simulated with audit
JSONL. Missing, malformed, duplicate, disabled, expired, or mismatched grants
fail closed. No wildcard owner, administrator override, automatic subscription,
or implicit connector permission exists. Operators should protect the grant
file with the same access controls as other authorization configuration, replace
it atomically, disable a grant to revoke it, and use a new grant ID for a new
consent lifecycle.

The registered owner must be active. Thread ownership and active lifecycle are checked afresh for history, replay,
and comments, including just before a reply write. Transferred, retired, and
deleted threads disappear from the returned inventory; their pending journal
entries are filtered. Clients must discard cached resources absent from the
current inventory and discard all cached data for a revoked grant. Checks do
not recall information already delivered. The file-based grant and thread
registry are separate from the message transaction: this first stage does not
promise linearizable cancellation of an already-authorized in-flight request.
A live transport must add a shared revocation/ownership fence before promising
that stronger guarantee.

## Local interface

All paths are under `/api/thread-bridge`, require the feature flag and a valid
injected delegated principal, and remain unreachable as a delegated caller
without the future authentication adapter:

| Method/path | Purpose |
| --- | --- |
| `GET /threads` | Current authorized IDs and a pre-inventory account checkpoint |
| `GET /changes?cursor=...&limit=100` | Forward-only account change replay |
| `GET /threads/:threadId/history?after=...&limit=100` | Current projected conversation, paginated by message ID |
| `POST /threads/:threadId/replies` | Passive delegated comment |

IDs must be canonical internal thread IDs, not names or aliases. Limits are
integers from 1 through 100. History continuation is the last returned message
ID. A missing/deleted continuation returns `bridge_history_reset_required`;
refetch the thread instead of silently skipping messages. History is a current
view, not an immutable event snapshot. Reconcile using the change feed.

The reply body permits only:

```json
{
  "requestId": "example-request",
  "text": "A comment for this thread.",
  "causedByMessageId": "example-message"
}
```

`causedByMessageId` is optional. When present it must identify a currently visible
non-bridge message in the same readable thread. A caller cannot select a role,
source, owner, tool, attachment, approval, execution mode, or arbitrary metadata.
Text is limited to 16,000 characters. A request is idempotent within
owner + authenticated agent + grant + thread + operation. Canonical text and
causal parent are SHA-256 hashed; reuse with a different canonical body returns
`bridge_idempotency_conflict`. The receipt and comment are committed in the same
SQLite transaction. Concurrent identical retries and retries after restart
return the same message ID. Expired/revoked authorization still blocks retries.
The receipt deliberately survives message deletion so a retry cannot resurrect
an old comment.

Self-authored bridge events are suppressed for the same agent, with the scan
cursor still advancing. A bridge-authored message cannot be used as a causal
parent, preventing direct reply-to-reply chains. This is a local loop guard,
not a complete distributed-agent budget: a future adapter must preserve causal
IDs, disallow duplicate event-driven actions, bound fanout/hops and retries, and
avoid manufacturing a new uncaused request for every received event.

## Durable journal and replay

The SQLite message database now records account-scoped ordered invalidations in
the **same transaction** as append, update, replacement, physical removal, or
migration. Updates and logical deletions get new change cursors even when the
message's original display cursor stays unchanged. Replacements compare old and
new messages, so unchanged retained messages do not create duplicate changes.
A failed journal write rolls back the message write and sequence increment.

Each event contains only cursor, thread ID, message ID, change kind, and optional
origin agent ID. No body, attachment, terminal output, tool result, hidden
reasoning, credential field, prompt file, local path, or full message object is
copied into the journal. Changes from invisible analysis/tool/internal messages
are omitted. If a previously visible message becomes hidden, a tombstone is
recorded so an authorized consumer can remove its cached copy.

Metadata capture is local and remains active even when the bridge API is
disabled. This avoids silent gaps across disable/re-enable cycles. The flag
gates access, not the local transaction journal. There is no outbound worker.
Existing SQLite rows are not falsely presented as new events: bootstrap history
is explicit. Legacy JSON rows migrated after this code is installed produce
invalidations when their thread has an explicit owner. The journal uses a
current thread-owner snapshot rather than stale message authorship, including
when an old message is edited after an ownership transfer. Rows whose thread
has missing ownership are not assigned to a guessed account; they remain
discoverable only through current authorized history. Ownership changes racing
a message transaction still require the future shared ownership fence.

A bootstrap/reconnect algorithm is:

1. Call `/threads`; save its `checkpoint`, captured before inventory lookup.
2. Read each returned thread's history to completion, treating all text as
   context. Establish this local baseline before triggering any action.
3. Replay `/changes` from the saved checkpoint, processing events in order.
   Refetch current history for invalidated threads rather than trusting an old
   payload. Apply deletions and reconcile the returned thread inventory.
4. Continue with the response's `cursor` until `hasMore` is false. Persist this
   cursor only after the page is processed successfully. Retries are at least
   once; deduplicate by account + event cursor.
5. Periodically refresh inventory even with no message changes. Thread creation,
   ownership changes, retirement and deletion are reflected in inventory but do
   not yet have dedicated lifecycle journal events or push notifications.

`cursor` is the last **scanned** row in the page, not the database maximum.
`lastDeliveredCursor` is the last returned event, or null if the page was fully
filtered. Advancing the scan cursor over revoked resources or own-agent echoes
prevents loops while preserving later authorized events. `currentCursor` is an
informational watermark; clients must never use it to skip outstanding pages.
An empty page can have `hasMore: true`.

A cursor binds a database epoch to its owner account and includes an
account-local sequence. Malformed,
foreign-epoch and future cursors fail with `bridge_cursor_reset_required`.
Cursors are position tokens, not bearer authorization. This stage retains
journal entries and idempotency receipts indefinitely and provides no pruning
API. A future retention policy must record an explicit low-water mark and
return a reset/resnapshot response for older cursors; silent truncation is
forbidden. Database reset creates a new epoch. Restoring an older backup or
rolling back software while writes continue requires operator-forced resnapshot
and epoch rotation before reconnecting a consumer; automatic restore detection
is not implemented.

## History privacy and limitations

History is an allowlist of message ID, user/assistant role, visible text,
creation time, minimal actor identity and `contextOnly`. It excludes deleted,
superseded, internal, non-final, tool and reasoning messages, and the `NO_REPLY`
sentinel. Attachments and their paths/URLs are not exported. No raw terminal,
runtime metadata, connector account objects or credentials are exported.

Visible user/assistant text itself can contain sensitive information. This
projection is not a secret scanner and must not be advertised as one. An owner
must explicitly consent to sharing the selected conversation content with the
recipient before a future transport is enabled. Outbound events should remain
metadata-only; fetch text under the current grant. If an installation requires
content classification or redaction, add a reviewed outbound content policy
before connecting it. Never include actual account history or configuration in
public examples, test fixtures, logs, or pull requests.

## Remote MCP endpoint (stage 1)

With `ORKESTR_THREAD_BRIDGE_ENABLED=1` the app origin also serves a remote MCP
server for clients such as ChatGPT plugins:

- `POST /mcp` (Streamable HTTP, stateless) with tools `list_threads`,
  `read_thread`, `read_changes`, `comment_on_thread`, `send_message`,
  `get_thread_status`, `wait_for_reply`, `get_provider_quotas` and
  `list_incoming_whatsapp_messages`.
- `get_provider_quotas` (read-only, optional `provider`: `codex` or
  `claude`) returns the owner's Codex and Claude subscription quota from the
  same snapshot as the WhatsApp footer and `GET /api/quota/providers`; see
  [provider-quota.md](provider-quota.md#mcp-tool-get_provider_quotas). It
  needs no new scope: `threads:read` plus a grant whose `observe` is `"all"`
  (every OAuth connection), because quota is account-wide. A grant limited
  to some threads gets `bridge_quota_not_granted`. The grant is checked again
  after the read. Connections approved before this tool existed get it
  without reconnecting: the readings are the owner's own and add nothing
  beyond what an all-threads read grant already implies (the same quota is
  in the owner's footers and web display, and `get_thread_status` already
  reports provider, model and quota failures). The consent page names the
  quota readings for connections approved from now on; revoking a connection
  removes this access with the rest.
- `list_incoming_whatsapp_messages` (read-only, `account`: `orkestr` or
  `german`) returns recent messages other people sent to one of the owner's
  connected WhatsApp accounts; see [whatsapp-incoming.md](whatsapp-incoming.md).
  It needs `threads:read`, a grant whose `observe` is `"all"`, and the grant
  field `whatsappRead` naming that account. Unlike the quota readings this is
  its own consent: a personal account is not thread data. The consent page
  lists the owner's enrolled accounts and approving grants exactly those;
  connections approved earlier get `bridge_whatsapp_not_granted` until they
  reconnect or the operator records the owner's approval in their grant. The
  grant and thread ownership are checked again after the read.
- Messaging (`thread-bridge-messaging.js`) is a separate permission: OAuth
  scope `threads:message` plus grant field `message` (`"all"` or thread IDs).
  `send_message` queues input (`source: thread_bridge_message`, labelled with
  the assistant's id, actor `delegated-agent`) that the thread's agent acts
  on; it is idempotent by `request_id`, limited to 30 per hour per assistant,
  carries no chat route. The completed answer is also delivered through the
  originating thread's existing eligible WhatsApp binding by default; set
  `deliver_to_whatsapp=false` to opt out. If the thread has no eligible binding,
  no WhatsApp destination is inferred. The input is never echoed back to the
  sending assistant as an event. MCP message text is never parsed as an Orkestr
  control or settings command: `/now`, `/stop`, `/reset`, `/model` stay
  literal. This is enforced by source (`thread_bridge_message`), so inputs
  queued before the `commandProcessing: "disabled"` metadata existed are
  covered too. By the same source rule an MCP message is always passive: it
  never steers or force-interrupts a running Claude Code or Codex turn, even
  if an older queued record carries `instant_steer` /
  `forceDeliveryAfterInterrupt` flags from a rewritten `/now`, so it cannot
  interrupt or be coalesced into another request's turn. Independently, Claude Code only coalesces queued
  steer inputs with the same reply authority (bridge agent, WhatsApp opt-out,
  origin chat/account, reply route); inputs left out wait for the running
  turn instead of interrupting it. `wait_for_reply` waits at most 45 s for
  the answer to exactly that input: a completed final whose
  `parentMessageId` is the input, or one from the same runtime turn of the
  same generation when several inputs were batched (Codex turn ids repeat per
  Codex thread, so the Codex thread id must match; Claude attempt ids are
  unique). Deleted, internal or superseded finals are skipped, a visible
  answer wins over `NO_REPLY`, and later finals for other inputs never count. It
  returns `answered`, `failed`, `completed_without_reply` (a NO_REPLY final,
  or the runtime recorded the input's own turn as completed without a final)
  or `still_working`. Input state is not turn evidence: Codex marks an input
  completed as soon as `turn/start` is accepted, so only the runtime's
  `lastTurnId`/`lastTurnStatus` for that turn ends a wait early; without such
  evidence the wait runs to its timeout. Protocol errors (header mismatch,
  unsupported version, notifications) are answered before any streaming and
  keep their HTTP status. When the client accepts
  `text/event-stream`, the call is answered as an SSE stream that sends
  keep-alive comments every 2 s, so idle or first-byte timeouts cannot cut it
  off; a client disconnect cancels the wait. `get_thread_status` reports
  working, queued, idle or last_turn_failed. For a thread delegated to
  Orkestr V2 the V1 mirror states and local runtime record say nothing about
  the work, so the state comes from the native Core execution (Deep and Fast
  roles plus the window queue), read through the thread's own configured
  adapter binding (`GET threads/<remote id>/status`, the backend's existing
  bearer token, 3 s timeout) and checked to answer for this thread. It adds
  `execution` (native phase, active role, per-role run, provider and model),
  `execution.pendingInput` (Core's eligible pending inbox input: the age of
  the oldest queued or claimed input that is not held; reserved steering has
  consumed its input, deferred steering stays pending. Core gives an age, not
  a count, so pending input makes `queuedMessages` null instead of a guessed
  number; a running run with pending input stays `working`, a finished run
  with pending input is `queued`; without Core's field the inbox is
  unobserved and a thread with nothing running is `unknown`, not idle),
  `pendingForwardMessages` (V1 inputs the adapter has not acknowledged) and
  `taskOutcome: "unknown"`: a native run that `completed` (accepted by Core)
  or is `awaiting_acceptance` is not proof that the task succeeded. States
  add `awaiting_acceptance`, `blocked` and `last_turn_cancelled`. When the
  native status cannot be read (timeout, adapter or Core unavailable,
  revoked binding, stale or foreign answer) the state is `unknown` with a
  closed `lastError` reason, never `idle`. History and `lastAnswer` stay the
  V1 thread's. The grant and thread scope are checked again after the read.
- Every `POST /mcp` request is recorded as an `mcp_request` event (protocol
  era, method, tool, duration, outcome, HTTP status, JSON-RPC error code,
  client disconnect). Arguments, message content and raw error messages are
  never recorded: failures keep only `errorClass` and `errorCode` from
  explicit allowlists (`safe-error-diagnostics.js`; anything else becomes
  `Error` / `null`, whatever its syntax) and an opaque `errorId`, which is
  also returned to the client in `error.data.errorId` of the JSON-RPC
  `-32603` so a reported failure can be matched to its record. Legacy (SDK)
  responses are classified from a bounded in-memory copy of the written body
  (`ok`, `tool_error`, `rpc_error` + code); the copy is not stored.
  Connections approved before messaging existed must
  reconnect to get the new scope.
- OAuth 2.1 with PKCE (S256) and dynamic client registration:
  `/.well-known/oauth-protected-resource[/mcp]`,
  `/.well-known/oauth-authorization-server`, `/mcp-oauth/register`,
  `/mcp-oauth/authorize`, `/mcp-oauth/token`, `/mcp-oauth/revoke`.
- People authenticate with their normal Orkestr login (Keycloak when
  configured). The consent page names the client and the scope (all threads,
  comments); approving it writes the grant to `thread-bridge-grants.json`
  (`authMethod: orkestr-oauth`, 90 days). Removing or disabling that grant
  revokes access immediately.
- Redirect URIs must be HTTPS on `ORKESTR_MCP_OAUTH_REDIRECT_HOSTS`
  (default `chatgpt.com,chat.openai.com`). Access tokens last one hour;
  refresh tokens rotate. Only token hashes are stored, under `secrets/`.
- `ORKESTR_MCP_PUBLIC_URL` overrides the public base (default: the canonical
  app URL).
- History entries carry `actor.kind`: `human` only for messages typed by a
  person (WhatsApp, web UI); timers, workers, watches, mailbox routing and CLI
  sends are `automation`.

The endpoint is dual-era: requests carrying MCP 2.0 (`2026-07-28`) `_meta`
are served statelessly (`server/discover`, mirrored-header validation,
`resultType`), while legacy clients that open with `initialize` use the SDK
transport. A browser opening `/mcp` gets a page with the address, setup steps
and (signed in) the connected assistants with a revoke button. The OAuth server
also accepts Client ID Metadata Documents (HTTPS `client_id`) and returns `iss`
in authorization responses.

### Files (send_file, list_thread_files, read_thread_file)

File access is a separate grant permission (`files`), offered unticked on the
consent page; grants without it get `bridge_files_not_granted`. `send_file`
takes one file of at most 48 KiB; like uploads it is refused
(`attachment_encryption_required`) while the owner's attachment encryption
applies. Optionally, files an assistant sends are scanned with the host's
clamd before they are stored (`ORKESTR_BRIDGE_FILE_SCAN=clamd`,
`ORKESTR_CLAMD_SOCKET`): a match gives `bridge_file_rejected_by_scan`, an
unreachable scanner `bridge_file_scan_unavailable` (nothing goes through on
doubt). Attachment downloads carry `X-Content-Type-Options: nosniff`. `read_thread_file` without `offset`/`length`
returns a whole file of at most 48 KiB, as before. With them it returns one range of at most 48 KiB
of a stored file of at most 10 MiB, with `size`, `offset`, `length`, `eof` and
the whole file's `sha256`; pass that checksum as `expected_sha256` on later
ranges and a file that changed is refused (`bridge_file_changed`). When the
owner's attachment encryption applies, or its registry cannot be read
strictly, no plaintext and no checksum is returned.

`examples/mcp-file-download/download-thread-file.mjs` is a client for larger
files: it downloads in ranges into `<out>.part`, pins size and checksum in
`<out>.part.json`, resumes after an interruption, and moves the file into place
only after it hashed the result from disk. A changed source, a refusal or a
bad answer removes the partial file. It talks only to an https endpoint (plain
http just for a loopback address with `--allow-loopback-http yes`, for local
development), never follows a redirect, and reads at most 512 KiB per answer.
From the command line:

```sh
ORKESTR_MCP_TOKEN=<access token> node examples/mcp-file-download/download-thread-file.mjs \
  --url https://<your-host>/mcp --thread <thread_id> --file <file_id> --out report.pdf
```

`examples/mcp-file-download/README.md` explains the errors and options;
`examples/mcp-file-download/e2e-synthetic.mjs` runs the whole path locally
with synthetic data (server, OAuth consent with file access, `/mcp`, a 10 MiB
download, resume, revocation) and prints one JSON receipt.

Larger files go to a thread's agent in chunks: `begin_file_upload` (name,
type, size, sha256; returns a server-generated `upload_id` bound to the
connection and the thread), `put_file_chunk` (48 KiB each, any order; a
repeated identical chunk is a no-op, a different one for the same index is
refused) and `finish_file_upload` (text). Finish hashes the staged file from
disk, and then sends it through the `send_file` message path: idempotency, the
rate limit, and one more grant and encryption check right before the message
is stored. A repeated finish returns the same message. Up to 10 MiB per file.
Staging is private (0700/0600) under the server's home, expires after an hour,
and is limited per connection and in total; abandoned staging (expired, a
grant that lost access, encryption now on) is swept at server start and
periodically. `begin_file_upload` and `put_file_chunk` are rate limited per
connection (30 begins per hour, 600 chunks per minute by default). File access, the message grant and
the owner's encryption policy (strict) are checked on every call (at begin
once more inside the upload queue, right before staging); losing them
removes the staged data. Expired uploads are removed by the next upload call,
not when they expire. Threads run by Orkestr V2 need a backend with attachment
uploads (else `bridge_file_delegated_text_only`, as for `send_file`); the
upload is bound to that backend and remote thread (a change gives
`bridge_upload_target_changed`), and after finish the existing delegated input
path forwards the file (one bounded JSON upload per file, receipt checked:
upload id, sha256, size) and one input keyed by the message id. Before any
file of such a bridge input is sent, and again before its input is posted,
the forwarder re-checks what it was stored with (`bridgeDispatch`: grant,
agent, thread, target, each file's size and sha256): the grant with message
scope and file access, the owner's encryption policy (strict), the same remote
target with attachment uploads (no host-path fallback), and the file's bytes.
A failed check refuses the input (`bridge_file_dispatch_refused:<reason>`)
and never deletes the stored file; files the adapter accepted before a refusal
stay staged there (reported as `attachmentsTransmitted`), and an input the
adapter may have accepted from an earlier attempt whose answer was lost cannot
be withdrawn. Mutations are serialized within one server process. `examples/mcp-file-upload/` has the client and a synthetic
end-to-end exercise.

Files the agent of a thread delegated to Orkestr V2 returns are kept when
the reply is imported, before its delivery is acknowledged (the adapter serves
them only until then), up to 10 MiB each: streamed from the configured
backend's own download endpoint (no URL from the reply, no redirects) into a
private temporary file, checked against the declared size and sha256 (required
over 48 KiB), and installed content-addressed in the thread's artifacts
(an existing file is reused or left alone, never replaced). File access, the
owner's encryption policy (strict) and the thread's target are checked before
the download, before installing and before linking. Per import at most 8 files,
24 MiB declared and 120 s. A file that is not kept is listed with
`readable: false, reason: "not_kept"` and its `not_kept_reason`; it does not
become available later. Read kept files like any other (ranged over 48 KiB).
Imports are serialized per thread within one process.

### Live events (MCP Events)

- `events/list` offers `thread.message.created` (arguments: optional
  `thread_id`, `actors` subset of `human`/`assistant`/`automation`, default
  human + assistant). The connected agent's own comments are never echoed.
- `events/subscribe` requires `delivery.mode: "webhook"`, a public HTTPS URL
  and a `whsec_` secret (24-64 bytes). The callback is verified with a signed
  `{type: "verification", challenge}` request whose challenge must be echoed;
  successful verification is cached for 24 h per client and URL.
  Subscriptions are idempotent by owner, client, URL, event and arguments,
  live 24 h by default (1 h - 7 d) and are stored in
  `secrets/mcp-event-subscriptions.json`.
- Delivery (`mcp-event-delivery.js`, every 5 s) replays the bridge journal
  from each subscription's cursor, re-checks the grant each run, and posts one
  Standard Webhooks-signed event per request (`webhook-id` = deterministic
  `eventId`, `x-mcp-subscription-id`, body <= 256 KiB, text <= 8000 chars).
  The cursor advances only after a 2xx; failures back off exponentially (up to
  10 attempts per event), `410` removes the subscription, `413` skips the
  event, and a revoked grant removes it.
- Outbound requests resolve DNS once, refuse private/local/reserved
  addresses, pin the validated address with the original hostname for TLS and
  never follow redirects (`safe-public-fetch.js`).

## Remaining work before a live connection

The local contract above must not be confused with MCP Events support. The
existing connector gateway documentation describes a separate tool surface.
Current authoritative transport guidance:
[OpenAI MCP Events](https://developers.openai.com/plugins/build/mcp-events).
The published events protocol is `2026-07-28`; simply changing a version string
on an existing MCP server is not an implementation.

A separately reviewed implementation should deliver these stages:

1. **Identity and consent**: verified delegated authentication; narrow machine
   ingress; owner-bound consent UI for existing/future observation, history
   window, selected comment targets and recipient; credential rotation and
   revocation; persistent permissions established only with explicit approval.
2. **Complete lifecycle log**: account/thread create, rename, retirement,
   deletion, ownership and grant changes; resource-generation and grant-revision
   fencing; transactional revocation semantics; stable bounded snapshot/replay
   contract; retention floors and backup-restore handling. Until then, inventory
   polling is necessary and no all-thread push completeness claim is valid.
3. **MCP tools/resources adapter**: map read/change/comment operations to the
   actual negotiated protocol, retain trusted provenance, expose minimal
   schemas, and publish no shell/admin/general-purpose execution escape hatch.
4. **MCP Events transport**: implement the official persistent subscription,
   event discovery, webhook proof/signatures and delivery requirements using
   their specified methods and schemas. Store owner + delegated subject +
   resource filters + authorization revision + destination binding + generation
   and delivery cursor. Revalidate access both at enqueue and immediately before
   delivery. No broad account subscription without express consent.
5. **Delivery reliability/security**: durable transactional outbox tied to the
   journal; verified destination and SSRF restrictions; bounded retry/backoff,
   deduplication, acknowledgement and dead-letter handling; reconnect replay;
   signature verification and rotation; cancellation and credential revocation;
   payload minimization; rate limits and non-content audit records.
6. **Optional execution**: separate explicit grants for concrete actions and
   resources, human approval where required, immutable source identity through
   every runtime, causal budgets, and tests that old transcript approvals cannot
   authorize fresh actions. Passive comments remain usable without this stage.

## Verification

Run the synthetic local suite without connecting any account:

```sh
npm run build:server
node --import ./test/test-bootstrap.mjs --test test/thread-bridge.test.js test/thread-bridge-api.test.js
npm run check
npm run oss:boundary-check
```

Tests cover default denial, owner/agent/issuer binding, scope separation,
future-thread discovery, visible-history projection, pagination beyond 100,
filtered-page continuation, edit/delete invalidations, storage reopen,
ownership changes/revocation/retirement, transactional rollback, concurrent
idempotency, hash conflicts, forged input fields, and passive reply semantics.
Network authentication, webhook delivery and runtime execution are deliberately
not claimed as tested or implemented by this change.
