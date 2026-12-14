"""One-way notice admission and receipt reconciliation. No provider sends."""
import json
import time
from . import activity

KEY = "thread_work_notice_v1"


def admit(binding, body):
    """Just before each unsent part, bind fresh evidence to this exact export."""
    from .work_notices import _validate, _signature
    from .registry import scrubs_paths
    worker = binding.worker

    def enabled():
        return (binding.state == "enabled" and binding.worker is worker and worker
                and worker.work_notices and worker.deep_heartbeat and binding.ledger.work_notices
                and binding.config["progress_updates"] and not scrubs_paths(binding.config)
                and binding.config["public_thread_id"] == body["thread"]
                and binding.config["conversation_id"] == worker.client.conversation
                and binding.ledger.scope["conversation_id"] == worker.client.conversation)

    if not enabled():
        return False
    page = worker.call("GET", "/ledger/whatsapp-activity")
    with binding.ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        row = db.execute(
            "SELECT i.data FROM exports e JOIN inputs i ON i.remote_id=e.input_id "
            "WHERE e.export_id=? AND e.input_id=? AND e.outcome IS NULL AND e.ack IS NULL "
            "AND e.kind='final' AND json_extract(i.data,'$.activity_notice.thread_work')=1",
            (body["export"], body["parent"])).fetchone()
        if not row or not enabled():
            return False
        parent = json.loads(row[0])
        notice = parent["activity_notice"]
        now = time.time()
        rows = _validate(page, worker.client.conversation, now)
        live = {r["task"]: _signature(r) for r in rows or ()}
        if (rows is None or notice["issued"] > now or parent.get("settled") or parent["public_thread_id"] != body["thread"]
                or not now * 1000 < body["deadline"] == int(notice["until"] * 1000)
                or not all(live.get(k) == v for k, v in notice["observed"].items())):
            return False
        notice["claimed"] = True
        binding.ledger.save(parent, db)
        return True


def receipt(db, parent, ack):
    """Only confirmed deliveries advance the cursor. An unresolved send
    fences the same transition, without blocking unrelated future updates."""
    note = parent["activity_notice"]
    outcome = ack.get("outcome")
    stamp = activity.delivered_at(json.dumps(ack))
    stored = db.execute("SELECT value FROM ledger_meta WHERE key=?", (KEY,)).fetchone()
    cursor = json.loads(stored[0]) if stored else None
    for key, signature in note["observed"].items():
        fence = "work_unresolved:" + key
        prior = db.execute("SELECT value FROM ledger_meta WHERE key=?", (fence,)).fetchone()
        old = cursor["tasks"].get(key, {}) if cursor else {}
        confirmed = "work_confirmed:" + key
        proof = db.execute("SELECT value FROM ledger_meta WHERE key=?", (confirmed,)).fetchone()
        if proof and json.loads(proof[0])["seq"] > note["issued"]:
            continue
        if old.get("seq", 0) > note["issued"] or (prior and json.loads(prior[0])["seq"] > note["issued"]):
            continue
        if outcome == "uncertain" or (not stamp and (ack.get("connectorMessageIds")
                                                    or ack.get("deliveryState") == "partial_delivery")):
            db.execute("INSERT OR REPLACE INTO ledger_meta VALUES (?,?)",
                       (fence, json.dumps(dict(signature=signature, seq=note["issued"]))))
            continue
        db.execute("DELETE FROM ledger_meta WHERE key=?", (fence,))
        if stamp:
            result = dict(state=note["states"][key], signature=signature,
                          at=max(note["issued"], stamp), seq=note["issued"])
            db.execute("INSERT OR REPLACE INTO ledger_meta VALUES (?,?)", (confirmed, json.dumps(result)))
            if cursor:
                cursor["tasks"][key] = result
    if cursor:
        db.execute("INSERT OR REPLACE INTO ledger_meta VALUES (?,?)", (KEY, json.dumps(cursor)))
    if stamp:
        db.execute("INSERT INTO ledger_meta VALUES ('work_delivered',?) ON CONFLICT(key) DO UPDATE "
                   "SET value=excluded.value WHERE CAST(ledger_meta.value AS REAL) < CAST(excluded.value AS REAL)",
                   (str(stamp),))
