# WhatsApp footer

Every chat whose footer is enabled gets the same footer: owner-only chats,
shared groups with members, and replies to a member's input (owner decision
2026-10-28). Only tenant isolation, the per-thread/chat footer-off switch
(`suppressWhatsAppDebugFooter`, `whatsappDebugFooter: false`, the
`ORKESTR_WHATSAPP_SUPPRESS_DEBUG_FOOTER_*` lists) and the global footer flag
remove it.

Model replies (a reply to an input, a grouped final, a coordinator post, a
timer answer, a health-probe answer, a V1-native reply) carry one model line:

```text
🤖 <provider> <model>/<effort> · <Coordinator|Agent> · msg:*<final|update>*
codex <5h/wk quota | no data>
claude <5h/wk quota | no data>
q:<n> · load:<n>% · api:<n>% · help:/switch
```

Rust V2 chats point to `/switch`, which opens their model command help.
V1-native chats point to `/help`.

The role is `Coordinator` for a coordinator post and `Agent` for every other
reply. Only the reply's own observed identity fills the line, never another
reply's run and never settings. `codex ?` means the provider is known but no
model was reported; an unreported effort is left out (`codex gpt-x`); with no
observed identity the line is the role alone (`🤖 Agent`, `🤖 Coordinator`).
`msg:*update*` marks a progress update. A V1-native thread's line is
`dbg: <provider>/<model> · rt:<surface>[ · mode:plan]`.

Notices (⚙️ System, 🚨 alerts, Operator posts, queue/mode/router/delivery
notices, and the scoped transport's operator-notice send class used by
orkestr-notify's fallback) carry only the two quota lines and the q/load line.

These fields belong to exported message/run evidence, never local thread or account defaults:

- `provider`, `model`: the answering run's observed identity; a coordinator post's own preserved identity.
- `layer`: `fast`, `deep`, `coordinator`, or `notice`. `coordinator` sets the role; `notice` gets the notice footer (no model line). The other layers only steer quoting; the footer never names them.
- `identitySource`: `run` or `post`. Coordinator identities require `post`; older adapters can overwrite these with an unrelated native identity, so such a post shows `🤖 Coordinator` without a model.
- `observedReasoningEffort`: optional observed `low`, `medium`, `high`, `xhigh`, `max`, or `ultra`. Configured effort alone does not qualify.
- `sourceInputId`: original input identity shared by the layers, including synthetic notification parents.
- `runId`: optional answering run identity.
- `quickProvider`, `quickModel`, `quickObservedReasoningEffort`, `quick`: still imported as `remoteQuick*` for older exports; the footer does not show them.

V1 preserves these as `remote*` message metadata. The footer reads only the
reply's own fields; other replies of the same input never fill or change it.

Existing exports without the extended fields continue to deliver, with unknown
facts left out.

Coordinator author evidence flows from the adapter ledger listing (`postAuthor` on the pseudo-parent) through `materializeRemoteTimerParent` into the stored parent `postAuthor`. The importer receives that exact parent. Existing timer-parent tests cover this materialization. A missing post author makes the reply a plain `Agent` line.
