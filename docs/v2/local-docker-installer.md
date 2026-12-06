# Local Docker first-install helper (review draft)

This helper addresses terminal installs that appear to do nothing while Docker
is unavailable. It checks a local engine with a deadline, reports progress,
pulls the pinned public image, starts its loopback-only container and waits for
the local web page to answer. Docker Desktop on a Mac runs a Linux engine:
the helper checks the **engine's** OS and architecture, not the Mac host OS.

This is a source review artifact, not a new release or a published download
endpoint. It installs the existing [public beta.6][release]. That release uses
the bootstrap token; the [password-only source setup](local-docker-account-setup.md)
is a different, unreleased flow. The helper does not enable it on beta.6.

## From a checkout containing this helper

Install and start Docker Desktop on a Mac, or use an authorized local Docker
Engine on Linux. The terminal needs Bash and curl. Then run from the repository
root:

```bash
bash v2/packaging/oss/install-local.sh --dry-run
bash v2/packaging/oss/install-local.sh
```

The dry run queries Docker and prints the planned command. It does not pull an
image, create a container or contact the local app. Neither mode installs
Docker or changes your contexts, groups, socket permissions or host services.
It rejects remote Docker endpoints before querying the remote engine.
It accepts absolute Unix socket paths or exact `127.0.0.1`/`localhost` TCP
addresses with a numeric port from 1 to 65535. It pins the validated address for
all subsequent Docker commands, so changing the selected context during the
download cannot redirect the installation. Your terminal's context is unchanged.

The helper reserves the quick start's names: container `orkestr`, volumes
`orkestr-state` and `orkestr-credentials`, and local port `19822`. If that
container or either volume already exists, it stops before pulling or starting
anything. It rechecks those names after downloading, before the start request.
Keep using or inspect that installation; do not delete data just to
make this first-install helper continue. It performs no upgrade or reset.

Default limits are ten seconds for each Docker prerequisite/start command,
fifteen minutes for the image pull, and ninety seconds for the page to answer.
Slow commands print a progress message every ten seconds. The startup loop can
finish one in-flight bounded page probe after its deadline. For a shorter test,
`--timeout 3` overrides each step's limit to three seconds. A timeout ends and
reaps the helper's CLI process; it does not stop Docker or remove containers,
images or volumes. An interrupted or uncertain start must be inspected before
retrying.

Once the page answers, open **http://127.0.0.1:19822**. Beta.6's **First-time
setup** requires its bootstrap token. Retrieve it in your own terminal from
`docker logs orkestr`; keep the token and complete logs out of chat and public
issues. Create your local account, connect your provider and verify a real
conversation using the release's instructions. A successful page probe proves
neither provider login nor a model answer.

## Reopen an existing installation

If the helper reports `Container orkestr already exists`, it has left that
container intact. Start Docker Desktop or your local Docker Engine, then inspect
the container instead of running the first-install helper again:

```bash
docker container inspect --format '{{.Config.Image}} {{.State.Status}}' orkestr
```

For an installation made by this helper, the image should be
`ghcr.io/otcan/orkestr:v2.0.0-beta.6`. If it differs, use that installation's
instructions. If its state is `running`, open **http://127.0.0.1:19822**. If it
is `exited`, start the existing container:

```bash
docker container start orkestr
```

This uses the existing container and its two named volumes; it does not pull an
image, recreate an account or replace stored data. Allow it time to start, then
check the application's health with beta.6's shipped administration CLI:

```bash
docker exec orkestr orkestr-beta health
```

The health command is silent on success (exit 0). A failure or a state such as
`restarting` needs investigation; do not loop starts or rerun the installer.
Health confirms the local application endpoint, not provider sign-in or a model
answer. Use your existing account at the same browser URL once it is healthy.

If inspection says the container is missing but the helper reports existing
data volumes, stop here and preserve those volumes. This first-install helper
does not reconstruct a missing container or qualify a stopped-state restore.
The [beta.6 release notes](../releases/v2.0.0-beta.6.md) describe the named-volume
layout and the release's recovery limitations. These commands do not change the
real-install qualification status below.

## Validation and release boundary

The Python fixture tests substitute Docker, curl and the host OS query. They
cover Linux/macOS host labels with Linux architecture aliases, bounded hung
commands and child cleanup, remote-context precedence, preserved existing
data, pull/start/page failures, dry runs, invalid arguments and private
diagnostic suppression. They make no network or provider calls.

This has not yet been qualified on a real Mac or a fresh real Docker engine.
Before advertising it as a supported installer, review the patch, run the
applicable CI, perform fresh Mac/Linux installs against the exact image and
record provider sign-in/conversation acceptance. Intel Mac and Windows support
remain subject to the published release's limitations. A public installer URL,
release tag/image change or announcement remains a separate release decision.

No website route, CTA analytics or search performance is claimed for this draft.

[release]: https://github.com/otcan/orkestr/releases/tag/v2.0.0-beta.6
