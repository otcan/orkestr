import assert from "node:assert/strict";
import test from "node:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { parse } from "yaml";
import { validateWorkflow } from "../scripts/security/workflow-policy.mjs";

const source = fs.readFileSync(new URL("../.github/workflows/cache-prune.yml", import.meta.url), "utf8");
const workflow = parse(source);
const script = workflow.jobs.prune.steps[0].run;
const GiB = 1024 ** 3;

test("cache prune workflow is least privilege and passes the workflow policy", () => {
  assert.deepEqual(validateWorkflow(source, "cache-prune.yml"), { jobs: 1, actions: 0 });
  assert.deepEqual(workflow.jobs.prune.permissions, { actions: "write" });
  assert.deepEqual(workflow.permissions, { contents: "read" });
  assert.deepEqual(Object.keys(workflow.on).sort(), ["schedule", "workflow_dispatch"]);
  assert.ok(workflow.on.workflow_dispatch.inputs.dry_run);
  assert.doesNotMatch(source, /secrets\s*[.[]/);
});
test("actions:write is refused anywhere else or with extras", () => {
  assert.throws(() => validateWorkflow(source, "ci.yml"), /workflow_permissions/);
  assert.throws(() => validateWorkflow(source.replace("      actions: write\n", "      actions: write\n      contents: write\n"), "cache-prune.yml"), /workflow_permissions/);
  assert.throws(() => validateWorkflow(source.replace("steps:\n", "steps:\n      - uses: actions/checkout@d23441a48e516b6c34aea4fa41551a30e30af803\n        with: {persist-credentials: false}\n"), "cache-prune.yml"), /workflow_cache_prune_actions/);
});

function run({ caches, runs, dry }) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "cache-prune-"));
  try {
    fs.writeFileSync(path.join(dir, "caches.json"), JSON.stringify(caches));
    fs.writeFileSync(path.join(dir, "runs.json"), JSON.stringify({ workflow_runs: runs }));
    fs.writeFileSync(path.join(dir, "gh"), `#!/bin/bash
case "$1 $2" in
  "cache list") cat "${dir}/caches.json" ;;
  "api repos/o/r/actions/runs?status=in_progress&per_page=100") cat "${dir}/runs.json" ;;
  "api repos/o/r/actions/runs?status=queued&per_page=100") echo '{"workflow_runs":[]}' ;;
  "cache delete") echo "$3" >> "${dir}/deleted" ;;
  *) echo "unexpected gh $*" >&2; exit 9 ;;
esac
`, { mode: 0o755 });
    const result = spawnSync("bash", ["-c", script], {
      env: { PATH: `${dir}:${process.env.PATH}`, GH_REPO: "o/r", DRY_RUN: dry ? "true" : "", BUDGET_BYTES: String(6 * GiB), HOME: dir },
      encoding: "utf8",
    });
    const deleted = fs.existsSync(path.join(dir, "deleted")) ? fs.readFileSync(path.join(dir, "deleted"), "utf8").split("\n").filter(Boolean) : [];
    return { ...result, deleted };
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
}
const cache = (id, gib, accessed, ref = "refs/heads/integration", key = `k${id}`) =>
  ({ id, key, ref, sizeInBytes: gib * GiB, lastAccessedAt: `2026-12-${accessed}T00:00:00Z` });

test("deletes oldest first until under the budget and logs each deletion", () => {
  const r = run({ caches: [cache(1, 3, "10"), cache(2, 3, "11"), cache(3, 3, "12"), cache(4, 3, "13")], runs: [] });
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(r.deleted, ["1", "2"]);
  assert.match(r.stdout, /delete id=1 .*key=k1/);
  assert.match(r.stdout, /delete id=2 .*key=k2/);
  assert.match(r.stdout, /after: 6442450944 bytes/);
});
test("does nothing when already within the budget", () => {
  const r = run({ caches: [cache(1, 3, "10"), cache(2, 3, "11")], runs: [] });
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(r.deleted, []);
});
test("never deletes caches of a ref or commit with a live run", () => {
  const r = run({
    caches: [cache(1, 4, "10", "refs/pull/7/merge"), cache(2, 4, "11", "refs/heads/feat"), cache(3, 4, "12", "refs/heads/x", "build-abc123"), cache(4, 4, "13")],
    runs: [{ event: "pull_request", head_branch: "feat", head_sha: "abc123", pull_requests: [{ number: 7 }] }],
  });
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(r.deleted, ["4"]);
  assert.match(r.stdout, /warning::cache still above budget/);
});
test("dry run logs but deletes nothing", () => {
  const r = run({ caches: [cache(1, 5, "10"), cache(2, 5, "11")], runs: [], dry: true });
  assert.equal(r.status, 0, r.stderr);
  assert.deepEqual(r.deleted, []);
  assert.match(r.stdout, /would-delete id=1 /);
});
