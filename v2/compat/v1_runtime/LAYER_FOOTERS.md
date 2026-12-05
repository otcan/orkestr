# Observed reply layers

New exports retain their existing IDs, text, ordering and acknowledgement contract. Optional metadata describes the producing layer:

- `layer`: `fast`, `deep`, or `coordinator`.
- `runId` and `identitySource: run`: exact run status, verified against the requested run ID.
- `provider` and `model`: model evidence for that exact run: `models.actual_model`, else the `models.resolved_model` Core resolved for the same run (the V2 UI's fallback too). Missing evidence stays absent (`unreported`); conversation settings never supply an identity.
- `quickProvider`, `quickModel`, `quickObservedReasoningEffort` (Deep finals only): the exact Fast run of the input the final answers, so V1's footer shows the Quick layer without correlating messages (grouped and parallel finals name another input). `quick: "none"` marks a timer final, which no Quick answers.
- `observedReasoningEffort`: Core's `models.actual_reasoning_effort` for the producing run. Core records Codex's reported effort alongside its answer model after matching it to the owned turn. Claude can report effort from its native API request event when the selected launcher opts in with `ORKESTR_CLAUDE_FOOTER_EFFORT=1` in its operator-controlled environment. The broker binds the native answer message, API request, session, prompt and model before recording the result. The receiver is loopback-only, holds only bounded evidence in memory, and uses no raw-body export. An unconfirmed override or a rerouted answer without fresh evidence has no effort. The Claude quota line still uses separate account-window evidence.
- `sourceInputId`: original same-ledger input identity, including Fast's notification parent.

External coordinator/operator posts preserve their own provider, model and optional effort with `identitySource: post`. Native questions retain their exact producing run identity.

Adapter status lines (Deep heartbeat, legacy running/missing-run notice, deadline or release continuation) are template text, but they report on one run: they carry that run's identity from the same status read that produced them (`model_identity.run_identity`). A waiting input's line names the earlier running turn from that turn's own fresh status read (`transport_activity.deep_identity`). Without a verified run a line carries no identity, so the footer reads a generic agent rather than a guessed one.

V1's footer types a pseudo-timer reply by its parent's source id: `status`, `web-progress` and `task-update-progress` are updates; an operator/system `post` is a notice (compact footer, no agent line); every other reply (a timer answer, coordinator post, question, `web` or `task-update` answer, or the `local-reply` group copy of a reply to V1-local input) is a final. The mirror of the owner's own web message is exported with `kind: "notice"`: it is not an agent's answer.

A coordinator post with `request_key: coordinator-input:<public-input-uuid>:answer` links only to that exact public input in the same scoped ledger. Legacy, foreign or missing inputs remain unlinked; neither the latest event sequence nor message text supplies a substitute. Replayed posts and pending exports retain their first frozen metadata.

The effort field is optional. Older runs and posts can still be displayed and replayed with their original attribution.

Before enabling Claude effort collection, verify that the installed CLI emits
the documented [API request and assistant response events](https://code.claude.com/docs/en/monitoring-usage#events)
for the owning invocation and that managed settings allow the local endpoint.
Leave collection off when an organization or an existing operator environment
already configures telemetry export.
