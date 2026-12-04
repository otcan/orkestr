"""Durable Orkestr Core inbox and Codex transcript outbox."""

import contextlib
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import time
import uuid

from coordinator_journal import evidence_line, markers, scan_turn, split_reply
from coordinator_storage import (CORE_READER, HOST_RUN_SQL, MESSAGE_SQL, POST_SQL, RECEIPT_SQL,
                                 atomic_write, command, lock, log, read_core)


@dataclass(frozen=True)
class Settings:
    state: Path
    workspace: Path
    attachment: Path
    sessions: Path
    conversation: str
    core: Path
    model: str
    effort: str
    whatsapp_header: str
    codex_command: str = "codex"
    codex_options: tuple[str, ...] = ()
    core_reader_command: tuple[str, ...] = ()
    reply_command: tuple[str, ...] = ()


SKIP = ("[Orkestr timer", "Orkestr update is finished", "(Resent by Orkestr")
ACKNOWLEDGEMENT = "On it — still working on the previous step, I'll answer shortly."
UNCLAIMED = "done = 0 AND batch_key IS NULL AND offset IS NULL AND turn IS NULL"
OWNER = "kind = 'message' AND label = 'WhatsApp'"
CONTEXT = "kind = 'post' OR label IN ('peer note', 'connected assistant', 'host tool result')"
POST_MAX_AGE = 30 * 60
ACK_WAIT = 20
ACK_INTERVAL = 5 * 60
TURN_POLL_INTERVAL = 2


