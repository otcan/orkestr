# Updated native Apple Silicon Bash 3.2 input — NOT RUN for this source

Installer source `f1def0d3318065ca63c9675eefbe99fded343db0`, SHA256 `c7fdea5cdfe8be9bd143392f532b46851eb5db02b5bc8780227aea760d8d1788`.
The old native Mac run46613602379 qualified installer `b3f1cd3b62d3ea87099ee13cfde5361ff1672b92` only.
This input refreshes the exact script and sixteen offline installer tests for
PR674's strict authority and endpoint-pinning fixes. No workflow edit, runner
allocation, Docker Desktop install, credential, account or provider call.

Use only the existing authorized native Darwin arm64 runner and system Bash3.2.
The existing branch push runs this lane; do not dispatch a duplicate job.
From this folder:

```bash
/usr/bin/shasum -a 256 -c SHA256SUMS
/usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin /bin/bash --noprofile --norc ./run-bash32.sh --approved-existing-runner
```

Retain bash32-results.json plus actual runner/job identity. This is native
parser validation, not Docker acceptance. The unchanged existing workflow also
runs the sixteen offline fixtures when a preinstalled Python is available.
That step is non-gating: inspect its actual test count/exit and fixtures-result.txt;
a skipped or failed fixture step must not be reported as a pass.
Real Mac Docker Desktop acceptance is a separate approved-runner lane.
