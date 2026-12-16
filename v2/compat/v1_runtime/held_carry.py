"""Messages a release cut held: carried into the cut turn's one continuation (ORK-902).

While a Deep turn works, later messages of the same sender are admitted at
once and join its execution window (each gets its own Fast reply). When the
release train stops that turn, Core's Stop boundary holds every one of them
that is still queued. A joined message has no window intent of its own, so
nothing in Core runs it again (store-sqlite `cut_release.rs` keeps such a
hold), and the adapter closed each one silently, as if the owner had pressed
Stop (`recovery.recover`).

The stopped turn itself continues once when Root recorded its run as
interrupted by the release (ORK-792, `Worker.continue_after_deadline`). That
continuation now also carries the messages this cut held, numbered in
arrival order, so they are answered in that one turn, the first after the
update, and settle with its final:

* only inputs behind the stopped turn's row, of the same sender, chat and
  account (one author's text never rides on another author's turn), each
  held at the Stop boundary of exactly the Root-recorded run. An older cut's
  hold or an owner Stop (the owner's Stop has no Root record) is never
  carried; an owner-stop hold closes exactly as before;
* each one is first retired through Core's owner route (`POST
  /inputs/<message>/retire`, key `adapter-carry:<message>`). Core's
  retirement gate proves in its own transaction that nothing of it ran or can
  still run (queued, no run but a finished Fast, no open window, no queued
  intent), and Core never runs or releases a retired input: the original
  can never run beside the continuation. A replay returns the same receipt;
* a prefix of the queue: the first input that does not qualify (or a steer
  or blocked row of the same sender) ends the carry, so a carried message
  never overtakes one that keeps its own path. A message admitted after the
  cut is not held and follows the continuation;
* while the stopped turn's window is still closing, Core still lists the
  messages in it (or has not cut their hold yet), and while a message's own
  Fast proposal awaits acceptance Core refuses its retirement (the adapter
  accepts it): the continuation waits, at most CARRY_WAIT_S, then goes on
  with what it has and alerts. A message whose own intent Core put back in
  line runs by itself;
* the fold (the carried rows leave the queue, `absorbed_into` the head) and
  the continuation are one ledger transaction (`Ledger.continue_notice`).

Without such messages nothing changes. Anything that does not qualify keeps
today's path; `recovery.recover` alerts (`input_closed_release_hold`) when it
closes a message held by a Root-recorded release cut.
"""
import copy
import json
import sys
import time

from . import fast_watch, recovery
from .auto_steer import holds as steer_holds
from .ledger_indexes import OPEN_PHASE
from .participants import compose

CARRY_KEY = "adapter-carry:"
CARRY_REASON = "adapter_carried_into_release_continuation"
# With the stopped turn's own message: at most a grouped turn's twelve inputs.
MAX_CARRY = 11
CARRY_TEXT_MAX_BYTES = 32 * 1024
# The stopped turn's window normally closes seconds after its run stopped;
# a window the old process left open is closed by the next one at its start.
# Well inside Core's own wait for the resume (cut_release.rs): a longer wait
# would let Core release or pass over the messages this carry still wants.
CARRY_WAIT_S = 200
SCAN_ROWS = 64
OPEN_WINDOW = ("opening", "active", "retiring", "reconciliation_required")
NOTE = ("[%d later message(s) from the same sender arrived while the stopped turn was working and were held "
        "during the update. They follow below in arrival order; answer them in this same reply too.]")


def log(worker, event, data, alert=False, **fields):
    # Identifiers only, never message text.
    extra = "".join(" %s=%s" % item for item in sorted(fields.items()))
    print("%sorkestr-v2-wa-adapter %s conversation=%s input=%s%s"
          % ("ALERT " if alert else "", event, getattr(worker.client, "conversation", "?"), data["remote_id"], extra),
          file=sys.stderr, flush=True)


def same_sender(head, row):
    def author(value):
        value = value.get("author") or {}
        return value.get("role"), value.get("id")
    return (all(row.get(k) == head.get(k) for k in ("chat_id", "account_id", "public_thread_id")) and
            author(row) == author(head))


def candidates(ledger, head):
    """Open chat inputs behind `head` that Core already admitted, of the same
    sender, in queue order. Ends at the first input not in Core yet: it and
    everything after it arrived after the cut."""
    with ledger.connect() as db:
        rows = db.execute("SELECT data FROM inputs WHERE rowid > (SELECT rowid FROM inputs WHERE remote_id=?) "
                          "AND %s ORDER BY rowid LIMIT ?" % OPEN_PHASE, (head["remote_id"], SCAN_ROWS)).fetchall()
    found = []
    for (raw,) in rows:
        row = json.loads(raw)
        if row.get("absorbed_into") or row.get("origin") or row.get("digest"):
            continue  # Core-owned (a timer), a pseudo row, or already folded elsewhere.
        mine = same_sender(head, row)
        if mine and (steer_holds(row) or row.get("blocked")):
            break  # Its own decision is pending: nothing after it may overtake it.
        if not (row.get("intake") or {}).get("message_id"):
            break
        if mine:
            found.append(row)
    return found


