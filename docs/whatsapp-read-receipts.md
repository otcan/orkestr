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
