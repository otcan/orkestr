# ADR 0007 — Hygiene and CI guardrails

## Status

Accepted 2026-12-17

## Context

The current product tree spans a V1 root layout and a V2 workspace and includes
checked-in `dist/` output. GitHub Actions already runs the V2 workspace and
browser suites, strict Clippy and a secret scan. Required checks can prevent
new cleanup work while existing code moves.

## Decision

### Source and placement

- Keep dated folders and backup copies out of tracked source. Reject date
  stamps in directory names and backup names such as `.bak`, `.before` and
  `.before-*`. Treat `dist/`, `__pycache__/` and other build output as
  generated artifacts. Store release evidence and receipts in the train
  record and preserve historical source in Git or a verified archive.
- Keep a reviewed retired-path list. Reject new code in those paths.
  Move live legacy maintenance to its private repo. Remove each retired
  product path after verifying references and traffic, and then reject any
  reappearance. During the root move apply the rule to concrete retired
  paths so moved V2 sources remain buildable.
- Enforce the language placement and generated contract rules in
  [ADR 0002](0002-language-policy.md). Each top-level area has a CODEOWNERS
  entry and a README and AGENTS.md with its build and test commands and scope.
  Keep files small and purpose-specific.

### Required CI

Use path filters for area checks and require the full applicable suite before
selecting a candidate on `prod`. Start guardrails in report-only mode long
enough to record and review the baseline, then make them required on
`integration`. Lint error counts can stay flat or fall. Keep baselines by tool
and check, reject new findings and lower a baseline when findings are removed.

| Language | Checks |
|---|---|
| Rust | `cargo fmt --check`, Clippy with warnings denied, and `cargo machete` |
| Python | Ruff and Pyright, with changed files checked and strict typing for new files |
| TypeScript | Strict `tsc --noEmit` and ESLint |

Run dead-code checks nightly with Clippy, Vulture and Knip. Build a live map
from package manifests, installed entry points and their source dependencies.
Flag non-test source that is neither shipped nor reachable from a shipped
entry point, unless an exception names an owner and expiry. Check the reverse
mapping too. Every live executable must map to a released artifact and pinned
source. Review inventory and runtime references before archiving unused code.

### Repairs and provenance

Fix a capability or release by changing its source, bumping its package
version and updating the lock. The train and package manager hold the
installation record. A live repair issue is a registry condition or alert.
Host CI blocks new `ops/repairs/` paths and rejects the retired `ops/` tree
after migration. Remove existing receipts only after packages and the lock
replace any live references.

The train verifies pinned source and manifest digests, and refuses release
directories with hand-patch files such as `*_PROVENANCE.json` or unlisted
files. Rollback uses the previous accepted lock and the recovery procedure.

## Alternatives considered

- Rely on code review alone. Generated files and path violations are easy
  to miss in a large diff.
- Require zero existing lint findings before allowing any change. An
  enforced ratchet allows incremental fixes and stops new debt immediately.
- Keep hand-patch folders as installation records. The resulting runtime
  is harder to reproduce and validate than a versioned package.

## Consequences

Moving a responsibility means updating CI, packaging references and ownership
in the same PR. Exceptions need owners and expiry. Dead-code and live-map
findings require review before removal, especially for dynamic entry points.

## How we check it

- Test the guards with generated output, dated and backup names, retired
  paths, misplaced source and a raised lint baseline. Require redacted secret
  scanning on changes that leave the worktree.
- Nightly, require zero unexplained live files and zero expired exceptions.
- Test that release prep rejects a patch receipt and an unlisted executable,
  and that a fix published as a version bump installs and rolls back from
  verified locks.
