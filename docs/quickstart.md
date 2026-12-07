# Quickstart

## Install the public V2 Docker beta

Start your local Docker Engine on Linux x86_64/arm64, or Docker Desktop on
Apple Silicon. Intel Mac and Windows Docker Desktop remain untested in this
release. The command below uses the published **v2.0.0-beta.6** image; current
source can contain newer features. The `:latest` image belongs to legacy V1.

For a **new local installation** with no existing container named `orkestr` or
data volumes named `orkestr-state` and `orkestr-credentials`:

```bash
docker run -d --name orkestr --cap-add SYS_PTRACE -p 127.0.0.1:19822:19823 \
  -v orkestr-state:/state -v orkestr-credentials:/credentials \
  ghcr.io/otcan/orkestr:v2.0.0-beta.6
```

Open **http://127.0.0.1:19822** on the same computer. The port is published on
loopback only. Keep the two named volumes; do not mount your home directory or
the Docker socket. See the [release notes](releases/v2.0.0-beta.6.md) for remote
access through an SSH port forward and the release's limitations.

## Create your account and connect models

Beta.6 uses a **First-time setup** token. Find it in your own terminal:

```bash
docker logs orkestr 2>&1 | grep 'First-time setup token'
```

Keep the token and complete logs out of chat and public issues. Choose
**First-time setup**, enter the token and create a username and a password of
at least 12 characters. Password-only setup in newer source is a separate flow;
it is not enabled by this pinned image.

Choose **Connect models** and complete Codex's ChatGPT device sign-in using
the link and code shown in your browser. Codex requires that sign-in; an API
key does not replace it in this release. Claude is optional. Choose **Activate
models**, then create a thread and send a simple message. A working setup page
or local health check alone does not establish a provider login or a real
model answer. See the [full V2 instructions](../v2/README.md#quick-start-one-docker-run).

## Return to an existing installation

Do not run the installation command again to reopen an existing instance.
Inspect it instead:

```bash
docker container inspect --format '{{.Config.Image}} {{.State.Status}}' orkestr
```

For the beta.6 instance above, open the same browser URL if it is `running`.
If it is `exited`, start that existing container:

```bash
docker container start orkestr
```

Use the existing account and volumes. If the image differs, the
container is missing, or it is restarting or failing, preserve the data and
follow that installation's instructions. Do not remove volumes to retry setup;
upgrade, rollback and stopped-state restore remain unqualified in beta.6.

## Source development and legacy V1

For current source, follow the [V2 Compose instructions](../v2/README.md#build-from-source-with-docker-compose)
and [contributing guide](../CONTRIBUTING.md). The old Node startup and Agent Job
commands are documented separately in the [legacy V1 guide](../README.v1.md)
and [Agent Job runner reference](spec/agent-job-runner.md).
