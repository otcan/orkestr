"""Guarded re-admissions of a stranded chat input, or one honest notice.

An input whose attempt ended for good (a terminal Deep, or a window that ended
before its Deep started) settles instead of staying `running`. It is retried
automatically and silently, with backoff (RETRY_BACKOFF_S), only when Core
itself proves that nothing of the original ran or can still run: the adapter
first retires the original Core input through the owner route
`POST /inputs/<message>/retire`. Core allows that only while the inbox row is
still queued, no run (Fast or Deep) references
the message, it is in no open window and no window intent is queued for it
(store-sqlite `retired_inputs.rs`). That one gate also covers an input Core
handed to a successor window, an input an owner stop moved to the held
inputs, and a run that never emitted a journal observation. Only after a
successful retirement is the input admitted again under fresh keys:

* younger than MAX_AGE_S from its original `arrived_at` (rows written before
  this field existed are treated as possibly started and never retried);
* no final or uncertain export, no accepted Deep, fewer than
  len(RETRY_BACKOFF_S) re-admissions so far, not a deadline continuation, and
  the journal read through Core's current head (a non-streaming snapshot read,
  not a bounded stream read);
* never a timer occurrence: Core owns timer retries (`stranded_open.rs`), so
  the adapter only reports a failed occurrence;
* the original public and remote IDs stay; the retired Core message, window
  and runs are kept in `readmitted.previous` (earlier attempts in
  `readmissions`) and in `own_messages`.

A window that ended before anything of the input ran is usually a transient
start-up failure (a host under load misses a setup deadline). Retry n waits
RETRY_BACKOFF_S[n-1] after the previous attempt's failure was decided; with
each attempt's own window (about 1.5 minutes) the retries span roughly 15
minutes. The chat sees nothing meanwhile. When they are used up, the input
closes with one plain notice that says why (`setup_unavailable`, no reason
code) and one operator ALERT (ORK-770).

While another input's window is open, the retirement is asked for at once:
a window Core reconciled or failed releases its unrun inputs to the inbox,
and no later window picks them up, so waiting for that window never helps.
When Core refuses the retirement it still owns the input (for example in a
successor window): the adapter keeps matching and waiting, at most
RETIRE_WAIT_S, then closes it as before this change. A terminal Deep always
has a run, so it is never retried: the input closes with one notice in the
chat's language plus an operator ALERT. Older than MAX_AGE_S: settled
silently (no export) with an ALERT (no historic replay).

The same retirement-gated re-admission is available to an operator (`main`):
the command records a request row; the live binding worker decides and
performs it in-process on its own thread.
"""
import argparse
import json
import os
import sqlite3
import sys
import time
from urllib.parse import quote
import uuid

MAX_AGE_S = 24 * 3600
# A continued row from an adapter that did not record `arrived_at` may have
# arrived up to one window ceiling before its continuation.
LEGACY_CONTINUED_MARGIN_S = 5 * 3600
# An operator request that cannot be decided within this time is refused.
REQUEST_MAX_PENDING_S = 600
REQUESTS_PER_PASS = 4
# Wait before automatic re-admission n+1 (index n = re-admissions so far),
# counted from the pass that found attempt n failed. Its length is the most
# automatic re-admissions an input gets. Each wait stays well below the
# 10-minute "no running task" status notice of activity.py.
RETRY_BACKOFF_S = (0, 60, 120, 240)


def initialize(db):
    db.execute("CREATE TABLE IF NOT EXISTS readmit_requests (request_key TEXT PRIMARY KEY, "
               "public_id TEXT UNIQUE NOT NULL, data TEXT NOT NULL)")


def arrival(data):
    """Original arrival time (seconds), conservative for legacy rows."""
    if isinstance(data.get("arrived_at"), (int, float)):
        return data["arrived_at"]
    times = [data.get(k) for k in ("queued_at", "admitted_at")]
    times.append((data.get("continued") or {}).get("at"))
    times = [t for t in times if isinstance(t, (int, float))]
    if not times:
        return None
    return min(times) - (LEGACY_CONTINUED_MARGIN_S if data.get("continued") else 0)


def too_old(data, now):
    since = arrival(data)
    return since is None or now - since >= MAX_AGE_S


