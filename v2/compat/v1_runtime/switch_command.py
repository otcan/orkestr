"""WhatsApp help and owner model controls without a model turn.

The adapter consumes these commands at intake. A command is stored as a
completed input (no provider turn or burst ever sees it) and this binding's
worker answers it through the ordinary export path. Only the verified WhatsApp
owner may switch; members, V1-local senders (agents, threads, CLI) and timers
are refused with a reply. Every change runs the root-owned
`orkestr-model-switch` tool with a fixed, validated argument list (never a
shell): a dry run first, then the apply. A provider switch needs `/switch yes`
from the owner within two minutes. The tool writes its own record and
COORDINATION.md line; the adapter also logs one `SWITCH` line per call.

  /help
  /model [<model> [effort]]
  /switch status | help | yes | back [all]
  /switch <model|default> [effort] [all | for claude] [from <old>]
"""
import json
import os
import re
import time
import uuid

from .participants import split_header
from .switch_tool import (Switcher, applied_details, catalog_refusal, first_line, log,
                          plan_details, plan_lines, planned_count, reason)  # noqa: F401 (re-exported)

COMMAND = re.compile(r"^/(?:status$|help$|(?:switch|model)(?:\s|$))", re.I)
# Starts with a letter or digit: a value can never be read as an option (`--yes`, `-x`).
MODEL = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,119}$")
EFFORTS = ("none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra")
CLAUDE_HINT = re.compile(r"^(claude|opus|sonnet|haiku)", re.I)
KEYWORDS = ("deep", "fast", "model", "provider", "all", "for", "from", "status", "back", "yes", "help", "claude", "codex")
CONFIRM_S = 120
CLAUDE_EFFORTS = ("low", "medium", "high", "max")
# Shorthand targets: `/switch claude` and `/switch codex` (the configured
# global Codex default wins over CODEX_DEFAULT when the tool reports one).
CLAUDE_DEFAULT = "opus"
CODEX_DEFAULT = "gpt-6.1-sol"
PENDING_KEY = "switch_pending"
NAMESPACE = uuid.UUID("2a7c4e91-5b3d-4f08-9e6a-c1d2b3a4f5e6")
FOOTER = "\n\n⚙️ WhatsApp command · no model turn"
PLAN_LIMIT = 6
HELP = ("Model switch (owner only, handled without a model turn)\n"
        "/model · show this chat's agent model and effort\n"
        "/model <name> [effort] · set this chat's agent model and optional effort\n"
        "/switch status · this chat's agent model, plus all chats\n"
        "/switch <model> [effort] · set this chat's agent model and optional effort\n"
        "/switch deep <model> [effort] · alias for /switch <model> [effort]\n"
        "  add `all` for every Codex chat, `from <old>` to change only chats on <old>\n"
        "  `default` as model clears the model override\n"
        "/switch claude | /switch codex · switch to that provider's default model (asks /switch yes)\n"
        "/switch <codex model> for claude · move the Claude chats to Codex (asks /switch yes)\n"
        "/switch back · undo the latest switch of this chat\n"
        "/switch back all · undo the latest fallback switch\n"
        "/switch yes · confirm a provider switch within 2 minutes\n"
        "/switch help · show these forms\n"
        "Try /switch gpt-6.1-sol high")
WHATSAPP_HELP = ("*Orkestr help*\n\n"
                 "Send an ordinary message to talk to this chat.\n\n"
                 "/status · current thread result, wait and next step (owner only)\n\n"
                 + HELP + "\n\n"
                 "*Reply footer*\n"
                 "Agent reply footers show the model and reasoning effort when reported, plus "
                 "provider quotas, reset times, queue length and host load.")
RETIRED_FAST = "That option is no longer available. Use /switch <model> or /switch codex|claude for this chat."


class Invalid(ValueError):
    pass


def command_text(text):
    """The message without the relay's `[WhatsApp: <group>]` header, or None."""
    if not isinstance(text, str):
        return None
    body = split_header(text)[1].strip()
    return body if COMMAND.match(body) else None


def denied(value):
    """Never a Fable model, in any spelling or position (owner policy)."""
    return "fable" in value.lower()


def model_ok(value):
    return (value == "default" or (bool(MODEL.match(value)) and not value.isdigit() and
                                   value.lower() not in KEYWORDS + ("openai", "azure", "openrouter")))


