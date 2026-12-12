# Goals and tasks in WhatsApp

The V2 WhatsApp adapter handles these slash commands for the verified WhatsApp
owner of a bound conversation.

| Command | Result |
| --- | --- |
| `/goal` | List goals in priority order, with status and next step when present. |
| `/goal add <text>` | Add a goal and report its number. |
| `/goal N edit <text>` | Update the title of goal N. |
| `/goal N pause` | Pause goal N. |
| `/goal N done` | Mark goal N done. |
| `/goal N first` | Move goal N to the top of the conversation's priority order. |
| `/tasks` | List open tasks in the conversation, with their goal and due weekday (UTC) or state. |
| `/task N done` | Mark task T-N done. |
| `/task N drop` | Drop task T-N. |

Goal numbers are conversation-local priorities and may change after reordering.
T-numbers are per-owner identifiers. Use the number shown after `T-` for
`/task`. Core checks that the task belongs to the posting conversation.

Commands are case-insensitive. They are capped at 1,000 characters, with a
240-character goal title limit. Lists show up to eight goals or ten open tasks
and show the remaining count as `+K more`. Members and V1-local senders get a
one-line refusal. A command carrying a timer origin gets the same refusal.
The adapter commits the input as completed and exports its answer with a
“handled by the adapter, no model turn” note. A missing route answers
`Goals are not available right now`.

Messages beginning with `Task:` and the phrase `not a task` continue through
ordinary input. Core owns task registration, reversal and those replies.

## Final reply footer

A final group answer can end with one line such as
`Goal 1: Publish the draft · +2 goals · Open: 4 tasks · 1 decision`.
The title is limited to 55 characters. Missing and zero parts are omitted.
The adapter appends the summary after any existing Needs you text, in the same
durable export. Progress, initial web mirrors and adapter command answers
carry no summary.

Managed bindings enable it by default. Set `"goal_footer": false` in the
adapter binding JSON to disable it for that conversation. The registry reloads
the boolean with other mutable settings. Adapter versions that predate this
field reject binding documents that include it.

Each binding caches its conversation summary for 45 seconds. Refresh uses the
already verified Core session in the background, with a 1.5-second budget shared
by both reads. A reply uses the current cache without waiting. A previous valid
result may remain visible during refresh and through a transient transport or
service error. A cold cache, a missing or refused route, an invalid response
or a timed-out refresh omits the line.

## Adapter-facing Core API

All paths below are under `/api/v2/conversations/{id}/ledger/whatsapp`. The real
transport uses the same conversation-pinned service session as
`POST /api/v2/conversations/{id}/ledger/whatsapp-footer`.

| Request | Contract |
| --- | --- |
| `GET /goals` | `{goals: [{n, title, status, next_step, progress_text}], summary: {main_goal: {n, title, progress_text}, extra_goals, open_decisions, decision_refs, open_tasks}}`. Goals are ordered by priority. `main_goal` can be null. |
| `POST /goals/commands` | `{command_id, source_message_id, kind, goal_n, fields}`. Kinds are `add`, `edit`, `pause`, `done`, `make_main` and `reorder`. The adapter sends title in `fields.title` for `add` and `edit`, and expects `{n}` for a successful add. `goal_n` is null for add. Slash commands expose `make_main` through `first`. |
| `GET /tasks` | `{tasks: [{t_number, title, goal_n, state, due_ms}], open_count}`. Goal and due time can be null. This read supplies the footer count when `summary.open_tasks` is unavailable. |
| `POST /tasks/commands` | `{command_id, source_message_id, kind, task_n}`. Kinds are `done` and `drop`. |

`command_id` is a deterministic UUIDv5 of the binding ID, adapter input UUID
and normalized command payload. A replay after an interrupted export uses
the same mutation key. Core must verify owner authorship for
`source_message_id` in the conversation. The adapter sends its stored input
UUID at this seam. An adapter-handled command has no ordinary Core message
row. The route implementation must resolve this ID to trusted adapter receipt
evidence or provide an explicit no-turn source registration contract.

The Core routes and source proof are pending in the Goals and Tasks changes.
`GoalsTasksClient(request)` uses `RustClient.request` in the adapter and an
in-memory callable in unit tests. Footer tests replace
`RustClient.read_whatsapp_ledger_hint` with a fake read that accepts a route and
remaining timeout. Neither test fixture is used at runtime. The adapter
already targets the agreed routes and handles their absence. Confirm the
wire shapes, status codes and source identity against the landed routes before
enabling mutations in a release.
