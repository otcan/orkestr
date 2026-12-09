// The end-to-end example (examples/mcp-file-download/e2e-synthetic.mjs) at a
// CI-friendly size: real server, OAuth consent with file access, /mcp route,
// command-line download, resume, small file, revocation. Synthetic only.
import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { promisify } from "node:util";

const run = promisify(execFile);
const SCRIPT = fileURLToPath(new URL("../examples/mcp-file-download/e2e-synthetic.mjs", import.meta.url));

test("the synthetic end-to-end download exercise passes every check", async (t) => {
  const { stdout } = await run(process.execPath, [SCRIPT, "--size-bytes", String(1024 * 1024 + 7)], { env: { PATH: process.env.PATH }, timeout: 180_000 });
  const receipt = JSON.parse(stdout.trim().split("\n").pop());
  t.diagnostic(`calls ${receipt.full?.calls}, ${receipt.full?.ms} ms`);
  assert.equal(receipt.ok, true, JSON.stringify(receipt));
  assert.equal(receipt.full.calls, Math.ceil((1024 * 1024 + 7) / (48 * 1024)));
  assert.equal(receipt.resume.resumedFrom, 3 * 48 * 1024);
  assert.deepEqual(receipt.checks.filter((entry) => !entry.ok), []);
  assert.equal(receipt.checks.length, 12);
});
