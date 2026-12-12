"""One durable queue and final export for adapter-handled chat commands."""
import json
import os
import time
import uuid


def pending(ledger):
    with ledger.connect() as db:
        rows = db.execute("SELECT data FROM inputs WHERE json_extract(data,'$.command.state') IN ('queued','started') "
                          "ORDER BY rowid LIMIT 8").fetchall()
    return [json.loads(row[0]) for row in rows]


def mark(ledger, data, state, **extra):
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        data["command"].update(state=state, **extra)
        ledger.save(data, db)


def reply(ledger, data, text, namespace, footer):
    """Commit the answer and its normal final export together."""
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        message = {"id": str(uuid.uuid5(namespace, data["remote_id"])), "role": "assistant", "state": "completed",
                   "phase": "final_answer", "kind": "notice", "source": "rust-v2-adapter",
                   "command": data["command"]["kind"], "parentMessageId": data["remote_id"], "text": text + footer}
        data["command"].update(state="answered", answered_at=time.time())
        ledger.save(data, db)
        ledger._export(db, data, "final", "final:" + data["remote_id"], message)
    return message


def drive(worker, handlers):
    ledger = worker.ledger
    if not ledger.commands_due:
        return False
    # Clear before reading; intake sets this after commit, even if it races us.
    ledger.commands_due = False
    try:
        rows = pending(ledger)
    except Exception:
        ledger.commands_due = True
        raise
    if rows:
        ledger.commands_due = True
    handled = False
    for data in rows:
        handler = handlers.get(data["command"]["kind"])
        if handler is not None:
            handler(worker, data)
            handled = True
    return handled


def start(ledger, data):
    mark(ledger, data, "started", started_at=time.time(), pid=os.getpid())
