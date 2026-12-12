"""Nonblocking, per-conversation WhatsApp footer summaries."""
import threading
import time

from . import local_inputs
from .goals_command import compact
from .goals_tasks_client import LedgerError

TTL_S = 45
TIMEOUT_S = 1.5
TITLE_CHARS = 55


def compose(summary):
    parts = []
    main = summary.get("main_goal")
    title = compact(main["title"], TITLE_CHARS) if main else ""
    if title:
        parts.append("Goal %d: %s" % (main["n"], title))
    extra = summary.get("extra_goals", 0)
    if extra:
        parts.append("+%d goal%s" % (extra, "" if extra == 1 else "s"))
    opened = []
    for key, singular, plural in (("open_tasks", "task", "tasks"), ("open_decisions", "decision", "decisions")):
        count = summary.get(key, 0)
        if count:
            opened.append("%d %s" % (count, singular if count == 1 else plural))
    if opened:
        parts.append("Open: " + " · ".join(opened))
    return " · ".join(parts)


class FooterCache:
    def __init__(self, client, read, clock=time.monotonic):
        self.client, self.read, self.clock = client, read, clock
        self._lock = threading.Lock()
        self._line = None
        self._next_refresh = 0
        self._deadline = None

    def line(self):
        """Return what's cached and schedule at most one background refresh."""
        with self._lock:
            now = self.clock()
            if self._deadline is not None:
                return self._line if now < self._deadline else None
            if now >= self._next_refresh:
                self._deadline = now + TIMEOUT_S
                try:
                    threading.Thread(target=self._refresh, args=(self._deadline,), daemon=True,
                                     name="whatsapp-goals-footer").start()
                except RuntimeError:
                    self._deadline = None
                    self._next_refresh = now + TTL_S
                    self._line = None
            return self._line

    def _refresh(self, deadline):
        def read(route):
            remaining = deadline - self.clock()
            if remaining <= 0:
                raise LedgerError("timeout")
            return self.read(route, remaining)

        line, transient = None, False
        try:
            line = compose(self.client.summary(read)) or None
        except LedgerError as error:
            transient = error.code == "temporary_failure"
        except Exception:
            pass  # An optional footer cannot fail an export.
        finally:
            with self._lock:
                now = self.clock()
                if now >= deadline:
                    self._line = None
                elif not transient:
                    self._line = line
                self._next_refresh = now + TTL_S
                self._deadline = None


def append_final(cache, data, message):
    """The ledger uses final export envelopes for some intermediate messages."""
    text = message.get("text")
    if (not isinstance(text, str) or text.strip() in ("", "NO_REPLY") or message.get("noReply")
            or message.get("kind") == "notice" or data.get("command")
            or any(key in data for key in ("first_response_for", "activity_notice", "deep_update"))
            or (data.get("web") or {}).get("kind") not in (None, "answer")
            or (data.get("post") or {}).get("author") in ("assistant_question", "operator")
            or local_inputs.is_local_author(data.get("author"))):
        return
    line = cache.line()
    if not line:
        return
    # The scoped relay recognizes Needs you as a trailing block of up to
    # four LF-delimited rows. Keep the summary with that block (including
    # when all four rows are in use) as a separate visual line.
    separator = "\u2028" if message.get("needsYou") else "\n\n"
    message["text"] = text.rstrip() + separator + line
