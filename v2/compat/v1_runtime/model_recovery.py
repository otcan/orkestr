"""One retry of a Codex chat turn rejected before doing any work.

Core owns run evidence and window closure. The adapter waits for that closure
and owns the settings change, retry and ordinary WhatsApp export.
"""
import json
import sys
import time
import uuid

from . import auto_steer, continuation_guard, deep_group, recovery, switch_command
from .participants import compose, split_header
from .rust_client import ClientError
from .switch_tool import Switcher, log

KIND = "model_unavailable"
SETTINGS = "/settings?include_default_model=true"
COOLDOWN_S = 3600
CLOSE_WAIT_S = 150  # The failed provider lease lasts at most 60 seconds.


def initialize(db):
    db.execute("CREATE TABLE IF NOT EXISTS model_recovery_windows (window_id TEXT PRIMARY KEY)")
    db.execute("CREATE TABLE IF NOT EXISTS model_recovery_alerts (model TEXT PRIMARY KEY, at REAL NOT NULL)")


def model_name(value):
    return (isinstance(value, str) and value != "default"
            and switch_command.MODEL.fullmatch(value) and not switch_command.denied(value))


def previous_override(records, conversation, settings):
    expected = {"provider": "codex", "model": settings["model"], "effort": settings["reasoning_effort"]}
    for record in records:
        if record.get("kind") != "switch" or record.get("layer") != "deep":
            continue
        if str(record.get("reason") or "").startswith("model-unavailable:"):
            continue  # The model this recovery replaced was rejected.
        for change in record.get("changed") or []:
            if (change.get("conversation") == conversation and change.get("after") == expected
                    and change.get("revision") == settings["revision"]):
                before = change.get("before") or {}
                return before if before.get("provider") == "codex" else {}
    return {}


def claim_alert(db, model, now):
    # The binding ledger scopes this clock to one chat. Commit it with the
    # terminal health marker so a crash cannot consume the alert on its own.
    db.execute("DELETE FROM model_recovery_alerts WHERE at<=?", (now - COOLDOWN_S,))
    return bool(db.execute("INSERT OR IGNORE INTO model_recovery_alerts VALUES (?,?)", (model, now)).rowcount)


def log_alert(worker, data, window, model, cause):
    header, _ = split_header(data.get("text") or "")
    chat = header.strip().removeprefix("[WhatsApp: ").removesuffix("]") or worker.ledger.scope.get("remote_thread_id", "")
    print("ALERT orkestr-v2-wa-adapter model_unavailable conversation=%s chat=%s window=%s model=%s cause=%s"
          % (worker.client.conversation, json.dumps(chat[:160]), window, model, cause),
          file=sys.stderr, flush=True)


def finish(worker, data, window, model, cause):
    reason = KIND + ":" + model
    message = worker.ledger.refuse(data, reason, alert_model=model, level="INFO", notice={
        "text": "Model %s is not available for chats. Choose another model and send the message again." % model,
    })
    if message and (data.get("stalled") or {}).get("failed") == reason:
        log_alert(worker, data, window, model, cause)
    return True


def reserve(worker, data, window, plan):
    with worker.ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        if not db.execute("INSERT OR IGNORE INTO model_recovery_windows VALUES (?)", (window,)).rowcount:
            return False
        data["model_recovery_plan"] = plan
        worker.ledger.save(data, db)
        return True


def is_retry(data):
    return (data.get("continued") or {}).get("cause") == KIND


def retry_settings_match(worker, data):
    settings = worker.call("GET", SETTINGS)
    return (settings.get("provider") == "codex"
            and settings.get("provider_generation") == continuation_guard.generation(data)
            and settings.get("revision") == data["model_recovery_revision"]
            and (settings.get("model") or settings.get("default_model")) == data["model_recovery_target"])


def plan_reset(switcher, conversation, window, deep, rejected, settings):
    if settings.get("provider") != "codex" or settings.get("model") != rejected:
        return None
    previous = previous_override(switcher.history(), conversation, settings)
    override = previous.get("model")
    if not model_name(override) or override.lower() == rejected.lower():
        override = None
    target = override or settings.get("default_model")
    if not model_name(target) or target.lower() == rejected.lower():
        return None
    args = ["--layer", "deep", "--scope", conversation, "--from", rejected,
            "--to", override or "default", "--reason", "model-unavailable:" + deep["run_id"]]
    effort = previous.get("effort")
    if override and effort in switch_command.EFFORTS:
        args += ["--effort", effort]
    return {"revision": settings["revision"], "generation": settings["provider_generation"],
            "override": override, "target": target, "run": deep["run_id"], "window": window,
            "args": args}