def readmissions(data):
    """Re-admissions this input already had. A row written before ORK-770
    records no count and had at most one."""
    record = data.get("readmitted")
    if not record:
        return 0
    attempt = record.get("attempt") if isinstance(record, dict) else None
    return attempt if type(attempt) is int and attempt > 0 else 1


def log(worker, event, data, alert=False, **fields):
    # Identifiers only, never message text.
    extra = "".join(" %s=%s" % item for item in sorted(fields.items()))
    print("%sorkestr-v2-wa-adapter %s conversation=%s input=%s%s"
          % ("ALERT " if alert else "", event, getattr(worker.client, "conversation", "?"), data["remote_id"], extra),
          file=sys.stderr, flush=True)


def blocking_export(ledger, data):
    """A final reply or an uncertain delivery already exists for this input."""
    with ledger.connect() as db:
        return db.execute("SELECT 1 FROM exports WHERE input_id=? AND (kind='final' OR outcome='uncertain') LIMIT 1",
                          (data["remote_id"],)).fetchone() is not None


def readmit(worker, data, trigger, reason, request_key=None, operator=None):
    """Turn `data` into a fresh, unadmitted turn of the same input. Ledger only."""
    from .worker import RESET_KEYS
    from .participants import compose
    from .auto_steer import carry
    window = data.get("window") or {}
    previous = {"message_id": (data.get("intake") or {}).get("message_id"),
                "event_id": (data.get("intake") or {}).get("event_id"),
                "window_id": (window.get("status") or {}).get("window_id") or window.get("window_id"),
                "runs": list(data.get("matched_runs") or []),
                "phase": data.get("phase")}
    attempt = readmissions(data) + 1
    record = {"at": time.time(), "trigger": trigger, "reason": reason, "previous": previous, "attempt": attempt}
    if request_key:
        record.update(request_key=request_key, operator=operator)
    if data.get("readmitted"):
        # Every retired attempt stays on record, oldest first.
        data.setdefault("readmissions", []).append(data["readmitted"])
    if data.get("continued"):
        record["continued"] = data.pop("continued")
    data.pop("continuation_guard", None)
    if data.get("steered"):
        # Messages steered into the failed turn ride along; they settle with it.
        data["intake_text"] = carry(worker.ledger, data, data.get("intake_text") or compose(data))
    if "arrived_at" not in data and arrival(data) is not None:
        data["arrived_at"] = arrival(data)
    for key in RESET_KEYS + ("deep_missing_since", "unstarted_since", "terminal_since", "retry_wait_since", "ended_seen_at", "closed",
                "journal_behind_logged", "retry_due_at"):
        data.pop(key, None)
    for key in ("message", "window", "fast", "deep"):
        data["keys"][key] = str(uuid.uuid4())
    data.update(phase="queued", queued_at=time.time(), readmitted=record)
    with worker.ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        worker.ledger.save(data, db)
        # The previous attempt's Fast follow-up is over; its exports stay.
        db.execute("UPDATE fast_watch SET closed=1 WHERE input_id=? AND closed=0", (data["remote_id"],))
    log(worker, "input_readmitted", data, trigger=trigger, reason=reason,
        previous_message=previous["message_id"] or "none", attempt=attempt)


