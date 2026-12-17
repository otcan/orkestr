# Orkestr target architecture

Orkestr will have one public product repository and a separate repository for
host setup. Existing chats keep working while the features that still depend
on the old system are moved over. A thread can use and propose tools within its
permissions, and can get routine changes reviewed without waking the owner.
The owner still decides on sensitive actions such as spending money or sending
messages in their name. Each release records exactly what is installed and what
to roll back to. An ordinary release should go live within two minutes once
the exact candidate has been tested and approved.

## Decisions

| ADR | Decision |
|---|---|
| [0001](0001-repositories-and-boundaries.md) | Repositories and boundaries |
| [0002](0002-language-policy.md) | Language policy |
| [0003](0003-capability-model.md) | Capability model |
| [0004](0004-capability-runtime.md) | Capability runtime |
| [0005](0005-release-lock-and-deploys.md) | Release lock and deploys |
| [0006](0006-autonomy-and-escalation.md) | Autonomy and escalation |
| [0007](0007-hygiene-and-ci-guardrails.md) | Hygiene and CI guardrails |

These decisions describe the target. For current deployment procedures, see
the [release train runbook](../release-train.md).