def retry(worker, data, deep, rejected, window):
    from .worker import RESET_KEYS

    conversation = worker.client.conversation
    settings = worker.call("GET", SETTINGS)
    switcher = getattr(worker, "switcher", None) or Switcher()
    plan = data.get("model_recovery_plan")
    if not plan:
        plan = plan_reset(switcher, conversation, window, deep, rejected, settings)
        if not plan:
            return finish(worker, data, window, rejected, "no_safe_fallback")
        if not reserve(worker, data, window, plan):
            return finish(worker, data, window, rejected, "retry_already_reserved")
    if (plan["run"] != deep["run_id"] or plan["window"] != window
            or settings.get("provider") != "codex" or settings.get("provider_generation") != plan["generation"]):
        return finish(worker, data, window, rejected, "provider_or_window_changed")

    # The root tool rechecks the old model and applies the settings revision
    # CAS. If the adapter restarted after the write, prove that same change
    # below instead of invoking the tool again.
    if settings.get("revision") == plan["revision"] and settings.get("model") == rejected:
        code, _, _ = switcher.call(plan["args"], "recovery")
        log(conversation, plan["args"], code)
        settings = worker.call("GET", SETTINGS)
    target = plan["target"]
    guard = {"provider": "codex", "provider_generation": plan["generation"], "source_run_id": deep["run_id"]}
    if (settings.get("model") != plan["override"] or settings.get("provider") != "codex"
            or settings.get("provider_generation") != plan["generation"]
            or settings.get("revision") != plan["revision"] + 1
            or (settings.get("model") or settings.get("default_model")) != target):
        return finish(worker, data, window, rejected, "reset_unconfirmed")

    text = deep_group.carry(worker.ledger, data, data.get("intake_text") or compose(data))
    text = auto_steer.carry(worker.ledger, data, text)
    prior_message = data["intake"]["message_id"]
    for key in (*RESET_KEYS, "window_server_queued", "window_refusal",
                "model_recovery_plan", "model_failure_seen_at"):
        data.pop(key, None)
    for key in ("message", "window", "fast", "deep"):
        data["keys"][key] = str(uuid.uuid4())
    now = time.time()
    data.update(phase="queued", queued_at=now, intake_text=text, continuation_guard=guard,
                continued={"cause": KIND, "at": now, "previous_message_id": prior_message},
                model_recovery_target=target, model_recovery_revision=settings["revision"])
    worker.ledger.continue_notice(
        data, "Model %s is unavailable. I switched this whole chat to %s and retried your message. "
        "The chat will keep this model setting until you change it." % (rejected, target))
    return True


def handle(worker, data, deep, ids, caught_up, now=None):
    """Settle a model rejection. Tests can pass the observation time to drive the close deadline."""
    if (not deep or deep.get("run_id") not in ids or deep.get("phase") not in ("failed", "cancelled")
            or (deep.get("failure") or {}).get("class") != KIND):
        return False
    if not caught_up:
        return True
    models = deep.get("models") or {}
    rejected = models.get("refused_model")
    known = next((m for m in (rejected, models.get("resolved_model"), data.get("model_recovery_target"))
                  if model_name(m)), "unknown")
    admission = data["window"]
    window = (admission.get("status") or {}).get("window_id") or admission.get("window_id")
    now = time.time() if now is None else now
    before = data.get("model_failure_seen_at")
    if before is None:
        data["model_failure_seen_at"] = before = now
        worker.ledger.save(data)
    # This status read also drives Core's existing reaped-window reconciliation.
    try:
        current = worker.own_window_state_now(data)
    except ClientError as error:
        if error.code != "window_reconciling":
            raise
        current = "reconciliation_required"
    # Keep driving reconciliation even when no further launch is possible.
    # An idle dispatcher without queued input may stop polling the window.
    if current not in ("closed", None) and now - before < CLOSE_WAIT_S:
        return True
    if is_retry(data):
        return finish(worker, data, window, known, "retry_rejected")
    if (not window or models.get("provider") != "codex" or not model_name(rejected)
            or deep.get("progress") or data.get("origin") or data.get("continued") or data.get("readmitted")
            or not worker.ledger.technical_audience(data) or recovery.too_old(data, now)
            or recovery.blocking_export(worker.ledger, data)):
        return finish(worker, data, window, known, "retry_not_safe")
    if current != "closed":
        return finish(worker, data, window, known, "window_close_unconfirmed")
    return retry(worker, data, deep, rejected, window)