def collect(worker, head, deep, now=None):
    """The inputs the cut of `deep` held, retired in Core for this carry, in
    queue order (each with its `held_carry_of` record); None to wait for the
    stopped turn's window to close."""
    rows = candidates(worker.ledger, head)
    if not rows:
        return []
    now = time.time() if now is None else now
    seen = head.get("deep_stop_seen_ms")
    waited = now - seen / 1000 if isinstance(seen, int) else 0
    if worker.own_window_state_now(head) in OPEN_WINDOW:
        if waited < CARRY_WAIT_S:
            return wait(worker, head, "window_closing", len(rows))
        log(worker, "release_held_carry_window_open", head, alert=True, waited_s=int(waited))
    cut, carried, size, stopped = deep.get("run_id"), [], 0, None
    for row in rows:
        state, hold = recovery.hold_row(worker, row)
        if state != "held" or hold.get("boundary_run_id") != cut:
            stopped = "not_held_by_cut" if state != "unknown" else "hold_unknown"
            break
        text = row.get("intake_text") or compose(row)
        if len(carried) >= MAX_CARRY or size + len(text.encode()) > CARRY_TEXT_MAX_BYTES:
            stopped = "carry_full"
            break
        receipt = recovery.retire(worker, row["intake"]["message_id"], CARRY_KEY, CARRY_REASON)
        if receipt is None:
            if recovery.queued_for(worker, row) != "not_queued":
                stopped = "core_queued"  # Core put its own intent back in line: it runs it itself.
                break
            # Most often its own Fast proposal still awaits acceptance: Core
            # keeps that run open and refuses until it is accepted. Without
            # one, the refusal can mean a cut-pass retirement or a result
            # Core kept for its own host-result dispatch path.
            if not settle_fast(worker, row):
                stopped = "core_retired"
                break
            if waited < CARRY_WAIT_S:
                return wait(worker, head, "retirement_refused", len(rows))
            stopped = "core_owns_input"
            break
        row["held_carry_of"] = {"run_id": cut, "head": head["remote_id"], "retired": receipt}
        carried.append(row)
        size += len(text.encode())
    head.pop("held_carry_wait", None)  # Saved with the continuation.
    if carried or stopped not in (None, "not_held_by_cut"):
        # A message left behind keeps today's path; recovery alerts when it closes.
        log(worker, "release_held_carry", head, alert=stopped in ("carry_full", "hold_unknown", "core_owns_input", "core_retired"),
            run=cut, carried=len(carried), stopped=stopped or "none")
    return carried


def wait(worker, head, why, count):
    """Wait for the next pass (logged once); nothing is folded meanwhile, and
    a retirement Core already made is returned again by its key."""
    if not head.get("held_carry_wait"):
        head["held_carry_wait"] = True
        worker.ledger.save(head)
        log(worker, "release_held_carry_waiting", head, candidates=count, wait=why)
    return None


def settle_fast(worker, row):
    """Accept the row's own pending Fast proposal through its Fast watch, as
    intake_fast does (and Worker.settle_own_fast for the head). Best effort:
    the watch's next pass accepts it too. True while its Fast watch is open
    (its Fast may still hold the retirement back)."""
    from .worker import transient
    with worker.ledger.connect() as db:
        found = db.execute("SELECT data FROM fast_watch WHERE input_id=? AND closed=0", (row["remote_id"],)).fetchone()
    if not found:
        return False
    watch = json.loads(found[0])
    ids = set(watch.get("matched_runs") or ()) | set(row.get("matched_runs") or ())
    try:
        fast = worker.own_statuses(ids, roles=("fast",))["fast"] if ids else None
        if (isinstance(fast, dict) and fast.get("run_id") in ids and fast.get("phase") == "awaiting_acceptance"
                and "fast" not in watch.get("accepted", {})):
            view = copy.copy(worker)
            view.ledger = fast_watch.Ledger(worker.ledger)
            view.accept_role(watch, "fast", ids)
    except Exception as error:
        if transient(error):
            raise
    return True


def carry(text, rows):
    """The continuation text with the carried messages, numbered in order."""
    texts = [row.get("intake_text") or compose(row) for row in rows]
    if not texts:
        return text
    return (text + "\n\n" + NOTE % len(texts) +
            "".join("\n\n%d. %s" % (index + 1, item) for index, item in enumerate(texts)))


def prepare(worker, rows):
    """Before the fold: each carried input's own Fast reply keeps its watch."""
    from .intake_fast import isolated
    for row in rows:
        if isolated(worker, row) and "intake" in row and "window" in row:
            fast_watch.ensure(worker.ledger, row)


def fold(ledger, db, head, rows):
    """Inside the continuation's transaction: the carried rows leave the run
    queue and settle with `head`. Refuses (the caller retries the whole pass)
    when one of them changed since it was collected."""
    from .ledger import Conflict
    folded = []
    for row in rows:
        found = db.execute("SELECT data FROM inputs WHERE remote_id=?", (row["remote_id"],)).fetchone()
        current = json.loads(found[0]) if found else None
        if (current is None or current.get("phase") == "completed" or current.get("absorbed_into") or
                (current.get("intake") or {}).get("message_id") != row["intake"]["message_id"]):
            raise Conflict("held_carry_changed")
        current.update(phase="completed", absorbed_into=head["remote_id"], held_carry_of=row["held_carry_of"])
        ledger.save(current, db)
        folded.append(row["remote_id"])
    if folded:
        head["held_carry"] = {"run_id": rows[0]["held_carry_of"]["run_id"], "inputs": folded}


def inputs(data):
    """Inputs carried into this continuation; they settle with it."""
    return list((data.get("held_carry") or {}).get("inputs") or ())


def quote(data, reply):
    """The one final quotes the last carried message, as a grouped turn's does."""
    carried = inputs(data)
    if carried:
        reply.update(quoteSource=True, sourceInputId=carried[-1])
