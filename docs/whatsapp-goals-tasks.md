# Tasks and goals in WhatsApp

The V2 adapter accepts these commands from the verified WhatsApp owner of a bound
conversation.

| Command | Result |
| --- | --- |
| `/tasks` | List this conversation's open tasks with their goal and due weekday (UTC) or state. |
| `/task N done` | Mark task T-N done. |
| `/task N drop` | Drop task T-N. |
| `/goal` | List this conversation's goals in priority order when Core serves the Goals API. |
| `/goal add <title> [\| done when <text>]` | Add a goal and report its new number. When the clause is omitted, the done condition is `Complete: <title>`. |
| `/goal N edit <title>` | Change the title of goal N and preserve its done condition. |
| `/goal N pause`, `/goal N done`, `/goal N first` | Pause, complete, or move goal N to priority 1. |

T-numbers identify tasks across the owner's conversations. Use the number after
`T-` as N. Core checks that the task belongs to the posting conversation and
existed when the source was accepted.

The adapter recognizes ASCII command verbs case-insensitively and caps input
at 1,000 characters. The list shows up to ten tasks and adds `+K more` when
there are additional tasks. Members, V1-local senders and timer-origin
commands receive a one-line refusal. The adapter stores a completed input,
exports the answer through the usual reply path, and uses the committed answer
as read-receipt proof. Successful commands include an adapter note. A reply
that says the change could not be confirmed means neither attempt returned a
usable receipt. Check the current state with `/tasks` or `/goal`.

`Task:` messages and the phrase `not a task` continue through ordinary input.
Core handles task registration and reversal.

## Final reply footer

Routine goal and task summaries are off by default. An opted-in final group
answer can end with a line such as `Open: 4 tasks`. The Goals
API can also supply the main goal, additional goals and open decisions. When
the Goals route is missing or the conversation is unenrolled, the adapter
uses the task count. Empty summaries omit the line. The scoped relay keeps it
visible on the final message in a numbered reply or on the text preview when
it attaches the full reply.
Existing Needs you questions retain their delivery receipt. Progress, initial
web mirrors and adapter command answers omit the count.

Set `"goal_footer": true` in the adapter binding JSON to enable routine
summaries for one conversation. This also enables the `This thread` work
block on ordinary answers, web/local reply mirrors, and coordinator posts.
Existing explicit `true` settings are preserved. Set it to `false` or omit it
to keep those summaries off. The registry reloads the boolean with other
mutable settings.

When enabled, each binding caches successful reads for 45 seconds. The optional background
refresh has a 1.5-second budget and uses the existing verified Core session.
Replies omit the line while the cache is cold or expired and after a failed
refresh. Disabled summaries do not warm or refresh that cache. Explicit
`/tasks` and `/goal` commands still work, and necessary Needs you questions
keep their text, exact request references, and delivery receipts regardless
of this setting. The existing footer request is still read for those questions.
Replies already journaled retain their original text and binding on replay.

## Tasks API

Paths below are relative to `/api/v2/conversations/{id}/ledger/whatsapp/tasks`.
The adapter uses its conversation-pinned `service_browser` cookie session.
POST requests require Core's normal origin and CSRF checks. Core requires an
active general-purpose adapter credential and an owned conversation.

| Request | Contract |
| --- | --- |
| `GET` | Returns 200 with `{tasks: [{t_number, title, goal_n, state, due_ms}], open_count}`. Tasks are ordered by T-number and include planned and active tasks in the conversation. States are `planned`, `waiting`, `stalled`, and `due`. Goal number and due time can be null. |
| `POST /sources` | Registers `{command_id, kind, task_n}`. The command ID is a non-nil UUID. Core records the canonical `done T-N` or `drop T-N` as an owner-authored adapter message and retires it in the same transaction. Returns `{message_id}` with 201 on creation or 200 on exact replay. |
| `POST /commands` | Takes `{command_id, source_message_id, kind, task_n}` with kind `done` or `drop`. Returns a LedgerReceipt with the task reference and lifecycle. Returns 201 on first execution and 200 with `duplicate: true` on replay. |

