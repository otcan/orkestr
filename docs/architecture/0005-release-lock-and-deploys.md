# ADR 0005 — Release lock and deploys

## Status

Accepted 2026-12-17

## Context

The existing train pins an integrated source, imports its CI artifact and
takes a stopped checkpoint before activation.
The host also needs a single record of the product and capability versions to
install together. Running builds and qualification before approval shortens
the time between approval and verified service. See the
[release train runbook](../release-train.md).

## Decision

Keep a signed `release.lock` in the host repo. A signed commit covers the
product and capability package versions, artifact digests and pinned source
provenance. The train installs the exact versions from signed apt repositories,
verifies their SHA-256 digests and records the result. It runs lifecycle steps
and health gates. Keep maintainer scripts limited to idempotent file and
service setup. The train owns activation and migrations.

Roll back by installing the previous accepted lock and verifying health.
For a schema change, use rehearsed down steps or the verified checkpoint under
the recovery procedure. After admission has resumed, keep new inputs and
require reviewed data recovery before a snapshot restore. Any automatic
rollback after resume is limited to a compatible binary-only change.

Reconcile desired package versions and configuration against the installed
package database, `dpkg --verify`, registry state and Ansible check mode every
ten minutes. Raise a `Drifted` condition and an alert on a mismatch. This
replaces the hand-maintained tool-drift list and covers newly locked packages
automatically.

### Approval to live

Use the `integration` merge queue to test the combined candidate. Build its
artifacts and run host qualification before requesting approval. Bind the
approval to the exact candidate SHA. Import trusted CI evidence only when the
qualified SHA is the one that landed. Bind qualification to source, plan,
operational code, migration identity and checkpoint. Recheck under the deploy
lock and re-qualify when any binding changes.

The target for an ordinary, pre-qualified train is two minutes from exact
candidate approval to verified live service. Move staging and rehearsal before
the admission hold. Use measured readiness and verified immutable artifacts
to shorten the cut. Build and qualification time is measured separately.
Migration, busy-chat and protected operational changes keep their required
checks and receive separate timings.

### Cut invariants

- Import sealed artifacts for the exact reviewed source from trusted CI. Pin
  their digests, producers and qualification evidence. Keep publish serialized
  and require human review of protected operational and activation changes.
- Keep exclusive stopped-state custody and take a verified restore point
  before changing the live selector or applying migrations. At most one
  process may write Core's SQLite database. Rehearse new migrations on an
  isolated copy and test rollback.
- Drain with bounded grace and notice. Durably carry held owner and
  participant inputs and reconcile every in-flight turn or continuation.
  Honor stop and maintenance controls, keep the restart watchdog, and release
  admission on recovery from a failed cut.
- Accept only after admission resumes, the expected Core, UI and adapter are
  healthy, enabled bindings are verified and the scoped train receipt passes.
  Keep ad hoc tests outside the canary pool and owner chats. Real WhatsApp
  E2E stays optional unless required for the specific release.

## Alternatives considered

- Keep tool path pins and file-copy installers. They leave the desired state
  scattered across package fragments and operator notes.
- Build and qualify after approval. This puts repeatable compute and retries
  on the critical path while chats wait for a fix.
- Use an immediate zero-downtime handoff. That requires a separate design
  for writer fencing, in-flight work ownership and a recoverable checkpoint.

## Consequences

Ordinary trains can be fast once evidence is ready. A stale candidate returns
to qualification. Migration and busy-chat releases can take longer. The train
still selects `prod`, verifies live acceptance and only then advances `main`
to the accepted SHA.

## How we check it

- Reject bad signatures, undeclared files, mismatched digests, stale approval
  or drifted qualification before activation. Test a failed cut and a restore
  in an isolated environment, including recovery of held inputs and turns.
- For ten consecutive ordinary trains, use timing records to measure
  approval-to-verified-live at a median of at most two minutes and a 90th
  percentile of at most four minutes. Record admission hold separately.
- For each train, record the installed lock, tested rollback target, zero
  unresolved held-cut inputs, healthy enabled bindings and cleared admission
  hold. Record migration and busy-chat runs separately.
