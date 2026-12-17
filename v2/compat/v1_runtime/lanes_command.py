"""Owner WhatsApp /lanes: the coordinator's lanes, answered without a model turn.

Off unless ORKESTR_LANES_CONVERSATION names this binding's conversation (only the coordinator's own
chat). The text comes from the host's read-only lanes export (orkestr-coordinator-lanes), which has
already redacted labels. An unavailable or expired export is answered as unavailable, never as stale.
"""
import json
import os
import re
import time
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
        with open(os.environ.get("ORKESTR_LANES_FILE", DEFAULT_FILE), "rb") as f:
            doc = json.loads(f.read(2_000_000))
    except (OSError, ValueError):
        return None
    if (not isinstance(doc, dict) or doc.get("schema") != 1 or doc.get("available") is not True
            or not isinstance(doc.get("expires_at"), (int, float)) or doc["expires_at"] < now
            or not isinstance(doc.get("lanes"), list) or not isinstance(doc.get("generated_at"), (int, float))):
        return None
    return doc


def clock(ts):
    return time.strftime("%H:%M", time.localtime(ts))


def render(now=None):
    doc = load(now)
    if doc is None:
        return UNAVAILABLE
    lines = ["Coordinator lanes (%s)" % clock(doc["generated_at"])]
    lanes = sorted((l for l in doc["lanes"] if isinstance(l, dict) and isinstance(l.get("name"), str)),
                   key=lambda l: ORDER.index(l["state"]) if l.get("state") in ORDER else len(ORDER))
    for i, lane in enumerate(lanes, 1):
        state = str(lane.get("state"))
        if state == "No output" and isinstance(lane.get("no_output_minutes"), int):
            state = "no output %dm" % lane["no_output_minutes"]
        elif state == "Waiting" and isinstance(lane.get("waiting_on"), str):
            state = "waiting (%s)" % lane["waiting_on"]
        else:
            state = state.lower()
        since = " since %s" % clock(lane["since"]) if isinstance(lane.get("since"), (int, float)) else ""
        lines.append("%d %s: %s%s" % (i, lane["name"], state, since))
        if isinstance(lane.get("next"), str):
            lines.append("   Next: %s" % lane["next"])
    if not lanes:
        lines.append("No open lanes.")
    extra = ["%d %s" % (doc[k], label) for k, label in (("shell_jobs", "shell jobs"), ("monitors", "monitors"))
             if isinstance(doc.get(k), int) and doc[k]]
    if extra:
        lines.append("+" + ", ".join(extra))
    return "\n".join(lines)[:MAX_REPLY_CHARS]


def handle(worker, data, _recovering=False):
    if (data.get("author") or {}).get("role") != "owner" or data.get("origin"):
        text = "Only the verified WhatsApp owner of this chat can use /lanes."
    else:
        text = render()
    return adapter_commands.reply(worker.ledger, data, text, NAMESPACE, FOOTER)
