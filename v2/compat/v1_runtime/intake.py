"""Authenticated immutable intake and ordinary execution-window admission."""
import time
import sys

from . import continuation_guard, continuation_review, queued_replay, window_staleness
from .rust_client import ClientError
from .execution_mode import freeze
from .participants import compose


# Stored author role -> Core's verified input author. Only "owner" may command
# a thread ask; a burst only ever merges inputs of one author.
AUTHOR_FEATURE = "message_author"
# The server links a re-admitted input to its retired attempt (ORK-780).
RETRY_FEATURE = "message_retries_v1"
AUTHORS = {"owner": "owner", "member": "member", "v1_owner": "v1_owner", "v1_agent": "v1_agent",
           "v1_external": "v1_external"}
# Keep private request content in the fields the ledger already prunes on settlement.
CONTINUATION_CONTENT = {"text": "intake_text", "reply_to": "reply_to",
                        "whatsapp_ledger_reply": "whatsapp_ledger_reply"}


def author_supported(client):
    """Whether the server advertises `message_author`. Before the first
    identity check of this process, one (cached) check reads it."""
    return feature_supported(client, AUTHOR_FEATURE)


def feature_supported(client, feature):
    features = getattr(client, "features", None)
    if features is None:
        return False
    if not features and hasattr(client, "ensure_login"):
        client.ensure_login(mutation=False)
        features = client.features
    return feature in features


def retried_attempt(data):
    """The Core message of this input's previous attempt, retired before this
    re-admission (recovery.py), else None."""
    previous = ((data.get("readmitted") or {}).get("previous") or {}).get("message_id")
    return previous if isinstance(previous, str) and previous else None


def verified_author(data):
    """The author this adapter verified for a chat or V1-local input, else None
    (timer, digest and post rows have no human author)."""
    if data.get("origin"):
        return None
    return AUTHORS.get((data.get("author") or {}).get("role"))


def with_quoted_id(text, reply_to):
    """Add the quoted message's id to the visible `[Replying to …]` line, so the
    model can look up a quoted message by id (e.g. `orkestr-provenance <id>`
    when the owner asks where a system message came from). Same line, so the
    UI still hides it with the quote; nothing changes without a reply line."""
    message_id = (reply_to or {}).get("message_id")
    if not message_id or not isinstance(text, str):
        return text
    marker = "[quoted message id: %s]" % message_id
    if marker in text:
        return text
    lines = text.split("\n")
    for index, line in enumerate(lines):
        if line.startswith("[Replying to ") and line.endswith("]"):
            lines[index] = line + " " + marker
            return "\n".join(lines)
    return text


def message_request(worker, data):
    text = with_quoted_id(data.get("intake_text") or compose(data), data.get("reply_to"))
    if data.get("origin") != "timer":
        text = worker.with_rules(data, text)
    request = {"client_message_id": data["keys"]["message"], "text": text}
    author = verified_author(data)
    if author and author_supported(worker.client):
        # Only to a server that accepts it: its body refuses unknown fields.
        request["author"] = author
    if data.get("reply_to"):
        request["reply_to"] = data["reply_to"]
    previous = retried_attempt(data)
    if previous and feature_supported(worker.client, RETRY_FEATURE):
        # The chat shows one message for the input, not one per attempt.
        request["retry_of"] = previous
    from . import needs_you
    needs_you.add_intake(worker.client, data, request)
    return request


def continuation_request(worker, data):
    from .worker import Refused
    frozen = data.get("continuation_request")
    if frozen is not None:
        return {key: data[CONTINUATION_CONTENT[key]] if key in CONTINUATION_CONTENT else value
                for key, value in frozen.items()}
    request = message_request(worker, data)
    try:
        request["expected_provider_generation"] = continuation_guard.generation(data)
        request["continuation_source_run_id"] = data["continuation_guard"]["source_run_id"]
    except ValueError as error:
        raise Refused(str(error)) from None
    for key, field in CONTINUATION_CONTENT.items():
        if key in request:
            data[field] = request[key]
    data["continuation_request"] = {key: None if key in CONTINUATION_CONTENT else value
                                    for key, value in request.items()}
    worker.ledger.save(data)
    return request


