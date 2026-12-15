"""One-way, per-binding work updates, independent of any foreground reply.

The store decides what is running or verified. The observer never launches a
turn, satisfies a request or advances a task. Only hashes, times and opaque
keys enter its cursor. Delivery uses the existing transactional status export.
"""
import hashlib
import json
import random
import sys
import time
import uuid

from . import activity
from .rust_client import ClientError
from .work_delivery import KEY, receipt

FEATURE = "whatsapp_activity_v1"
POLL = 60
INTERVAL = 300
SPACING = 30
MAX_LINES = 5
STATES = ("decision", "blocked", "verified", "waiting", "running")


def _text(value, required=False):
    if value is None and not required:
        return
    if not isinstance(value, str) or not value.strip() or len(value) > 160 or not value.isprintable():
        raise ValueError("invalid work text")


def _validate(page, conversation, now):
    if not isinstance(page, dict) or page.get("conversation_id") != conversation or "rows" not in page:
        raise ValueError("invalid work scope")
    rows = page["rows"]
    if rows is None:
        return None  # Disabled or unenrolled. Forget the baseline.
    if not isinstance(rows, list) or len(rows) > 32:
        raise ValueError("invalid work page")
    tasks = set()
    for row in rows:
        key = row["task"]
        if str(uuid.UUID(key)) != key or key in tasks or row["state"] not in STATES:
            raise ValueError("invalid work row")
        tasks.add(key)
        _text(row["title"], True)
        for field in ("actor", "detail", "result"):
            _text(row.get(field))
        stamp = row.get("progress_ms")
        if stamp is not None and (type(stamp) is not int or not 0 < stamp <= now * 1000):
            raise ValueError("invalid work progress")
        expiry = row.get("expires_ms")
        if expiry is not None and type(expiry) is not int:
            raise ValueError("invalid work expiry")
        if row["state"] in ("running", "verified") and not expiry:
            raise ValueError("missing work expiry")
    return [row for row in rows if row.get("expires_ms") is None or row["expires_ms"] > now * 1000]


def _signature(row):
    # A heartbeat renewal and a changed result are not state transitions.
    data = [row["state"], row["title"], row.get("actor"), row.get("detail")]
    if row["state"] == "verified":
        data.append(row["progress_ms"])
    return hashlib.sha256(json.dumps(data).encode()).hexdigest()


def _line(row, previous, now):
    state = row["state"]
    unchanged = previous and previous["signature"] == _signature(row)
    title, detail = row["title"], row.get("detail")
    if state == "running":
        if not unchanged:
            return f"🔵 Started · {title}"
        if now - previous["at"] < INTERVAL:
            return None
        progress = row.get("progress_ms") or 0
        if row.get("result") and progress > previous["at"] * 1000:
            return f"🔵 Still working · {title} · Verified · {row['result']}"
        return f"🔵 Still working · {title} · No new verified result yet"
    if unchanged:
        return None
    if state == "verified":
        result = row.get("result")
        return f"🟢 Finished · {title}" + (" · " + result if result else "")
    if state == "decision":
        return f"🟠 Needs you · {title} · Open the request in this thread"
    if detail in ("Paused", "Status unavailable", "Planned") or not detail:
        return None
    if detail.startswith("Next ·") or detail == "No active run":
        if previous and previous["state"] == "running":
            return f"🟡 No active run · {title} · " + (
                detail if detail.startswith("Next ·") else "No verified completion recorded")
        return None
    label = "🔴 Blocked" if state == "blocked" else "🟡 Waiting"
    actor = row.get("actor") or "Responsibility unrecorded"
    return f"{label} · {title} · {actor} · {detail}"


def _retire(ledger, db, rows, now):
    """Withdraw obsolete, unacknowledged exports. Uncertain sends retain
    their original keys and never turn into new delivery attempts here."""
    live = {r["task"]: _signature(r) for r in rows or ()}
    pending = db.execute(
        "SELECT e.export_id,i.data FROM exports e JOIN inputs i ON i.remote_id=e.input_id "
        "WHERE e.outcome IS NULL AND e.ack IS NULL AND e.kind='final' "
        "AND json_extract(i.data,'$.activity_notice.thread_work')=1").fetchall()
    for export_id, raw in pending:
        parent = json.loads(raw)
        notice = parent["activity_notice"]
        if rows is not None and notice["until"] > now and all(live.get(k) == v for k,v in notice["observed"].items()):
            continue
        if notice.get("claimed"):
            receipt(db, parent, {"outcome": "uncertain"})
        db.execute("UPDATE exports SET outcome='superseded' WHERE export_id=? AND outcome IS NULL", (export_id,))
        ledger._settle(db, parent, "superseded")