class Coordinator:
    def __init__(self, settings, test_root=None, *, verify_route=None):
        self.settings = settings
        self.verify_route = verify_route
        self.test = test_root is not None
        self.state = test_root if self.test else settings.state
        self.work = test_root if self.test else settings.workspace
        self.attach = self.state / "attached.json" if self.test else settings.attachment
        self.conversation = "local-test" if self.test else settings.conversation
        self.core = self.state / "core.sqlite3" if self.test else settings.core
        self.state.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.db = sqlite3.connect(self.state / "coordinator.sqlite3", timeout=15)
        self.db.row_factory = sqlite3.Row
        self.db.executescript("""
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS inbox (
                ordinal INTEGER PRIMARY KEY, key TEXT UNIQUE NOT NULL, kind TEXT NOT NULL,
                position INTEGER NOT NULL, occurred TEXT NOT NULL, label TEXT NOT NULL,
                body TEXT NOT NULL, offset INTEGER, turn TEXT, evidence TEXT,
                done INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS outbox (
                inbox_key TEXT NOT NULL, part INTEGER NOT NULL, text TEXT NOT NULL,
                receipt TEXT, PRIMARY KEY(inbox_key, part)
            );
        """)
        columns = {row["name"] for row in self.db.execute("PRAGMA table_info(inbox)")}
        with self.db:
            if "batch_key" not in columns:
                self.db.execute("ALTER TABLE inbox ADD COLUMN batch_key TEXT")
            if "acknowledged" not in columns:
                self.db.execute("ALTER TABLE inbox ADD COLUMN acknowledged INTEGER NOT NULL DEFAULT 0")
        self.last_heartbeat = 0
        self.child = None

    def get(self, name):
        row = self.db.execute("SELECT value FROM meta WHERE name = ?", (name,)).fetchone()
        return row[0] if row else None

    def set(self, name, value):
        self.db.execute("INSERT OR REPLACE INTO meta VALUES (?, ?)", (name, value))

    @property
    def session(self):
        return self.get("session")

    def query(self, kind, value):
        queries = {"message": MESSAGE_SQL, "post": POST_SQL, "receipt": RECEIPT_SQL,
                   "host_runs": HOST_RUN_SQL}
        if self.test or not self.settings.core_reader_command:
            return read_core(self.core, queries[kind], self.conversation, value)
        return json.loads(command([
            *self.settings.core_reader_command, "-c", CORE_READER, self.core.as_uri(),
            queries[kind], self.conversation, str(value),
        ]))

    def transcript(self):
        if not self.session:
            raise RuntimeError("Coordinator session is not seeded")
        paths = list(self.settings.sessions.glob(f"*/*/*/rollout-*-{self.session}.jsonl"))
        if len(paths) != 1:
            raise RuntimeError("Expected one Codex session transcript")
        return paths[0]

    def codex(self, prompt, *, resume):
        args = [self.settings.codex_command, "--no-daemon", "exec"]
        if resume:
            args += ["resume", self.session]
        else:
            args += ["-C", str(self.work)]
        args += [*self.settings.codex_options, "--model", self.settings.model,
                 "-c", f"model_reasoning_effort={json.dumps(self.settings.effort)}", "--json",
                 "--disable", "hooks", "--disable", "multi_agent", "--disable", "multi_agent_v2",
                 "--disable", "goals"]
        if self.test:
            args += ["--ignore-user-config", "--ignore-rules"]
        args.append("-")
        env = os.environ.copy()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        env["ORKESTR_POST_DRY_RUN"] = "1"  # only the outbox process can mirror a reply
        if resume:
            env["ORKESTR_API_SESSION_ID"] = self.session
        else:
            env.pop("ORKESTR_API_SESSION_ID", None)
        with (self.state / "turn.jsonl").open("w+b") as output:
            self.child = subprocess.Popen(
                args, cwd=self.work, stdin=subprocess.PIPE, stdout=output,
                stderr=subprocess.DEVNULL, env=env, start_new_session=True,
            )
            try:
                try:
                    self.child.stdin.write(prompt.encode())
                    self.child.stdin.close()
                except BrokenPipeError:
                    pass
                next_poll = 0
                while self.child.poll() is None:
                    if resume:
                        self.beat()
                        if time.monotonic() >= next_poll:
                            self.poll_during_turn()
                            next_poll = time.monotonic() + TURN_POLL_INTERVAL
                    time.sleep(0.5)
                status = self.child.returncode
            finally:
                self.stop_child()
            if not resume:
                if status:
                    raise RuntimeError(f"Codex seed failed with exit {status}")
                output.seek(0)
                for line in output:
                    event = json.loads(line)
                    if event["type"] == "thread.started":
                        return str(uuid.UUID(event["thread_id"]))
                raise RuntimeError("Codex did not emit a session ID")
            return status

    def stop_child(self):
        if self.child is not None:
            if self.child.poll() is None:
                with contextlib.suppress(ProcessLookupError):
                    os.killpg(self.child.pid, signal.SIGKILL)
                self.child.wait()
            self.child = None

    def seed(self):
        if not self.session:
            sid = self.codex(
                "Initialize this durable coordinator session offline. Read the supplied standing "
                "instructions. Do not start work, call tools, attach to chats or send anything. "
                "Return exactly NO_REPLY.", resume=False,
            )
            with self.db:
                self.set("session", sid)
        path = self.transcript()
        with path.open() as handle:
            metadata = json.loads(handle.readline())["payload"]
        if metadata["id"] != self.session or Path(metadata["cwd"]) != self.work:
            raise RuntimeError("Seed session metadata mismatch")
        log(f"Seeded {self.settings.model} {self.settings.effort} session {self.session}")

    def attachment(self):
        return json.loads(self.attach.read_text())

    def live(self):
        try:
            record = self.attachment()
            return record["session"] == self.session and record["live_until"] >= time.time()
        except (OSError, ValueError, KeyError, TypeError):
            return False

    def write_attach(self, session, live=True):
        now = int(time.time())
        record = dict(session=session, refreshed_at=now, live_until=now + 180 if live else now - 1,
                      note="Refreshed by the attached Orkestr coordinator. Stale = not attached.")
        atomic_write(self.attach, json.dumps(record) + "\n", 0o644)

    def beat(self):
        if time.monotonic() - self.last_heartbeat < 30:
            return
        with lock(self.state / "attach.lock"):
            if self.get("active") != "1" or self.attachment()["session"] != self.session:
                raise RuntimeError("Codex no longer owns the attachment")
            self.write_attach(self.session)
        self.last_heartbeat = time.monotonic()

    def initialize_cursors(self, sequence, post_ms):
        with self.db:
            self.set("sequence", sequence)
            self.set("post_cursor", post_ms + 1)
            self.set("post_seen", post_ms)

    def poll(self):
        seq = int(self.get("sequence"))
        post_ms = int(self.get("post_cursor"))
        messages = self.query("message", seq)
        posts = self.query("post", post_ms)
        with self.db:
            for seq, occurred, body, request_key in messages:
                body = body.strip()
                if body.startswith("[Chat rules") and "]" in body:
                    body = body.split("]", 1)[1].strip()
                if not body or body.startswith(SKIP):
                    continue
                via = ("host tool result" if (request_key or "").startswith("automatic-host-result-") else
                       "peer note" if body.startswith("[Note from thread ") else
                       "connected assistant" if body.startswith("[Orkestr V1: Connected assistant]") else
                       "WhatsApp" if body.startswith(self.settings.whatsapp_header) else "web")
                self.enqueue(f"message-{seq}", "message", seq, occurred, via, body)
            for identity, post_ms, label, body in posts:
                self.enqueue(f"post-{identity}", "post", post_ms, str(post_ms), label, body)
            self.set("sequence", seq)
            self.set("post_cursor", post_ms)
            if posts:
                self.set("post_seen", post_ms)
        return len(messages) == 100

    def enqueue(self, key, kind, position, occurred, label, body):
        self.db.execute(
            "INSERT OR IGNORE INTO inbox (key, kind, position, occurred, label, body) VALUES (?, ?, ?, ?, ?, ?)",
            (key, kind, position, occurred, label, body),
        )

    def head(self):
        return self.db.execute("SELECT * FROM inbox WHERE done = 0 ORDER BY ordinal LIMIT 1").fetchone()

    def skip_stale(self):
        # Also check older queued web messages whose host-result request key
        # predated the inbox label. Only Core's source fence proves a run ended.
        candidates = self.db.execute(f"""
            SELECT position FROM inbox WHERE {UNCLAIMED}
            AND kind = 'message' AND label IN ('host tool result', 'web') ORDER BY position
        """).fetchall()
        runs = self.query("host_runs", json.dumps([row[0] for row in candidates])) if candidates else []
        with self.db:
            self.db.executemany(f"""
                UPDATE inbox SET label = 'host tool result' WHERE {UNCLAIMED}
                AND kind = 'message' AND label = 'web' AND position = ?
            """, ((position,) for position, _ in runs))
            skipped = self.db.execute(f"""
                UPDATE inbox SET done = 2 WHERE {UNCLAIMED}
                AND kind = 'post' AND position < ? RETURNING key
            """, ((time.time() - POST_MAX_AGE) * 1000,)).fetchall()
            for position, ended in runs:
                if ended:
                    skipped.extend(self.db.execute(f"""
                        UPDATE inbox SET done = 2 WHERE {UNCLAIMED}
                        AND kind = 'message' AND label = 'host tool result' AND position = ? RETURNING key
                    """, (position,)).fetchall())
        for row in skipped:
            log(f"Skipped {row['key']}")

    def claim(self, offset):
        # An interrupted turn keeps its original membership and outbox key.
        row = self.db.execute("""
            SELECT * FROM inbox WHERE done = 0 AND offset IS NOT NULL ORDER BY ordinal LIMIT 1
        """).fetchone()
        if row:
            return row
        self.skip_stale()
        row = self.db.execute(f"""
            SELECT *, ({OWNER}) AS owner, ({CONTEXT}) AS context FROM inbox WHERE {UNCLAIMED}
            ORDER BY owner DESC, CASE WHEN ({OWNER}) THEN position ELSE ordinal END LIMIT 1
        """).fetchone()
        if row is None:
            return None
        key = row["key"]
        with self.db:
            if row["owner"] or row["context"]:
                self.db.execute(f"""
                    UPDATE inbox SET batch_key = ? WHERE {UNCLAIMED} AND (({OWNER}) OR ({CONTEXT}))
                """, (key,))
            self.db.execute("UPDATE inbox SET batch_key = ?, offset = ? WHERE key = ?", (key, offset, key))
        return self.db.execute("SELECT * FROM inbox WHERE key = ?", (key,)).fetchone()

    @staticmethod
    def format_input(row):
        return (f"Source: {row['kind']} / {row['label']}. Time: {row['occurred']}.\n"
                f"BEGIN CORE INPUT\n{row['body']}\nEND CORE INPUT")

    def input_body(self, row):
        # Keep the original format for pre-update turns and standalone web inputs.
        if row["batch_key"] is None or (row["kind"] == "message" and row["label"] == "web"):
            return self.format_input(row)
        members = self.db.execute(f"""
            SELECT *, ({OWNER}) AS owner FROM inbox WHERE batch_key = ?
            ORDER BY owner DESC, CASE WHEN ({OWNER}) THEN position ELSE ordinal END
        """, (row["key"],))
        owner, context = [], []
        for member in members:
            (owner if member["owner"] else context).append(self.format_input(member))
        sections = []
        if owner:
            sections.append("Owner WhatsApp messages in sequence order. Answer the owner first.\n\n"
                            + "\n\n".join(owner))
        if context:
            sections.append("Other queued Core inputs. Keep their source and authority in mind.\n\n"
                            + "\n\n".join(context))
        return "\n\n".join(sections)

    def process(self, row):
        path = self.transcript()
        key = row["key"]
        offset = row["offset"]
        if offset > path.stat().st_size:
            raise RuntimeError(f"Transcript truncated for {key}")
        accepted, result = scan_turn(path, self.session, offset, key)
        if result is None:
            first, recover = markers(key)
            if accepted:
                replay = self.state / "interrupted-input.txt"
                atomic_write(replay, self.input_body(row))
                prompt = (f"{recover}\nResume the interrupted input with this same identity. "
                          f"Its exact inputs are in {replay} if needed. Inspect prior tool results and "
                          "verify remote state before retrying any side effects. Then finish the reply.")
            else:
                prompt = f"{first}\n{self.input_body(row)}"
            log(f"{'Recovering' if accepted else 'Submitting'} {key} on {self.session}")
            status = self.codex(prompt, resume=True)
            _, result = scan_turn(path, self.session, offset, key)
            if not result:
                raise RuntimeError(f"No completed final for {key}, Codex exit {status}")
        turn, reply, end = result
        evidence = f"{path}:{evidence_line(path, end)}"
        parts = [] if reply.strip() == "NO_REPLY" else split_reply(reply)
        with self.db:
            self.db.execute("UPDATE inbox SET turn = ?, evidence = ? WHERE key = ? OR batch_key = ?",
                            (turn, evidence, key, key))
            self.db.executemany("INSERT INTO outbox (inbox_key, part, text) VALUES (?, ?, ?)",
                                ((key, index, text) for index, text in enumerate(parts, 1)))
        log(f"Completed {key} turn={turn} parts={len(parts)}")

    def deliver(self, row):
        key = row["key"]
        parts = self.db.execute(
            "SELECT part, text FROM outbox WHERE inbox_key = ? AND receipt IS NULL ORDER BY part", (key,)
        ).fetchall()
        for part, body in parts:
            self.beat()
            request_key = f"codex-coordinator-{key}-{part}"
            with lock(self.state / "attach.lock"):
                if not self.live() or self.get("active") != "1":
                    raise RuntimeError("Attachment lost before posting")
                if self.test:
                    receipt = self.local_sink(request_key, body, row["evidence"])
                else:
                    receipt = self.post(request_key, body, row["evidence"])
            with self.db:
                self.db.execute(
                    "UPDATE outbox SET receipt = ? WHERE inbox_key = ? AND part = ?", (receipt, key, part)
                )
        with self.db:
            self.db.execute("UPDATE inbox SET done = 1 WHERE key = ? OR batch_key = ?", (key, key))

    def poll_during_turn(self):
        try:
            with lock(self.state / "ingest.lock", nonblocking=True):
                if self.get("draining"):
                    return
                self.poll()
            self.acknowledge()
        except (OSError, ValueError, KeyError, RuntimeError, sqlite3.Error, subprocess.TimeoutExpired) as exc:
            # Intake or acknowledgement failures must not interrupt a Codex turn.
            if not isinstance(exc, BlockingIOError):
                log(f"During-turn intake retry: {type(exc).__name__}")

    def acknowledge(self):
        if self.child is None or self.child.poll() is not None:
            return
        now = time.time()
        last = self.get("last_ack")
        if last is not None and now - float(last) < ACK_INTERVAL:
            return
        waiting = self.db.execute(f"""
            SELECT key, occurred FROM inbox WHERE {UNCLAIMED} AND ({OWNER}) AND acknowledged = 0
            ORDER BY position
        """).fetchall()
        for row in waiting:
            try:
                occurred = datetime.fromisoformat(row["occurred"])
            except ValueError:
                continue
            if occurred.tzinfo is None:
                occurred = occurred.replace(tzinfo=timezone.utc)
            if now - occurred.timestamp() > ACK_WAIT:
                break
        else:
            return
        with lock(self.state / "attach.lock"):
            if not self.live() or self.get("active") != "1" or self.child.poll() is not None:
                return
            # Reserve the rate limit before sending. An ambiguous send or a
            # crash must not acknowledge the same group again.
            with self.db:
                self.set("last_ack", now)
                self.db.executemany("UPDATE inbox SET acknowledged = 1 WHERE key = ?",
                                    ((item["key"],) for item in waiting))
            key = row["key"]
            request_key = f"codex-coordinator-ack-{key}"
            evidence = f"{self.state / 'coordinator.sqlite3'}#inbox/{key}"
            if self.test:
                self.local_sink(request_key, ACKNOWLEDGEMENT, evidence)
            else:
                self.post(request_key, ACKNOWLEDGEMENT, evidence, timeout=8)

    def local_sink(self, request_key, body, evidence):
        self.db.execute("""
            CREATE TABLE IF NOT EXISTS test_sink (
                request_key TEXT PRIMARY KEY, body TEXT NOT NULL, evidence TEXT NOT NULL
            )
        """)
        with self.db:
            self.db.execute("INSERT OR IGNORE INTO test_sink VALUES (?, ?, ?)", (request_key, body, evidence))
        return request_key

    def post(self, request_key, body, evidence, *, timeout=65):
        if self.verify_route is None or not self.settings.reply_command:
            raise RuntimeError("Coordinator reply route is not configured")
        self.verify_route()
        found = self.query("receipt", request_key)
        if not found:
            env = dict(os.environ, ORKESTR_API_SESSION_ID=self.session)
            env.pop("ORKESTR_POST_DRY_RUN", None)
            command([*self.settings.reply_command, "--answer", "--evidence", evidence,
                     "--request-key", request_key], data=body, env=env, timeout=timeout)
            found = self.query("receipt", request_key)
        if len(found) != 1:
            raise RuntimeError(f"Core receipt missing for {request_key}")
        return found[0][0]

    def backoff(self, seconds):
        deadline = time.monotonic() + seconds
        while self.get("active") == "1" and time.monotonic() < deadline:
            time.sleep(min(5, max(0, deadline - time.monotonic())))
            with contextlib.suppress(OSError, ValueError, KeyError, RuntimeError):
                self.beat()

    def run(self):
        with lock(self.state / "worker.lock", nonblocking=True):
            delay = 5
            while True:
                if self.get("active") != "1":
                    time.sleep(2)
                    continue
                try:
                    self.beat()
                    with lock(self.state / "ingest.lock"):
                        full_batch = not self.get("draining") and self.poll()
                    if full_batch:
                        continue
                    row = self.claim(self.transcript().stat().st_size) if self.head() else None
                    if row is None:
                        time.sleep(5)
                    else:
                        if not row["turn"]:
                            self.process(row)
                            row = self.db.execute("SELECT * FROM inbox WHERE key = ?", (row["key"],)).fetchone()
                        self.deliver(row)
                    delay = 5
                except (OSError, ValueError, KeyError, RuntimeError, sqlite3.Error, subprocess.TimeoutExpired) as exc:
                    # Report only our task state, never child error messages or inputs.
                    log(f"Coordinator retry: {type(exc).__name__}")
                    self.backoff(delay)
                    delay = min(delay * 2, 300)
