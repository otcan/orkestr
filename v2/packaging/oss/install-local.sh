#!/usr/bin/env bash
# First-install helper for the published Docker beta; macOS Bash 3.2 compatible.
set -euo pipefail
image=ghcr.io/otcan/orkestr:v2.0.0-beta.6
name=orkestr
probe_timeout=10
pull_timeout=900
start_timeout=90
dry_run=0
active=
output=
fail() { printf 'Orkestr installer: %s\n' "$1" >&2; exit 2; }
cleanup() {
    if [[ -n "$active" ]]; then
        kill -TERM "$active" 2>/dev/null || true
        kill -KILL "$active" 2>/dev/null || true
        wait "$active" 2>/dev/null || true
    fi
    if [[ -n "$output" ]]; then rm -f -- "$output"; fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
while [[ $# -gt 0 ]]; do
    case "$1" in
        --help)
            printf 'Usage: bash install-local.sh [--dry-run] [--timeout SECONDS]\n'
            printf 'First install of public beta.6 on a local Linux Docker engine.\n'
            printf 'Requires Docker and curl. Keeps existing installations intact.\n'
            printf 'Default limits: probes 10s, image pull 900s, UI startup 90s.\n'
            printf -- '--timeout overrides each limit (1-900 seconds).\n'
            exit 0 ;;
        --dry-run) dry_run=1; shift ;;
        --timeout)
            [[ $# -ge 2 ]] || fail 'Use --help for supported options.'
            [[ "$2" =~ ^[1-9][0-9]{0,2}$ ]] && [[ "$2" -le 900 ]] \
                || fail 'Timeout must be an integer from 1 to 900 seconds.'
            probe_timeout=$2; pull_timeout=$2; start_timeout=$2; shift 2 ;;
        *) fail 'Use --help for supported options.' ;;
    esac
done
case "$(uname -s 2>/dev/null)" in
    Darwin|Linux) ;;
    *) fail 'Use a Mac or Linux terminal with a local Docker engine.' ;;
esac
command -v docker >/dev/null || fail 'Docker CLI missing. Install Docker Desktop on Mac or Docker Engine on Linux.'
command -v curl >/dev/null || fail 'curl is required to check the local setup page.'
output=$(mktemp)
# Capture diagnostics privately: raw Docker errors may contain local paths.
# Kill/reap only our direct CLI process; never stop a daemon or a container.
bounded() {
    local limit=$1 deadline next_note status
    shift
    "$@" > "$output" 2>/dev/null &
    active=$!
    deadline=$((SECONDS + limit)); next_note=$((SECONDS + 10))
    while kill -0 "$active" 2>/dev/null; do
        if [[ "$SECONDS" -ge "$deadline" ]]; then
            kill -TERM "$active" 2>/dev/null || true
            kill -KILL "$active" 2>/dev/null || true
            wait "$active" 2>/dev/null || true
            active=
            return 124
        fi
        if [[ "$SECONDS" -ge "$next_note" ]]; then
            printf 'Still waiting for the current step...\n'
            next_note=$((SECONDS + 10))
        fi
        sleep 0.1
    done
    if wait "$active"; then status=0; else status=$?; fi
    active=
    return "$status"
}
printf 'Checking the selected local Docker engine...\n'
endpoint=${DOCKER_HOST:-}
if [[ -n "${DOCKER_CONTEXT:-}" ]]; then
    bounded "$probe_timeout" docker context inspect "$DOCKER_CONTEXT" --format '{{.Endpoints.docker.Host}}' \
        || fail 'Context inspection failed or timed out. Check Docker Desktop and your selected context.'
    endpoint=$(cat "$output")
elif [[ -z "$endpoint" ]]; then
    bounded "$probe_timeout" docker context inspect --format '{{.Endpoints.docker.Host}}' \
        || fail 'Context inspection failed or timed out. Check Docker Desktop and your selected context.'
    endpoint=$(cat "$output")