def recover(worker, data, reason, started=False):
    """The input's attempt ended for good. Retry it (with backoff), or close it.

    `started`: a Deep run of this input exists or may have acted. Returns True
    when handled (retried, briefly waiting, or settled); raises the worker's
    Refused (one notice + ALERT) otherwise. The serial queue waits only while
    Core may still run the input itself, at most RETIRE_WAIT_S."""
    from .worker import Refused
    now = time.time()
    if too_old(data, now):
        worker.ledger.finish_silently(data, "suppressed")
        log(worker, "input_failed_too_old", data, alert=True, reason=reason)
        return True
    timer = data.get("origin") == "timer"
    state, hold = hold_row(worker, data) if not timer else ("not_held", None)
    if state == "held":
        # An owner stop moved it to Core's held inputs: honour the stop. Core
        # would still retire a held queued row, so the adapter itself refuses.
        if release_hold(worker, hold):
            # A release cut held it and it did not ride in the stopped turn's
            # continuation (held_carry.py): it is not answered. Say so, and
            # retire it in Core, where an unretired joined input would hold
            # back the release of the cut's later inputs (cut_release.rs).
            if queued_for(worker, data) != "not_queued":
                # Core put its own intent back in line and may still run it:
                # keep matching it, bounded as any input Core still owns.
                return wait_or_close(worker, data, now, reason, "release_hold_queued")
            receipt = retire(worker, data["intake"]["message_id"], "adapter-release-close:",
                             "adapter_closed_release_hold")
            worker.ledger.finish_silently(data, "held")
            # Refused with no request of its own queued: Core already retired
            # it (its cut-pass), so it never runs either.
            log(worker, "input_closed_release_hold", data, alert=True, reason=reason,
                run=hold.get("boundary_run_id"), retired="yes" if receipt else "already")
            return True
        worker.ledger.finish_silently(data, "held")
        log(worker, "input_closed_owner_stop", data, reason=reason)
        return True
    if started or ("arrived_at" not in data and not timer):
        data["retry_withheld"] = "run_started" if started else "pre_upgrade_row"
        raise Refused(reason)
    if timer:
        raise Refused(reason)  # Core retries timer occurrences itself.
    if data.get("continued") or blocking_export(worker.ledger, data):
        raise Refused(reason)
    done = readmissions(data)
    if done >= len(RETRY_BACKOFF_S):
        if reason == "window_setup_failed":
            # No run of any attempt ever existed: say so plainly, once.
            data["setup_retries_exhausted"] = {"attempts": done + 1,
                                               "minutes": max(1, int((now - (arrival(data) or now)) // 60))}
        raise Refused(reason)
    if done:
        # Back off before the next attempt. Only cheap checks run meanwhile;
        # every proof below is taken again once the wait is over.
        due = data.get("retry_due_at")
        if not isinstance(due, (int, float)):
            data["retry_due_at"] = due = now + RETRY_BACKOFF_S[done]
            worker.ledger.save(data)
            log(worker, "input_retry_scheduled", data, reason=reason, attempt=done + 1,
                wait_s=RETRY_BACKOFF_S[done])
        if now < due:
            return True
    caught = journal_caught_up(worker, data)
    if caught == "unreadable":
        # Core's head is ahead but its stream shows nothing more: no catch-up
        # is happening, so the bounded wait applies as before.
        return wait_or_close(worker, data, now, reason, "journal_unreadable")
    if caught is not True:
        # Unread journal may still hold this input's runs: Core may well have
        # run (even answered) it. Never start the close countdown for that;
        # the next passes read on until the input's cursor reaches the head.
        if not data.get("journal_behind_logged"):
            data["journal_behind_logged"] = True
            worker.ledger.save(data)
            log(worker, "input_journal_behind", data, reason=reason)
        return True
    state = own_window_state(worker, data)
    if state == "successor_open":
        data.pop("ended_seen_at", None)
        if released_input_retired(worker, data):
            readmit(worker, data, "automatic", reason)
            return True
        return wait_or_close(worker, data, now, reason, state)
    if state in ("successor_queued", "reconciliation_required"):
        # Core may hand the joined-but-unrun input to that window and run it.
        data.pop("ended_seen_at", None)
        return wait_or_close(worker, data, now, reason, state)
    if state != "ended":
        raise Refused(reason)
    # "Ended, no successor" must hold on two observations ENDED_CONFIRM_S
    # apart: a requeue can precede the dispatcher's next poll.
    seen = data.setdefault("ended_seen_at", now)
    if seen == now:
        worker.ledger.save(data)
    if now - seen < ENDED_CONFIRM_S:
        return True
    if data.get("matched_runs") or held(worker, data) != "not_held":
        # A run references the message (often its Fast), so Core will never
        # retire it: close now instead of holding the chat's queue.
        data["retry_withheld"] = "run_exists" if data.get("matched_runs") else "hold_unknown"
        raise Refused(reason)
    if retire_original(worker, data) != "retired":
        return wait_or_close(worker, data, now, reason, "retire_refused")
    readmit(worker, data, "automatic", reason)
    return True


def released_input_retired(worker, data):
    """True when Core retired an input whose own window ended while another
    window is open, so it can be admitted again at once.

    Core either handed the joined-but-unrun input to that window (it runs
    there) or released it back to its inbox, where no window picks it up
    again: a reconciled or failed window releases every input no run
    consumed. Waiting for the open window never helps the released one.
    Core's retirement gate tells the two apart in one transaction: it refuses
    while the input is in an open window, has a queued window request or any
    run references it. Its own window closed before the other could open, so
    no requeue of it is still in flight (unlike "ended, no successor")."""
    if data.get("matched_runs") or held(worker, data) != "not_held":
        return False  # Core never retires it; an owner stop is never undone.
    if queued_for(worker, data) != "not_queued":
        return False  # Core requeued it for a window of its own.
    return retire_original(worker, data) == "retired"


# Core may still run the input itself (a newer open window, a queued window
# intent, reconciliation): the serial queue waits at most this long, with one
# operator ALERT when the wait starts, then the input is closed.
RETIRE_WAIT_S = 600
ENDED_CONFIRM_S = 30


def wait_or_close(worker, data, now, reason, why):
    from .worker import Refused
    since = data.get("retry_wait_since")
    if since is None:
        data["retry_wait_since"] = since = now
        worker.ledger.save(data)
        log(worker, "input_waiting_for_core", data, alert=True, reason=reason, wait=why)
    if now - since < RETIRE_WAIT_S:
        return True
    raise Refused(reason)


# A server advertising this answers for one message by id (ORK-795).
HELD_LOOKUP_FEATURE = "held_input_lookup_v1"
# An older server is read page by page, at most this many pages of 100.
HELD_PAGES = 100


def held(worker, data):
    """'held' / 'not_held' / 'unknown': whether an owner stop holds this
    input's own Core message. Asked by message id, so the answer does not
    depend on how many other inputs are held (one chat had 221; the first
    page of 50 left every later message 'unknown'). A held message whose
    input was retired afterwards still reads 'held': it never runs."""
    return hold_row(worker, data)[0]


def release_hold(worker, hold):
    """Whether Root recorded the run whose Stop boundary holds it as
    interrupted by a release (release_interruption.py), not an owner stop."""
    from .release_interruption import recorded
    run = (hold or {}).get("boundary_run_id")
    return recorded(getattr(worker, "release_interruption_dir", None), getattr(worker.client, "conversation", None), run)


def hold_row(worker, data):
    """`held`'s answer and, when 'held', Core's hold row of the message (its
    `boundary_run_id` names the stopped run whose Stop boundary holds it)."""
    message = (data.get("intake") or {}).get("message_id")
    if not message:
        return "not_held", None
    if not isinstance(message, str):
        return "unknown", None
    from .intake import feature_supported
    try:
        if feature_supported(worker.client, HELD_LOOKUP_FEATURE):
            page = worker.call("GET", "/held-inputs?message_id=" + quote(message, safe=""))
            rows = page.get("held") if isinstance(page, dict) else None
            if not isinstance(rows, list) or page.get("next_after_sequence") is not None:
                return "unknown", None
            if any(not isinstance(row, dict) or row.get("message_id") != message for row in rows):
                return "unknown", None
            return ("held", rows[0]) if rows else ("not_held", None)
        return held_by_pages(worker, message)
    except Exception as error:
        from .worker import transient
        if transient(error):
            raise
        return "unknown", None


def held_by_pages(worker, message):
    """The same answer from a server without the lookup: every page."""
    after = 0
    for _ in range(HELD_PAGES):
        page = worker.call("GET", "/held-inputs?after_sequence=%d&limit=100" % after)
        rows = page.get("held") if isinstance(page, dict) else None
        if not isinstance(rows, list):
            return "unknown", None
        found = next((row for row in rows if isinstance(row, dict) and row.get("message_id") == message), None)
        if found is not None:
            return "held", found
        cursor = page.get("next_after_sequence")
        if cursor is None:
            return "not_held", None
        if type(cursor) is not int or cursor <= after:
            return "unknown", None
        after = cursor
    return "unknown", None


# Events between an input's cursor and Core's head checked in one decision.
HEAD_CHECK_PAGES = 20


def journal_caught_up(worker, data):
    """True when no unread run evidence of this input remains up to Core's
    current journal head (a non-streaming snapshot read); False while it is
    behind or one of its own runs appears; "unreadable" when Core's head is
    ahead but its event stream returns nothing more, or no head is provable.

    Events written after the input's last read (another input's Fast often
    streams meanwhile) are read through the binding's shared journal and
    checked against this input's own source tuple; none of them may match.
    The input's cursor is left as is: its own observation reads them again
    from memory."""
    from .journal import PAGE, shared
    from .intake_fast import EVENT_WAIT_S
    snapshot = worker.call("GET", "")
    head = snapshot.get("last_sequence") if isinstance(snapshot, dict) else None
    cursor = data.get("cursor")
    if type(head) is not int or type(cursor) is not int:
        # No provable head: keep the bounded wait (an unbounded journal-behind
        # wait here would hold the serial queue forever).
        return "unreadable"
    journal = shared(worker)
    for _ in range(HEAD_CHECK_PAGES):
        if head <= cursor:
            return True
        events = journal.read(worker.client, cursor, PAGE, timeout_s=EVENT_WAIT_S)
        if not events:
            return "unreadable"
        if worker.client.matching_run_ids(events, data["intake"]):
            return False  # Its own run: the ordinary path settles it.
        cursor = events[-1]["sequence"]
    return head <= cursor


def retire_original(worker, data):
    """'retired' when Core retired the original input, else 'conflict'."""
    message = (data.get("intake") or {}).get("message_id")
    if not message:
        return "retired" if "intake" not in data and "window" not in data else "conflict"
    receipt = retire(worker, message, "adapter-readmit:", "adapter_readmit")
    if receipt is None:
        return "conflict"
    data["retired_original"] = receipt
    return "retired"


def retire(worker, message, prefix, reason):
    """Retire one Core input through the owner route under the key
    `<prefix><message>` (a replay returns the same receipt). Its receipt
    fields, or None when Core refused (still queued elsewhere, a run, an open
    window, or not found). Transient failures raise."""
    from .rust_client import ClientError
    from .worker import transient
    body = {"request_key": (prefix + message)[:128], "reason": reason}
    try:
        status, value = worker.client.request("POST", "/inputs/%s/retire" % message, body=body, allowed=(200, 201))
    except ClientError as error:
        if transient(error):
            raise
        return None  # 409 (still queued elsewhere, held, run, open window) or 404.
    if not isinstance(value, dict) or value.get("message_id") != message or value.get("state") != "retired":
        return None
    return {k: value.get(k) for k in ("retirement_id", "message_id", "event_id", "retired_at_ms")}


def own_window_state(worker, data):
    """'ended', 'reconciliation_required' or 'live' for the input's own window."""
    window = data.get("window") or {}
    own = (window.get("status") or {}).get("window_id") or window.get("window_id")
    current = worker.call("GET", "/window", allowed=(200, 204))
    if (isinstance(current, dict) and current.get("state") == "reconciliation_required" and
            (own is None or current.get("window_id") == own)):
        return "reconciliation_required"
    if not worker.window_ended(data):
        return "live"
    if (isinstance(current, dict) and own is not None and current.get("window_id") != own and
            current.get("state") in ("opening", "active")):
        return "successor_open"
    if queued_for(worker, data) != "not_queued":
        # Core requeued the joined-but-unrun input for a successor window the
        # dispatcher has not opened yet: the old window already reads closed.
        return "successor_queued"
    return "ended"


def queued_for(worker, data):
    """'queued' / 'not_queued' / 'unknown': a window request for this input's
    own event waits in Core's window queue."""
    from .rust_client import ClientError
    event = (data.get("intake") or {}).get("event_id")
    if not event:
        return "not_queued"
    try:
        value = worker.call("GET", "/window/queue")
    except ClientError as error:
        from .worker import transient
        if transient(error):
            raise
        return "not_queued" if error.status == 404 else "unknown"  # 404: no window queue configured.
    entries = value.get("entries") if isinstance(value, dict) else None
    if not isinstance(entries, list):
        return "unknown"
    return "queued" if any(isinstance(e, dict) and e.get("input_event_id") == event and
                           e.get("state") == "queued" for e in entries) else "not_queued"


# Operator re-admission ------------------------------------------------------
def check(worker, data, now):
    """Why the operator re-admission of `data` is refused before Core's
    retirement gate, or None."""
    if data.get("origin"):
        return "not_chat_input"
    if data.get("phase") == "completed" or data.get("settled"):
        return "input_completed"
    if too_old(data, now):
        return "older_than_24h"
    if data.get("readmitted"):
        return "already_readmitted"
    if data.get("steer") or data.get("absorbed_into"):
        return "input_held"
    if "deep" in (data.get("accepted") or {}) or "deep_accept_request" in data:
        return "deep_accepted"
    if blocking_export(worker.ledger, data):
        return "final_or_uncertain_export"
    if own_window_state(worker, data) != "ended":
        return "window_live"
    if held(worker, data) != "not_held":
        return "input_held"  # An owner stop is never undone.
    return None


def drive(worker):
    """Decide pending operator requests of this binding (worker thread only)."""
    with worker.ledger.connect() as db:
        rows = db.execute("SELECT request_key,public_id,data FROM readmit_requests "
                          "WHERE json_extract(data,'$.state')='requested' ORDER BY rowid LIMIT ?",
                          (REQUESTS_PER_PASS,)).fetchall()
    for key, public_id, raw in rows:
        request = json.loads(raw)
        now = time.time()
        with worker.ledger.connect() as db:
            row = db.execute("SELECT data FROM inputs WHERE public_id=?", (public_id,)).fetchone()
        data = json.loads(row[0]) if row else None
        try:
            reason = "unknown_input" if data is None else check(worker, data, now)
        except Exception as error:
            # Unknown outcome: decide again next pass, bounded by the request age.
            if now - request.get("requested_at", now) < REQUEST_MAX_PENDING_S:
                continue
            reason = "stale_request:" + type(error).__name__
        if reason is None:
            try:
                retired = retire_original(worker, data)
            except Exception:
                if now - request.get("requested_at", now) < REQUEST_MAX_PENDING_S:
                    continue
                retired = "conflict"
            reason = None if retired == "retired" else "core_still_owns_input"
        if reason is None:
            readmit(worker, data, "operator", "operator_request", key, request.get("operator"))
            request.update(state="readmitted", input_id=data["remote_id"])
        else:
            request.update(state="refused", reason=reason)
            if data is not None:
                log(worker, "readmit_refused", data, reason=reason)
        request["decided_at"] = now
        with worker.ledger.connect() as db:
            db.execute("UPDATE readmit_requests SET data=? WHERE request_key=?", (json.dumps(request), key))


def request(path, public_id, request_key, operator):
    """Record one operator request (idempotent by request key). Returns its row."""
    if os.path.islink(path) or not os.path.isfile(path):
        raise ValueError("ledger_path")
    if os.stat(path).st_uid != os.geteuid():
        # Run as the adapter service user: a SQLite journal created by another
        # user (for example root through sudo) would lock the service out.
        raise ValueError("run_as_ledger_owner")
    db = sqlite3.connect(path, timeout=5)
    try:
        with db:
            db.execute("BEGIN IMMEDIATE")
            if not db.execute("SELECT 1 FROM sqlite_master WHERE type='table' AND name='ledger_scope'").fetchone():
                raise ValueError("not_a_ledger")
            initialize(db)
            row = db.execute("SELECT public_id,data FROM readmit_requests WHERE request_key=?", (request_key,)).fetchone()
            if row:
                if row[0] != public_id:
                    raise ValueError("request_key_reused")
                return dict(json.loads(row[1]), duplicate=True)
            if db.execute("SELECT 1 FROM readmit_requests WHERE public_id=?", (public_id,)).fetchone():
                raise ValueError("recovery_already_requested")
            found = db.execute("SELECT data FROM inputs WHERE public_id=?", (public_id,)).fetchone()
            if not found:
                raise ValueError("unknown_input")
            if too_old(json.loads(found[0]), time.time()):
                raise ValueError("older_than_24h")
            value = {"state": "requested", "public_id": public_id, "operator": operator, "requested_at": time.time()}
            db.execute("INSERT INTO readmit_requests VALUES (?,?,?)", (request_key, public_id, json.dumps(value)))
            return value
    finally:
        db.close()


def main(argv=None):
    parser = argparse.ArgumentParser(description="Request one guarded re-admission of a stranded input. "
                                     "The running adapter decides and performs it; this only records the request.")
    parser.add_argument("--ledger", required=True, help="the binding's ledger file")
    parser.add_argument("--public-id", required=True, help="the input's public message ID")
    parser.add_argument("--request-key", required=True, help="stable key; repeating it is idempotent")
    parser.add_argument("--operator", required=True, help="who asked (audit)")
    args = parser.parse_args(argv)
    try:
        value = request(args.ledger, args.public_id, args.request_key, args.operator)
    except (ValueError, sqlite3.Error) as error:
        print(json.dumps({"ok": False, "error": str(error)}))
        return 1
    print(json.dumps(dict(value, ok=True)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
