#!/usr/bin/env python3
"""Metadata-only Codex 0.173.0 handshake in a fresh isolated directory.

No thread/start, turn/start, model request, login, or provider profile access.
Only public version and handshake field names are printed, never raw metadata.
"""
import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time

LIMIT_SECONDS = 10
MAX_OUTPUT = 65536


def handshake(process, request):
    """Send initialize and close stdin only after its reply: Codex 0.173 can drop
    the reply to a request still in flight at EOF. One deadline covers the reply
    and the child's exit; a reader thread drains stdout throughout, so shutdown
    output never blocks the child and a descendant holding the pipe never blocks
    the probe. Returns (reply or None, outcome); the child is always reaped."""
    deadline = time.monotonic() + LIMIT_SECONDS
    found = {}
    answered = threading.Event()  # the reply, EOF or a refused line

    def remaining():
        return max(0.0, deadline - time.monotonic())

    def drain():
        size = 0
        try:
            for line in process.stdout:
                size += len(line)
                if size > MAX_OUTPUT:
                    found.setdefault("refused", "oversized")
                    return
                if "reply" not in found and line.strip():
                    value = json.loads(line)
                    if isinstance(value, dict) and value.get("id") == 1:
                        found["reply"] = value
                        answered.set()
        except Exception:  # a non-JSON or pathological line, or a closed pipe
            found.setdefault("refused", "invalid")
        finally:
            answered.set()

    reader = threading.Thread(target=drain, daemon=True)
    reader.start()
    outcome = "timeout"
    try:
        process.stdin.write(json.dumps(request) + "\n")
        process.stdin.flush()
        if answered.wait(remaining()):
            outcome = found.get("refused", "ok")
    except OSError:
        outcome = "invalid"
    finally:
        if outcome != "ok":
            process.kill()
        with contextlib.suppress(OSError):
            process.stdin.close()  # EOF bounds the protocol: the only request sent is initialize.
        try:
            process.wait(timeout=remaining())
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()
            outcome = "timeout"
        reader.join(remaining())
    if outcome == "ok":
        outcome = found.get("refused", "ok")  # refused output during shutdown
    return found.get("reply"), outcome


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default="codex")
    parser.add_argument("--scratch-parent", type=Path, required=True)
    args = parser.parse_args()
    binary = shutil.which(args.binary)
    if binary is None:
        raise SystemExit("BLOCKED: Codex executable missing")
    args.scratch_parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="metadata-only-", dir=args.scratch_parent) as scratch:
        env = {key: os.environ[key] for key in ("PATH", "SYSTEMROOT", "TMPDIR") if key in os.environ}
        env.update(HOME=scratch, CODEX_HOME=scratch)
        version = subprocess.run([binary, "--version"], env=env, cwd=scratch,
                                 capture_output=True, text=True, timeout=10, check=True).stdout.strip()
        if version != "codex-cli 0.173.0":
            raise SystemExit("BLOCKED: installed Codex version differs from 0.173.0")
        request = {"id": 1, "method": "initialize", "params": {
            "clientInfo": {"name": "orkestr_v2_probe", "title": "Orkestr v2 metadata probe", "version": "0.0.1"},
            "capabilities": {"experimentalApi": False}}}
        process = subprocess.Popen([binary, "app-server", "--listen", "stdio://"],
                                   cwd=scratch, env=env, stdin=subprocess.PIPE,
                                   stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        reply, outcome = handshake(process, request)
        if outcome == "timeout":
            raise SystemExit("BLOCKED: metadata handshake timed out")
        if outcome == "oversized":
            raise SystemExit("BLOCKED: oversized metadata response")
        if outcome == "invalid":
            raise SystemExit("BLOCKED: invalid metadata response")
        if process.returncode:
            raise SystemExit("BLOCKED: metadata process failed")
        if not reply or not isinstance(reply.get("result"), dict):
            raise SystemExit("BLOCKED: no initialize result")
        print(json.dumps({"version": version, "initialize": "ok", "result_fields": sorted(reply["result"]),
                          "inference": "not_attempted", "auth": "not_checked"}))


if __name__ == "__main__":
    main()
