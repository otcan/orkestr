"""A refused continuation stays on its original input until an operator resumes it."""
import json
import re
import sys
import time
import uuid

PHASE = "continuation_review"
REASON = "continuation_admission_requires_review"


def hold(ledger, data, reply):
    error = reply.get("error", reply.get("code")) if isinstance(reply, dict) else None
    if isinstance(error, dict):
        error = error.get("code")
    code = error if isinstance(error, str) and re.fullmatch(r"[a-z0-9_]{1,80}", error) else "conflict"
    from . import notices
    from .ledger import NOTICE_NAMESPACE

    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        data["phase"] = PHASE
        data.setdefault("continuation_review", {}).update(
            reason=REASON, coreCode=code, atMs=int(time.time() * 1000),
        )
        ledger.save(data, db)
        key = "continued:review:" + data["remote_id"]
        lang = notices.language_for(db, data)
        message = {"id": str(uuid.uuid5(NOTICE_NAMESPACE, key)), "role": "assistant", "state": "completed",
                   "phase": "commentary", "kind": "progress", "source": "rust-v2-adapter",
                   "parentMessageId": data["remote_id"],
                   "text": notices.render(lang, "continuation_review")}
        ledger._export(db, data, "progress", key, message)
    print("ALERT orkestr-v2-wa-adapter input_held thread=%s input=%s reason=%s core_code=%s"
          % (ledger.scope.get("remote_thread_id", "?"), data["remote_id"], REASON, code),
          file=sys.stderr, flush=True)


def view(data):
    return {"publicMessageId": data["public_id"], **data["continuation_review"]}


def listing(ledger):
    with ledger.connect() as db:
        rows = db.execute("SELECT data FROM inputs WHERE json_extract(data,'$.phase')=? ORDER BY rowid",
                          (PHASE,)).fetchall()
    return [view(json.loads(raw)) for (raw,) in rows]


def resume(ledger, public_id):
    """Retry the same fenced admission. The operator cannot bypass Core's checks."""
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        row = db.execute("SELECT data FROM inputs WHERE public_id=?", (public_id,)).fetchone()
        if row is None:
            return False
        data = json.loads(row[0])
        if data.get("phase") != PHASE or not data.get("continued") or not data.get("continuation_request"):
            return False
        data.update(phase="queued", queued_at=time.time())
        data["continuation_review"]["resumedAtMs"] = int(data["queued_at"] * 1000)
        ledger.save(data, db)
    return True


def post(handler, binding):
    try:
        body = handler.json_body(2048)
        public_id = body.get("publicMessageId")
        if set(body) != {"publicMessageId"} or not isinstance(public_id, str) or not 1 <= len(public_id) <= 256:
            raise ValueError()
    except (ValueError, UnicodeError):
        return handler.answer(400, {"ok": False, "error": "invalid_resume"})
    if not resume(binding.ledger, public_id):
        return handler.answer(409, {"ok": False, "error": "continuation_not_held"})
    binding.stop.wake()
    return handler.answer(202, {"ok": True, "publicMessageId": public_id})
