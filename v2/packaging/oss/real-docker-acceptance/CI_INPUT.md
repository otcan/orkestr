# Updated real Docker acceptance input — NOT RUN for this source

Installer source `f1def0d3318065ca63c9675eefbe99fded343db0`, SHA256 `c7fdea5cdfe8be9bd143392f532b46851eb5db02b5bc8780227aea760d8d1788`.
Target is the unchanged public `ghcr.io/otcan/orkestr:v2.0.0-beta.6`,
embedded application source `114a49fbefc97449e74b3cf74be27c3deebfa135`.
The prior Linux run46604445688 qualified installer `b3f1cd3b62d3ea87099ee13cfde5361ff1672b92` only.
This strict-endpoint fix requires a new exact-source run; old results do not carry over.

Use the existing authorized Linux amd64/arm64 disposable CI runners only.
Do not use a shared engine, clear an engine to pass guards, add capacity or spend.
Existing containers/volumes or occupied loopback19822 cause refusal.
From this folder, verify `sha256sum -c SHA256SUMS`, then:

```bash
python3 -B -m unittest -v test_guards.py
python3 -B accept_install.py --approved-disposable-runner --check-only --report eligibility.json
python3 -B accept_install.py --approved-disposable-runner --report real-docker-results.json
```

The flag asserts prior authorization. No automatic retry/reset, accounts or
provider calls. Real checks cover first install/exact-source health/loopback
and mounts; repeat preserves identity; restart preserves marker, identity and
health; success removes only the exact owned container and volumes initially
proven absent. Failure preserves uncertain state. Retain the actual receipts.
The existing workflow's push path skips Linux; the existing CI operator must
reconcile and dispatch the authorized new-source Linux run once.
No workflow configuration change is included here. Mac Docker Desktop,
provider conversation and timer/Stop qualification remain separate.
