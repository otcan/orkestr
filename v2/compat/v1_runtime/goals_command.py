"""Owner WhatsApp goals and tasks commands, handled without provider admission."""
from datetime import datetime, timezone
import re
import uuid

from . import adapter_commands
from .goals_tasks_client import GOALS, TASKS, LedgerError
from .rust_client import integer
from .switch_command import command_text as relay_command_text

COMMAND = re.compile(r"^/(?:goal|tasks?)(?:\s|$)", re.I)
NUMBER = re.compile(r"[0-9]{1,16}")
GOAL_USAGE = "Use /goal, /goal add <text>, or /goal N edit <text>|pause|done|first."
TASK_USAGE = "Use /tasks or /task N done|drop."
MAX_COMMAND_CHARS = 1000
MAX_TITLE_CHARS = 240
GOAL_LIMIT = 8
TASK_LIMIT = 10
WEEKDAYS = ("Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun")
NAMESPACE = uuid.UUID("ce72c1c6-a2a5-4db4-b00b-b6be84e7ffc1")
UNAVAILABLE = "Goals are not available right now"


class Invalid(ValueError):
    pass


def command_text(text):
    return relay_command_text(text, COMMAND)


def capture(text, conversation):
    body = command_text(text)
    if body is not None:
        # Keep one extra character so an oversized command is refused as a whole.
        return {"kind": "goals_tasks", "text": body[:MAX_COMMAND_CHARS + 1], "conversation": conversation}
    return None


def number(word, usage):
    value = int(word) if NUMBER.fullmatch(word) else 0
    if not integer(value, 1):
        raise Invalid(usage)
    return value


def title(words, usage):
    text = " ".join(words)
    if not text:
        raise Invalid(usage)
    if len(text) > MAX_TITLE_CHARS:
        raise Invalid("Goal text can be at most %d characters." % MAX_TITLE_CHARS)
    if not text.isprintable():
        raise Invalid("Goal text contains an unsupported character.")
    return {"title": text}


def parse(text):
    """Return the resource and normalized API command. None fields mean list."""
    if len(text) > MAX_COMMAND_CHARS:
        raise Invalid("Goals and tasks commands can be at most %d characters." % MAX_COMMAND_CHARS)
    route, *words = text.split()
    route = route.lower()
    if route == "/goal":
        if not words:
            return GOALS, None
        if words[0].lower() == "add":
            return GOALS, {"kind": "add", "goal_n": None, "fields": title(words[1:], GOAL_USAGE)}
        n = number(words[0], GOAL_USAGE)
        if len(words) >= 2 and words[1].lower() == "edit":
            return GOALS, {"kind": "edit", "goal_n": n, "fields": title(words[2:], GOAL_USAGE)}
        if len(words) == 2 and words[1].lower() in ("pause", "done", "first"):
            kind = words[1].lower()
            return GOALS, {"kind": "make_main" if kind == "first" else kind, "goal_n": n, "fields": {}}
        raise Invalid(GOAL_USAGE)
    if route == "/tasks" and not words:
        return TASKS, None
    if route == "/task" and len(words) == 2 and words[1].lower() in ("done", "drop"):
        return TASKS, {"kind": words[1].lower(), "task_n": number(words[0], TASK_USAGE)}
    raise Invalid(TASK_USAGE)


def compact(text, limit):
    text = " ".join(text.split())
    return text if len(text) <= limit else text[:limit - 1].rstrip() + "…"


def sentence(text):
    text = compact(text, MAX_TITLE_CHARS)
    return text if text.endswith((".", "!", "?", "…")) else text + "."


def goals_list(rows):
    lines = ["Goals (%d)" % len(rows)]
    for row in rows[:GOAL_LIMIT]:
        line = "%d. %s %s." % (row["n"], sentence(row["title"]), row["status"].capitalize())
        if row.get("next_step"):
            line += " Next: " + sentence(row["next_step"])
        lines.append(line)
    if len(rows) > GOAL_LIMIT:
        lines.append("+%d more" % (len(rows) - GOAL_LIMIT))
    return "\n".join(lines)


def task_due(row):
    if row.get("due_ms") is not None:
        try:
            return WEEKDAYS[datetime.fromtimestamp(row["due_ms"] // 1000, tz=timezone.utc).weekday()]
        except (OverflowError, OSError, ValueError):
            pass
    return compact(row["state"], 24)


def tasks_list(rows, count):
    lines = ["Open tasks (%d)" % count]
    shown = rows[:TASK_LIMIT]
    for row in shown:
        goal = "G%d" % row["goal_n"] if row.get("goal_n") else "–"
        lines.append("%s · T-%d %s · %s" % (goal, row["t_number"], compact(row["title"], MAX_TITLE_CHARS), task_due(row)))
    if count > len(shown):
        lines.append("+%d more" % (count - len(shown)))
    if shown:
        done = next((row for row in shown if row["state"] == "planned" and row.get("due_ms") is None), shown[0])
        drop = next((row for row in shown if row["state"] == "stalled"), shown[-1])
        lines.append("Also: /task %d done · /task %d drop" % (done["t_number"], drop["t_number"]))
    return "\n".join(lines)


def confirmation(resource, fields, number_added):
    kind = fields["kind"]
    if kind == "add":
        n = number_added
        return "Added as goal %d. Also: /goal %d edit …, /goal %d pause, /goal 1 done, /goal %d first" % (
            n, max(1, n - 1), n, n)
    if resource == TASKS:
        return "Task T-%d %s." % (fields["task_n"], "done" if kind == "done" else "dropped")
    if kind == "make_main":
        return "Goal %d is now Goal 1." % fields["goal_n"]
    return "Goal %d %s." % (fields["goal_n"], {"edit": "updated", "pause": "paused", "done": "done"}[kind])


def handle(worker, data):
    if (data.get("author") or {}).get("role") != "owner" or data.get("origin"):
        return "Only the verified WhatsApp owner of this chat can use goals and tasks commands."
    try:
        resource, fields = parse(data["command"]["text"])
    except Invalid as error:
        return str(error)
    client = worker.goals_tasks
    try:
        if fields is None:
            return goals_list(client.goals()) if resource == GOALS else tasks_list(*client.tasks())
        binding = worker.ledger.scope.get("remote_thread_id", data["command"]["conversation"])
        input_id = data["remote_id"]
        # These completed inputs never enter Core's ordinary messages/window
        # path. The ledger route must resolve this adapter source identity.
        added = client.change(binding, input_id, (resource, fields), source_message_id=input_id)
        return confirmation(resource, fields, added)
    except LedgerError as error:
        if error.code == "refused":
            target = "goal" if resource == GOALS else "task"
            hint = "/goal" if resource == GOALS else "/tasks"
            return "Could not change that %s. Check %s and try again." % (target, hint)
        return UNAVAILABLE


def footer(data):
    verb = data["command"]["text"].split(maxsplit=1)[0].lower()
    return "\n\n⚙️ %s · handled by the adapter, no model turn" % verb


def drive_one(worker, data):
    # A restarted mutation can safely retry its same Core idempotency key.
    if data["command"]["state"] != "started":
        adapter_commands.start(worker.ledger, data)
    text = handle(worker, data)
    return adapter_commands.reply(worker.ledger, data, text, NAMESPACE, footer(data))
