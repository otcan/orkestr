import crypto from "node:crypto";
import { constants as fsConstants } from "node:fs";
import fs from "node:fs/promises";
import path from "node:path";
import { dataPaths } from "../../storage/src/paths.js";

const markdownLinkPattern = /!?\[[^\]\n]*]\(([^)\n]+)\)/g;
const plainSandboxUriPattern = /(?:sandbox:\/(?!\/)|file:\/\/\/)[^\s<>"'`\])}]+/gi;
const trailingUriPunctuationPattern = /[.,;:!?]+$/;

function pickString(...values) {
  for (const value of values) {
    const text = String(value || "").trim();
    if (text) return text;
  }
  return "";
}

function safeThreadId(threadId) {
  return String(threadId || "").replace(/[^a-zA-Z0-9_.-]/g, "_") || "default";
}

export function safeSandboxArtifactFilename(value = "artifact") {
  return path.basename(String(value || "artifact"))
    .replace(/[^a-zA-Z0-9_. -]/g, "_")
    .slice(0, 200) || "artifact";
}

export function sandboxArtifactMaxBytes(env = process.env) {
  const value = Number(
    env.ORKESTR_THREAD_ATTACHMENT_MAX_BYTES ||
      env.ORKESTR_THREAD_ARTIFACT_MAX_BYTES ||
      25 * 1024 * 1024,
  );
  return Number.isFinite(value) && value > 0 ? value : 25 * 1024 * 1024;
}

function uriReferenceHash(scheme, filePath) {
  return crypto.createHash("sha256").update(`${scheme}\n${filePath}`).digest("hex");
}

function parseSandboxArtifactUri(value = "") {
  const target = String(value || "").trim().replace(/^<|>$/g, "");
  const match = target.match(/^(sandbox:|file:)(.*)$/i);
  if (!match) return null;
  const scheme = match[1].toLowerCase();
  const suffix = match[2];
  const supported = scheme === "sandbox:"
    ? suffix.startsWith("/") && !suffix.startsWith("//")
    : suffix.startsWith("///") && !suffix.startsWith("////");
  if (!supported) {
    return { ok: false, reason: "attachment_uri_not_absolute", scheme, filename: "artifact" };
  }
  const encodedPath = scheme === "file:" ? suffix.slice(2) : suffix;
  if (encodedPath.includes("?") || encodedPath.includes("#")) {
    return { ok: false, reason: "attachment_uri_ambiguous", scheme, filename: "artifact" };
  }
  let decoded = "";
  try {
    decoded = decodeURIComponent(encodedPath);
  } catch {
    return { ok: false, reason: "attachment_uri_invalid_encoding", scheme, filename: "artifact" };
  }
  const filename = safeSandboxArtifactFilename(path.basename(decoded));
  if (!decoded || decoded.includes("\0") || decoded.includes("\\") || !path.isAbsolute(decoded)) {
    return { ok: false, reason: "attachment_uri_not_absolute", scheme, filename };
  }
  if (decoded.split(/[\\/]+/g).includes("..")) {
    return { ok: false, reason: "attachment_uri_traversal", scheme, filename };
  }
  const filePath = path.resolve(decoded);
  return {
    ok: true,
    scheme,
    path: filePath,
    filename,
    uriHash: uriReferenceHash(scheme, filePath),
  };
}

function referenceForMatch({ raw, target, start, end, source }) {
  const parsed = parseSandboxArtifactUri(target);
  if (!parsed) return null;
  return { ...parsed, raw, target, start, end, source };
}

export function extractSandboxArtifactUriReferences(text = "") {
  const source = String(text || "");
  const references = [];
  const markdownRanges = [];
  for (const match of source.matchAll(markdownLinkPattern)) {
    const start = Number(match.index || 0);
    const end = start + match[0].length;
    const reference = referenceForMatch({
      raw: match[0],
      target: match[1],
      start,
      end,
      source: "sandbox_markdown_uri",
    });
    if (!reference) continue;
    references.push(reference);
    markdownRanges.push([start, end]);
  }
  for (const match of source.matchAll(plainSandboxUriPattern)) {
    const start = Number(match.index || 0);
    if (markdownRanges.some(([left, right]) => start >= left && start < right)) continue;
    const raw = match[0].replace(trailingUriPunctuationPattern, "");
    const reference = referenceForMatch({
      raw,
      target: raw,
      start,
      end: start + raw.length,
      source: "sandbox_plain_uri",
    });
    if (reference) references.push(reference);
  }
  return references.sort((left, right) => left.start - right.start);
}

export function sandboxArtifactPathCandidates(text = "") {
  return extractSandboxArtifactUriReferences(text).map((reference) => reference.ok
    ? {
        path: reference.path,
        raw: reference.raw,
        filename: reference.filename,
        sandboxArtifact: true,
        sandboxUriHash: reference.uriHash,
        source: reference.source,
      }
    : {
        invalid: true,
        raw: reference.raw,
        filename: reference.filename,
        reason: reference.reason,
        sandboxArtifact: true,
        source: reference.source,
      });
}

export function rewriteSandboxArtifactUris(text = "", references = [], acceptedUriHashes = new Set()) {
  let rewritten = String(text || "");
  for (const reference of [...references].sort((left, right) => right.start - left.start)) {
    const accepted = reference.ok && acceptedUriHashes.has(reference.uriHash);
    const replacement = accepted
      ? `Attached: ${safeSandboxArtifactFilename(reference.filename)}`
      : "Attachment unavailable";
    rewritten = `${rewritten.slice(0, reference.start)}${replacement}${rewritten.slice(reference.end)}`;
  }
  return rewritten;
}

export async function readSandboxArtifactSource(filePath, maxBytes) {
  const expectedPath = path.resolve(String(filePath || ""));
  const confirmedPath = await fs.realpath(expectedPath).catch(() => "");
  if (!confirmedPath) return { ok: false, reason: "attachment_path_missing" };
  if (confirmedPath !== expectedPath) return { ok: false, reason: "attachment_path_changed" };
  let handle = null;
  try {
    handle = await fs.open(expectedPath, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW || 0));
    const stats = await handle.stat();
    if (!stats.isFile()) return { ok: false, reason: "attachment_path_not_file" };
    if (stats.size > maxBytes) {
      return { ok: false, reason: "attachment_too_large", size: stats.size, maxBytes };
    }
    const chunks = [];
    let size = 0;
    while (true) {
      const chunk = Buffer.alloc(Math.min(64 * 1024, maxBytes - size + 1));
      const { bytesRead } = await handle.read(chunk, 0, chunk.length, null);
      if (!bytesRead) break;
      size += bytesRead;
      if (size > maxBytes) return { ok: false, reason: "attachment_too_large", size, maxBytes };
      chunks.push(chunk.subarray(0, bytesRead));
    }
    const after = await handle.stat();
    if (after.size !== stats.size || after.mtimeMs !== stats.mtimeMs || after.ctimeMs !== stats.ctimeMs) {
      return { ok: false, reason: "attachment_path_changed" };
    }
    const buffer = Buffer.concat(chunks, size);
    return { ok: true, buffer, stats };
  } catch {
    return { ok: false, reason: "attachment_read_failed" };
  } finally {
    await handle?.close().catch(() => {});
  }
}

