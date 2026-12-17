"""Owner WhatsApp /lanes: the coordinator's lanes, answered without a model turn.

Off unless ORKESTR_LANES_CONVERSATION names this binding's conversation (only the coordinator's own
chat). The text comes from the host's read-only lanes export (orkestr-coordinator-lanes), which has
already redacted labels. An unavailable or expired export is answered as unavailable, never as stale.
"""
import json
import os
import re
import stat
import time
import unicodedata
import uuid

from . import adapter_commands
from .switch_command import command_text as relay_command_text

COMMAND = re.compile(r"^(?ai:/lanes)\s*$")
NAMESPACE = uuid.UUID("7d0f2b64-3c1a-4e55-9a8b-5e6f1c2d3a47")
FOOTER = "\n\n⚙️ /lanes · handled by the adapter, no model turn"
DEFAULT_FILE = "/var/lib/orkestr-coordinator/lanes.json"
UNAVAILABLE = "Coordinator lanes are unavailable right now."
ORDER = ("Working", "Waiting", "Stalled?", "No output", "Idle")
MAX_REPLY_CHARS = 4000
MAX_NAME_CHARS = 60
MAX_TEXT_CHARS = 120
MAX_FILE_BYTES = 2_000_000
TRUSTED_OWNERS = {0}
WA_MARKUP = str.maketrans("*_~`[]>@", "＊＿～｀［］＞＠")
BIDI = set("\u202a\u202b\u202c\u202d\u202e\u2066\u2067\u2068\u2069\u200e\u200f\u061c")


def trusted_owners():
    owners = set(TRUSTED_OWNERS)
    try:
        import pwd
        owners.add(pwd.getpwnam("orkestr").pw_uid)
    except (ImportError, KeyError):
        pass
    return owners


def clean(value, limit):
    """One line, no controls or bidi marks, WhatsApp markup neutralised, length capped."""
    text = "".join(" " if c.isspace() else "" if c in BIDI or unicodedata.category(c).startswith("C") else c
                   for c in value)
    text = " ".join(text.translate(WA_MARKUP).split())
    return text if len(text) <= limit else text[:limit - 1].rstrip() + "…"


def reject_constant(name):
    raise ValueError("non-finite number " + name)


def number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def enabled_for(conversation):
    return bool(conversation) and os.environ.get("ORKESTR_LANES_CONVERSATION") == conversation


def capture(text, conversation):
    if not enabled_for(conversation):
        return None
    body = relay_command_text(text, COMMAND)
    return {"kind": "lanes", "text": "/lanes", "conversation": conversation} if body is not None else None


def load(now=None):
    now = time.time() if now is None else now
    try:
        fd = os.open(os.environ.get("ORKESTR_LANES_FILE", DEFAULT_FILE), os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as f:
            info = os.fstat(f.fileno())
            if (not stat.S_ISREG(info.st_mode) or info.st_uid not in trusted_owners() or info.st_mode & 0o022
                    or info.st_size > MAX_FILE_BYTES):
                return None
            doc = json.loads(f.read(MAX_FILE_BYTES), parse_constant=reject_constant)
    except (OSError, ValueError, RecursionError):
        return None
    if (not isinstance(doc, dict) or doc.get("schema") != 1 or doc.get("available") is not True
            or not number(doc.get("expires_at")) or doc["expires_at"] < now
            or not isinstance(doc.get("lanes"), list) or not number(doc.get("generated_at"))):
        return None
    return doc


def clock(ts):
    return time.strftime("%H:%M", time.localtime(ts))


def render(now=None):
    try:
        return _render(now)
    except Exception:
        return UNAVAILABLE


def _render(now=None):
    doc = load(now)
    if doc is None:
        return UNAVAILABLE
    lines = ["Coordinator lanes (%s)" % clock(doc["generated_at"])]
    body = []
    lanes = sorted((l for l in doc["lanes"] if isinstance(l, dict) and isinstance(l.get("name"), str)),
                   key=lambda l: ORDER.index(l["state"]) if l.get("state") in ORDER else len(ORDER))
    for i, lane in enumerate(lanes, 1):
        state = clean(str(lane.get("state")), MAX_NAME_CHARS)
        if state == "No output" and isinstance(lane.get("no_output_minutes"), int):
            state = "no output %dm" % lane["no_output_minutes"]
        elif state == "Waiting" and isinstance(lane.get("waiting_on"), str):
            state = "waiting (%s)" % clean(lane["waiting_on"], MAX_TEXT_CHARS)
        else:
            state = state.lower()
        since = " since %s" % clock(lane["since"]) if number(lane.get("since")) else ""
        block = ["%d %s: %s%s" % (i, clean(lane["name"], MAX_NAME_CHARS), state, since)]
        if isinstance(lane.get("next"), str):
            block.append("   Next: %s" % clean(lane["next"], MAX_TEXT_CHARS))
        body.append(block)
    if not lanes:
        lines.append("No open lanes.")
    extra = ["%d %s" % (doc[k], label) for k, label in (("shell_jobs", "shell jobs"), ("monitors", "monitors"))
             if isinstance(doc.get(k), int) and not isinstance(doc.get(k), bool) and doc[k]]
    tail = ["+" + ", ".join(extra)] if extra else []
    # Whole lanes only, with an explicit marker for what did not fit.
    kept = 0
    for index in range(len(body) + 1):
        shown = [line for block in body[:index] for line in block]
        marker = ["(+%d more)" % (len(body) - index)] if index < len(body) else []
        if len("\n".join(lines + shown + marker + tail)) <= MAX_REPLY_CHARS:
            kept = index
    shown = [line for block in body[:kept] for line in block]
    marker = ["(+%d more)" % (len(body) - kept)] if kept < len(body) else []
    return "\n".join(lines + shown + marker + tail)[:MAX_REPLY_CHARS]


def handle(worker, data, _recovering=False):
    if (data.get("author") or {}).get("role") != "owner" or data.get("origin"):
        text = "Only the verified WhatsApp owner of this chat can use /lanes."
    else:
        text = render()
    return adapter_commands.reply(worker.ledger, data, text, NAMESPACE, FOOTER)
