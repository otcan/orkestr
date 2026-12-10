"""Owner WhatsApp goals and tasks commands, handled without provider admission."""
from datetime import datetime, timezone
import re
import unicodedata
import uuid

from . import adapter_commands
from .goals_tasks_client import GOALS, TASKS, LedgerError
from .outbound_text import neutralise_local_links
from .switch_command import command_text as relay_command_text

COMMAND = re.compile(r"^(?ai:/(?:goal|tasks?))(?:\s|$)")
NUMBER = re.compile(r"[0-9]{1,19}")
GOAL_USAGE = "Use /goal, /goal add <title> [| done when <text>], or /goal N edit <title>|pause|done|first."
TASK_USAGE = "Use /tasks or /task N done|drop."
MAX_COMMAND_CHARS = 1000
MAX_TITLE_CHARS = 240
GOAL_TITLE_BYTES = 200
GOAL_CONDITION_BYTES = 2000
MAX_REPLY_CHARS = 4300
GOAL_LIMIT = 8
TASK_LIMIT = 10
WEEKDAYS = ("Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun")
NAMESPACE = uuid.UUID("ce72c1c6-a2a5-4db4-b00b-b6be84e7ffc1")
UNAVAILABLE = "Goals are not available right now."
TASKS_UNAVAILABLE = "Tasks are not available right now."
WA_MARKUP = str.maketrans("*_~`[]>@", "＊＿～｀［］＞＠")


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


def number(word, usage, maximum=(1 << 63) - 1):
    value = int(word) if NUMBER.fullmatch(word) else 0
    if not 1 <= value <= maximum:
        raise Invalid(usage)
    return value


def goal_text(text, label, maximum):
    if not text:
        raise Invalid(GOAL_USAGE)
    if not text.isprintable():
        raise Invalid("%s contains an unsupported character." % label)
    if len(text.encode("utf-8")) > maximum:
        raise Invalid("%s can be at most %d UTF-8 bytes." % (label, maximum))
    return text


def add_fields(words):
    title, *condition = re.split(r"(?:^| )\| (?ai:done when)(?: |$)", " ".join(words), maxsplit=1)
    title = goal_text(title, "Goal title", GOAL_TITLE_BYTES)
    done_when = condition[0] if condition else "Complete: " + title
    return {"title": title, "done_when": goal_text(done_when, "Done condition", GOAL_CONDITION_BYTES)}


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
            return GOALS, {"kind": "add", "goal_n": None, "fields": add_fields(words[1:])}
        n = number(words[0], GOAL_USAGE, (1 << 32) - 1)
        if len(words) >= 2 and words[1].lower() == "edit":
            title = goal_text(" ".join(words[2:]), "Goal title", GOAL_TITLE_BYTES)
            return GOALS, {"kind": "edit", "goal_n": n, "fields": {"title": title}}
        if len(words) == 2 and words[1].lower() in ("pause", "done", "first"):
            kind = words[1].lower()
            return GOALS, {"kind": "make_main" if kind == "first" else kind, "goal_n": n, "fields": {}}
        raise Invalid(GOAL_USAGE)
    if route == "/tasks" and not words:
        return TASKS, None
    if route == "/task" and len(words) == 2 and words[1].lower() in ("done", "drop"):
        return TASKS, {"kind": words[1].lower(), "task_n": number(words[0], TASK_USAGE)}
    raise Invalid(TASK_USAGE)


def compact(text, limit, rewrite=neutralise_local_links):
    # Neutralize code delimiters before path rewriting, then remove controls
    # from the rewritten fields too (a percent-decoded name can contain them).
    text = rewrite(text.replace("`", "｀").replace("~", "～"))
    text = " ".join("".join(" " if c.isspace() else "" if unicodedata.category(c).startswith("C")
                            else c for c in text).translate(WA_MARKUP).split())
    return text if len(text) <= limit else text[:limit - 1].rstrip() + "…"


def sentence(text, rewrite):
    text = compact(text, MAX_TITLE_CHARS - 1, rewrite)
    return text if text.endswith((".", "!", "?", "…")) else text + "."


def goals_list(rows, rewrite=neutralise_local_links):
    lines = ["Goals (%d)" % len(rows)]
    for row in rows[:GOAL_LIMIT]:
        line = "%d. %s %s." % (row["n"], sentence(row["title"], rewrite), row["status"].capitalize())
        if row.get("next_step"):
            line += " Next: " + sentence(row["next_step"], rewrite)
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


def tasks_list(rows, count, rewrite=neutralise_local_links):
    lines = ["Open tasks (%d)" % count]
    shown = rows[:TASK_LIMIT]
    for row in shown:
        goal = "G%d" % row["goal_n"] if row.get("goal_n") else "–"
        title = compact(row["title"], MAX_TITLE_CHARS, rewrite)
        lines.append("%s · T-%d %s · %s" % (goal, row["t_number"], title, task_due(row)))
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
        return "Added as goal %d. Also: /goal %d edit …, /goal %d pause, /goal %d done, /goal %d first" % (n, n, n, n, n)
    if resource == TASKS:
        return "Task T-%d %s." % (fields["task_n"], "done" if kind == "done" else "dropped")
    if kind == "make_main":
        return "Goal %d is now Goal 1." % fields["goal_n"]
    return "Goal %d %s." % (fields["goal_n"], {"edit": "updated", "pause": "paused", "done": "done"}[kind])


def handle(worker, data):
    if (data.get("author") or {}).get("role") != "owner" or data.get("origin"):
        return "Only the verified WhatsApp owner of this chat can use goals and tasks commands.", ""
    try:
        resource, fields = parse(data["command"]["text"])
    except Invalid as error:
        return str(error), ""
    client = worker.goals_tasks
    try:
        if fields is None:
            def rewrite(text):
                return worker.ledger.scrub({"text": text})["text"]

            text = goals_list(client.goals(), rewrite) if resource == GOALS else tasks_list(*client.tasks(), rewrite=rewrite)
        else:
            binding = worker.ledger.scope.get("remote_thread_id", data["command"]["conversation"])
            added = client.change(binding, data["remote_id"], (resource, fields))
            text = confirmation(resource, fields, added)
        return text[:MAX_REPLY_CHARS], footer(data)
    except LedgerError as error:
        if error.code == "uncertain":
            return "I couldn't confirm whether this change was applied. Check %s." % ("/goal" if resource == GOALS else "/tasks"), ""
        if error.code == "not_found" and resource == TASKS and fields is not None:
            return "Task T-%d wasn't found in this chat. Check /tasks." % fields["task_n"], ""
        if resource == GOALS and error.code == "adapter_required":
            return "Goals require a verified WhatsApp adapter connection for this chat.", ""
        if resource == GOALS and error.code == "ledger_not_enrolled":
            return "Goals are off for this chat.", ""
        if error.code == "refused":
            target = "goal" if resource == GOALS else "task"
            hint = "/goal" if resource == GOALS else "/tasks"
            return "Could not change that %s. Check %s and try again." % (target, hint), ""
        return (UNAVAILABLE if resource == GOALS else TASKS_UNAVAILABLE), ""


def footer(data):
    verb = data["command"]["text"].split(maxsplit=1)[0].lower()
    return "\n\n⚙️ %s · handled by the adapter, no model turn" % verb


def drive_one(worker, data, _recovering):
    # A restarted mutation can safely retry its same Core idempotency key.
    text, note = handle(worker, data)
    return adapter_commands.reply(worker.ledger, data, text, NAMESPACE, note, scrub_text=False)
