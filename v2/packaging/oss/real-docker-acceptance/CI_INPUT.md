# Opt-in real Docker acceptance input — NOT RUN

Installer source: `b3f1cd3b62d3ea87099ee13cfde5361ff1672b92`.
Installer SHA256: `0b49ee9c0acd80796e68487f00e9e714e5fd28df29834c013a6bf7ce9eee11dd`.
Application target: existing public `ghcr.io/otcan/orkestr:v2.0.0-beta.6`,
expected embedded source `114a49fbefc97449e74b3cf74be27c3deebfa135`.

This input exercises the actual frozen installer without rewriting its names,
port, image or command flags. It is not a new workflow, runner allocation,
registry publication or a claim that CI has run.

## Required existing environment

Use only a runner already approved for disposable OSS testing. It must run Linux
amd64 or arm64, have Python 3, Bash, curl and an accessible Docker Engine, and
have sufficient existing memory/storage for the published image. Do not start
new paid capacity for this input. The Docker Engine must have no containers or
volumes, and local port 19822 must be free. Existing cached images are allowed.

The explicit flag below asserts prior runner approval; it does not grant it.
An empty engine alone does not establish approval. Do not use the live service
host, another project's worker, a shared build daemon or an engine with a
running BuildKit container. Do not clear an engine just to pass the guard.

First verify the input's refusal guards without Docker:

```bash
python3 -B -m unittest -v test_guards.py
```

On that **already approved disposable** runner, from the extracted input folder:

```bash
python3 -B accept_install.py --approved-disposable-runner --check-only --report eligibility.json
python3 -B accept_install.py --approved-disposable-runner --report real-docker-results.json
```

This is a test step for an existing authorized runner, not a request to dispatch
or pay for CI. Allow up to 25 minutes for its bounded image download/startup.
Retain `real-docker-results.json` as the qualification receipt. No new GitHub
workflow or runner configuration is included.

## Real checks when the input is eventually run

1. Refuse an unapproved, occupied, unsupported or unavailable engine before
   invoking the installer or pulling an image.
2. Execute the exact frozen installer. Observe the actual release's HTTP health
   and embedded source; verify loopback-only publication and exactly two named
   volume mounts. Record the pulled image's registry digest.
3. Write only a synthetic marker into the new test state volume. Run the same
   installer again: expect exit 2 and preserve the original container identity.
4. Restart that exact container, wait for real exact-source health, and verify
   the marker and identity persist.
5. On success, remove only that validated container ID and the two volumes
   proven absent before the test. No global prune, host service restart or
   unrelated cleanup is performed. Failures preserve state for inspection;
   they are never automatically reset/retried.

This input never reads bootstrap tokens, account stores or raw container logs.
It makes no provider requests, creates no owner account and performs no model
inference. Its result does not qualify provider login, a conversation, timers,
Stop, upgrade/rollback or a real Mac installation.

## Current observed blocker and validation

On 1 December, the executor's Docker client could not access its daemon socket.
The supported host interface reached a Linux x86_64 Docker 29.1.3 engine, but
that engine already contains service containers and port 19822 is occupied.
It was not used for a destructive or installation test. The available scoped
running-instance inventory identified no approved disposable OSS test runner;
no new resource was started. No approved Mac runner was identified.

Seven guard tests pass offline. Running without the approval flag returns
`approved_disposable_runner_required` before any Docker command. These are
control-flow checks, not real Docker acceptance. The earlier thirteen installer
unit tests and five stateful simulated lifecycle checks remain separate evidence.

The supported Git route still does not allow this repository in this chat.
The last attachment attempt returned `grant_missing_or_invalid`; it was not
retried and no permission, socket/group, remote or deployment configuration
was changed. This package is retained locally for the authorized operator.

## Remaining actual matrix

| Target | State |
| --- | --- |
| Linux amd64, real clean install/repeat/restart | Prepared input; no approved disposable runner available here. |
| Linux arm64, real clean install/repeat/restart | Same input; requires an existing approved native runner. |
| Apple Silicon, system Bash 3.2 and Docker Desktop | Not run; requires an existing approved Mac runner. |
| Live provider and exact two-turn conversation | Not run; separate acceptance with an authorized account. |
| Timer / Stop / restart with model work | Not run; separate candidate acceptance. |
| Maintainer review and applicable CI | Outstanding; no skipped job is counted as a pass. |
