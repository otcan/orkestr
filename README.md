# Orkestr

Orkestr V2 is the primary application: a self-hosted Rust runtime for persistent
agent conversations, browser desktops, schedules and provider integrations.
It is a local-first workstation for running persistent coding and
operations agents, with persistent threads and WhatsApp routing.
Use your own Codex CLI login; Claude is optional. State stays on your machine.

The current published image is **2.0.0-beta.6**, a pre-release. The `main`
branch tracks source accepted by the production release train; it can include
changes newer than the published image.

## Start V2

You need:

- [Docker Engine](https://docs.docker.com/engine/install/) on Linux x86_64 or
  arm64, or [Docker Desktop](https://docs.docker.com/desktop/) on an Apple
  Silicon Mac, with about 2 GB of memory free for the container. Intel Mac and
  Windows Docker Desktop are untested.
- A ChatGPT account for the Codex sign-in. An OpenAI API key does not work.
  A Claude account is optional.

Check Docker first: `docker info` must print the server details without an
error. If it does not, the message says why:

- the shell cannot find `docker` (`command not found` or `not found`): Docker
  is not installed; install it (link above).
- `failed to connect to the docker API` (older Docker: `Cannot connect to the
  Docker daemon`): Docker is installed but not running; start Docker Desktop
  or the Docker service, then try again.
- `permission denied while trying to connect`: your user may not use Docker
  on this machine. Ask its administrator. Access to the Docker daemon (for
  example through the `docker` group) is equivalent to root on that machine,
  see [Docker's notes](https://docs.docker.com/engine/install/linux-postinstall/).
  Docker's [rootless mode](https://docs.docker.com/engine/security/rootless/)
  avoids that, but Orkestr is untested with it. Do not change the
  permissions of `docker.sock`.

Start the container:

```sh
docker run -d --name orkestr --cap-add SYS_PTRACE -p 127.0.0.1:19822:19823 \
  -v orkestr-state:/state -v orkestr-credentials:/credentials \
  ghcr.io/otcan/orkestr:v2.0.0-beta.6
```

Check that it started: `docker ps --filter name=orkestr` shows it `Up`, and
`(healthy)` within about a minute.

Then set it up in your browser:

1. Print the one-time setup token and keep it private:
   `docker logs orkestr 2>&1 | grep 'First-time setup token'`
2. Open **http://127.0.0.1:19822** (use `127.0.0.1`, not `localhost`), choose
   **First-time setup**, paste the token and create a username and a password
   of at least 12 characters.
3. Choose **Connect models** and **Sign in to Codex**. Open the link shown,
   sign in with your ChatGPT account and enter the one-time code.
4. Enter your Orkestr username and password again and choose **Activate
   models**. After about a minute the page opens your conversation; send a
   message and wait for the reply.

The named volumes keep your account, conversations and model logins across
`docker stop orkestr` / `docker start orkestr` and container replacement. Do not
run `docker run` again to reopen an existing install; use `docker start orkestr`.
On a remote server, use an SSH port forward and keep the port on loopback.
The [V2 quick start](v2/README.md) covers Claude sign-in, removal and the
security model.

For current source builds, use the [V2 Compose instructions](v2/README.md#build-from-source-with-docker-compose).
See the [release notes](docs/releases/v2.0.0-beta.6.md),
[acceptance checklist](docs/v2/public-beta-checklist.md) and
[contributing guide](CONTRIBUTING.md).

## Development and releases

```text
feature branch → integration → prod → main
```

Open feature PRs against `integration`. CI tests and builds the integrated
candidate once. The release train pins that exact commit on `prod`, deploys
it, and advances `main` to the same commit after production acceptance.
A failed deployment leaves `main` unchanged. Details and recovery behavior are
in [the release train runbook](docs/release-train.md).

V1 and its Node bridge remain in this repository for compatibility. Its
[documentation](README.v1.md) and `:latest` image are legacy; use the explicit
V2 image tag above for the primary application.

[OSS vs managed](docs/oss-managed-boundary.md) · [MIT license](LICENSE) · [Security policy](SECURITY.md)
