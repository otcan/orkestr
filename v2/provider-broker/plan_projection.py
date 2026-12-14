"""Bounded snapshots for task detail; no raw plan prose or tool arguments."""
import json
import re
import unicodedata

MAX_ITEMS = 32
MAX_LABEL_BYTES = 256
MAX_SNAPSHOT_BYTES = 8 * 1024
STATUS = {"pending": "pending", "inProgress": "in_progress",
          "in_progress": "in_progress", "completed": "completed"}

# High-signal credential formats shared with the public repository's scanner.
# Redact a whole label if it contains private-key material or a vault handle.
PRIVATE = re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----|\bsecret://")
CREDENTIAL = re.compile(
    r"\b(?:sk-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{36,}"
    r"|github_pat_[A-Za-z0-9_]{60,}|(?:AKIA|ASIA)[0-9A-Z]{16}"
    r"|GOCSPX-[A-Za-z0-9_-]{10,}|AIza[0-9A-Za-z_-]{30,}"
    r"|xox[baprs]-[A-Za-z0-9-]{12,}|ya29\.[A-Za-z0-9_-]{20,})(?![A-Za-z0-9_-])"
    r"|\bBearer\s+[A-Za-z0-9._~+/-]{8,}=*", re.IGNORECASE
)


def redact(label):
    return "[redacted]" if PRIVATE.search(label) else CREDENTIAL.sub("[redacted]", label)


def visible_character(char):
    return (unicodedata.category(char) not in ("Cc", "Zl", "Zp")
            and char not in "\u061c\u200e\u200f\u2060"
            and not "\u202a" <= char <= "\u202e"
            and not "\u2066" <= char <= "\u2069")


def clip_label(label, limit, json_bytes=False):
    def size(char):
        return len(char.encode("utf-8")) + (json_bytes and char in '\"\\')

    if sum(map(size, label)) <= limit:
        return label
    available = limit - len("…".encode("utf-8"))
    for index, char in enumerate(label):
        available -= size(char)
        if available < 0:
            return label[:index] + "…"


def encode_snapshot(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def project(items, label_key):
    if not isinstance(items, list):
        return None
    snapshot = []
    for item in items[:MAX_ITEMS]:
        if not isinstance(item, dict):
            return None
        label, status = item.get(label_key), item.get("status")
        if (not isinstance(label, str)
                or not isinstance(status, str) or status not in STATUS):
            return None
        try:
            label.encode("utf-8")
        except UnicodeEncodeError:
            return None
        # Match both whitespace-separated credentials and tokens split by a
        # control character before publishing the stripped label.
        clean = redact("".join(filter(visible_character, redact(label))))
        if not clean.strip():
            return None
        snapshot.append({"text": redact(clip_label(clean, MAX_LABEL_BYTES)), "status": STATUS[status]})
    if len(encode_snapshot(snapshot)) > MAX_SNAPSHOT_BYTES:
        # Reserve a share of the encoded budget for each of the kept items,
        # accounting for JSON's escaping of quotes and backslashes.
        item_budget = (MAX_SNAPSHOT_BYTES - 1) // len(snapshot) - 1
        for item in snapshot:
            overhead = len(encode_snapshot(dict(item, text="")))
            item["text"] = redact(clip_label(item["text"], item_budget - overhead, json_bytes=True))
    return snapshot


def claude_plan(content):
    """The last valid whole TodoWrite list in this top-level assistant frame."""
    snapshot = None
    for block in content:
        if block.get("type") == "tool_use" and block.get("name") == "TodoWrite":
            args = block.get("input")
            if isinstance(args, dict):
                items = project(args.get("todos"), "content")
                if items is not None:
                    snapshot = items
    return snapshot
