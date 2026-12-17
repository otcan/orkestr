# ADR 0004 — Capability runtime

## Status

Accepted 2026-12-17

## Context

V2 already has durable timers, an alerts API and broker code for advertising
managed tools. Capabilities need one runtime path per kind so grants, health
and audit data stay current as a version changes. See
[agent timers](../v2/agent-timers.md) and [operator alerts](../v2/operator-alerts.md).

## Decision

Core owns the registry, grants, timers, event outbox and operator alerts.
Capabilities only use its versioned API and generated contracts. The train
installs packages and runs lifecycle checks, while the package manager places
files and records the installed version.

### Host tools

The broker exposes one MCP tool family per chat session,
`orkestr_capability.{list,describe,call}`. The chat identity comes from a
Core-issued launch context. The broker filters both discovery and invocation
by the chat's current grants, validates arguments against the operation
schema and requires an active registered version that matches the installed
package. Chat identity is outside model-supplied arguments.

Tools run with only their reviewed permissions and the credentials they need.
Host runners use dedicated service identities and systemd hardening. Keep
direct host execution for audited administrative break-glass use. Ordinary
invocations use the broker.

### Watchers and hooks

Watchers use Core durable timers with declared overlap, retry and deadline
policy. Results update the registry and go through the Core operator-alerts API
when the configured alert route calls for it. Each schedule can be inspected
and disabled through its capability.

Hooks consume typed events from the Core outbox, such as `run.finished`,
`timer.fired` and `capability.state_changed`. Delivery is at least once.
Each subscription has a durable cursor. The event ID is the idempotency key.
Bound handler runs with a timeout, retry with backoff and raise an alert for
exhausted deliveries in the dead-letter queue. A temporary watcher may bridge
a missing event until the Core producer is reliable.

### Skills and visibility

Generate the Codex and Claude session configuration from the chat's grants.
Load each granted capability's `SKILL.md` and any applicable agent-session
hooks. Core events drive system hooks. Generated skills replace
`host-tools.md`, manually synchronized skills and hash-pinned tool rules.

The web app and `/caps` display capability kind, version, lifecycle state,
owner, health and last run. They show grants and status within the viewer's
scope. Link failures to their alert cases so the owning thread can investigate.

## Alternatives considered

- Keep direct script calls and path-and-hash rules. Every tool update would
  continue to require edits to rules and tool lists.
- Use one systemd timer or poller per capability. Schedules and failures would
  stay split across host services and the product.
- Use provider session hooks for system events. They only run while the
  provider session is active, so Core events need their own durable delivery.

## Consequences

Callers use a stable capability ID and operation as package versions change.
Hook authors must tolerate replay. During migration, compare alerts and
effects in shadow before turning on a new watcher or hook. Keep compatibility
wrappers until generated grants and skills cover existing callers.

## How we check it

- Test that an ungranted, revoked or disabled capability is neither listed
  nor callable. Exercise forged chat arguments and confirm they cannot
  change the invocation identity.
- Restart Core in an isolated test with a pending watcher and hook. Verify
  timer recovery, hook replay without duplicate effects, and an alert on
  exhausted delivery. Verify health and last run in both read surfaces.
- During cutover, measure business host-tool calls through the gateway.
  Target at least 95% for seven days with no increase in failed or refused
  calls. Compare old and shadow alert sets over the same period.