def parse(text):
    """Parse one adapter model command."""
    parts = text.split()
    words = parts[1:]
    chat_only = bool(parts and parts[0].lower() == "/model")
    if chat_only and not words:
        return {"op": "status", "chat_only": True}
    if any(denied(w) for w in words):
        raise Invalid("Fable models are not allowed.")
    low = [w.lower() for w in words]
    if not chat_only:
        if not words or low == ["help"]:
            return {"op": "help"}
        if low in (["status"], ["yes"]):
            return {"op": low[0]}
        if low in (["back"], ["back", "all"]):
            return {"op": "back", "all": len(low) == 2}
        if low[0] == "fast":
            raise Invalid(RETIRED_FAST)
        # Deep and model are compatibility aliases for the primary agent.
        if low[0] in ("deep", "model", "provider"):
            provider_form = low[0] == "provider"
            words, low = words[1:], low[1:]
            if provider_form and low not in (["codex"], ["claude"]):
                raise Invalid("Use /switch provider codex|claude.")
        if low in (["claude"], ["codex"]):
            return {"op": "provider", "layer": "deep", "provider": low[0]}
    if not words:
        raise Invalid("Give a model name.")
    if low[0] in EFFORTS:
        raise Invalid("Ignored effort %r because a model name is required first. Nothing changed." % words[0])
    model = words[0]
    if not model_ok(model):
        name, _, effort = model.partition("/")
        if model_ok(name) and name.lower() not in EFFORTS and effort.lower() in EFFORTS:
            prefix = " ".join(parts[:len(parts) - len(words)])
            raise Invalid("Did you mean `%s %s %s`?" % (prefix, name, effort))
        raise Invalid("Invalid model name %r." % model)
    effort = low[1] if len(low) > 1 and low[1] in (*EFFORTS, "default") else None
    i = 2 if effort else 1
    if chat_only and i < len(words):
        raise Invalid("I did not understand %r for /model." % words[i])
    out = {"op": "set", "layer": "deep", "model": model, "effort": effort, "scope": "chat", "from": None}
    while i < len(words):
        w = low[i]
        if w == "all" and out["scope"] == "chat":
            out["scope"] = "all"
        elif w == "for" and i + 1 < len(words) and low[i + 1] == "claude" and out["scope"] == "chat":
            out["scope"] = "claude"
            i += 1
        elif w == "from" and i + 1 < len(words) and out["from"] is None and model_ok(words[i + 1]):
            out["from"] = words[i + 1]
            i += 1
        else:
            raise Invalid("I did not understand %r." % words[i])
        i += 1
    if out["scope"] == "claude" and CLAUDE_HINT.match(out["model"]):
        raise Invalid("`for claude` moves Claude chats to a Codex model; %s is a Claude model." % out["model"])
    return out


def bullet(lines):
    shown = ["• " + line for line in lines[:PLAN_LIMIT]]
    if len(lines) > PLAN_LIMIT:
        shown.append("• … and %d more" % (len(lines) - PLAN_LIMIT))
    return "\n".join(shown)


# ------------------------------------------------------------------ commands

def describe(layer, model, effort, provider=None):
    return "%s%s/%s" % ((provider + ":") if provider else "", model or "default", effort or "default")


def chat_row(status, conversation):
    return next((c for c in status.get("chats") or [] if c.get("conversation") == conversation), None)


def status_text(status, conversation, *, chat_only=False):
    row = chat_row(status, conversation)
    codex = status.get("global_codex_default") or {}
    lines = []
    if row:
        provider = row.get("provider") or "codex"
        model = row.get("model") or ("default (%s)" % codex.get("model") if provider == "codex" else "default")
        lines.append("This chat (%s):" % (row.get("name") or "?"))
        lines.append("Agent: %s %s, effort %s" % (provider, model, row.get("effort") or "default"))
    else:
        lines.append("This chat has no live settings row.")
    if chat_only:
        return "\n".join(lines)
    count = lambda d: ", ".join("%s ×%s" % kv for kv in sorted((d or {}).items(), key=lambda kv: -kv[1])) or "none"
    lines.append("")
    lines.append("All live chats: %s" % count(status.get("deep")))
    lines.append("Global Codex default: %s/%s" % (codex.get("model") or "?", codex.get("effort") or "default"))
    return "\n".join(lines)


def set_args(cmd, conversation, status):
    """(args, needs confirmation) for the primary agent's model change."""
    args = ["--layer", cmd["layer"], "--to", cmd["model"]]
    if cmd["effort"]:
        args += ["--effort", cmd["effort"]]
    provider = None
    if cmd["scope"] == "all":
        args += ["--scope", "codex"]
    elif cmd["scope"] == "claude":
        args += ["--scope", "claude"]
        provider = "codex"
    else:
        args += ["--scope", conversation]
        row = chat_row(status, conversation) or {}
        current = row.get("provider") or "codex"
        if cmd["layer"] == "deep" and cmd["model"] != "default":
            wanted = "claude" if CLAUDE_HINT.match(cmd["model"]) else "codex"
            if wanted != current:
                provider = wanted
    if cmd["from"]:
        args += ["--from", cmd["from"]]
    if provider:
        args += ["--provider", provider]
    return args, bool(provider)