The adapter derives the same UUIDv5 command ID from the binding ID, adapter
input UUID and normalized action on every attempt. It sends the Core
`message_id` from registration as `source_message_id`. The command route looks
up the stored owner message, checks that the conversation, credential and
canonical action match, and consumes the proof and stores the command receipt
atomically. A raw adapter input UUID fails that proof. Registration and the
mutation can each retry once with the same payload. A crash before reply
export can replay both with the same IDs.

Invalid payloads return 400 (`ledger_invalid`). Authentication may return 401,
or 403 for a failed CSRF check or missing or mismatched adapter credential
(`adapter_required` for the latter). An unknown conversation or task returns
404 (`ledger_not_found`). The adapter distinguishes that JSON error from a
missing HTTP route. A mismatched or consumed source and conflicting command-ID
replays return 409 with a ledger conflict code. Core uses 503
(`ledger_unavailable`) for store unavailability.

The existing `POST /api/v2/conversations/{id}/ledger/whatsapp-footer` authenticates
the adapter and renders the conversation's enabled Needs you footer from
`{text}`. It is read-only and supplies no mutation source proof.

## Goals API

Paths below are relative to `/api/v2/conversations/{id}/ledger/whatsapp/goals`.
The adapter uses the same conversation-pinned session as Tasks. Core PR #852
requires an active general-purpose adapter credential, an owned conversation and
ledger enrollment. A `403 adapter_required` tells the owner that this chat
requires a verified adapter connection. A `409 ledger_not_enrolled` replies
“Goals are off for this chat.”

| Request | Contract |
| --- | --- |
| `GET` | Core #852 returns 200 with `goals`, `footer`, its `summary` alias, and `goals_enabled`. The adapter uses each goal's `n`, `title`, `status` and `next_step`, plus the summary's `main_goal`, `extra_goals`, `open_tasks` and `open_decisions`. |
| `POST /commands` | Core #852 accepts the flat `{command_id, source_message_id, kind, goal_n, fields}` envelope. Add sends a null `goal_n` and both `title` and `done_when`. Edit sends `title` and a goal number. Pause, done and `make_main` send a goal number and empty `fields`. Titles use Core's 200 UTF-8 byte limit. A `goal.set` receipt contains `command_id`, `applied`, `duplicate`, `n`, and the matching `goal.n`, with 201 on first execution and 200 on replay. |
| `POST /sources` | Required Core follow-up for #852. The adapter sends the same flat envelope without `source_message_id` and waits for `{message_id}`. |

### Core change needed for no-turn goal writes

Add `POST /api/v2/conversations/{id}/ledger/whatsapp/goals/sources` next to
`/commands` in `ledger_whatsapp_goals_http.rs`. Use the same `owner_credential`
and origin/CSRF checks and the store's `whatsapp_goals_scope` in write mode.
Validate the non-nil UUID `command_id` and the `kind`, `goal_n`, and `fields`
with the same rules as `/commands`. Return 201 with `{message_id}` when Core
creates proof and 200 with the same ID on exact replay. Reject changed payloads
for a previously registered key with `409 ledger_source_key_conflict`.

Use the task source registration transaction as the model. Give goal sources
a dedicated request-key prefix and retirement reason. In one transaction,
record the canonical action as an owner-authored message in the same
conversation, with `whatsapp_adapter` provenance, the adapter credential ID,
and a `message_accepted` event. Retire the corresponding inbox row before
commit. Verify the same credential, retirement reason and canonical payload on
registration replay. In `/commands`, check that registered proofs match the
source's command ID and payload. Preserve #852's owner, conversation,
adapter-credential, acceptance, revision and durable replay checks. Test the
real registration-to-command sequence, exact replay, changed-body and
cross-credential rejection, and that no provider turn can see the retired row.

Until Core supplies that route, goal changes reply “Goals are not available
right now.” The list works once #852's `GET` route lands. A missing list or
command route gives the same unavailable reply. The adapter uses only the
returned Core UUID for a mutation. The Tasks `/sources` route is scoped to
`done` and `drop`, and ordinary `/messages` would enqueue model work.

Merge #822 first. It supplies Tasks source registration and the adapter's
route wiring, and works before Core exposes goals. Then rebase and merge #852
with the Goals source route for the full WhatsApp command flow.
