# Existing-runner Apple Silicon / Bash 3.2 input — NOT RUN ON MAC

This is the smallest native compatibility check for the frozen installer at
`b3f1cd3b62d3ea87099ee13cfde5361ff1672b92`. It does not qualify Docker Desktop
installation or claim that all Bash runtime paths have been exercised.

## Eligibility and ownership

Use only an **already-approved existing Apple Silicon runner** with native
Darwin arm64 and the system `/bin/bash` version 3.2. This package does not
authorize a runner, allocate capacity, install tools, dispatch a workflow or
choose a paid macOS runner label. Do not start a matching check if the release
owner has an active exact-input job. No Apple Silicon runner or execution route
has been confirmed to this OSS thread; the current workspace is Linux/Bash 5.2.

No credentials, account state, provider requests or Docker command is needed.
The approval argument asserts existing authorization; it does not grant it.
An Intel Mac or a Rosetta x86_64 process must not be reported as Apple Silicon.

## Minimal invocation

Extract the retained package on the eligible runner, then run from its root:

```bash
/usr/bin/shasum -a 256 -c SHA256SUMS
/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin /bin/bash --noprofile --norc ./run-bash32.sh --approved-existing-runner
```

Retain `bash32-results.json`, command exit status and the existing job identity.
The script verifies input checksums, rejects the wrong OS/architecture/shell,
checks the exact installer's syntax, two help/parser success cases and five
invalid-argument refusals. Every executed installer case exits during argument
parsing before it can invoke Docker, curl or even its host-OS query. Child
environments are empty except system PATH, a new temporary HOME and C locale.
Only its own temporary directory is removed. No shell/profile, socket, context,
container, volume, host service or stored account is read or changed.

## Optional existing offline fixtures

The unchanged thirteen installer tests are retained in their original relative
layout. They may be run only if a suitable Python 3 interpreter is **already
installed and approved**; do not trigger Xcode/Homebrew/package installation or
sign-in to obtain one. On such a runner, set `existing_python` to its known
absolute executable path. The system-only PATH forces the tests' `bash` child
to resolve to Apple's Bash; their Docker/curl/uname executables are synthetic.

```bash
fixture_home=$(/usr/bin/mktemp -d /tmp/orkestr-bash32-fixtures.XXXXXX)
/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME="$fixture_home" TMPDIR="$fixture_home" LC_ALL=C "$existing_python" -I -S -B v2/packaging/oss/tests/test_install_local.py
```

Retain the real exit status and unittest summary. Remove only `fixture_home`
after the command has completed. These are native Bash 3.2 **offline fixture**
results, never a real Docker install, even if all thirteen pass. This optional
step is not part of the minimal parser receipt.

## Existing evidence and separate review lane

Reuse Linux run [46604445688](https://github.com/otcan/orkestr/actions/runs/46604445688).
The release owner read both amd64/arm64 job logs and confirmed real clean
install, repeat, restart and owned cleanup. This package must not rerun it.

The restart-doc addition `d6a31acd35b6b4394663715d9da9dfbe4847f595` is a
separate one-file review (+39 lines). Its patch is
`oss-local-installer-doc-reopen-20261201.patch`, SHA256
`19949e81739bdf905236823c536feb08ef54b927726573620ad7bfa095a72b5c`.
Do not count Linux CI at another head as review or CI of that doc commit.
Do not merge, publish a release or advertise a Mac-qualified installer from
this compatibility input. Real Mac Docker, provider conversation and timer/Stop
acceptance remain separate gates.