def provider_args(cmd, conversation, status):
    """`/switch claude|codex`: (args, None) or (None, reply)."""
    row = chat_row(status, conversation)
    if not row:
        return None, "This chat has no live settings row."
    current = row.get("provider") or "codex"
    if cmd["layer"] == "fast":
        return None, RETIRED_FAST
    if current == cmd["provider"]:
        codex = (status.get("global_codex_default") or {}).get("model")
        model = row.get("model") or ("default (%s)" % codex if current == "codex" and codex else "default")
        return None, "Already on %s %s, effort %s.\n\n%s" % (current, model, row.get("effort") or "default",
                                                              status_text(status, conversation))
    if cmd["provider"] == "claude":
        effort = row.get("effort") if row.get("effort") in CLAUDE_EFFORTS else "high"
        model = CLAUDE_DEFAULT
    else:
        effort = "high"
        model = (status.get("global_codex_default") or {}).get("model") or CODEX_DEFAULT
        if not model_ok(model) or denied(model) or CLAUDE_HINT.match(model):
            model = CODEX_DEFAULT
    return ["--layer", "deep", "--to", model, "--effort", effort, "--scope", conversation,
            "--provider", cmd["provider"]], None


def back_args(conversation, status, history):
    """(args, needs confirmation, note) undoing the newest switch of this chat
    that still holds; None args when there is nothing to undo."""
    row = chat_row(status, conversation)
    if not row:
        return None, False, "This chat has no live settings row."
    current = {"deep": {"provider": row.get("provider") or "codex", "model": row.get("model"), "effort": row.get("effort")}}
    for record in history:
        if record.get("kind") != "switch" or record.get("layer") != "deep":
            continue
        mine = [c for c in record.get("changed") or [] if c.get("conversation") == conversation]
        if not mine:
            continue
        change, layer = mine[0], record["layer"]
        after = {k: v for k, v in (change.get("after") or {}).items() if k in current[layer]}
        if any(current[layer].get(k) != v for k, v in after.items()):
            continue  # Changed again since: not the switch that is in effect here.
        before = change.get("before") or {}
        if len(record.get("changed") or []) == 1:
            confirm = before.get("provider") is not None and before.get("provider") != after.get("provider")
            return ["--revert", record["record"]], confirm, record["record"]
        args = ["--layer", layer, "--to", before.get("model") or "default", "--scope", conversation]
        if before.get("effort"):
            args += ["--effort", before["effort"]]
        confirm = layer == "deep" and before.get("provider") and before.get("provider") != after.get("provider")
        if confirm:
            args += ["--provider", before["provider"]]
        return args, bool(confirm), record["record"]
    return None, False, "Nothing to switch back in this chat: no switch of it is still in effect."


def undo_hint(args):
    scope = args[args.index("--scope") + 1] if "--scope" in args else None
    if scope in ("codex", "claude", "all"):
        return "/switch back to undo for this chat, /switch back all for every chat."
    return "/switch back to undo."


def effort_notice(effort, ignored):
    if effort == "default":
        return "Effort 'default' was ignored because the switch tool treats it as an omitted effort."
    return bullet(ignored)


def applied_text(args, out, effort):
    # Apply recomputes the plan, so its rows can differ from the dry run.
    header, lines, ignored = plan_details(out, effort)
    if planned_count(header) == 0:
        text = "Nothing changed. The tool found no changes to apply."
        notice = effort_notice(effort, ignored)
        return text + ("\n" + notice + "\n\n" + HELP if notice else "")
    out_lines = (out or "").splitlines()
    summary = next((l[len("applied: "):] for l in out_lines if l.startswith("applied: ")), "")
    counts = re.search(r"(\d+) (?:changed|restored), (\d+) skipped", summary)
    skipped = [l.strip()[len("skipped "):] for l in out_lines if l.strip().startswith("skipped ")]
    applied, applied_ignored = applied_details(out, effort)
    if applied or skipped:
        ignored = applied_ignored
    scope = args[args.index("--scope") + 1] if "--scope" in args else None
    if "--revert" in args:
        text = "✅ Switched back"
    else:
        where = {"codex": "all Codex chats", "claude": "the Claude chats"}.get(scope, "this chat")
        text = ("Agent switch for %s" if counts and counts[1] == "0" else "✅ Agent switched for %s") % where
    if counts:
        text += " (%s changed, %s skipped)" % counts.groups()
    shown = applied or (lines if not skipped else [])
    text += ":\n" + bullet(shown) if shown else "."
    if skipped:
        if not applied and lines and counts and counts[1] != "0":
            text += "\nApply plan\n" + bullet(lines)
        text += "\nSkipped\n" + bullet(skipped)
    if not counts or counts[1] != "0":
        text += "\n" + ("/switch back to undo." if "--revert" in args else undo_hint(args))
    notice = effort_notice(effort, ignored)
    missing_applied_rows = counts and counts[1] != "0" and not shown
    settings_mismatch = any(": server stored " in line for line in skipped)
    if effort and not notice and (missing_applied_rows or settings_mismatch):
        notice = "The tool did not report whether effort %s was applied. Check /switch status." % effort
    if notice:
        text += "\n" + notice + "\n\n" + HELP
    return text


