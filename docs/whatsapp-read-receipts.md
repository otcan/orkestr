# WhatsApp group read receipts

Orkestr's scoped WhatsApp Web bridge enables automatic group read receipts by
default for existing and newly bound groups. Set `"read_receipts": false` in an
individual V2 adapter binding JSON to turn them off for that group. The adapter
reloads the field with the rest of the binding. Omit the field or set it to `true`
to enable receipts. The V1 thread binding uses the same boolean for groups the
primary relay serves locally. Delegated groups use the V2 binding's setting.

The bridge tracks exact incoming WhatsApp IDs for eligible owner and participant
messages. Receipt evidence comes from committed dispatch to a run, acknowledged
steering, a committed answer (including a silent `NO_REPLY`), or an attached
reader's explicit acknowledgement. A message retired after proven processing
qualifies. Arrival, queueing, an unconfirmed run reservation, policy rejection,
expiry, and retirement alone leave the message unread. Direct chats are outside
this group feature.

## Attached coordinators and watchers

After consuming the contents, a trusted local reader calls the installed
`orkestr-wa-seen record CONVERSATION_UUID SEQUENCE [SEQUENCE ...]` client with
1–64 exact Core sequences. Persist the reader cursor after the call succeeds, or
retain failed batches for retry. Before writing an idempotent local record, the
client verifies each sequence against the conversation's Core input, adapter
ledger, and WhatsApp relay route. An unknown or unrelated sequence rejects the
entire batch. Submit only sequences from routed WhatsApp group inputs. The
observer independently checks the route and applies the binding's switch.

## Transport behavior

The adapter's background observer uses committed evidence from the last seven
days. The scoped worker checks that the current unread tail and its pending
store are entirely covered by the proof before issuing WhatsApp's chat-level
read action. Missing history, unsupported WhatsApp Web backends, unread edits,
or a mixture of consumed and unconsumed unread messages can delay receipts. The
worker coalesces already-read chats and limits writes per chat and globally.
Each request has a four-second browser budget. A timed-out dispatch is
uncertain, and the in-page proof guard stays in place until the action settles.

After an `unconsumed` response, the observer leaves the chat unread and waits
for an additional consumed WhatsApp message ID in the proof set. Elapsed time,
a config reload, or the same proof returning after a gap will not trigger a retry
while the observer retains that chat's attempt history. To trigger a fresh
check, consume a routed input the current proof does not cover. Normal
processing can supply the evidence, or a trusted reader can use
`orkestr-wa-seen record` for the newly read sequence on a V2 route. The worker
still requires proof of the entire unread tail before issuing a receipt.

The adapter starts the observer with its normal process. It checks
`/etc/orkestr-wa-seen/read-receipts.json` at startup and every 30 seconds. Set
`ORKESTR_V2_WA_READ_RECEIPTS_CONFIG` to override the path. Install the settings
as a root-owned regular file with mode `0600`. The observer is idle while the
file is missing or invalid and logs one fixed warning per invalid period.
Installing, removing, or correcting the file takes effect at the next check.

The settings declare absolute paths for `core_db`, `transport_db`, `relay_db`,
`watch_db`, `worker_socket`, `worker_env`, and `adapter_config`. Set
`v1_threads_db` when the primary relay also handles V1 threads locally. The
`watch_db` parent must be an existing private directory owned by the adapter
user. The CLI accepts the same settings file via `--config`. Its explicit,
root-only `manual` operation acknowledges the entire scoped group and adds the
worker's `X-Orkestr-Operator: root-cli` signal. Automatic requests carry exact IDs
in a proof header of up to 12,288 bytes.

Omit `only_chats` to allow every otherwise eligible group. An explicit
`"only_chats": []` allows zero groups. A nonempty array limits V2 and
local V1 proof collection and worker dispatch, including the manual operation,
to the listed group IDs. Each ID uses ASCII digits, optionally followed by a
hyphen and more digits, then `@g.us`. An invalid entry disables observation
until the settings file is corrected.
