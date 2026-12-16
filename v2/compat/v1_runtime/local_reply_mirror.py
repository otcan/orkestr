"""Group copy of a reply outcome for V1-local input.

A V1-local input (connected assistant, CLI `orkestr send`, thread watch,
Worker, mailbox, V1 web UI; see local_inputs.py) is answered to its
requester in Orkestr: V1 keeps that reply in the V1 thread, where the
requester reads it, and acknowledges it `suppressed`. The owner also wants
every real reply of a thread on WhatsApp. So the accepted final (or refusal
notice) of such an input is copied once to the chat as its own pseudo timer
turn: the shape V1 already materializes for V2 timers, posts and web answers,
and the scoped relay already delivers, deduplicates and acknowledges. The
original reply still returns to the requester unchanged.

The copy opens with a header naming the requester and, unless the input is
external (untrusted) content, a one-line excerpt of the request, so the group
can tell what it answers. The full request is not posted.

For connected-assistant inputs with group mirroring enabled, an exact
NO_REPLY or empty final yields a fixed acknowledgement in the group. Progress
and Quick notes are excluded. Group mirroring requires the pinned
`group_mirror` flag, which respects both requester and binding opt-outs.
The copy is keyed by the input and the exported reply, written in the
caller's transaction, and a replay adopts nothing new. Nothing here sends.
"""
import time
import uuid

from . import local_inputs, notices
from .layer_identity import IDENTITY_FIELDS
from .ledger import LOCAL_ROLES

NAMESPACE = uuid.UUID("4f6c2d1a-9b7e-4c35-8e0a-6d2b9f1c7a54")
# The pseudo timer's source id: a named transport source, not a reminder, so
# the relay adds no timer header and V1 types the copy as a final answer.
SOURCE_ID = "local-reply"
EXCERPT_CHARS = 80
MAX_FILE_NAMES = 8


def _silent_final(text):
    return text.strip() in ("", "NO_REPLY")


def wanted(data, kind, message):
    """Whether this newly exported message of `data` gets a group copy."""
    author = data.get("author") or {}
    text = message.get("text") if isinstance(message, dict) else None
    if (kind != "final" or data.get("origin") is not None or author.get("role") not in LOCAL_ROLES
            or author.get("group_mirror") is not True or not isinstance(text, str)):
        return False
    if _silent_final(text):
        return local_inputs.is_connected_assistant(author) and not message.get("attachments")
    return not message.get("noReply")


def excerpt(text, limit=EXCERPT_CHARS):
    words = " ".join(str(text or "").split())
    return words if len(words) <= limit else words[:limit].rstrip() + "…"


def file_names(message):
    names = []
    for item in message.get("attachments") or ():
        name = " ".join(str((item or {}).get("filename") or (item or {}).get("name") or "").split())[:120]
        if name and name not in names:
            names.append(name)
    if len(names) > MAX_FILE_NAMES:
        names = names[:MAX_FILE_NAMES] + ["…"]
    return names


def compose(lang, data, message, assistant_label):
    """(header, text) of the group copy."""
    author = data["author"]
    if local_inputs.is_connected_assistant(author):
        suffix = f" ({assistant_label})" if assistant_label else ""
        header = notices.render(lang, "connected_assistant_reply_header", label=suffix)
    else:
        header = notices.render(lang, "local_reply_header", label=author.get("label") or "Orkestr")
    lines = [header]
    request = excerpt(data.get("text")) if author["role"] != "v1_external" else ""
    if request:
        lines.append("> " + request)
    text = "\n".join(lines) + "\n\n" + message["text"].strip()
    names = file_names(message)
    if names:
        text += "\n\n" + notices.render(lang, "local_reply_files", files=", ".join(names))
    return header, text


def copy_ids(remote_id, reply_id):
    key = "%s:%s" % (remote_id, reply_id)
    return (str(uuid.uuid5(NAMESPACE, "copy:" + key)),
            str(uuid.uuid5(NAMESPACE, "copy-reply:" + key)))


def copy(ledger, db, data, message, footer=None):
    """Export the group copy of `message`, in the caller's transaction.

    Returns the copy's reply, or None when it already exists."""
    if _silent_final(message["text"]):
        message = dict(message, text=notices.SILENT_FINAL_ACKNOWLEDGEMENT)
    assistant_label = data["author"].get("connected_assistant_label")
    # Leave out labels rewritten by the outbound filter. Decoding a filename
    # can introduce line breaks or other characters forbidden in a label.
    if assistant_label and ledger.scrub({"text": assistant_label})["text"] != assistant_label:
        assistant_label = None
    header, text = compose(notices.language_for(db, data), data, message, assistant_label)
    remote_id, reply_id = copy_ids(data["remote_id"], message["id"])
    reply = {"id": reply_id, "role": "assistant", "state": "completed",
             "phase": "final_answer", "source": message.get("source") or "rust-v2-pilot",
             "parentMessageId": remote_id, "text": text}
    from . import needs_you
    needs_you.append(reply, footer, include_work=ledger.routine_footer)
    reply.update({k: message[k] for k in IDENTITY_FIELDS if message.get(k)})
    if message.get("kind") == "notice":
        reply["kind"] = "notice"
    if message.get("attachments"):
        reply["attachments"] = list(message["attachments"])
    extra = {"local_reply_for": {"input_id": data["remote_id"], "export_id": message["id"],
                                 "source": (data.get("author") or {}).get("source")}}
    created = ledger._pseudo_timer(db, remote_id, header, int(time.time() * 1000), extra, reply, source_id=SOURCE_ID)
    return reply if created else None