def execute(switcher, conversation, args, confirmed=False):
    """Dry run, then apply. Returns (reply text, pending dict or None)."""
    if "--layer" in args and args[args.index("--layer") + 1] == "fast":
        return RETIRED_FAST, None  # A pre-migration pending confirmation cannot revive Fast.
    reason_args = ["--reason", "WhatsApp /switch by the owner in conversation %s" % conversation]
    code, out, err = switcher.call(args + ["--dry-run"] + (["--yes"] if confirmed else []), "dry")
    log(conversation, args + ["--dry-run"], code)
    if code != 0:
        if refusal := catalog_refusal(err, code):
            return refusal, None
        text = "❌ /switch refused: %s. Nothing was applied." % reason(err, code).rstrip(".")
        return text + ("\n\n" + HELP if code == 2 else ""), None
    effort = args[args.index("--effort") + 1] if "--effort" in args else None
    header, lines, ignored = plan_details(out, effort)
    if header is None and "--revert" in args:
        # "nothing to revert ..." or "... superseded ...": the tool says why.
        return "Nothing to switch back: %s" % (first_line(out) or "no switch in effect."), None
    if planned_count(header) == 0:
        if effort:
            text = "Nothing changed. The tool planned no update for the requested model and effort %s." % effort
            notice = effort_notice(effort, ignored)
            return text + ("\n" + notice if notice else "") + "\n\n" + HELP, None
        return "Nothing to change: already on that setting.", None
    if not confirmed and ("--provider" in args or "PROVIDER SWITCH" in (header or "") or "WARNING" in out):
        provider = args[args.index("--provider") + 1] if "--provider" in args else "the previous provider"
        text = ("⚠️ Provider switch to %s:\n%s\nEach chat finishes its current turn, then continues on %s "
                "with a one-time handoff. Reply /switch yes within 2 minutes to apply."
                % (provider, bullet(lines), provider))
        notice = effort_notice(effort, ignored)
        if notice:
            text += "\n" + notice + "\n\n" + HELP
        return text, {"args": args, "expires_at": time.time() + CONFIRM_S, "conversation": conversation}
    full = args + reason_args + (["--yes"] if confirmed else [])
    code, out, err = switcher.call(full, "apply")
    log(conversation, full, code, "applied" if code in (0, 1) else "failed")
    if code not in (0, 1):
        if refusal := catalog_refusal(err, code):
            return refusal, None
        return "❌ /switch did not apply: %s" % reason(err, code), None
    return applied_text(args, out, effort), None


def answer(switcher, ledger, data, now=None):
    """The reply text for one stored command; never raises for a tool failure."""
    now = time.time() if now is None else now
    command = data["command"]
    conversation = command["conversation"]
    role = (data.get("author") or {}).get("role")
    if role in ("owner", "member") and not data.get("origin") and command["text"].lower() == "/help":
        return WHATSAPP_HELP
    if role != "owner" or data.get("origin"):
        log(conversation, ["refused", "role=%s" % (role or data.get("origin") or "unknown")], "-")
        return "Only the verified WhatsApp owner of this chat can use model commands. Nothing was changed."
    try:
        cmd = parse(command["text"])
    except Invalid as error:
        log(conversation, ["refused", "invalid"], "-")
        return "%s\n\n%s" % (error, HELP)
    if cmd["op"] == "help":
        return HELP
    if cmd["op"] == "yes":
        pending = pop_pending(ledger)
        if not pending or pending.get("conversation") != conversation or pending.get("expires_at", 0) < now:
            return "No provider switch is waiting for confirmation (it expires after 2 minutes). Send the /switch command again."
        return execute(switcher, conversation, pending["args"], confirmed=True)[0]
    try:
        status = switcher.status()
    except (RuntimeError, ValueError) as error:
        log(conversation, ["--status"], "failed")
        return "❌ Could not read the model settings: %s" % (str(error)[:300] or "status failed")
    if cmd["op"] == "status":
        return status_text(status, conversation, chat_only=cmd.get("chat_only", False))
    if cmd["op"] == "provider":
        args, note = provider_args(cmd, conversation, status)
        if args is None:
            return note
    elif cmd["op"] == "back":
        if cmd["all"]:
            latest = next((r for r in switcher.history() if r.get("kind") == "switch"), None)
            if latest and latest.get("layer") != "deep":
                return "The latest switch is for a retired role. Use /switch back for this chat's agent."
            args = ["--revert", "latest"]
        else:
            args, _, note = back_args(conversation, status, switcher.history())
            if args is None:
                return note
    else:
        args, _ = set_args(cmd, conversation, status)
    pop_pending(ledger)  # A new change replaces any waiting confirmation.
    text, waiting = execute(switcher, conversation, args)
    if waiting:
        save_pending(ledger, waiting)
    return text


