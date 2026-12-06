"""Keep an exact Deep recovery watch after it stops holding the foreground."""
import sys
import time

from . import deep_group, recovery

FOREGROUND_WAIT_S = 90
POLL_S = 5
WATCHES_PER_PASS = 2


def original_run(data):
    return (data.get("stall_watch") or {}).get("run_id")


def waiting(worker, data, original, status, ids):
    recovery = (original or {}).get("stall_resume")
    watch = data.get("stall_watch")
    if watch is None and not isinstance(recovery, dict):
        return False
    now = time.time()
    # Persist the original run id, even if a successor is available already.
    # A later pass must resolve the link again after Stop or a release veto.
    if watch is None:
        watch = data["stall_watch"] = {"run_id": original["run_id"], "since": now}
        worker.ledger.save(data)
    recovery = recovery or {}
    pending = ((status or {}).get("stall_resume") or {}).get("pending") is True
    in_flight = ("queued", "starting", "running", "cancel_requested")
    declined_unfinished = (recovery.get("state") == "blocked" and recovery.get("run_id") is None
                           and original.get("phase") in in_flight)
    successor_unfinished = (recovery.get("run_id") is not None
                            and (status or {}).get("phase") in in_flight)
    if original is not None and not (pending or declined_unfinished or successor_unfinished):
        return False
    if "detached_at" not in watch and now - watch["since"] >= FOREGROUND_WAIT_S:
        # Keep the whole original group on this watch before allowing the
        # next foreground input to start.
        deep_group.fold(worker, data, original, ids)
        watch["detached_at"] = now
        print("orkestr-v2-wa-adapter stall_watch_detached input=%s run=%s"
              % (data["remote_id"], watch["run_id"]), file=sys.stderr, flush=True)
        worker.ledger.save(data)
    return True


def settle_declined(worker, data, deep):
    decision = deep.get("stall_resume")
    if not isinstance(decision, dict) or decision.get("state") != "blocked":
        return False
    reason = decision.get("reason")
    if reason not in (
            "effect_or_reply", "input_unavailable", "native_profile_unverified", "owner_stopped",
            "platform_release", "release_publication_unserialized"):
        return False
    if reason == "input_unavailable" and data.get("origin") == "timer":
        return False  # Keep the existing missed-occurrence notice.

    # An unverified native might already have replied outside the adapter.
    # Core already exposes the decline to the owner. Silently settle the adapter input.
    worker.ledger.finish_silently(data, "held" if reason == "owner_stopped" else "suppressed")
    recovery.log(worker, "stall_recovery_declined", data, reason=reason, run=deep["run_id"])
    return True


def drive(worker):
    from .worker import Refused

    now = time.time()
    for data in worker.ledger.detached_stall_watches(now - POLL_S, WATCHES_PER_PASS):
        data["stall_watch"]["checked_at"] = now
        worker.ledger.save(data)
        try:
            worker.observe(data)
        except Refused as error:
            worker.ledger.refuse(data, str(error))
        except Exception:
            pass  # The exact watch stays durable across transient failures.