// Options for callers that must not read or replace more than they wrote
// (the thread bridge): `existingMaxBytes` bounds the read of a file already
// at the destination (readSandboxArtifactSource: no symlink, bounded), and
// `refuseMismatch` throws sandbox_artifact_materialization_conflict instead
// of replacing a different file there. Without them nothing changes.
export async function materializeSandboxArtifact({ thread = {}, filename = "artifact", buffer, sha256 = "", env = process.env, existingMaxBytes = 0, refuseMismatch = false } = {}) {
  const bytes = Buffer.isBuffer(buffer) ? buffer : Buffer.from(buffer || "");
  const digest = pickString(sha256) || crypto.createHash("sha256").update(bytes).digest("hex");
  const paths = dataPaths(env);
  const artifactDir = path.join(paths.home, "uploads", safeThreadId(pickString(thread.id, thread.threadId)), "artifacts");
  const storedName = `${digest}-${safeSandboxArtifactFilename(filename)}`;
  const destination = path.join(artifactDir, storedName);
  await fs.mkdir(artifactDir, { recursive: true, mode: 0o700 });
  if (await fs.realpath(artifactDir) !== path.resolve(artifactDir)) throw new Error("sandbox_artifact_directory_changed");
  await fs.chmod(artifactDir, 0o700);
  const existingStats = await fs.lstat(destination).catch(() => null);
  const readExisting = async () => {
    if (!(existingMaxBytes > 0)) return fs.readFile(destination).catch(() => null);
    const source = await readSandboxArtifactSource(destination, existingMaxBytes);
    return source.ok ? source.buffer : null;
  };
  const existing = existingStats?.isFile() && !existingStats.isSymbolicLink() ? await readExisting() : null;
  if (existing && crypto.createHash("sha256").update(existing).digest("hex") === digest) {
    return { path: destination, sha256: digest, reused: true };
  }
  if (refuseMismatch && existingStats) throw new Error("sandbox_artifact_materialization_conflict");
  const temporary = path.join(artifactDir, `.${storedName}.${crypto.randomUUID()}.tmp`);
  await fs.writeFile(temporary, bytes, { flag: "wx", mode: 0o600 });
  try {
    const handle = await fs.open(temporary, "r+");
    try { await handle.sync(); } finally { await handle.close(); }
    await fs.rename(temporary, destination);
  } catch (error) {
    await fs.rm(temporary, { force: true }).catch(() => {});
    if (error?.code !== "EEXIST") throw error;
    const concurrentStats = await fs.lstat(destination).catch(() => null);
    const concurrent = concurrentStats?.isFile() && !concurrentStats.isSymbolicLink()
      ? await readExisting()
      : null;
    if (!concurrent || crypto.createHash("sha256").update(concurrent).digest("hex") !== digest) {
      throw new Error("sandbox_artifact_materialization_conflict");
    }
  }
  await fs.chmod(destination, 0o600).catch(() => {});
  if (process.platform !== "win32") {
    const directory = await fs.open(artifactDir, "r");
    try { await directory.sync(); } finally { await directory.close(); }
  }
  return { path: destination, sha256: digest, reused: false };
}

