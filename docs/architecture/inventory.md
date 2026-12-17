# Keep, move and delete inventory

ORK-923, 2026-12-17. Table A is pinned to [otcan/orkestr integration](https://github.com/otcan/orkestr/tree/2f35a8133ac91fe9f3081f515989e364a6adf070). Table B covers the private host repository at its reviewed main commit. The operator copy of Table B and the per-file reference index accompany the clean-day task in its private workspace. They contain customer destinations, private source paths and installed file identities.

Files are Git-tracked blobs, including symlinks. Lines are logical lines in text blobs, including a final line without a newline. Binary blobs contribute zero lines. Parent counts include their children. Rows count decisions, including overrides and grouped file rows, so row counts and unique repository paths are different measures. A KEEP in Table A preserves the work during R1. The last destination is the later ADR 0001 move. “V1 legacy” refers to the private Metastatebio/orkestr-v1-legacy repository. More-specific rows override parents.

## A. Product source

DELETE 20, KEEP 73, LEGACY 13 across 106 decisions. The tree has 5,972 tracked files and 1,108,132 text lines.

| Path | Files | Lines | Live? Evidence | Action | R1 | Destination after R1 | Notes |
| --- | ---: | ---: | --- | --- | --- | --- | --- |
| `.dockerignore` | 1 | 11 | V1 Docker input; V2 uses Dockerfile-specific ignore | KEEP | merge ignore policy | .dockerignore | Preserve V2 context exclusions. |
| `.env.example` | 1 | 233 | V1 Docker/Node sample; V2 setup has separate config | DELETE | remove V1 sample | — | Keep needed settings with private V1 build instructions. |
| `.gitattributes` | 1 | 2 | Git checkout inputs | KEEP | same | .gitattributes | Keep line endings stable for digest checks. |
| `.github` | 14 | 2241 | CI workflows, templates and dependency policies | KEEP | same | .github | Reconcile path filters, required check identities and merge-group events. |
| `.github/workflows/v2-ios.yml` | 1 | 69 | Only iOS CI consumer; no host unit or release payload | DELETE | remove | — | Remove its required check if configured. |
| `.gitignore` | 1 | 23 | Git and CI build hygiene | KEEP | merge with v2/.gitignore | .gitignore | Preserve Rust, WASM and Python ignores. |
| `.puppeteerrc.cjs` | 1 | 7 | V1 browser build config; V2 package owns browser setup | DELETE | remove V1 config | — | Preserve in R3 if the reproducible V1 build requires it. |
| `AGENTS.md` | 1 | 149 | Worker and release instructions | KEEP | consolidate in root | AGENTS.md | Update root layout and examples. |
| `CHANGELOG.md` | 1 | 160 | Published release history | KEEP | same | CHANGELOG.md | Preserve. |
| `CONTRIBUTING.md` | 1 | 174 | Contributor entry point | KEEP | update | CONTRIBUTING.md | Replace V1 commands with root V2 commands. |
| `Dockerfile` | 1 | 97 | V1 Node image; V2 uses two packaging Dockerfiles | DELETE | remove V1 root image | — | Keep in R3 if needed to reproduce legacy. |
| `LICENSE` | 1 | 22 | Distribution license | KEEP | same | LICENSE | Preserve. |
| `README.md` | 1 | 73 | Product install entry point | KEEP | merge with v2/README.md | README.md | One root V2 README. |
| `README.v1.md` | 1 | 574 | Superseded V1 navigation; V2 install has separate entry points | DELETE | remove | — | Git preserves it for legacy maintenance. |
| `ROADMAP.md` | 1 | 38 | Product navigation | KEEP | update | ROADMAP.md | Update retired surfaces. |
| `SECURITY.md` | 1 | 58 | Vulnerability reporting | KEEP | update | SECURITY.md | Preserve reporting route. |
| `angular.json` | 1 | 47 | Angular build input for deployed legacy UI | LEGACY | remove after R3 | V1 legacy root | Preserve the deployed revision and its build inputs. |
| `apps` | 382 | 75619 | V1 UI/public units and CLI wrapper | LEGACY | remove after R3; v2/apps hoists here | V1 legacy apps/ | R3 sources from deployed provenance. |
| `apps/cli` | 48 | 9143 | Installed orkestr wrapper enters V1 CLI | LEGACY | remove after R3 | V1 legacy apps/cli/ | Verify attach and desk/tool delegation. |
| `apps/launcher` | 4 | 543 | V1 launcher CI scripts only; no active host entry point or V2 payload | DELETE | remove | — | Remove companion scripts and links. |
| `apps/server` | 186 | 26054 | Active V1 UI/public units; mailbox, Google connect and desk proxy routes | LEGACY | remove after R3 | V1 legacy apps/server/ | Keep transitive build inputs and hotfixes. |
| `apps/web` | 144 | 39879 | Legacy UI build and V1 server static routes | LEGACY | remove after R3 | V1 legacy apps/web/ | Rebuild the deployed bundle. |
| `charts` | 6 | 189 | Helm/k3s demo only; no active Orkestr k3s unit or V2 release consumer | DELETE | remove | — | Remove demo job references. |
| `dist` | 210 | 2009 | Generated V1 web bundle; host legacy serves built output; no V2 payload | DELETE | remove tracked artifacts | — | Rebuild output from R3 source. |
| `docker-entrypoint.sh` | 1 | 46 | V1 Dockerfile entry point; V2 images use Python entrypoints | DELETE | remove V1 image glue | — | Preserve in R3 if needed. |
| `docs` | 392 | 41358 | Current runbooks, ADRs and operator docs | KEEP | merge v2/docs into docs/ | docs/ | Preserve docs/v2 URLs initially; curate older pages and links. |
| `docs/commercial-demo.md`, `docs/demo-clip.md`, `docs/demo-script.md`, `docs/isolated-oss-demo.md`, `docs/public-kubevirt-rollout.md`, `docs/twilio-voice-assistant.md` | 6 | 592 | Retired demo, k3s and Twilio docs; no release input | DELETE | remove after archive | — | Rewrite cross-links. |
| `docs/demo-logs` | 2 | 42 | Historical demo evidence; no release input or runtime import | DELETE | remove after archive | — | Remove dead demo links. |
| `docs/release-train-v1.md` | 1 | 611 | Legacy maintenance runbook; still needed for live V1 | LEGACY | remove after R3 | V1 legacy docs/ | Retain active public V2 release-train.md. |
| `examples` | 16 | 2042 | V1 examples; no V2 manifest or runtime consumer | DELETE | remove | — | Keep generic V2 install examples. |
| `orkestr.install.json.example` | 1 | 21 | V1 installer input; V2 local install has separate input | DELETE | remove V1 example | — | Update quickstart install commands. |
| `package-lock.json` | 1 | 10728 | Locked Node server and CLI build | LEGACY | remove after R3 | V1 legacy root | Replace V2 CI use of root npm bootstrap with explicit V2 dependency setup. |
| `package.json` | 1 | 123 | Node V1 workspace and build entry points | LEGACY | remove after R3 | V1 legacy root | Port any still-used CI command to its owning workflow. |
| `packages` | 757 | 158363 | Transitive V1 server/CLI and connector imports; host desk tools import V1 internals | LEGACY | remove after R3 | V1 legacy packages/ | Keep five packages and dependency closure; extract generic WA and desk leaves later. |
| `report-a-fix.md` | 1 | 29 | Contribution and issue triage | KEEP | update | docs/ | Remove retired reproduction links. |
| `schemas` | 4 | 79 | V1 overlay schemas; no V2 manifest or live import found in baseline | DELETE | remove | — | Generate new contracts from Rust later. |
| `scripts` | 155 | 32388 | Mixed host entry points, CI and V1 glue | KEEP | retain V2/common scripts only | release/, tests/, distribution/ | Use script dispositions below; trace static and dynamic dependencies. |
| `scripts/ direct files`, `delete group` | 16 | 5327 | Demo, k3s, launcher or Twilio scripts; no active entry point in baseline and no V2 ship target | DELETE | remove after archive | — | Remove dedicated CI and docs links; recheck name and transitive refs after F1. |
| `scripts/ direct files`, `deleteci group` | 5 | 785 | V1 test shards and reporters used by retired npm jobs | DELETE | remove V1 CI test runner | — | Retain shared security and V2 check jobs. |
| `scripts/ direct files`, `keep group` | 36 | 8866 | Shared or uncertain host, build and test support | KEEP | same during R1 | release/, tests/, distribution/, capabilities/ | Positive use or no safe retirement proof; complete the entry-point audit before removing any member. |
| `scripts/ direct files`, `legacy group` | 46 | 11078 | Active Node units, wrapper scripts and V1 deploy/import closure | LEGACY | remove after R3 | V1 legacy scripts/ | Include dependencies of deployed scripts, including instances and overrides. Rebuild the separately selected primary relay. |
| `scripts/release-provenance` | 7 | 874 | V1 importer/verifier consumers; V2 trusted CI import is separate | LEGACY | remove after R3 dependency review | V1 legacy scripts/release-provenance/ | Confirm cross-repo consumers. |
| `scripts/security` | 26 | 2510 | CI governance, advisory, scanner and workflow policy commands | KEEP | update roots and workflow policy | tests/policy/ | Preserve exact required-check names. |
| `scripts/sre` | 19 | 2948 | Release qualification and operator tooling | KEEP | retain verified helpers | release/operations/ | Audit defaults, wrappers and installed copies before renaming. |
| `skills` | 1 | 35 | Generic desktop skill | KEEP | same | capabilities/desk/ | Convert alongside the desk engine. |
| `test` | 686 | 170691 | V1 root CI shards only; V2 test and acceptance suites are separate | DELETE | remove V1 CI suite | — | R3 retains legacy tests needed for build verification. |
| `tsconfig.json` | 1 | 22 | Root V1 TS build config | LEGACY | remove after R3 | V1 legacy root | Keep TS build closure. |
| `tsconfig.server.json` | 1 | 27 | V1 server JS output build input | LEGACY | remove after R3 | V1 legacy root | Keep build parity. |
| `v2` | 3327 | 610454 | Root Cargo workspace, release, CI and docs | KEEP | hoist children; remove empty wrapper | per-area below | Preserve release ABI, imports and artifact names. |
| `v2/.gitignore` | 1 | 4 | Git build hygiene | KEEP | merge into .gitignore | .gitignore | Resolve collision explicitly. |
| `v2/Cargo.lock` | 1 | 7789 | Locked workspace and CI build input | KEEP | Cargo.lock | core/Cargo.lock | Regenerate demo lock entry only if needed. |
| `v2/Cargo.toml` | 1 | 31 | Workspace root and vendored SQLx patch | KEEP | Cargo.toml | core/Cargo.toml | Remove demo member and keep relative paths aligned. |
| `v2/DEPLOY_DRAIN_DIAGNOSTICS.md` | 1 | 9 | Drain diagnostics and release operations | KEEP | docs/v2/deploy-drain-diagnostics.md | docs/v2/ | Update inbound links. |
| `v2/FAST_ROLE_SETTINGS.md` | 1 | 99 | Fast schema, operator docs and role tests | KEEP | docs/v2/fast-role-settings.md pending roles review | docs/v2/ | Retire with verified Fast removal. |
| `v2/README.md` | 1 | 308 | V2 build/install guide | KEEP | consolidate with README.md | README.md | Fix relative paths. |
| `v2/acceptance` | 98 | 11950 | Acceptance scripts and release probes | KEEP | acceptance/ | tests/acceptance/ | Repoint workflows and cross-component references. |
| `v2/acceptance/beta_restart_preservation` | 1 | 118 | Release recovery acceptance plan | KEEP | acceptance/beta_restart_preservation/ | tests/acceptance/beta_restart_preservation/ | Retain in-flight recovery coverage. |
| `v2/acceptance/browser` | 75 | 6083 | Browser workflow and installed-UI checks | KEEP | acceptance/browser/ | tests/browser/ | Keep fixtures and headless tool dependencies. |
| `v2/apps` | 937 | 175290 | V2 server and WASM build closure | KEEP | apps/ after root V1 apps leaves | core/ and ui/ | Split later. |
| `v2/apps/ios` | 20 | 2602 | Standalone iOS workflow; no server, UI or release payload dependency | DELETE | remove | — | Remove proposed simulator CI too. |
| `v2/apps/server` | 508 | 118416 | Core binary used by V2 pilot, Cargo workspace member | KEEP | apps/server/ | core/server/ | Preserve embedded assets and migration inputs. |
| `v2/apps/server/src/owned_execution/fast*.rs` | 8 | 2605 | Tracked entry/config/tests; Fast status unresolved | KEEP | apps/server/src/owned_execution/fast*.rs pending roles audit | core/server/ | Remove only after readable roles, package decisions and callers establish retirement. |
| `v2/apps/ui` | 409 | 54272 | V2 pilot UI payload and GHCR build | KEEP | apps/ui/ | ui/ | Preserve WASM and interop assets and service worker paths. |
| `v2/ci` | 83 | 9275 | Browser workflow, rendered UI and upload harnesses | KEEP | ci/ | tests/browser/ and tests/ci/ | Keep real browser coverage. |
| `v2/ci/ios-simulator.yml.proposed` | 1 | 49 | Proposal for retired iOS skeleton only | DELETE | remove | — | Remove with iOS workflow. |
| `v2/compat` | 176 | 37304 | V2 adapter and release-packaging imports | KEEP | compat/ with import-name bridge | broker/compat/ and transports/compat/ temporarily | Keep v2.compat module namespace in artifacts. |
| `v2/compat/tests` | 7 | 1148 | Compatibility artifact and service-peer tests | KEEP | compat/tests/ | tests/contracts/ or owning package | Keep until bridge retires. |
| `v2/compat/v1_runtime` | 164 | 35664 | Active V2 WhatsApp adapter and packaged import graph | KEEP | compat/v1_runtime/ with runtime namespace intact | transports/compat/ temporarily | Retire only after Core delivery migration. |
| `v2/compat/v1_runtime/fast_watch*.py` | 3 | 206 | Tracked entry/config/tests; Fast status unresolved | KEEP | compat/v1_runtime/fast_watch*.py pending roles audit | transports/compat/ | Remove only after readable roles, package decisions and callers establish retirement. |
| `v2/compat/v1_runtime/intake_fast.py` | 1 | 149 | Tracked entry/config/tests; Fast status unresolved | KEEP | compat/v1_runtime/intake_fast.py pending roles audit | transports/compat/ | Remove only after readable roles, package decisions and callers establish retirement. |
| `v2/crates` | 1388 | 271682 | Cargo members | KEEP | crates/ | core/crates/ | Move by area once artifact paths are stable. |
| `v2/crates/application` | 7 | 583 | Workspace member and server application logic | KEEP | crates/application/ | core/crates/application/ | Keep Cargo dependency paths. |
| `v2/crates/contracts` | 113 | 18903 | Server/store/UI contract imports | KEEP | crates/contracts/ | core/contracts/ | Generated schemas go under core/contracts/schema/. |
| `v2/crates/mail-reader` | 68 | 5932 | Workspace member used by mail intake | KEEP | crates/mail-reader/ | core/crates/mail-reader/ | Verify mailbox event contract. |
| `v2/crates/orkestr-demo` | 2 | 63 | Demo member; no ship target or code dependency found | DELETE | remove and adjust Cargo membership | — | Drop lock entry through Cargo if present. |
| `v2/crates/orkestr-domain` | 4 | 543 | Workspace member and domain types | KEEP | crates/orkestr-domain/ | core/crates/orkestr-domain/ | Retain live same-SHA build. |
| `v2/crates/orkestr-runtime` | 189 | 37233 | Server/runtime workspace linkage | KEEP | crates/orkestr-runtime/ | core/crates/orkestr-runtime/ | Retain native-worker tests. |
| `v2/crates/restricted` | 17 | 4342 | Workspace link and restricted access tests | KEEP | crates/restricted/ | core/crates/restricted/ | Keep alongside Core authorization logic. |
| `v2/crates/store-sqlite` | 988 | 204083 | Core DB and SQLx migrations embedded in build | KEEP | crates/store-sqlite/ | core/crates/store-sqlite/ | Preserve migration identities and inverse receipts. |
| `v2/docs` | 8 | 721 | Current V2 operator and build docs | KEEP | merge into docs/v2/ | docs/v2/ | Merge eight files; no identical target path in the pinned tree. |
| `v2/fixtures` | 20 | 642 | Cargo, acceptance and migration fixtures | KEEP | fixtures/ | tests/fixtures/ | Verify embedded paths. |
| `v2/fixtures/migration-audit` | 3 | 387 | Migration audit samples and regression inputs | KEEP | fixtures/migration-audit/ | tests/fixtures/migration-audit/ | Retain validation and rollback evidence. |
| `v2/local-install` | 20 | 2666 | Packaged local install and setup endpoint | KEEP | local-install/ | distribution/local-install/ | Update install/update/uninstall paths. |
| `v2/local-install/tests` | 11 | 1578 | Local setup CI | KEEP | local-install/tests/ | distribution/local-install/tests/ | Preserve public smoke coverage. |
| `v2/migration` | 36 | 5755 | One-off tooling still associated with five enabled worktree monitors | KEEP | migration/ | release/migration/ | Retire or re-home timer execution under E3 before removing dependencies. |
| `v2/migration/recipes` | 2 | 20 | Migration fixture/recipe loader | KEEP | migration/recipes/ | release/migration/recipes/ | Public synthetic recipes only. |
| `v2/migration/tests` | 13 | 2285 | Migration and rollback tests | KEEP | migration/tests/ | release/migration/tests/ | Keep until migration tools retire. |
| `v2/packaging` | 98 | 12891 | Image, native and adapter artifact builds | KEEP | packaging/ | release/ and distribution/ | Preserve v2.* namespaces where part of release interface. |
| `v2/packaging/candidate` | 11 | 956 | Artifact pair, receipt and CI candidate consumers | KEEP | packaging/candidate/ | release/candidate/ | Preserve original SHA binding. |
| `v2/packaging/desktop` | 5 | 522 | Desktop build and runtime pins consumed by release prep | KEEP | packaging/desktop/ | distribution/desktop/ | Keep codex pin JSON and bundle digests. |
| `v2/packaging/docker` | 10 | 921 | Docker candidate build input | KEEP | packaging/docker/ | distribution/docker/ | Update context, COPY, working dirs and imports. |
| `v2/packaging/oss` | 41 | 6555 | Image/publish workflows, local bootstrap and setup | KEEP | packaging/oss/ | distribution/oss/ | Update Dockerfile and matching ignore together. |
| `v2/packaging/service` | 27 | 3562 | Builds manager and launchers for V2 pilot | KEEP | packaging/service/ | release/service/ | Verify bootstrap roles and manifest closure. |
| `v2/provider-broker` | 234 | 35672 | Release broker payload and provider launch support | KEEP | provider-broker/ | broker/ | Preserve entry modules and pinned inventory. |
| `v2/provider-broker/codex_bounded` | 10 | 856 | Broker isolation/import closure | KEEP | provider-broker/codex_bounded/ | broker/codex_bounded/ | Keep permission and recovery tests. |
| `v2/provider-broker/codex_service` | 69 | 11371 | Packaged Codex service bridge | KEEP | provider-broker/codex_service/ | broker/codex_service/ | Keep runtime entry points and release selection. |
| `v2/provider-broker/isolation` | 12 | 1337 | Broker subprocess/import closure | KEEP | provider-broker/isolation/ | broker/isolation/ | Preserve existing isolation behavior. |
| `v2/recipes` | 1 | 922 | Product recipe inputs | KEEP | recipes/ | capabilities/ | Generic templates only. |
| `v2/recipes/job-tracker` | 1 | 922 | Product recipe template; no direct daemon entry | KEEP | recipes/job-tracker/ | capabilities/job-tracker/ | Move with launcher and synthetic test inputs. |
| `v2/rust-toolchain.toml` | 1 | 4 | Toolchain selection and CI cache input | KEEP | rust-toolchain.toml | core/ or workspace root | Preserve versions and components. |
| `v2/tests` | 109 | 15693 | Cross-component workspace and workflow tests | KEEP | tests/ | tests/ | Keep role coverage until removal is verified. |
| `v2/tools` | 55 | 11121 | Host-installed tool implementations and release checks | KEEP | tools/ | cli/, capabilities/ and release/ | Preserve installed names/hashes while relocating source. |
| `v2/tools/operator-alerts` | 4 | 93 | Alert client units and pin definitions | KEEP | tools/operator-alerts/ | capabilities/operator-alerts/ | Preserve wrappers until registry/grants migration. |
| `v2/tools/tests` | 25 | 4703 | Tool contract and host-gate tests | KEEP | tools/tests/ | tests/ or owning capability | Move tests with implementation. |
| `v2/vendor` | 57 | 10626 | Cargo offline patched source closure | KEEP | vendor/ | core/vendor/ | Anchored at Cargo workspace root. |
| `v2/vendor/sqlx-sqlite-0.8.6` | 57 | 10626 | Cargo patch override | KEEP | vendor/sqlx-sqlite-0.8.6/ | core/vendor/sqlx-sqlite-0.8.6/ | Pinned source and behavior stay stable. |


The four direct-file script groups cover every script directly under `scripts/`. Subdirectories have their own rows. For R1, use the following lists.

- **KEEP** `backup-sqlite-snapshots.py`, `bootstrap-tenant-vm.mjs`, `canonical-url-release-gate.mjs`, `check-installed-deps.mjs`, `codex-input-repair.mjs`, `codex-question-audit.mjs`, `deploy-active-work-check.mjs`, `deploy-backup-policy.sh`, `deploy-detached-runner.mjs`, `deploy-detached-summary.mjs`, `deployment-split-plan.mjs`, `diagnose-interruptions.mjs`, `install-resource-lifecycle-watchdog.sh`, `install.sh`, `jobs-fit-agent-codex.mjs`, `launch-check.mjs`, `llm-sanitizer-codex.mjs`, `llm-sanitizer-ollama.mjs`, `main-module.mjs`, `measure-local-model-baseline.mjs`, `migrate-canonical-public-references.mjs`, `oss-boundary-check.mjs`, `prune-release-directories.sh`, `real-wa-e2e-preflight.mjs`, `real-wa-e2e.mjs`, `release-regression-core.mjs`, `release-regression.mjs`, `reset-vps-state.sh`, `resource-lifecycle-watchdog.mjs`, `runtime-control-release-gate.mjs`, `secure-secrets-migrate-env.mjs`, `smoke-environment.mjs`, `smoke.mjs`, `uninstall.sh`, `whatsapp-output-identity-audit.mjs`, `whatsapp-recovery-audit.mjs`.
- **LEGACY** `bootstrap-vps.sh`, `broker-wa-router.mjs`, `browserctl-port-identity.mjs`, `browserctl-visual-readiness.mjs`, `browserctl.mjs`, `build-runtime.sh`, `connector-runtime-release.mjs`, `deploy-connectors-release.sh`, `deploy-git-release.sh`, `deploy-ui-scope.sh`, `ensure-server-build.mjs`, `full-run-pipeline.mjs`, `install-postfix-mailbox.sh`, `install-runtime-deps.sh`, `linkedin-mcp-runtime.mjs`, `migrate-connectors-mcp.sh`, `orkestr-connectors-doctor.mjs`, `orkestr-connectors-mcp.mjs`, `orkestr-inbound-attachment-worker.mjs`, `orkestr-mailbox-postfix.mjs`, `orkestr-wa-policy.mjs`, `orkestr-wa-readiness.mjs`, `orkestr-wa-service.mjs`, `orkestr-wa-worker.mjs`, `outbound-staging-retention.mjs`, `owner-selfchat-adapter.mjs`, `owner-selfchat-router.mjs`, `parent-runtime-proxy.mjs`, `parent-whatsapp-bridge-proxy.mjs`, `patch-whatsapp-media-id.mjs`, `prepare-scoped-group-bridge.mjs`, `prepare-scoped-group-notifications.mjs`, `release-instance-broker.mjs`, `release-manifest.mjs`, `release-whatsapp-notify.mjs`, `scoped-group-preflight.mjs`, `scoped-group-relay.mjs`, `scoped-group-runtime-files.mjs`, `scoped-group-settle-stale.mjs`, `scoped-native-group-reply.mjs`, `scoped-worker-wrapper.mjs`, `smoke-public-domain.sh`, `smoke-vps-aws.sh`, `update-watch.sh`, `verify-static-web.mjs`, `whatsapp-group-probe.mjs`.
- **DELETE** `audit-isolated-demo-instance.mjs`, `build-launcher.mjs`, `coding-agent-demo.mjs`, `demo-vm-ready-notify.mjs`, `k3s-vm-public-ip.sh`, `migrate-public-kubevirt.sh`, `public-wa-acceptance.mjs`, `real-wa-demo-onboarding.mjs`, `record-demo.mjs`, `record-orkestr-oxrm-demo.mjs`, `smoke-k3s-oss-demo.mjs`, `smoke-vps-k3s.sh`, `test-tenant-chat.mjs`, `twilio-smoke.mjs`, `twilio-voice-assistant.mjs`, `verify-static-launcher.mjs`.
- **DELETE (V1 CI)** `ci-test-child.mjs`, `ci-test-failure-report.mjs`, `ci-test-flaky.mjs`, `ci-test-progress-reporter.mjs`, `ci-test-runner.mjs`.


## B. Private host source

CAPABILITY 35, CUSTOMER 15, DELETE 46, KEEP 74, PINNED 6 across 176 decisions. These counts include 61 repair folders. The private path-level map records each row's exact path, destination, evidence and unresolved checks. D1 and D2 use that map for execution.

| Action | Rows | Repairs | Evidence and execution rule |
| --- | ---: | ---: | --- |
| KEEP | 74 | 10 | Host infrastructure, private tool sources and installed compatibility. Hold a receipt when a current hash, unit, repo consumer or drift checker still depends on it. |
| CAPABILITY | 35 | 0 | Generic portions can move to product capabilities after packaging, permissions and installed compatibility are verified. Keep host and customer configuration private. |
| CUSTOMER | 15 | 3 | Copy to the authorized customer repository or private archive first. Verify consumer handoff and retain required audit evidence before deleting the source copy. |
| DELETE | 46 | 46 | Receipt-only candidates. Require an archive and zero unresolved direct references in current train, drift, installed and restricted scopes before D1 execution. |
| PINNED | 6 | 2 | Train source, release-prep and operational policy. Preserve the existing source and installation until the ADR 0005 lock replaces their references. |

## Host evidence and open checks

- The V1 UI and public service are active. The readable installed V1 release manifest identifies `7880bdb76`, which is outside the reviewed integration ancestry. The installed connector revision is `01528c9a7`. Each selected tree has 13 top-level provenance receipts. Multiple services use those trees for Google connect, desk proxy, connector MCP, WhatsApp sending and mailbox ingestion. The active primary group relay has a separate selected release. R3 must reconcile all selectors and their patches, including subsequent live hotfixes, before any public V1 source is removed.
- The V2 pilot and V2 WhatsApp adapter are active. The pilot selector and readable adapter revision point to `d51d6a90a520`. The current pilot package and its runtime `beta.json` were permission-denied. The baseline study matched the V2 manifest to repository sources. This inventory independently checked unit definitions and selector metadata, readable installed releases, V1 manifest and connector/adapter revision markers. The live V2 manifest and Fast roles still require operator verification. The disabled Fast latency timer provides no evidence about the effective role settings. Keep the Fast code, tests and config until that check and a caller audit pass.
- The demo unit is installed, inactive and disabled. k3s is masked. iOS still has a macOS workflow with an Xcode check. Treat it as CI-only based on the workflow and absence of an iOS ship path. The earlier study's “never compiled” claim is unnecessary to the disposition.
- Five dormant migration monitor timers and the combined-train timer are enabled. The latter points through an installed wrapper that was unreadable to this scan. Track E3 owns any retirement or move off scratch/worktree execution. Keep migration tooling available until E3 confirms exact callers.
- Read `systemctl cat` for 303 `orkestr-*` unit-file names and captured path evidence from 349 distinct unit fragments, including overrides. Checked readable installation content under `/usr/local/{bin,sbin,libexec}`, relevant `/etc` unit/config trees and selected `/opt/orkestr*` release trees. Exact protected inputs under the train, post and adapter config roots and the active V2 pilot package require authorized read access. The scan recorded 293 inaccessible entries, including unrelated installations. Inspection used Git and filesystem metadata, readable executable/source files, build manifests and revision markers. No Core DBs, approvals, leases, credential stores or browser state were opened.

## R1 path references

The reference index gives exact tracked filenames, matching-line counts and all matching line numbers for both snapshots and the readable installed train inputs. Counts below are matching **lines**, deduplicated within each grep, with overlap across grep patterns. Files with path construction from parent directories are listed even when a direct source path match is absent. API namespaces, public URL paths, historical citations and deployed package module names require individual review. Keep those stable when the source path changes.

- **Product path forms** account for 641 lines in 208 files. Six workflows account for 96 of those lines. The per-workflow counts are `ci.yml` 3, `v2-browser.yml` 15, `v2-image.yml` 44, `v2-ios.yml` 6, `v2-publish.yml` 16 and `v2-rust.yml` 12. Update path filters, Cargo working dirs, cache prefixes/inputs, artifact upload and import paths, lint invocations, dependency/provenance checks, sparse checkouts and Docker context. Remove the obsolete V1 jobs and iOS workflow with their check dependencies. Preserve merge-queue and trusted CI evidence. Verify dependency-required-checks and scripts/security/workflow-policy rules even where there is no literal source match.
- **Packaging and Docker** account for 71 direct lines under `v2/packaging/` (candidate 15, OSS 43, selected-provider helpers 4, service 9). The OSS Dockerfile has 6 direct matches. The candidate Dockerfile has zero matches to the narrow expression, so review its COPY/build-context assumptions and callers anyway. Check `packaging/{candidate,docker,oss,service}`, the OSS-specific Docker ignore, Compose, local bootstrap and provider downloads, staging/closure, manager generation, pair receipts and offline builds. Keep installed `v2.compat.v1_runtime` and packaged `v2.*` import paths stable through source-to-artifact mapping. The namespace sweep has 365 product lines in 88 files. The focused derived-root sweep has 432 product lines in 268 files. Resolve launchers, fixtures and imperative paths built with parent traversal.
- **Scripts and docs** account for 21 direct script lines in four files and 213 direct root-doc lines in 78 files, plus 8 in `v2/docs/`. Inspect `scripts/security/{cargo-advisories.mjs,gitleaks.toml,reviewed-secret-findings.json}` and `scripts/sre/tests/test_executor_inventory.py`. Preserve reviewed scanner baselines by explicit relocation. The broad V1 retirement sweep has 3,995 lines in 856 files, including historical records and paths reused by moved V2 sources. Update current README, AGENTS, contribution/install guides, release docs, ADR cross-links, headless harnesses, tool tests and path-based policies. Classify them at the actual R1 head.
- **Private repo and installed train** account for 254 direct lines in 109 private files. The active train source subtree contributes 58 lines, release-prep source 7 and drift tooling 12. The installed `/usr/local/libexec/orkestr-v2-release-prep/release_prep.py` has 7 matching source-path lines, 3 derived-root lines and 7 lines matching old repo identity or protected-pin vocabulary. It references Cargo/toolchain inputs, the OSS Dockerfile, UI, broker, packaging, adapter and migration source. Check paired native/wheel builds, trusted CI artifact import, adapter staging, selected-provider closure, migration inverse/checksum tools, URI/public UI publication, qualification fixtures, operational source pins, protected manifests, and install/preflight tests. Two repair directories are referenced directly from protected runtime and consumer source. A third has a direct installed tool-drift reference. The inventory preserves all three. Check the restricted train manifests and approved digest bindings before accepting the count as complete. Exact private references and installed line counts are in the operator index.
- **Repository identity** moves in R2. Search the old org/name, remote scopes, release provenance, runner config, lane/reviewer references and installed grants independently of the source move. Protected rules and manifests may pin file bytes as well as paths. Qualify against the new repo identity and validate those bindings without rewriting prior accepted records.

R1 can regenerate the public direct-path list from the pinned tree. The pattern includes path candidates in historical docs and a few API routes. Review the broad sweep and the private index alongside it.

~~~sh
rev=2f35a8133ac91fe9f3081f515989e364a6adf070
src_pat='v2/(acceptance|apps|ci|compat|crates|docs|fixtures|local-install|migration|packaging|provider-broker|recipes|tests|tools|vendor)([/[:space:]'"'"'"`.)*:;]|$)|v2/(Cargo\.(toml|lock)|rust-toolchain\.toml|\.gitignore|[[:upper:]_]+\.md)|["'"'"']v2["'"'"']|cd[[:space:]]+v2|working-directory:[[:space:]]+\.?/?v2|context:[[:space:]]+\.?/?v2'
git grep -I -c -E "$src_pat" "$rev" --
git grep -I -n -E "$src_pat" "$rev" -- | cut -d: -f1-3
~~~

## R1 execution order

1. Confirm R0's no-op merge and F1 acceptance. Refresh both source refs and the observed service selectors against the reviewed cut. Archive before deleting, via the approved archive tag and verified off-host bundle. Obtain every R3 live build input and match the actual installed V1 server, connector and separate relay bytes. Record blocked directories explicitly.
2. Stage protected train source updates and approved manifests so the train can qualify both pre-hoist and root-layout candidates. Verify access, path/byte pins and rollback bindings in an isolated run. Keep the active train and selectors on their accepted configuration until their authorized cut.
3. Build the baseline at the same source, with the same toolchains, vendored inputs, provider pins and release configuration. Retire the evidenced V1-only and dead sources in the candidate checkout. Preserve private V1 maintenance, operator entry points, the live Python compatibility adapter, and Fast/migration code whose retirement is pending verification.
4. Hoist V2 paths after vacating V1 `apps/`. Reconcile root `.gitignore` and `README.md`, merge the eight `v2/docs/` files into `docs/v2/`, and place top-level V2 diagnostic/role docs there. Use explicit tracked moves including dotfiles. Adjust Cargo demo membership, CI, packaging contexts, derived paths and all still-live consumers together. Keep release ABI and existing installed command names.
5. Review the reference index at the actual PR head and verify all surviving old-source-path hits. Include protected workflow/path policies and check names, migration byte pins, SBOM/provenance and the packaged Python namespace. Run required Rust/browser/CI checks via the queue and a release-prep dry run with publication disabled. Compare binary and wheel digests with baseline under identical normalized build inputs. If a compiled path or default wheel metadata changes bytes, fix the build mapping or obtain review of the exact delta before merge.
6. Merge the single R1 PR after the required checks and R3 verification. R2 owns repo-identity cutover and the authorized train; R4 archives the original repo after the new train passes post-checks. ADR area moves follow individually with owners and build/test coverage. ADR 0005 and 0007 govern replacing receipt paths and drift checks; source removal alone cannot switch installed tooling.

## Conflicts and running-chat risks

The earlier product study proposed a historical V1 archive and a late hoist. ADR 0001 requires the reproducible private live V1 repository and the early mechanical hoist. The earlier ops study's 54 receipt-only estimate is superseded by the current main scan. The language ADR sets target ownership for footers, delivery and state. Preserve the running compatibility code until its callers and contracts have migrated. The following ten risks control execution.

1. **V1 provenance drift.** The active V1 server has a non-integration base and patched artifacts. Rebuild the live tag from installed provenance.
2. **Separate relay selector.** Preserve the active relay, sender, mailbox, MCP and desk-proxy dependency closure. Prove each resolver and patched byte in R3.
3. **Live Python adapter.** Hoisting checkout source must preserve the WhatsApp adapter module namespace, service permissions, runtime inputs and delivery handoff.
4. **Unverified Fast roles.** The effective protected role config needs operator verification. Keep every live role and dependent test until proven retired.
5. **Root collisions.** Root docs and ignore rules merge deliberately, and V1 apps leave before the V2 apps move. A broad cleanup glob can remove live V2 sources or tracked policy.
6. **Trusted build parity.** Cargo patch paths, UI/Docker contexts, CI producer identity and migration/runtime pins must stay aligned with the reviewed candidate and artifact digests.
7. **Protected train inputs.** Source-path and digest bindings can invalidate qualification/import. Test old and new layouts against staged operational inputs without changing the running train.
8. **Worktree timers.** Five migration monitors and the enabled combined-train watchdog need a controlled E3 handoff. Preserve their live permissions and input state.
9. **Live receipt and wrapper dependencies.** Two train receipts, the drift source reference and enabled usage unit byte matches block blanket receipt removal. Preserve installed wrappers and compare current hashes on D1's SHA.
10. **Customer route continuity.** Copy and verify destination ownership, private grants and scoped routing before D2 removes sources. Never run owner-account sends, use canary-pool chats for ad hoc tests, edit runtime state or restart services during inventory and source cleanup.
