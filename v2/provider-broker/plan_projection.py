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


def project(items, label_key):
    if not isinstance(items, list) or len(items) > MAX_ITEMS:
        return None
    snapshot = []
    for item in items:
        if not isinstance(item, dict):
            return None
        label, status = item.get(label_key), item.get("status")
        if (not isinstance(label, str) or len(label) > MAX_LABEL_BYTES
                or not isinstance(status, str) or status not in STATUS):
            return None
        # Reject invalid Unicode and oversized input before any transformation.
        try:
            if len(label.encode("utf-8")) > MAX_LABEL_BYTES:
                return None
        except UnicodeEncodeError:
            return None
        # Match both whitespace-separated credentials and tokens split by a
        # control character before publishing the stripped label.
        label = "".join(c for c in redact(label) if unicodedata.category(c) != "Cc")
        if not label.strip():
            return None
        label = redact(label)
        if len(label.encode("utf-8")) > MAX_LABEL_BYTES:
            return None
        snapshot.append({"text": label, "status": STATUS[status]})
    encoded = json.dumps(snapshot, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    return snapshot if len(encoded) <= MAX_SNAPSHOT_BYTES else None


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
