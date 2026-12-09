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
retain failed batches for retry. The client stores an idempotent local record.
The adapter independently verifies the same conversation and input through its
ledger and the relay journal and applies the binding's switch. Reporting web,
timer, or peer-note sequences cannot acknowledge a WhatsApp message. A reader
can use the same call for any bound conversation and can batch multiple reads.

## Transport behavior

The adapter's background observer uses committed evidence from the last seven
days. The scoped worker checks that the current unread tail and its pending
store are entirely covered by the proof before issuing WhatsApp's chat-level
read action. Missing history, unsupported WhatsApp Web backends, unread edits,
or a mixture of consumed and unconsumed unread messages can delay receipts. The
worker coalesces already-read chats and limits writes per chat and globally.
Each request has a four-second browser budget. A timed-out dispatch is
uncertain, and the in-page proof guard stays in place until the action settles.

A deployment enables the built-in observer by pointing
`ORKESTR_V2_WA_READ_RECEIPTS_CONFIG` to its private settings JSON. It declares
absolute paths for `core_db`, `transport_db`, `relay_db`, `watch_db`,
`worker_socket`, `worker_env`, and `adapter_config`. Set `v1_threads_db` when the
primary relay also handles V1 threads locally. The `watch_db` parent must be an
existing private directory owned by the adapter user. The CLI uses the same
settings file. Its explicit, root-only `manual` operation acknowledges the
entire scoped group and adds the worker's `X-Orkestr-Operator: root-cli` signal.
Automatic requests carry exact IDs in a proof header of up to 12,288 bytes.
