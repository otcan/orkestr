// A file the agent of a delegated thread attaches to its reply, through the
// delegated adapter's real HTTP server, ledger, worker, reply_files export and
// download route (v2/compat/v1_runtime, with a SYNTHETIC Core) and the real V1
// server, importer and /mcp: examples/mcp-file-download/e2e-delegated-reply.mjs.
// Needs python3 (as the adapter's own tests do); skipped without it.
import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const script = fileURLToPath(new URL("../examples/mcp-file-download/e2e-delegated-reply.mjs", import.meta.url));
let python = true;
try { execFileSync("python3", ["--version"], { stdio: "ignore" }); } catch { python = false; }

test("a delegated reply's 2 MiB file goes through the real adapter route and the importer to /mcp", { skip: !python && "python3 not available" }, async (t) => {
  const { stdout } = await promisify(execFile)(process.execPath, [script, "--size-bytes", String(2 * 1024 * 1024)], { env: { PATH: process.env.PATH }, timeout: 240_000 });
  const receipt = JSON.parse(stdout.trim().split("\n").pop());
  t.diagnostic(JSON.stringify(receipt.report));
  assert.equal(receipt.ok, true, JSON.stringify(receipt));
  assert.equal(receipt.checks.length, 13);
});
