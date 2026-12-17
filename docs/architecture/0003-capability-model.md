# ADR 0003 — Capability model

## Status

Accepted 2026-12-17

## Context

The current product has agent tools, timer grants and operator alerts. A thread
needs one way to find out what it can use, who maintains it and which version
is running. New tools also need a review path that covers their permissions
before installation.

## Decision

A capability has one kind and one directory. A **skill** provides instructions.
A **watcher** runs on a schedule or checks a condition. A **hook** handles a
typed event. A **host tool** provides a callable operation under a grant.
Each capability directory contains its `orkestr.yaml` manifest, `SKILL.md`,
applicable code and tests. Generate provider-specific metadata from the manifest.

### Manifest

The manifest declares identity, ownership, access, runtime and configuration.
This watcher uses fictional identifiers and a secret name.

```yaml
id: example.health
kind: watcher
version: 1.0.0
owner:
  thread: "thread:example-owner"
grants:
  default: deny
  chats: ["chat:example"]
permissions: ["net:egress:example-service", "credential:read:granted"]
secrets: ["example-service-token"]
trigger:
  schedule: "*:0/15"
  overlap: skip
  deadline: "5m"
subscribes: []
alert_route:
  default: warn
  to: owner_thread
  escalate: owner_digest
health:
  probe: bin/health
  interval: "10m"
  stale_after: "30m"
config_schema: schemas/config.json
state:
  path: /var/lib/orkestr/cap/example.health
  backup: true
```

Watchers declare a trigger. Hooks declare event subscriptions. Host tools also
declare operation schemas. Use a null trigger and an empty subscription list
where those fields do not apply. Secret names resolve through the OpenBao-backed
credential service at execution time and values go only to the runner. Store
host configuration separately and validate it against the declared schema.
Core manages effective per-chat grants and audited business configuration.
The manifest declares the permitted scope and the default is deny. Backup
coverage follows the declared state.

### Governance

Core owns the registry. A thread proposes a capability as a PR. Its declared
permissions set the highest applicable review tier. Permission increases
require review at the resulting tier.

| Tier | Scope | Review |
|---|---|---|
| T0 | Skill text and read-only watchers scoped to the proposing chat | CI and independent automated review |
| T1 | New host-tool operations, egress, credential reads, cross-chat effects and owner alerts | Coordinator and independent review |
| T2 | Root, spending, sending as the owner, credential writes or new secrets, train or broker changes, and bio-domain work | Direct owner approval |

The lifecycle is `proposed → reviewed → installed → active ↔ disabled → retired`.
The train installs reviewed packages. Health gates activation. Disabling
removes runtime access and registrations. Retirement finalizes registrations
and archives declared state. Repeated failures can disable a capability and
alert its owning thread. Inactivity, persistent failure or owner-thread
retirement puts the capability up for retirement. T2 retirement needs the
owner's approval.

Core audits state changes and invocations by chat, capability version,
operation, argument digest, result and duration. Secret values stay out of the
audit.

## Alternatives considered

- Adopt MCP for tool calls and the `SKILL.md` and Claude plugin layout for
  agent-facing packaging. Core supplies install lifecycle, grants and system
  events around those interfaces.
- Mirror StackStorm's triggers, rules and actions, Home Assistant's manifest,
  configuration migration and health conventions, Kubernetes reconciliation
  and retirement finalizers, and Backstage ownership and dependency metadata.
  Borrow retry, overlap and idempotency semantics from Temporal.
- Running StackStorm or Temporal would duplicate Core's execution and state.
  Running Backstage would add a portal and database alongside the web app.
  Running k3s would add a control plane to a host whose desk and credential
  services need host integration. Moving this host to NixOS would couple the
  capability migration to an operating system migration.

## Consequences

Existing tools and jobs need manifests and named owners. Wrapper paths can
serve existing callers until chat grants and discovery have moved. Packages
use semantic versions. Breaking operation changes require a major version bump
and a compatibility period. The registry records upgrades, disables and
retirement.

## How we check it

- Require valid manifests, per-operation contract tests, a permission diff,
  secret scanning and a review receipt at the required tier before packaging.
- Integration tests exercise lifecycle transitions, grant denial and a
  permission increase, and confirm the registry records each outcome.
- Track the share of installed capabilities with a named owner, an installed
  version and a visible health status. The target is 100%.