// Put an already verified file (a finished chunked upload of the thread
// bridge) into the thread's artifacts under the same content-addressed name
// materializeSandboxArtifact uses, without reading it into memory: a copy of
// `sourcePath` (copyFile into a private temporary name, synced, then linked to
// the final name), 0600. A copy and not a link, so the attached file shares no
// inode with the caller's source: removing the source later does not touch
// it (a reader that checks the file did not change while it read is not
// disturbed). The copy is hashed (streaming) and must match `sha256`. An
// identical file already there (same size, sha256 by a streaming read of at
// most `size` bytes, no symlink) is reused; a different one is never replaced
// (sandbox_artifact_materialization_conflict). The caller removes its source.
export async function installSandboxArtifactFile({ thread = {}, filename = "artifact", sourcePath, sha256, size, env = process.env } = {}) {
  const digest = pickString(sha256);
  if (!/^[0-9a-f]{64}$/.test(digest) || !Number.isSafeInteger(size) || size < 1) throw new Error("sandbox_artifact_source_invalid");
  const paths = dataPaths(env);
  const artifactDir = path.join(paths.home, "uploads", safeThreadId(pickString(thread.id, thread.threadId)), "artifacts");
  const storedName = `${digest}-${safeSandboxArtifactFilename(filename)}`;
  const destination = path.join(artifactDir, storedName);
  await fs.mkdir(artifactDir, { recursive: true, mode: 0o700 });
  if (await fs.realpath(artifactDir) !== path.resolve(artifactDir)) throw new Error("sandbox_artifact_directory_changed");
  await fs.chmod(artifactDir, 0o700);
  const sameFile = async (candidate = destination) => {
    let handle = null;
    try {
      handle = await fs.open(candidate, fsConstants.O_RDONLY | (fsConstants.O_NOFOLLOW || 0));
      const stats = await handle.stat();
      if (!stats.isFile() || stats.size !== size) return false;
      const hash = crypto.createHash("sha256");
      const chunk = Buffer.alloc(64 * 1024);
      let read = 0;
      while (read < size) {
        const { bytesRead } = await handle.read(chunk, 0, Math.min(chunk.length, size - read), read);
        if (!bytesRead) return false;
        hash.update(chunk.subarray(0, bytesRead));
        read += bytesRead;
      }
      return hash.digest("hex") === digest;
    } catch {
      return false;
    } finally {
      await handle?.close().catch(() => {});
    }
  };
  if (await fs.lstat(destination).catch(() => null)) {
    if (await sameFile()) return { path: destination, sha256: digest, reused: true };
    throw new Error("sandbox_artifact_materialization_conflict");
  }
  const temporary = path.join(artifactDir, `.${storedName}.${crypto.randomUUID()}.tmp`);
  try {
    await fs.copyFile(sourcePath, temporary, fsConstants.COPYFILE_EXCL);
    await fs.chmod(temporary, 0o600);
    const handle = await fs.open(temporary, "r+");
    try { await handle.sync(); } finally { await handle.close(); }
    // The copy itself is what gets attached: check it, not only the source.
    if (!await sameFile(temporary)) throw new Error("sandbox_artifact_source_invalid");
    try {
      await fs.link(temporary, destination);
    } catch (error) {
      if (error?.code !== "EEXIST") throw error;
      if (await sameFile()) return { path: destination, sha256: digest, reused: true };
      throw new Error("sandbox_artifact_materialization_conflict");
    }
  } finally {
    await fs.rm(temporary, { force: true }).catch(() => {});
  }
  await fs.chmod(destination, 0o600).catch(() => {});
  if (process.platform !== "win32") {
    const directory = await fs.open(artifactDir, "r");
    try { await directory.sync(); } finally { await directory.close(); }
  }
  return { path: destination, sha256: digest, reused: false };
}

