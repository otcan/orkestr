"""Read-only Core access, durable files, and process helpers."""

import contextlib
import fcntl
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile


CORE_READER = """
import json, sqlite3, sys
with sqlite3.connect(sys.argv[1] + "?mode=ro", uri=True, timeout=8) as db:
    db.execute("PRAGMA query_only=ON")
    print(json.dumps(db.execute(sys.argv[2], (sys.argv[3], sys.argv[4])).fetchall()))
"""
MESSAGE_SQL = """
    SELECT m.sequence, e.occurred_at, m.text, m.request_key FROM messages m
    JOIN events e ON e.message_id = m.id AND e.kind = 'message_accepted'
    WHERE m.conversation_id = ? AND m.sequence > ?
      AND (m.actor_kind = 'owner' OR m.request_key LIKE 'automatic-host-result-%')
    ORDER BY m.sequence LIMIT 100
"""
HOST_RUN_SQL = """
    SELECT m.sequence, COALESCE(r.state IN ('succeeded', 'cancelled', 'failed'), 0)
    FROM messages m
    LEFT JOIN source_admission_fences f ON f.message_id = m.id
    LEFT JOIN production_runs r ON r.id = f.source_run_id AND r.conversation_id = m.conversation_id
    WHERE m.conversation_id = ? AND m.sequence IN (SELECT value FROM json_each(?))
      AND m.request_key LIKE 'automatic-host-result-%'
"""
POST_SQL = """
    SELECT id, created_ms, label, text FROM conversation_posts
    WHERE conversation_id = ? AND author = 'operator' AND created_ms >= ?
    ORDER BY created_ms, id
"""
RECEIPT_SQL = """
    SELECT id FROM conversation_posts
    WHERE conversation_id = ? AND author = 'coordinator' AND request_key = ?
"""


def log(message):
    print(message, flush=True)


def atomic_write(path, data, mode=0o600):
    fd, temporary = tempfile.mkstemp(prefix=f".{path.name}-", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            os.fchmod(handle.fileno(), mode)
            handle.write(data)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
        fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    finally:
        Path(temporary).unlink(missing_ok=True)


@contextlib.contextmanager
def lock(path, nonblocking=False):
    with path.open("a") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX | (fcntl.LOCK_NB if nonblocking else 0))
        yield


def command(args, *, data=None, env=None, timeout=30):
    result = subprocess.run(args, input=data, capture_output=True, text=True, env=env, timeout=timeout)
    if result.returncode:
        # Child output can contain owner text or credentials.
        raise RuntimeError(f"{Path(args[0]).name} exited {result.returncode}")
    return result.stdout


def read_core(path, sql, conversation, watermark):
    with contextlib.closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True, timeout=8)) as db:
        db.execute("PRAGMA query_only=ON")
        return db.execute(sql, (conversation, watermark)).fetchall()
