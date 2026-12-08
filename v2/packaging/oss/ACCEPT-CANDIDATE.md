# Accepting an exact release candidate

`accept_candidate.py` checks one exact candidate: a reviewed source commit, and
the tested image archive built from it (a `docker save` file, for example from
the image workflow's artifacts). The checks run on a host the coordinator has
explicitly authorized as **disposable**. It reuses `fresh_install.py` (synthetic
owner) and the guards of `accept_local_install_macos.py`. It is not an
installer and does not publish anything.

## What you need

- the source commit (40 hex characters);
- the archive itself: a `docker save` file, plain or gzip-compressed. The
  image workflow (`v2-image.yml`) uploads
  `orkestr-oss-test-<arch>.tar.gz` with its `.sha256` file as the
  `v2-test-image-<arch>-<run id>` artifact;
- the image archive, with its sha256 and the image ID it must contain
  (`sha256:…`, the config digest);
- the platform: `linux/amd64` or `linux/arm64`.

The platform must be the host's own:

- a native Apple Silicon Mac takes `linux/arm64`;
- an x86_64 Linux host takes `linux/amd64`;
- an aarch64 Linux host takes `linux/arm64`.

There is no emulation.

## Host rules (refusals in the report)

- `--approved-disposable-host` must name this host exactly.
- Refused (`production_or_shared_host_refused`): a host with Orkestr
  production or shared paths (`/opt/orkestr*`, `/etc/orkestr`,
  `/var/lib/orkestr-*`).
- Refused: a remote Docker endpoint.
- The engine must have no containers, volumes or images, and loopback port
  19822 must be free.

## Steps

```sh
cd v2/packaging/oss
ARGS="--source <sha> --image-archive <file.tar> --archive-sha256 <hex> --image-id sha256:<hex> \
      --platform linux/amd64 --approved-disposable-host $(hostname)"

python3 accept_candidate.py archive-check $ARGS --report 1-archive.json    # no Docker needed
python3 accept_candidate.py preflight     $ARGS --report 2-preflight.json  # guards; nothing loaded
python3 accept_candidate.py synthetic     $ARGS --report 3-synthetic.json  # fresh install, synthetic owner
python3 accept_candidate.py owner-handoff $ARGS --report 4-handoff.json    # attended owner sign-in
# only after the owner's attended result is recorded as passed:
python3 accept_candidate.py cleanup       $ARGS --run-id <from 4-handoff.json> --handoff-report 4-handoff.json \
        --owner-result passed --report 5-cleanup.json
# a handoff that failed part way (its failure report), only when you decide to remove it:
python3 accept_candidate.py cleanup       $ARGS --run-id <from 4-handoff.json> --handoff-report 4-handoff.json \
        --authorize-partial-cleanup --report 5-cleanup.json
```

What each step does:

- **`archive-check`** checks the archive's sha256, the image ID inside it, its
  platform, and that its environment holds no provider secrets.
- **`synthetic`** loads the archive. Exactly one image must load, under
  `--image-id` (classic image store) or under a manifest digest from the
  archive's `index.json`. That digest must be verified to point at
  `--image-id`; with the containerd image store, Docker reports this digest.
  The runner then runs `fresh_install.py --keep-on-failure` with the exact
  source. On a pass it removes only the loaded image, and the engine must be
  empty afterwards. On a failure or a timeout everything is kept, and the
  report names what is there.
- **`owner-handoff`** starts the documented container: loopback
  `127.0.0.1:19822` only, named volumes, and a label with the run id. It waits
  for the exact source in health. The container keeps running for the owner,
  and the report contains the checklist.
  - The runner never reads the setup token, signs in or calls a provider.
  - **Access to the loopback port is a separate step owned by the coordinator**:
    an SSH port forward, or a private HTTPS route, never public.
- **`cleanup`** removes only the container, volumes and image of that run.
  It runs these checks in order:
  1. It needs that run's own report (`--handoff-report`) matching every
     input, and an explicit decision: `--owner-result passed`, or
     `--authorize-partial-cleanup` for a failure report. Without them, the
     state and credentials stay.
  2. It pins and checks the local engine and its platform before looking at
     anything. A remote `DOCKER_HOST` or context is refused.
  3. It removes nothing unless the engine holds only that run's exactly named
     and labelled container and volumes, plus its recorded image. At least
     one labelled container or volume must exist: a matching image digest
     alone is not proof of ownership.

Every report is JSON. It contains the state, a fixed refusal reason, the
inputs, the checks and the sha256 of the three scripts, and never secrets.
Exit code 0 means pass and 2 means refused or failed. Nothing is retried
automatically.
