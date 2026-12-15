"""One durable queue and final export for adapter-handled chat commands."""
import fcntl
import json
import time
import uuid


def pending(ledger):
    with ledger.connect() as db:
        rows = db.execute("SELECT data FROM inputs WHERE json_extract(data,'$.command.state') IN ('queued','started') "
                          "ORDER BY rowid LIMIT 8").fetchall()
    return [json.loads(row[0]) for row in rows]


def _transition(db, data, state, **extra):
    previous = data["command"]
    updated = dict(previous, state=state, **extra)
    changed = db.execute("UPDATE inputs SET data=json_set(data,'$.command',json(?)) WHERE remote_id=? "
                         "AND json_extract(data,'$.command.state')=? AND json_extract(data,'$.command.claim') IS ?",
                         (json.dumps(updated), data["remote_id"], previous["state"], previous.get("claim"))).rowcount
    if changed:
        data["command"] = updated
    return changed == 1


def mark(ledger, data, state, **extra):
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        return _transition(db, data, state, **extra)


def reply(ledger, data, text, namespace, footer, *, scrub_text=True):
    """Commit the claimed answer and its normal final export together."""
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        if data["command"]["state"] != "started" or not _transition(db, data, "answered", answered_at=time.time()):
            return None
        message = {"id": str(uuid.uuid5(namespace, data["remote_id"])), "role": "assistant", "state": "completed",
                   "phase": "final_answer", "kind": "notice", "source": "rust-v2-adapter",
                   "command": data["command"]["kind"], "parentMessageId": data["remote_id"], "text": text + footer}
        ledger._export(db, data, "final", "final:" + data["remote_id"], message, scrub_text=scrub_text)
    return message


def drive(worker, handlers):
    ledger = worker.ledger
    if not ledger.commands_due:
        return False
    # flock is separate from SQLite's record locks. It covers the external call
    # without holding a SQLite write transaction and is released on process exit.
    with open(ledger.path, "rb") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        return _drive_locked(worker, handlers)


def _drive_locked(worker, handlers):
    ledger = worker.ledger
    # Clear before reading; intake sets this after commit, even if it races us.
    ledger.commands_due = False
    try:
        rows = pending(ledger)
    except Exception:
        ledger.commands_due = True
        raise
    handled = False
    if rows:
        ledger.commands_due = True
    for data in rows:
        handler = handlers.get(data["command"]["kind"])
        if handler is None:
            continue
        recovering = data["command"]["state"] == "started"
        if mark(ledger, data, "started", claim=str(uuid.uuid4()), started_at=time.time()):
            handler(worker, data, recovering)
            handled = True
    return handled