def save_pending(ledger, value):
    with ledger.connect() as db:
        db.execute("INSERT INTO ledger_meta VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                   (PENDING_KEY, json.dumps(value)))


def pop_pending(ledger):
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        row = db.execute("SELECT value FROM ledger_meta WHERE key=?", (PENDING_KEY,)).fetchone()
        db.execute("DELETE FROM ledger_meta WHERE key=?", (PENDING_KEY,))
    try:
        return json.loads(row[0]) if row else None
    except ValueError:
        return None


# ------------------------------------------------------------------ ledger glue

def pending(ledger):
    with ledger.connect() as db:
        rows = db.execute("SELECT data FROM inputs WHERE json_extract(data,'$.command.state') IN ('queued','started') "
                          "ORDER BY rowid LIMIT 8").fetchall()
    return [json.loads(row[0]) for row in rows]


def mark(ledger, data, state, **extra):
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        data["command"].update(state=state, **extra)
        ledger.save(data, db)


def reply(ledger, data, text):
    """Export the command's one reply as its final answer (the server delivers it as usual)."""
    with ledger.connect() as db:
        db.execute("BEGIN IMMEDIATE")
        message = {"id": str(uuid.uuid5(NAMESPACE, data["remote_id"])), "role": "assistant", "state": "completed",
                   "phase": "final_answer", "kind": "notice", "source": "rust-v2-adapter", "command": "switch",
                   "parentMessageId": data["remote_id"], "text": text + FOOTER}
        data["command"].update(state="answered", answered_at=time.time())
        ledger.save(data, db)
        ledger._export(db, data, "final", "final:" + data["remote_id"], message)
    return message


def thread_status(worker, data):
    command = data["command"]
    if ((data.get("author") or {}).get("role") != "owner" or data.get("origin")
            or not command.get("conversation") or command["conversation"] != getattr(worker.client, "conversation", None)):
        return "Only the verified WhatsApp owner can request this thread's status."
    try:
        value = worker.call("GET", "/ledger/whatsapp-status")
        text = value.get("text") if isinstance(value, dict) else None
        if isinstance(text, str) and text.strip() and len(text) <= 2400:
            return text
    except Exception:
        pass
    return "I couldn't verify this thread’s status. No work was started."


def drive(worker, now=None):
    """Answer this binding's stored /switch commands. True when one was handled."""
    ledger = worker.ledger
    if not getattr(ledger, "commands_due", True):
        return False
    rows = pending(ledger)
    if not rows:
        ledger.commands_due = False
        return False
    switcher = getattr(worker, "switcher", None) or Switcher()
    for data in rows:
        if data["command"]["text"].lower() == "/status":
            # Safe to reread after interruption. The stable export ID deduplicates delivery.
            reply(ledger, data, thread_status(worker, data))
            continue
        if data["command"].get("state") == "started":
            # A pass (or the adapter) stopped while this command ran, before its
            # reply was saved: never re-run an apply blindly (a second `back`
            # would undo one more switch).
            reply(ledger, data, "The adapter restarted while this /switch was running, so it may or may not have "
                                "applied. Check with /switch status.")
            continue
        mark(ledger, data, "started", started_at=time.time(), pid=os.getpid())
        try:
            text = answer(switcher, ledger, data, now)
        except Exception as error:  # A reply is owed whatever failed.
            log(data["command"]["conversation"], ["error"], type(error).__name__)
            text = "❌ /switch failed (%s). Nothing is retried; check /switch status." % type(error).__name__
        reply(ledger, data, text)
    return True
