# ADR 0006 — Autonomy and escalation

## Status

Accepted 2026-12-17

## Context

Routine retries, review requests and repeated alerts can wake a coordinator
and interrupt the owner. Core already groups duplicate alerts and records
authenticated owner responses. The target uses those records to route work
and capture authority. See [operator alerts](../v2/operator-alerts.md) and the
[task ledger](../v2/task-ledger-architecture.md).

## Decision

Threads own their work within their grants and standing authority. They choose
tools, retry recoverable operations, change order or wording, and take
reversible steps. Routine retries, informational updates and degraded states
with a working fallback go to the digest. A missing platform tool or permission
goes to the front desk once. A request that needs a decision stays visible.

### Routing

- The front desk triages peer notes and relays. It routes them to the owning
  thread, a self-service tool or the digest. An explicit escalation wakes the
  coordinator. The same note produces one handling path. Operator notes that
  require no visible answer follow the existing `NO_REPLY` rule.
- The alert router directs a case to its owning thread. Platform cases go to
  the platform coordinator. One open case generates one wake. Repeats update
  its count and go to the digest. A genuinely new incident or a material
  change in severity can require immediate attention. Urgent safety,
  security, data loss and production outage reports bypass the routine queue.

### Self-service and approval

- An independent reviewer service checks the exact PR head in a read-only
  checkout. It checks scope, tests, CI, secrets, workflow changes and
  migration or rollback evidence when relevant. It records a review under
  its own identity.
- Low-tier PRs can merge automatically after that exact head passes review
  and required checks, where repo policy permits merge and standing authority
  or a recorded approval covers the change. A new head invalidates the
  review. Product PRs use the merge queue. A merge still delegates deployment
  to the release train. Higher-risk changes go to the coordinator and follow
  [the capability review tiers](0003-capability-model.md) where applicable.
- Threads can request their own repo grants within an explicit allowlist of
  repositories, paths and operations. Core audits the bounded grant. Workspace
  file access defaults to the thread's own workspace. Wider access follows
  the normal review and grant paths.
- Ask the owner once, with a recommendation and the exact action, for
  spending, outreach or sending as the owner, legal declarations, changes to
  the owner's credentials, 2FA and passkeys, deletion of customer data,
  production changes outside standing authority and T2 approvals. Capture a
  clear owner answer from its authenticated source against the open request.
  Use the recorded approval while its action and scope still match.

### Escalation budget

Count coordinator notes, formal owner requests and free-text asks per thread
each week. Publish counts in the digest. Beyond five routine coordinator
notes in a week, queue further routine notes to the digest and review the
thread's rules. Genuine decisions and urgent incidents remain immediate.

## Alternatives considered

- Change the rules alone. This removes acknowledgement traffic but leaves
  routine reviews, merges and access requests dependent on the coordinator.
- Add triage and deduplication alone. This cuts duplicate wakes but leaves
  threads waiting on the same platform actions.
- Give threads broad merge and grant authority. This would let a thread
  expand its scope or bypass independent review.

## Consequences

The coordinator sees fewer routine notes and trusts the recorded head review,
case ownership and approval evidence. A missed route can hide a real issue.
Run triage in shadow and review routed notes before using it as the sole path.
Standing authority and repository scope must be auditable for self-service.

## How we check it

- Exercise alert replay, emergency bypass, exact-head review invalidation,
  denied out-of-scope grants and authenticated owner approval capture.
- Compare weekly counts after rollout with the targets of at most 70
  non-owner coordinator wakes, 15 peer notes to the coordinator, 20 alert
  posts and 60 owner messages outside answers. Spot-check 20 routed items
  for missed genuine decisions.
