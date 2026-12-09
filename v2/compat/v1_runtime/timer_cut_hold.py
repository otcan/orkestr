"""A timer occurrence a release cut holds waits for Core's release (ORK-902).

When the release train stops a busy Deep turn, Core's Stop boundary holds
every input still queued in that conversation, timer occurrences (and task
ledger system continuations, which ride the same timer path) included
(`production_held_inputs`): the timer-inputs listing reads `held`. Until
ORK-902 such a hold was final, so the adapter closed a held occurrence at
once ("Core will never execute it"). Core now releases the update's cut once
after its restart (store-sqlite `cut_release.rs`): an occurrence whose own
window intent is still queued, or was withdrawn under its Core key, goes back
in line and runs a few minutes later. Closed, its reply had no relay to
WhatsApp.

An occurrence Core lists as held therefore:

* waits (phase `waiting_for_cut_release`, the chat's later inputs behind it,
  as behind any queued occurrence) when the Stop boundary that holds it is
  the stop of a run Root recorded as interrupted by a release
  (`recovery.hold_row`, `recovery.release_hold`: the same proof as for held
  chat messages) and its intent can still be restored (queued or withdrawn).
  It never opens a window of its own meanwhile. Once Core released it, the
  ordinary timer path follows (queued, dispatched, one reply);
* closes as before when another Stop holds it (the owner's, an operator's),
  when no Stop holds it (the timer was disabled or handed back, or Core
  retired it), or when Core cannot release it (no intent, or one already
  dispatched into the stopped window: Core passes it over);
* closes with an operator ALERT when it is still held CUT_WAIT_S after the
  stop. Core passes a blocker over a few minutes after its restart
  (`RESUME_WAIT_MS`) and retires it (`cut-pass:`); the hold stays, and the
  listing cannot tell that from a hold still waiting, so the bound ends both,
  and a cut Core never accepted.

The wait is recorded on the row (`cut_hold`), so a restarted adapter waits
for the same cut, even once its Root record expired, and never twice.
"""
import time

from . import recovery
from .release_interruption import record as release_record

PHASE = "waiting_for_cut_release"
# Core's resume wait is at most 6 minutes after it accepted the cut at its
# restart (apps/server cut_release.rs), and the train restarts minutes after
# its stop. A hold that outlives this is not released any more.
CUT_WAIT_S = 15 * 60
# Intents Core restores or still holds queued (cut_release.rs `releasable`).
RELEASABLE = ("queued", "withdrawn")


def release_cut(worker, hold):
    """The stop time (seconds) of the Root record that makes `hold` a release
    cut's Stop boundary (`recovery.release_hold`), else None: another Stop
    holds it."""
    value = release_record(getattr(worker, "release_interruption_dir", None),
                           getattr(worker.client, "conversation", None), (hold or {}).get("boundary_run_id"))
    return value["interrupted_at_ms"] / 1000 if value else None


def waits(worker, data, row, now=None):
    """For an occurrence Core lists as `held`: True while it waits for Core
    to release a release cut's hold; False when it closes as before."""
    now = time.time() if now is None else now
    mark = data.get("cut_hold")
    state, hold = recovery.hold_row(worker, data)
    if state == "unknown":
        if mark:
            return keep(worker, data, mark, now)  # A failed read never ends a cut's wait.
        recovery.log(worker, "timer_closed_hold_unknown", data, alert=True)
        return False
    if state != "held":
        if mark:
            recovery.log(worker, "timer_cut_hold_closed", data, alert=True, reason="not_stop_held",
                         run=mark.get("run_id"))
        return False
    run = hold.get("boundary_run_id")
    new = not (mark and mark.get("run_id") == run)
    if new:
        stopped = release_cut(worker, hold)
        if stopped is None:
            recovery.log(worker, "timer_closed_stop_hold", data, run=run)
            return False
        mark = {"run_id": run, "boundary_event_id": hold.get("boundary_event_id"), "since": min(now, stopped)}
        data["cut_hold"] = mark
    if row.get("window") not in RELEASABLE:
        recovery.log(worker, "timer_closed_release_hold", data, alert=True, reason="not_releasable",
                     run=run, window=row.get("window") or "none")
        return False
    return keep(worker, data, mark, now, new)


def keep(worker, data, mark, now, changed=False):
    waited = now - mark["since"]
    if waited >= CUT_WAIT_S:
        recovery.log(worker, "timer_cut_release_wait_expired", data, alert=True, run=mark.get("run_id"),
                     waited_s=int(waited))
        return False
    if data.get("phase") != PHASE or changed:
        logged, data["phase"] = data.get("phase") == PHASE, PHASE
        worker.ledger.save(data)
        if not logged:
            recovery.log(worker, "timer_waiting_for_cut_release", data, run=mark.get("run_id"))
    return True


def released(worker, data):
    """Core released the hold this occurrence waited for (logged once)."""
    mark = data.get("cut_hold")
    if mark and "released_at" not in mark:
        mark["released_at"] = time.time()
        worker.ledger.save(data)
        recovery.log(worker, "timer_cut_hold_released", data, run=mark.get("run_id"))


def adopt(worker, row):
    """Whether discovery adopts an occurrence Core lists as held: only one a
    release cut holds and may release. Any other held occurrence is skipped,
    as before."""
    state, hold = recovery.hold_row(worker, {"intake": {"message_id": row["message_id"]}})
    return state == "held" and row.get("window") in RELEASABLE and release_cut(worker, hold) is not None