def observe(worker, page, now):
    ledger = worker.ledger
    conversation = worker.client.conversation
    if not conversation or ledger.scope.get("conversation_id") != conversation:
        raise ValueError("work binding mismatch")
    rows = _validate(page, conversation, now)
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        _retire(ledger, db, rows, now)
        stored = db.execute("SELECT value FROM ledger_meta WHERE key=?", (KEY,)).fetchone()
        if rows is None:
            db.execute("DELETE FROM ledger_meta WHERE key=?", (KEY,))
            return
        before = json.loads(stored[0]) if stored else {}
        if before.get("at", 0) >= now:
            return
        # First adoption or return from a long outage: never announce a pile
        # of historical waits and completions. A current lease can speak.
        fresh = now - before.get("at", 0) <= 2 * INTERVAL
        previous = before.get("tasks", {})
        after, pending = {}, []
        for row in rows:
            key = row["task"]
            old = previous.get(key)
            current = dict(state=row["state"], signature=_signature(row), at=now)
            proof_key = "work_confirmed:" + key
            proof = db.execute("SELECT value FROM ledger_meta WHERE key=?", (proof_key,)).fetchone()
            if proof:
                confirmed = json.loads(proof[0])
                if confirmed["signature"] != current["signature"]:
                    db.execute("DELETE FROM ledger_meta WHERE key=?", (proof_key,))
                elif not old or old.get("seq", 0) < confirmed["seq"]:
                    old = confirmed
            if old and old["signature"] == current["signature"]:
                current = old
            fence = "work_unresolved:" + key
            unresolved = db.execute("SELECT value FROM ledger_meta WHERE key=?", (fence,)).fetchone()
            if unresolved:
                if json.loads(unresolved[0])["signature"] == current["signature"]:
                    if old:
                        after[key] = old
                    continue
                db.execute("DELETE FROM ledger_meta WHERE key=?", (fence,))
            line = _line(row, old, now)
            if line and (row["state"] == "running" or (stored and fresh)):
                pending.append((row, line))
                if old:
                    after[key] = old
            else:
                after[key] = current
        if pending and activity.status_slot_free(db, now, SPACING):
            # Avoid racing an in-flight reply. A prior completed answer does
            # not close or cancel a later background notification.
            _, in_transit = activity.chat_answers(db, now - SPACING, now)
            if not in_transit:
                pending.sort(key=lambda pair: STATES.index(pair[0]["state"]))
                batch = pending[:MAX_LINES]
                running = any(row["state"] == "running" for row, _ in batch)
                parent = batch[0][0]["task"]
                until = min([now + INTERVAL] + [r["expires_ms"] / 1000 for r, _ in batch if r.get("expires_ms")])
                observed = {r["task"]: _signature(r) for r, _ in batch}
                activity.post_status(ledger, db, {"remote_id": parent}, "\n".join(s for _, s in batch),
                                     now, running=running, thread_work=True, observed=observed, until=until,
                                     issued=now, states={r["task"]: r["state"] for r, _ in batch})
                db.execute("INSERT OR REPLACE INTO ledger_meta VALUES ('activity_notice',?)",
                           (json.dumps(dict(at=now, input_id=parent, running=running)),))
        if before.get("tasks") == after and now - before["at"] < INTERVAL:
            return
        snapshot = dict(at=now, tasks=after)
        db.execute("INSERT OR REPLACE INTO ledger_meta VALUES (?,?)", (KEY, json.dumps(snapshot)))


def drive(worker):
    if not getattr(worker, "work_notices", False) or not worker.deep_heartbeat:
        return
    now = time.monotonic()
    if now < getattr(worker, "_next_work_notice", 0):
        return
    worker._next_work_notice = now + POLL
    if FEATURE not in (getattr(worker.client, "features", None) or ()):
        return
    try:
        page = worker.call("GET", "/ledger/whatsapp-activity")
        if worker.work_notices and worker.deep_heartbeat:
            observe(worker, page, time.time())
    except Exception as error:
        code = error.code if isinstance(error, ClientError) else None
        if code == "outbound_capacity_refused":
            # This background read was refused before any bytes were sent.
            worker._next_work_notice = time.monotonic() + random.uniform(1, 5)
            return
        # Never infer a transition from a bad read.
        status = error.status if isinstance(error, ClientError) else None
        print("orkestr-v2-wa-adapter work_notice_unavailable", type(error).__name__,
              f"code={code}", f"status={status}", file=sys.stderr, flush=True)
