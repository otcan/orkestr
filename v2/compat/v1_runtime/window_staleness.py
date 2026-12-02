"""A frozen window request whose window has moved on is rebuilt, never replayed for good.

An input freezes its POST /window request (request key, expected generation,
active window or predecessor) so that a lost answer is replayed exactly and
Core admits it at most once. When the window that request names has moved on
(the joined window closed, or a later generation exists), Core answers every
replay with an uncertain 503 ("selected conversation or intent unavailable")
and the input waits until it expires (2026-12-01: one chat replayed such a
request every few seconds for a whole day).

After UNCERTAIN_LIMIT uncertain answers (5xx/408) to one frozen request, the
adapter reads Core's current window. Only when the request is provably
outdated is it dropped, under a fresh window key, so the next pass freezes a
new request from the current window. An unreadable window, an unchanged one,
a definite refusal, a request Core ever answered `queued` (its queue entry may
still dispatch it), and an input held for review (`window_refusal`, see
window_adoption.py) all keep the frozen request.

No duplicate is possible: Core answers a replay of a request it admitted with
that admission (200), never with repeated 503s, and keeps exactly one window
input and one queue entry per input event (UNIQUE event_id).
"""
import sys
import uuid

from . import queued_replay
from .rust_client import ClientError

UNCERTAIN_LIMIT = 3


def _uncertain(error):
    status = getattr(error, "status", None)
    return type(status) is int and (status >= 500 or status == 408)


def outdated(request, current):
    """Whether Core's current window has moved past the window `request` names."""
    current = current if isinstance(current, dict) and current.get("window_id") else None
    if request.get("window_id"):
        return current is None or current.get("window_id") != request["window_id"] or current.get("state") != "active"
    if current is None:
        return request.get("expected_generation") != 0
    return current.get("generation") != request.get("expected_generation")


def note_uncertain(worker, data, error):
    """Count an uncertain answer to the frozen request; drop it once provably outdated."""
    if not _uncertain(error) or "window_request" not in data or data.get("window_refusal"):
        return False
    if data.get("window_server_queued") or data.get("phase") != "admitted":
        # Core durably queued this exact request once (202, or 409 provider_policy_handoff_blocked):
        # its queue entry may still dispatch it, and a new key could never replace that entry
        # (UNIQUE event_id). A row in any other phase (rows queued before this flag existed wait in
        # waiting_for_window[_dispatch]) is likewise only ever replayed.
        return False
    data["window_uncertain"] = data.get("window_uncertain", 0) + 1
    if data["window_uncertain"] < UNCERTAIN_LIMIT:
        worker.ledger.save(data)
        return False
    try:
        current = worker.call("GET", "/window", allowed=(200, 204))
    except ClientError:
        worker.ledger.save(data)
        return False
    request = data["window_request"]
    if not outdated(request, current):
        worker.ledger.save(data)
        return False
    queued_replay.forget(worker, data)
    data.setdefault("superseded_window_requests", []).append(request["request_key"])
    data["keys"]["window"] = str(uuid.uuid4())
    for key in ("window_request", "previous_window", "window_uncertain"):
        data.pop(key, None)
    worker.ledger.save(data)
    print("orkestr-v2-wa-adapter window_request_rebuilt conversation=%s input=%s generation=%s" %
          (worker.client.conversation, data["remote_id"], request.get("expected_generation")),
          file=sys.stderr, flush=True)
    return True


def settled(data):
    """Any definite answer ends the uncertain streak."""
    data.pop("window_uncertain", None)
