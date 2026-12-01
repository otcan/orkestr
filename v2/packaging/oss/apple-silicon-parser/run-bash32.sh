#!/bin/bash
# Compatibility input only. Never invokes Docker, curl, a provider or an account.
set -eu
refuse() { printf 'Bash 3.2 compatibility: %s\n' "$1" >&2; exit 2; }
test "$#" -eq 1 && test "$1" = --approved-existing-runner \
    || refuse 'Requires an already-approved existing runner; nothing was tested.'
test "$(/usr/bin/uname -s)" = Darwin \
    && test "$(/usr/bin/uname -m)" = arm64 \
    || refuse 'Requires native Apple Silicon (Darwin arm64); nothing was tested.'
case "$BASH_VERSION" in
    3.2.*) ;;
    *) refuse 'Launch with the system /bin/bash 3.2; nothing was tested.' ;;
esac
root=$(CDPATH= cd -- "$(/usr/bin/dirname "$0")" && pwd)
cd "$root"
/usr/bin/shasum -a 256 -c SHA256SUMS >/dev/null \
    || refuse 'Input checksum mismatch; nothing was tested.'
script=$root/v2/packaging/oss/install-local.sh
probe_dir=$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/orkestr-bash32.XXXXXX")
trap 'rm -rf -- "$probe_dir"' EXIT
mkdir "$probe_dir/home"
# Empty environment prevents startup files, provider settings and proxy reuse.
probe() {
    /usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin HOME="$probe_dir/home" \
        LC_ALL=C /bin/bash --noprofile --norc "$script" "$@"
}
/bin/bash --noprofile --norc -n "$script"
probe --help > "$probe_dir/help.txt" 2> "$probe_dir/error.txt"
test ! -s "$probe_dir/error.txt"
/usr/bin/grep -Fq 'First install of public beta.6' "$probe_dir/help.txt"
probe --timeout 1 --help > "$probe_dir/help.txt" 2> "$probe_dir/error.txt"
test ! -s "$probe_dir/error.txt"
expect_refusal() {
    if probe "$@" > "$probe_dir/out.txt" 2> "$probe_dir/error.txt"; then
        refuse 'Invalid arguments were accepted.'
    else
        code=$?
        test "$code" -eq 2 || refuse 'Unexpected invalid-argument exit status.'
    fi
    test ! -s "$probe_dir/out.txt"
    /usr/bin/grep -Eq '^Orkestr installer: (Timeout must be an integer from 1 to 900 seconds\.|Use --help for supported options\.)$' "$probe_dir/error.txt"
}
expect_refusal --timeout 0
expect_refusal --timeout 901
expect_refusal --timeout 01
expect_refusal --timeout
expect_refusal --image other
printf '{"state":"completed","scope":"native_bash32_parser_only","host":"Darwin arm64","bash":"%s","installer_commit":"b3f1cd3b62d3ea87099ee13cfde5361ff1672b92","syntax_passed":true,"help_cases_passed":2,"invalid_argument_cases_passed":5,"docker_invoked":false,"provider_calls":0,"real_docker_acceptance":false}\n' "$BASH_VERSION" > bash32-results.json
printf 'Native Apple Silicon Bash 3.2 parser checks passed; no Docker acceptance run.\n'
