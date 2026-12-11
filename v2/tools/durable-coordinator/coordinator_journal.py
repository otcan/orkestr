"""Codex main-session transcript parsing and evidence for the coordinator."""

import json
import re

def split_reply(reply):
    parts = []
    rest = reply.strip()
    while rest:
        part = rest.encode()[:15000].decode(errors="ignore")
        if len(part) < len(rest):
            cut = part.rfind("\n\n")
            if cut > 5000:
                part = part[:cut]
        parts.append(part.strip())
        rest = rest[len(part):].lstrip()
    if len(parts) == 1:
        return parts
    return [f"({index}/{len(parts)})\n{text}" for index, text in enumerate(parts, 1)]


def markers(key):
    return (f"[Orkestr coordinator input {key}]", f"[Orkestr coordinator recovery {key}]")


def scan_turn(path, session, offset, key):
    """Only final_answer from the matched main-session turn and its task_complete qualify."""
    accepted = False
    active_turn = None
    final = None
    with path.open("rb") as handle:
        handle.seek(offset)
        while raw := handle.readline():
            if not raw.endswith(b"\n"):  # the writer has not flushed this record
                break
            try:
                record = json.loads(raw)
            except ValueError:
                continue
            if record.get("type") != "event_msg":
                continue
            payload = record["payload"]
            kind = payload.get("type")
            turn = payload.get("turn_id")
            if kind == "item_completed" and payload.get("thread_id") == session:
                item = payload["item"]
                if item["type"] == "UserMessage":
                    first_line = "".join(
                        node["text"] for node in item["content"] if node["type"] == "text"
                    ).split("\n", 1)[0]
                    active_turn = turn if first_line in markers(key) else None
                    accepted |= active_turn is not None
                    final = None
                if (active_turn and turn == active_turn and item["type"] == "AgentMessage"
                        and item.get("phase") == "final_answer"):
                    final = ("".join(node["text"] for node in item["content"] if node["type"] == "Text"),
                             handle.tell())
            if (kind == "task_complete" and active_turn and turn == active_turn
                    and payload.get("root_turn_id") == turn and final
                    and payload.get("last_agent_message") == final[0]):
                return accepted, (turn, *final)
    return accepted, None


def evidence_line(path, end):
    lines = 0
    with path.open("rb") as handle:
        while end:
            block = handle.read(min(end, 1024 * 1024))
            if not block:
                raise RuntimeError("Transcript evidence was truncated")
            lines += block.count(b"\n")
            end -= len(block)
    return lines