fi
case "$endpoint" in
    unix:///*) ;;
    *)
        # Match the entire authority: a loopback-looking userinfo prefix must
        # never allow a remote host, path, query or non-numeric port through.
        [[ "$endpoint" =~ ^tcp://(127[.]0[.]0[.]1|localhost):([1-9][0-9]{0,4})$ ]] \
            && [[ "${BASH_REMATCH[2]}" -le 65535 ]] \
            || fail 'A local Docker context is required. No remote engine was contacted.' ;;
esac
# Every later command must use the address we validated, even if the selected
# context changes during the pull. DOCKER_CONTEXT takes precedence over HOST.
export DOCKER_HOST="$endpoint"
unset DOCKER_CONTEXT
bounded "$probe_timeout" docker info --format '{{.OSType}}|{{.Architecture}}' \
    || fail 'Engine check failed or timed out. On Mac, open Docker Desktop; on Linux, check engine status and access.'
case "$(cat "$output")" in
    linux\|amd64|linux\|x86_64|linux\|arm64|linux\|aarch64) ;;
    *) fail 'The engine must run Linux amd64 or arm64 containers.' ;;
esac
printf 'Checking for an existing installation...\n'
contains_line() {
    local expected=$1 line
    while IFS= read -r line || [[ -n "$line" ]]; do
        if [[ "$line" = "$expected" ]]; then return 0; fi
    done < "$output"
    return 1
}
check_existing() {
    local volume
    bounded "$probe_timeout" docker container ls --all --filter "name=$name" --format '{{.Names}}' \
        || fail 'Could not check existing containers. No install was started.'
    if contains_line "$name"; then
        fail 'Container orkestr already exists. Keep using that installation; nothing was replaced.'
    fi
    for volume in orkestr-state orkestr-credentials; do
        bounded "$probe_timeout" docker volume ls --filter "name=$volume" --format '{{.Name}}' \
            || fail 'Could not check existing volumes. No install was started.'
        if contains_line "$volume"; then
            fail 'Orkestr data volumes already exist. Nothing was replaced; this helper does not perform upgrades.'
        fi
    done
}
check_existing
run_args=(run -d --name "$name" --cap-add SYS_PTRACE -p 127.0.0.1:19822:19823
    -v orkestr-state:/state -v orkestr-credentials:/credentials "$image")
if [[ "$dry_run" = 1 ]]; then
    printf 'Dry run: local prerequisites passed; no pull or container creation performed.\n'
    printf 'docker'; printf ' %q' "${run_args[@]}"; printf '\n'
    exit 0
fi
printf 'Pulling public beta.6 (limit %ss)...\n' "$pull_timeout"
bounded "$pull_timeout" docker pull "$image" \
    || fail 'Image pull failed or timed out. No container start was requested.'
printf 'Rechecking names after the download...\n'
check_existing
printf 'Starting Orkestr on loopback only...\n'
bounded "$probe_timeout" docker "${run_args[@]}" \
    || fail 'Container start was not confirmed. Inspect container orkestr before retrying; no cleanup or second start was attempted.'
printf 'Waiting for the local setup page (limit %ss)...\n' "$start_timeout"
deadline=$((SECONDS + start_timeout))
ready=0
while [[ "$SECONDS" -lt "$deadline" ]]; do
    # Ignore curlrc and proxy settings for this strictly local page probe.
    if bounded "$probe_timeout" curl --disable --noproxy '*' --fail --silent --show-error \
        --connect-timeout 2 --max-time 3 --output /dev/null http://127.0.0.1:19822; then
        ready=1; break
    fi
    sleep 0.2
done
[[ "$ready" = 1 ]] || fail 'The setup page did not answer in time. Keep the container and volumes; inspect the installation before retrying.'
printf 'Setup page answered: http://127.0.0.1:19822\n'
printf 'Beta.6 uses First-time setup. Find its setup token locally with: docker logs orkestr\n'
printf 'Keep that token private. Then create your Orkestr account and connect models in the browser.\n'
printf 'A setup page response does not prove a provider login or a model answer.\n'