def admit(worker, data, merge_burst=True):
    """Freeze and admit one source through the existing owner HTTP surface."""
    from .worker import Refused
    freeze(worker, data)
    if merge_burst:
        if not worker.gather_burst(data):
            return False
    elif "burst" not in data:
        # Freeze individual admission before I/O, including an uncertain POST.
        data["burst"] = []
        worker.ledger.save(data)
    if data.get("attachments") and "attachment_receipt" not in data:
        worker.import_attachments(data)
    if "intake" not in data:
        if data.get("continued"):
            request = continuation_request(worker, data)
            status, intake = worker.client.request("POST", "/messages", body=request, allowed=(200, 202, 409))
            if status == 409:
                continuation_review.hold(worker.ledger, data, intake)
                return False
        else:
            intake = worker.call("POST", "/messages", message_request(worker, data), (200, 202))
        if intake.get("status") != "accepted" or not all(intake.get(k) for k in ("message_id", "event_id", "sequence")):
            raise Refused("intake_receipt")
        data.pop("continuation_request", None)
        data.update(intake=intake, cursor=intake["sequence"] - 1, phase="admitted", admitted_at=time.time())
        # Every Core message this adapter admitted is never mirrored back as web input.
        own = data.setdefault("own_messages", [])
        if intake["message_id"] not in own:
            own.append(intake["message_id"])
        if intake.get("disposition") == "coordinator_attached":
            worker.ledger.finish_silently(data, "coordinator_attached")
            return False
        worker.ledger.save(data)
    worker.fire_trigger(data)
    return True


def window(worker, data):
    """Join/open/queue with the original capacity, custody and generation gates."""
    from .worker import Refused
    if "window" not in data:
        if "window_request" not in data:
            current = worker.call("GET", "/window", allowed=(200, 204))
            if isinstance(current, dict) and current.get("state") in ("opening", "retiring", "reconciliation_required"):
                # The previous window is still closing or awaits Core's
                # reconciliation: nothing is frozen yet, so wait and retry.
                if data.get("phase") != "waiting_for_window":
                    data["phase"] = "waiting_for_window"
                    worker.ledger.save(data)
                return False
            data.pop("window_refusal", None)
            data["previous_window"] = current
            data["window_request"] = worker.client.window_request(data["intake"], data["keys"]["message"], data["keys"]["window"], current)
            worker.ledger.save(data)
        if data.get("phase") == "waiting_for_window_dispatch" and not queued_replay.due(worker, data):
            return False
        try:
            status, reply = worker.client.request("POST", "/window", body=data["window_request"],
                                                  allowed=(200, 201, 202, 409))
        except ClientError as error:
            # Replayed as frozen; only a provably outdated request is rebuilt (window_staleness.py).
            window_staleness.note_uncertain(worker, data, error)
            raise
        window_staleness.settled(data)
        if status == 202 and isinstance(reply, dict) and reply.get("state") == "queued" \
                and not data.get("window_server_queued"):
            data["window_server_queued"] = True  # never rebuilt from now on (window_staleness.py)
            worker.ledger.save(data)
        if status == 202:
            # Durably queued in Core (capacity, or a follow-up that would get
            # under ten minutes of work time): Core's dispatcher opens the
            # window later, possibly as a successor. Replays of the same
            # frozen request report the queue row until it is dispatched,
            # paced once the wait gets long (queued_replay.py).
            if not worker.window_queued(data, reply):
                queued_replay.waited(worker, data)
                return False
            queued_replay.forget(worker, data)
        elif status == 409:
            # A definite refusal is not authority to change the frozen request.
            # Busy windows may clear; stale tuples require operator review.
            code = reply.get("error", reply.get("code"))
            if isinstance(code, dict):
                code = code.get("code")
            if code == "window_fenced":
                # A continuation Core admitted under its own window intent
                # (same message and event) is watched like a dispatched queue
                # row; window_adoption.py says what proves it.
                from . import window_adoption
                if window_adoption.adopt(worker, data):
                    return True
                # A definite request refusal does not prove that its admitted
                # Core source input is retired. Hold this exact frozen tuple
                # until Core proves safe settlement; never expose an orphan
                # to a later window or mint a replacement request.
                if "window_refusal" not in data:
                    data["window_refusal"] = {"code": code, "observed_at": time.time()}
                    worker.ledger.save(data)
                    print("ALERT orkestr-v2-wa-adapter window_input_requires_review conversation=%s input=%s" %
                          (worker.client.conversation, data["remote_id"]), file=sys.stderr, flush=True)
                return False
            # A standing operator provider switch waiting for earlier work
            # (ORK-837) already queued this input in Core: the same frozen
            # request is retried and reports that queue row.
            if code in ("window_busy", "provider_policy_handoff_blocked"):
                if code == "provider_policy_handoff_blocked":
                    data["window_server_queued"] = True  # Core queued it: never rebuilt (window_staleness.py)
                data["phase"] = "waiting_for_window"
                worker.ledger.save(data)
                return False
            raise Refused("window_refused")
        if status != 202:
            queued_replay.forget(worker, data)
            worker.window_admitted(data, reply)
    return True