export async function resolveSandboxArtifactCandidate({ candidate, thread, env, classifyPath, metadataForPath } = {}) {
  const outcome = (status, reason = "", extra = {}) => ({
    status,
    filename: safeSandboxArtifactFilename(candidate?.filename || "artifact"),
    reason,
    ...extra,
  });
  let realPath = path.resolve(String(candidate?.path || ""));
  try {
    realPath = await fs.realpath(realPath);
  } catch {
    return {
      skipped: { path: candidate?.path || "", raw: "", reason: "attachment_path_missing" },
      outcome: outcome("skipped", "attachment_path_missing"),
    };
  }
  const policy = classifyPath(realPath);
  if (!policy.ok) {
    return {
      skipped: { path: realPath, raw: "", reason: policy.reason },
      outcome: outcome("skipped", policy.reason),
    };
  }
  const source = await readSandboxArtifactSource(realPath, sandboxArtifactMaxBytes(env));
  if (!source.ok) {
    const details = {
      ...(source.size ? { size: source.size } : {}),
      ...(source.maxBytes ? { maxBytes: source.maxBytes } : {}),
    };
    return {
      skipped: { path: realPath, raw: "", reason: source.reason, ...details },
      outcome: outcome("skipped", source.reason, details),
    };
  }
  const sha256 = crypto.createHash("sha256").update(source.buffer).digest("hex");
  const materialized = await materializeSandboxArtifact({
    thread,
    filename: candidate.filename || path.basename(realPath),
    buffer: source.buffer,
    sha256,
    env,
  });
  const durableStats = await fs.stat(materialized.path);
  const attachment = metadataForPath({
    ...candidate,
    attachment: {
      filename: candidate.filename || path.basename(realPath),
      source: "sandbox_artifact",
      sandboxUriHash: candidate.sandboxUriHash,
      sha256,
      materialized: true,
    },
  }, materialized.path, durableStats);
  return {
    attachment,
    outcome: outcome(materialized.reused ? "reused" : "materialized", "", {
      attachmentId: attachment.id,
      size: attachment.size,
    }),
  };
}
