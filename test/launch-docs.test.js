import assert from "node:assert/strict";
import fs from "node:fs/promises";
import test from "node:test";

async function read(path) {
  return fs.readFile(path, "utf8");
}

test("public launch docs expose the minimum launch surface", async () => {
  const primary = await read("README.md");
  assert.match(primary, /V2 is the primary application/);
  assert.match(primary, /127\.0\.0\.1:19822:19823/);
  assert.match(primary, /README\.v1\.md/);
  const readme = await read("README.v1.md");
  const contributing = await read("CONTRIBUTING.md");
  const security = await read("SECURITY.md");
  const roadmap = await read("ROADMAP.md");
  const userGuide = await read("docs/user-guide.md");
  const architecture = await read("docs/architecture.md");
  const demoLog = await read("docs/demo-logs/coding-agent-first-run.md");
  const example = await read("examples/coding-agent-demo/README.md");

  assert.match(readme, /Why This Exists/);
  assert.match(readme, /Documentation Map/);
  assert.match(readme, /docker run --name orkestr -p 127\.0\.0\.1:3000:3000 -v orkestr-data:\/data ghcr\.io\/otcan\/orkestr:latest/);
  assert.match(readme, /http:\/\/localhost:3000\//);
  assert.match(readme, /The first visit asks you to create your login/);
  assert.match(readme, /docker exec orkestr orkestr connect approve <code shown on the page>/);
  assert.doesNotMatch(readme, /orkestr\/orkestr:latest/);
  assert.match(readme, /helm install orkestr \.\/charts\/orkestr/);
  assert.match(readme, /curl -fsSL/);
  assert.match(readme, /docs\/user-guide\.md/);
  assert.match(readme, /flowchart LR/);
  assert.match(readme, /Security Model/);
  assert.match(readme, /Docker\/Helm path is the primary OSS demo path/);
  assert.match(readme, /ROADMAP\.md/);
  assert.match(userGuide, /Public Facing Layer/);
  assert.match(userGuide, /Connect WhatsApp/);
  assert.match(userGuide, /Run Codex Agents/);
  assert.match(contributing, /Pull Request Checklist/);
  assert.match(contributing, /Automation Map/);
  assert.match(contributing, /smoke:vps:aws/);
  assert.match(security, /Do not expose/);
  assert.match(security, /out\s+of\s+the\s+box/);
  assert.match(readme, /orkestr-three-screen-demo\.png/);
  assert.match(readme, /generated WhatsApp source panel/);
  assert.match(readme, /TMUX capture/);
  assert.match(roadmap, /disposable fake-data runs/);
  assert.doesNotMatch(roadmap, /Virtual Desktop Generation/);
  assert.match(architecture, /Legacy `\/ng\/\*` paths/);
  assert.match(demoLog, /Coding-agent demo passed/);
  assert.match(readme, /smoke:k3s:oss-demo/);
  assert.match(readme, /Orkestr starts the default `orkestr` thread/);
  assert.match(readme, /\*\*Use my own WhatsApp\*\*: the wizard shows a QR code/);
  assert.match(readme, /The Orkestr relay is invitation-only and needs a broker/);
  assert.match(readme, /Virtual Desk startup wiring/);
  assert.match(example, /Codex signed in from the Orkestr setup page/);
  assert.doesNotMatch(example, /Codex workflow/);
});

test("README Docker check tells the three failures apart without risky advice", async () => {
  const primary = await read("README.md");
  const start = primary.indexOf("## Start V2");
  const section = primary.slice(start, primary.indexOf("\n## ", start + 1));
  assert.match(section, /`docker info` must print the server details/);
  // The messages Docker 29 and older clients actually print, normalized for wrapping.
  const flat = section.replace(/\s+/g, " ");
  for (const message of ["command not found", "failed to connect to the docker API", "Cannot connect to the Docker daemon", "permission denied while trying to connect"]) {
    assert.ok(flat.includes(message), message);
  }
  assert.match(section, /equivalent to root/);
  assert.match(section, /docs\.docker\.com\/engine\/install\/linux-postinstall\//);
  assert.match(section, /Orkestr is untested with it/);
  assert.match(section, /Do not change the\s+permissions of `docker\.sock`/);
  // No commands that widen Docker access or bypass it on the reader's host.
  assert.doesNotMatch(section, /\bsudo\b|usermod|newgrp|chmod|chown|groupadd/);
  // The started check stays.
  assert.match(section, /docker ps --filter name=orkestr/);
});
