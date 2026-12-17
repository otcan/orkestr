# ADR 0001 — Repositories and boundaries

## Status

Accepted 2026-12-17

## Context

V2 is the primary application. In the source tree at this decision, the V2
Cargo workspace lives under `v2/` alongside the V1 application at the root.
Live V1 functions still need a recoverable source while they are replaced.
Core, the web app, broker and transports need coordinated changes and releases.
The existing train distinguishes integrated, selected and production-accepted
source. See the [release train runbook](../release-train.md).

## Decision

- The new public `Metastatebio/orkestr` is the product repository. Move the
  pre-existing private repository of that name aside before creating it. Seed
  the new repository with the full history of `main`, the release tags and
  the `integration`, `prod` and `main` branches. Port open work that is still
  needed. Verify an off-host bundle of all original refs and archive
  `otcan/orkestr` read-only after the train and host switch repositories.
- Private `Metastatebio/orkestr-v1-legacy` holds exactly the live V1 server and
  connector code, including committed versions of the changes required to
  reproduce the live build. Direct V1 maintenance there. Retire that runtime
  as its remaining functions are replaced.
- `orkestr-personal` holds infrastructure as code and host configuration,
  including inventory and `release.lock`. Generic capability code belongs
  in the product. Customer code and its deployment belong in customer
  repositories. Owner-specific implementations and overlays stay private.
  Keep credentials and runtime state outside source control.

Hoist `v2/*` to the root in the December 17 cutover PR, after the V1 legacy
build is verified and the preceding train is complete. Remove superseded root
paths, then update CI, packaging and path references with the move. Reach the
layout below one area per PR after that mechanical move. Keep each PR buildable.

| Directory | Responsibility |
|---|---|
| `core/` | Rust server, store, contracts and runtime |
| `ui/` | Rust web app compiled to WebAssembly |
| `broker/` | Provider processes, isolation and MCP gateway |
| `transports/` | Transport adapters, including WhatsApp Web |
| `capabilities/` | Generic first-party capabilities and their tests |
| `cli/` | Thin command-line clients |
| `release/` | Release packaging and train tooling |
| `distribution/` | Public images, Docker and local installation |
| `tests/` | Cross-component and browser acceptance tests |
| `docs/` | Current product documentation and ADRs |

Feature PRs go through the required checks and merge queue on `integration`.
The train selects an exact candidate from `integration` that contains
`main`, then fast-forwards protected `prod` to it. After production
acceptance, the train fast-forwards protected `main` to that same commit.
Branch movement alone does not start a deployment.

## Alternatives considered

- Keep V1 and V2 side by side in the public repository. This keeps live
  maintenance close to V2 but leaves two application trees in the product.
- Keep the old product repository as the canonical home. The new public
  organization repository provides the merge queue required by this design.
- Split Core, the UI and connectors into separate repositories. Coordinated
  changes would need multiple PRs and cross-repository version pins.

## Consequences

The cutover updates repository identity in build provenance, train configuration,
reviewers and repository access grants. V1 can still be rebuilt from a private
tag while functions move off it. The public install flow remains self-hosted.
Each target area needs named ownership, a build and test guide, and CI coverage.

## How we check it

- Merge a no-op PR through the new queue with all required checks green.
- Verify the original bundle, the read-only archive and the ancestry of the
  seeded `main`. Build the V1 legacy tag and compare the deployed server and
  connector files byte for byte before removing their public source paths.
- Run full CI and release preparation without publication on the root move.
  Compare the binary and wheel digests across layouts for the same source
  content and build inputs.
- After the first train from the new repo, verify that live configuration
  references the new source and that accepted production, `prod` and `main`
  record the same commit.
