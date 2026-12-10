"""Read-only conversion of currently firing notifications for the seed CLI."""
from datetime import datetime
import json
from pathlib import Path

from . import operator_alerts_notify as notify

NOTIFY_STATE = Path("/var/lib/orkestr-notify")


def firing(state):
    return {
        key: row for key, row in state.items()
        if isinstance(row, dict) and row.get("active") is True
        and row.get("severity") in ("crit", "warn")
    }


def history(path, state):
    """Earliest available event in each current incident and latest matching metadata."""
    incidents = {}
    try:
        log = path.open(encoding="utf-8")
    except FileNotFoundError:
        return incidents
    with log:
        for line in log:
            try:
                entry = json.loads(line)
                key = entry["key"]
                if key not in state or entry["event"] not in ("queued", "collapsed", "digest_queued"):
                    continue
                at = datetime.fromisoformat(entry["at"]).timestamp()
                # Allow time for the matching log entry to be written after state.json.
                if at > state[key]["updated_at"] + 5:
                    continue
                if entry["severity"] in ("info", "ok"):
                    incidents.pop(key, None)
                    continue
                if entry["severity"] not in ("crit", "warn"):
                    continue
                first = min(incidents.get(key, (at, {}))[0], at)
                incidents[key] = (first, entry)
            except (AttributeError, KeyError, TypeError, ValueError):
                continue
    return incidents


def pending_metadata(directory, state):
    metadata = {}
    for branch in ("retry", "inflight", "spool"):
        for path in (directory / branch).glob("*.json"):
            try:
                item = json.loads(path.read_text())
                key = item["key"]
                if key in state and item["at"] == state[key]["updated_at"]:
                    metadata[key] = item
            except (KeyError, OSError, TypeError, ValueError):
                continue
    return metadata


def read_events(directory=NOTIFY_STATE, rules_file=None, rules_source=None):
    state = firing(json.loads((directory / "state.json").read_text()))
    incidents = history(directory / "log.jsonl", state)
    metadata = pending_metadata(directory, state)
    rules = notify.read_rules(rules_file)
    for key, row in sorted(state.items(), key=lambda entry: (entry[1]["updated_at"], entry[0])):
        at = row["updated_at"]
        first, previous = incidents.get(key, (at, {}))
        # Historical state contains only the latest timestamps. Do not copy
        # route/case metadata from a different event in the same incident.
        if previous and (previous.get("title") != row["title"] or previous.get("severity") != row["severity"]):
            previous = {}
        item = {
            "key": key, "title": row["title"], "severity": row["severity"], "at": at,
            "first_seen": min(first, at),
            "case_id": previous.get("case"), "route": previous.get("route"),
            "alert_class": previous.get("alert_class"),
        }
        yield notify.event({**item, **metadata.get(key, {})}, rules, rules_source)
