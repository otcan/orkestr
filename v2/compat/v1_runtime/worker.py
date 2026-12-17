"""Serial, restart-safe Rust intake for one binding. Only the matched Deep run is mirrored."""
import contextlib
import re
import sqlite3
import sys
import threading
import time
import uuid

from .ledger import (DEFAULT_MAX_INPUT_AGE_S, DIGEST_NAMESPACE as DIGEST_REPLY_NAMESPACE, LOCAL_ROLES,
                     PROGRESS_LIMIT, WEB_NAMESPACE, WEB_TEXT_LIMIT, no_reply)
from . import failure_cause
from .attachment_files import MEDIA_EXTENSIONS, attachment_export_settings, export_attachment
from . import execution_mode, intake_ahead
from . import instructions
from . import reply_files
from . import continuation_guard
from . import release_interruption
from . import auto_steer
from . import recovery
from . import thread_ask_relay
from . import input_revisions
from . import deep_group
from . import held_carry
from . import timer_cut_hold, work_notices
from . import deep_updates
from . import needs_you, local_reply_mirror
from . import parallel_watch
from .peer_observation import before_send_refused, alert_held
from . import adapter_commands, goals_command, lanes_command, model_recovery, switch_command
from .goals_tasks_client import GoalsTasksClient
from .goals_footer import FooterCache
from .notices import SILENT_FINAL_ACKNOWLEDGEMENT, TEMPLATES
from .participants import compose
from .rust_client import ClientError
from .model_identity import observed_identity, quick_identity, run_identity
from .policy_refusal import notice as policy_notice
from .first_response import capture as capture_first_response, repeats_fast
from .questions import QUESTION_PREFIX, QUESTION_LABEL, QUESTION_SCAN_LIMIT, export_question, repeats_question
from .outbound_text import complete_progress, progress_hold_s
from .activity import observe as observe_activity, waiting as waiting_heartbeat
from . import native_attach
from .input_activity import record as record_transport_activity
from .intake import admit as admit_input, window as admit_window
from .acceptance_retry import reconcile as reconcile_acceptance
from .foreground import drive as drive_foreground
from . import journal as shared_journal
from .idle_polls import DIGEST_IDLE_POLL_S, POST_IDLE_POLL_S, Polls
from .intake_fast import (EVENT_WAIT_S, isolated as isolated_fast,
                          drive as drive_intake_fast)

PROGRESS_INTERVAL_S = 60
PROGRESS_MAX_CHARS = 3500
TIMER_PAGE = 50
# Identity fields of a listed timer occurrence, and of a task ledger system
# continuation relayed the same way (ORK-896).
TIMER_INPUT_KEYS = ("message_id", "event_id", "namespace", "claim_id")
LEDGER_INPUT_KEYS = ("message_id", "event_id", "continuation_id", "task_ref")
# How long an older server's refusal of `include=ledger` is trusted.
LEDGER_REPROBE_S = 600
# Pass cadence. While an input is in flight a binding steps it every second;
# an idle binding sleeps until its next Rust poll is due (at most IDLE_PASS_S)
# and a new inbound input wakes it at once (see Signal). One host serves
# dozens of bindings, so idle polling dominates the adapter and server CPU;
# idle_polls.py leaves out the polls that cannot find anything (ORK-782).
PASS_S = 1
IDLE_PASS_S = 5
# While an owner Fast reply is in flight, its proposal is picked up, accepted
# and exported by the next pass: pass every FAST_PASS_S for at most
# FAST_PACE_S (a Fast turn takes 2-10 s), then fall back to PASS_S so a
# stranded or long-retained watch never keeps the fast pace.
FAST_PASS_S = 0.25
FAST_PACE_S = 20
# Scheduled timer occurrences: a few seconds of pickup delay is invisible.
TIMER_POLL_S = 5
# Digests are due a few times a day.
DIGEST_POLL_S = 30
# Conversation posts are interactive (a coordinator or an operator alert).
POST_POLL_S = 5
POST_PAGE = 20
POST_AUTHORS = ("coordinator", "operator", "agent")
# Owner messages typed in the web UI or posted through the owner messages API
# (snapshot `origin: "web"` / `"api"`) are mirrored to the group and their
# accepted Deep answer follows. Interactive, so looked for every 3 s.
WEB_ORIGINS = ("web", "api")
WEB_POLL_S = 3
WEB_PAGE = 50
WEB_PAGES = 4
WEB_WATCHES_PER_PASS = 8
# An answer is awaited at most this long (above the 4 h window ceiling).
WEB_ANSWER_MAX_S = 5 * 3600
# A web message with no Deep run of its own once no window is open is dropped.
WEB_NO_RUN_GRACE_S = 120
DEEP_TERMINAL_PHASES = ("failed", "lost", "cancelled", "blocked", "stopped", "interrupted")
APP_FILES = re.compile(r"\n*\[Files attached in the Orkestr app[^\n]*:\n((?:- [^\n]*\n?)*)\]?", re.S)
# The encrypted-upload note (one file): "[File attached in the Orkestr app,
# encrypted upload <id>: <name> (<type>, <n> bytes), SHA-256 <hex>, local file <path>]".
APP_FILE = re.compile(r"\n*\[File attached in the Orkestr app, encrypted upload [^:\n]+: (.+?) "
                      r"\([^()\n]*, [0-9]+ bytes\), SHA-256 [0-9a-fA-F]+, local file [^\n]*\]")
LOCAL_FILE = re.compile(r",? local file /[^\]\n]*")
# Runtime marker of an asynchronous question (Codex `request_user_input_async`)
# in a progress payload; must equal the runtime's ASYNC_QUESTION_PREFIX. Such a
# question is sent at once as its own message, never as the input's final.
# A Fast in these phases (or missing) can never become this input's proposal.
FAST_UNUSABLE_PHASES = ("failed", "lost", "cancelled", "blocked", "stopped", "interrupted", "completed")
FAST_GRACE_S = 60
# Burst handling: WhatsApp messages sent in quick succession (text, then photos
# one by one) go to Rust as one input, so one turn answers all of them. A fresh
# input waits until the chat was quiet this long; a continuous stream holds the
# first input at most BURST_MAX_WAIT_S. The registry enables the wait.
DEFAULT_BURST_QUIET_S = 3.0
BURST_MAX_WAIT_S = 10.0
BURST_MAX_INPUTS = 8
BURST_TEXT_MAX_BYTES = 16 * 1024
BURST_NOTE = ("[%d messages arrived together and are delivered as one turn. Read all of them, then answer "
              "in a single reply that covers everything; do not reply to each message separately.]")
# Frozen per-attempt state dropped when an input is sent again as a new turn.
RESET_KEYS = ("intake", "cursor", "fast_cursor", "window", "window_request", "previous_window", "matched_runs", "accepted",
              "fast_accept_request", "deep_accept_request", "fast_payload", "deep_payload", "admitted_at",
              "progress_at", "fast_unusable_since", "intake_rules", "questions_scanned", "question_payloads", "question_texts", "progress_hold", "activity", "deep_final_ready_at", "transport_activity",
              "deep_stop_seen_ms", "progress_report_wait_since")
# An admitted input whose window ended without starting any run of it.
ORPHAN_GRACE_S = 60
# A pass reads the journal page by page until it reaches the end, at most
# this many pages of 100 events or about this long (a binding has its own
# thread and lock, so this only bounds this binding's pass). Before, one
# short stream read per pass let a burst's later inputs fall minutes behind.
OBSERVE_PAGES = 20
OBSERVE_BUDGET_S = 2.0
# Deep phases a window work deadline leaves behind.
DEADLINE_STOP_PHASES = ("cancelled", "stopped", "interrupted")
# A Deep stop counts as the window's work deadline only when the deadline had
# passed (within this slack) when the adapter first saw the stop. Core's window
# status has no terminal cause, so a closed window alone (for example after a
# failed reconciliation) is not deadline evidence.
DEADLINE_SLACK_MS = 30_000
# An ended Deep waits at most this long for V1's report on its latest progress
# export before the ordinary notice goes out (answered_by_progress).
PROGRESS_REPORT_WAIT_S = 120
# English rendering; `Ledger.continue_notice` sends it in the chat's language.
CONTINUE_NOTICE = TEMPLATES["continue"]["en"]
CONTINUE_PREFIX = ("[The previous turn for this message reached its time limit and was stopped "
                   "before it finished. Continue the same task from where it stopped; do not "
                   "repeat steps that already succeeded.]\n\n")
# A Root-recorded release interruption continues like a deadline stop (see
# release_interruption.py), with its own wording.
RELEASE_NOTICE = TEMPLATES["release_continue"]["en"]
RELEASE_PREFIX = ("[The previous turn for this message was stopped by an Orkestr update before it "
                  "finished. Continue the same task from where it stopped; do not repeat steps "
                  "that already succeeded.]\n\n")
# The server paused this input's own window while its Deep ran (a managed control
# call it could not settle, a crash): Core reconciles that window
# (`reconciliation_required`). The owner's message is not dropped: it continues
# once like a deadline stop, and the owner is told honestly (PA 2026-11-22).
SERVER_NOTICE = TEMPLATES["server_continue"]["en"]
SERVER_PREFIX = ("[The previous turn for this message was interrupted by a server error before it "
                 "finished. Continue the same task from where it stopped; check what already "
                 "happened and do not repeat steps that already succeeded.]\n\n")


class Refused(RuntimeError):
    """A safety condition requires operator reconciliation, never silent replay."""


# Failures that may clear by themselves; the same frozen request is retried.
# A revoked owner session refuses every binding until the service restarts, so
# it is not a property of the input.
TRANSIENT_CODES = ("transport_failed", "transport_outcome_unknown", "session_revoked", "window_reconciling")


# A ledger that cannot be opened is retried after 1, 2, 4, ... up to 30 s; the
# operator is alerted once the outage lasts LEDGER_ALERT_AFTER passes.
LEDGER_RETRY_MAX_S = 30
LEDGER_ALERT_AFTER = 5


def ledger_retry_s(attempt):
    return min(LEDGER_RETRY_MAX_S, 2 ** max(0, attempt - 1))


def transient(error):
    if before_send_refused(error):
        return True
    code, status = getattr(error, "code", None), getattr(error, "status", None)
    if code is None or code in TRANSIENT_CODES:
        return True
    return code == "unexpected_status" and isinstance(status, int) and (status >= 500 or status in (408, 425, 429))


def refusal_reason(error):
    status = getattr(error, "status", None)
    return "upstream_refused:%s" % (status if status is not None else getattr(error, "code", "error"))


def attachment_note(text, manifest_id, references, paths=None):
    paths = paths or {}
    lines = ["[WhatsApp attachments imported into this conversation's attachment store, manifest %s:" % manifest_id]
    for r in references:
        line = "- %s (%s, %d bytes, reference %s" % (r["filename"], r["media_type"], r["byte_length"], r["reference_id"])
        path = paths.get(r["sha256"])
        lines.append(line + (", local file %s)" % path if path else ")"))
    if paths:
        lines.append("Open the local file to see an attachment (for an image use your image viewing tool).")
    return (text.rstrip() + "\n\n" if text.strip() else "") + "\n".join(lines) + "]"




class Signal:
    """A binding's stop flag that a worker sleeps on.

    `wait` has `threading.Event` semantics (returns True once stopped);
    `wake` ends the current or next sleep early without stopping, so a new
    input is stepped at once instead of after the idle pause."""

    def __init__(self):
        self._condition = threading.Condition()
        self._stopped = self._woken = False

    def set(self):
        with self._condition:
            self._stopped = True
            self._condition.notify_all()

    def is_set(self):
        return self._stopped

    def wake(self):
        with self._condition:
            self._woken = True
            self._condition.notify_all()

    def wait(self, timeout=None):
        with self._condition:
            if not (self._stopped or self._woken):
                self._condition.wait(timeout)
            self._woken = False
            return self._stopped


class Worker:
    def __init__(self, client, ledger, progress_updates=False, max_input_age_s=DEFAULT_MAX_INPUT_AGE_S,
                 attachment_dir=None, attachment_gid=None, burst_quiet_s=0.0, legacy_companions=False):
        self.client, self.ledger = client, ledger
        request = getattr(client, "request", None)
        self.goals_tasks = GoalsTasksClient(request, goals_request=request)
        read_footer = getattr(client, "read_whatsapp_ledger_hint", None)
        self._goal_footer_checked = None
        if read_footer is not None:
            ledger.goal_footer_cache = FooterCache(self.goals_tasks, read_footer)
        if type(legacy_companions) is not bool:
            raise ValueError("config_legacy_companions")
        self.legacy_companions = legacy_companions
        if not legacy_companions:
            execution_mode.retire_exports(ledger)
        # 0 sends a fresh input at once; queued inputs are still merged.
        self.burst_quiet_s = burst_quiet_s
        self.attachment_dir, self.attachment_gid = attachment_dir, attachment_gid
        self.progress_updates = progress_updates
        # Core-template "still working" line for a long Deep turn (activity.py).
        self.deep_heartbeat = True
        self.owner_label = None  # The binding's owner_label (registry), for notices.
        # Throttled "Update:" progress of a long Deep run (deep_updates.py).
        self.deep_updates = False
        self.fast_reply_policy = "legacy"
        # Steer owner messages into the running head turn (auto_steer.MODES).
        self.auto_steer = "off"
        self.max_input_age_s = max_input_age_s
        self._digest_checked = None
        self._posts_checked = None
        self._web_checked = None
        # Binding flags: mirror web-UI owner messages; name their files (else count only).
        self.web_mirror = True
        self.internal_context_dir = None
        # Root-recorded release interruptions continue once (off: None).
        self.release_interruption_dir = None
        self.attachments = False
        self._timers_checked = None
        # Also relay task ledger system continuations with timer inputs
        # (ORK-896). A server that refuses the parameter is asked for timers
        # only until this monotonic time, then probed again (it may update).
        self._ledger_probe_at = None
        self._burst_due = None  # Wall time a waiting burst head may be sent.
        self._fast_since = None  # Monotonic time owner Fast work became pending.
        self._revoked_alerted = False
        # Optional per-binding chat rules file (see instructions.py); not pinned.
        self.instructions_path = None
        self.instructions_error = None
        self.instructions_warning = None
        self._oversize_alerted = set()
        # Events read once serve every input, Fast watch and web watch of
        # this binding; each still keeps its own cursor (see journal.py).
        self.journal = shared_journal.Journal()
        # Which discovery polls can be left out (the registry sets its watch).
        self.polls = Polls(getattr(client, "conversation", None))

    def import_attachments(self, data):
        if "attachment_request" not in data:
            def reference(item, message=None):
                return {"reference_id": str(uuid.uuid4()), "message_id": message, "filename": item["filename"],
                        "media_type": item["media_type"], "byte_length": item["size"], "sha256": item["sha256"],
                        "state": "available"}
            source = [reference(item) for item in data["attachments"]]
            target = [dict(r, reference_id=str(uuid.uuid4())) for r in source]
            manifest = lambda conversation, refs: {"schema_version": 1, "manifest_id": str(uuid.uuid4()),
                "owner_id": self.client.owner, "conversation_id": conversation, "references": refs}
            # The source manifest only describes the transported bytes; the
            # server verifies length and digest of every copied object.
            data["attachment_request"] = {"request_key": data["keys"]["attachments"],
                "source": {"manifest": manifest(str(uuid.uuid4()), source)},
                "target_manifest": manifest(self.client.conversation, target),
                "mapping": [{"source_reference_id": a["reference_id"], "target_reference_id": b["reference_id"]}
                            for a, b in zip(source, target)]}
            self.ledger.save(data)
        request = dict(data["attachment_request"])
        contents, paths = [], {}
        for item, ref in zip(data["attachments"], request["source"]["manifest"]["references"]):
            content = self.ledger.upload_bytes(item["upload_id"])
            if content is None:
                raise Refused("attachment_bytes_missing")
            contents.append({"reference_id": ref["reference_id"], "bytes": list(content)})
            if self.attachment_dir:
                try:
                    path = export_attachment(self.attachment_dir, self.attachment_gid, self.client.conversation,
                                             item, content)
                except OSError:
                    path = None
                if path:
                    paths[item["sha256"]] = path
        request["source"] = dict(request["source"], contents=contents)
        receipt = self.client.import_attachments(request)
        target = request["target_manifest"]
        data["attachment_receipt"] = {"import_id": receipt["import_id"], "manifest_id": target["manifest_id"]}
        data["intake_text"] = attachment_note(compose(data), target["manifest_id"], target["references"], paths)
        self.ledger.save(data)
        self.ledger.release_uploads([item["upload_id"] for item in data["attachments"]])

    def capture_progress(self, data, status, ids):
        """Export distinct intermediate Deep payloads of this exact run, bounded and spaced."""
        if not self.progress_updates or not isinstance(status, dict) or status.get("phase") != "running":
            return
        payload_id = (status.get("progress") or {}).get("payload_id")
        seen = data.setdefault("progress_seen", [])
        if status.get("run_id") not in ids or not payload_id or payload_id in seen or len(seen) >= PROGRESS_LIMIT:
            return
        if payload_id in data.get("question_payloads", []):
            return  # Its own durable post is the only transport path.
        if deep_updates.sent(data, status.get("run_id"), payload_id):
            return  # Already in the chat as this run's "Update:" line.
        now = time.time()
        if now - data.get("progress_at", data.get("admitted_at", now)) < PROGRESS_INTERVAL_S:
            return
        held = data.get("progress_hold") or {}
        if held.get("payload_id") == payload_id and now - held.get("since", now) < progress_hold_s(held):
            return  # A held snapshot: wait until it grows, or settles while the run still runs.
        payload = self.call("GET", "/payloads/" + payload_id)
        if payload.get("run_id") != status["run_id"] or payload.get("payload_id") != payload_id:
            raise Refused("progress_payload_mismatch")
        text = payload.get("text")
        if export_question(self, data, payload_id, text, status["run_id"]):
            self.ledger.save(data)
            return
        if isinstance(text, str) and text.strip() and held.get("payload_id") != payload_id:
            # Core snapshots an item while the model is still writing it: never
            # post a half sentence. A later snapshot supersedes this one; if it
            # stays the latest for PROGRESS_HOLD_S the item is done as it is.
            # A complete snapshot settles for PROGRESS_SETTLE_S: the turn's last
            # item is snapshotted just before the run completes with it as the
            # final, and must not be posted a second time as progress.
            data["progress_hold"] = {"payload_id": payload_id, "since": now, "complete": complete_progress(text)}
            self.ledger.save(data)
            return
        data.pop("progress_hold", None)
        seen.append(payload_id)
        data["progress_at"] = now
        if not isinstance(text, str) or not text.strip() or no_reply(text) or repeats_question(data, text):
            self.ledger.save(data)
            return
        if len(text) > PROGRESS_MAX_CHARS:
            text = text[:PROGRESS_MAX_CHARS].rstrip() + " …"
        self.ledger.add_progress(data, payload_id, text, self.provider_identity(run_id=status["run_id"], status=status))

    def capture_questions(self, data, events, ids):
        """Send each asynchronous question of this input's runs at once.

        A question is a marked progress payload. It is exported like a
        conversation post (its own message, not this input's final) whatever
        `progress_updates` says and without the progress spacing or limit, so
        the owner sees it while the turn continues to its single final.
        """
        scanned = data.setdefault("questions_scanned", [])
        if len(scanned) >= QUESTION_SCAN_LIMIT and not data.get("question_scan_cap_logged"):
            data["question_scan_cap_logged"] = True
            self.ledger.save(data)
            print("ALERT orkestr-v2-wa-adapter question_scan_cap conversation=%s input=%s cap=%d"
                  % (getattr(self.client,"conversation","?"),data["remote_id"],QUESTION_SCAN_LIMIT),file=sys.stderr,flush=True)
        for event in events:
            payload = event.get("payload_ref_or_safe_payload") or {}
            observation = payload.get("observation") or {}
            payload_id = observation.get("payload_id")
            if (payload.get("kind") != "provider_observed" or event.get("schema_version") != 8 or
                    observation.get("kind") != "progress_ref" or payload.get("run_id") not in ids or
                    not isinstance(payload_id, str) or payload_id in scanned or len(scanned) >= QUESTION_SCAN_LIMIT):
                continue
            try:
                value = self.call("GET", "/payloads/" + payload_id)
            except ClientError as error:
                if error.status not in (404, 410):
                    raise
                value = {}  # Removed payload: nothing left to send.
            scanned.append(payload_id)
            text = value.get("text") if value.get("payload_id") == payload_id else None
            if value and value.get("run_id") != payload["run_id"]:
                raise Refused("progress_payload_mismatch")
            export_question(self, data, payload_id, text, payload["run_id"])
            self.ledger.save(data)

    def call(self, method, route, body=None, allowed=(200,)):
        try:
            return self.client.request(method, route, body=body, allowed=allowed)[1]
        except ClientError as error:
            # Reading the window status reconciles the previous window; while
            # that conflicts (a window pausing or awaiting reconciliation),
            # Core answers 409. That is the window's state, never a property
            # of this input: retry the same frozen request instead of refusing
            # it (an owner message was refused this way on 2026-11-20).
            if method == "GET" and route == "/window" and getattr(error, "status", None) == 409:
                raise ClientError("window_reconciling", 409) from None
            raise

    def timer_inputs(self, after, limit=TIMER_PAGE):
        """Timer occurrences, and task ledger system continuations (ORK-896,
        `origin: "ledger"`), admitted in this conversation after `after`.
        Both are relayed the same way; a server that predates the ledger
        rows refuses `include=ledger` and is asked for timers only."""
        route = "/timer-inputs?after_sequence=%d&limit=%d" % (after, limit)
        value = None
        if self._ledger_probe_at is None or time.monotonic() >= self._ledger_probe_at:
            try:
                value = self.call("GET", route + "&include=ledger")
                self._ledger_probe_at = None
            except ClientError as error:
                if getattr(error, "status", None) != 400:
                    raise
                self._ledger_probe_at = time.monotonic() + LEDGER_REPROBE_S
        if value is None:
            value = self.call("GET", route)
        rows = value.get("inputs") if isinstance(value, dict) else None
        if not isinstance(rows, list) or len(rows) > limit:
            raise Refused("timer_inputs_shape")
        previous = after
        for row in rows:
            ledger = isinstance(row, dict) and row.get("origin") == "ledger"
            prefix, keys = (("ledger-system:", LEDGER_INPUT_KEYS) if ledger else ("timer:", TIMER_INPUT_KEYS))
            if (not isinstance(row, dict) or type(row.get("sequence")) is not int or row["sequence"] <= previous or
                    not str(row.get("request_key", "")).startswith(prefix) or
                    not all(isinstance(row.get(k), str) and row[k] for k in keys)):
                raise Refused("timer_inputs_shape")
            previous = row["sequence"]
        return rows

    def discover_timers(self):
        """Adopt V2 timer occurrences admitted in this binding's conversation.

        The first scan only records the current position: occurrences admitted
        before this adapter relayed timers are never replayed to WhatsApp.
        Returns whether Rust listed any new occurrence.
        """
        cursor = self.ledger.timer_cursor()
        start = cursor or 0
        found = False
        while True:
            rows = self.timer_inputs(start)
            for row in rows:
                # A held occurrence is adopted only when a release cut holds
                # it: Core may still run it (timer_cut_hold.py).
                if cursor is not None and (not row.get("held") or timer_cut_hold.adopt(self, row)):
                    self.ledger.enqueue_timer(row)
                start = row["sequence"]
            if rows:
                found = True
                self.ledger.set_timer_cursor(start)
            if len(rows) < TIMER_PAGE:
                break
        if cursor is None:
            self.ledger.set_timer_cursor(start)
        return found

    def timer_final(self, data, raw):
        """Final text to deliver, or None when silent. A timer run's answer is
        classified by Rust first (silent unless changed, NO_REPLY, digest-held);
        a server without the route keeps the ordinary reply settings only."""
        claim = (data.get("timer") or {}).get("claim_id") if data.get("origin") == "timer" else None
        if claim:
            try:
                value = self.call("POST", "/timer-outcomes", {"claim_id": claim, "text": raw})
            except ClientError as error:
                if error.status != 404:
                    raise
                value = None
            if value is not None:
                if not isinstance(value, dict) or type(value.get("deliver")) is not bool:
                    raise Refused("outcome_shape")
                if not value["deliver"]:
                    return None
        return self.render_final(raw)

    def fire_trigger(self, data):
        """Tell Rust a new inbound message arrived, for event-triggered timers.
        Best effort and idempotent by message id: a failure never blocks the input."""
        author = data.get("author") or {}
        if data.get("origin") or data.get("trigger_sent") or author.get("role") == "v1_agent":
            return
        try:
            self.call("POST", "/timer-triggers", {"source": "message", "event_key": str(data["public_id"])[:128]})
        except ClientError as error:
            if error.status is None or error.status >= 500:
                return
        except Exception:
            return
        data["trigger_sent"] = True
        self.ledger.save(data)
        # An event-triggered timer may now be admitted: look at the next pass.
        self._timers_checked = None

    def discover_digests(self):
        """Adopt digests Rust created for this conversation and acknowledge them
        once the ledger holds them; the ledger exports each as a normal reply.
        Returns whether Rust listed any."""
        value = self.call("GET", "/timer-digests?limit=20")
        rows = value.get("digests") if isinstance(value, dict) else None
        if not isinstance(rows, list) or len(rows) > 20:
            raise Refused("timer_digests_shape")
        for row in rows:
            if not (isinstance(row, dict) and all(isinstance(row.get(k), str) and row[k] for k in ("id", "namespace", "text"))):
                raise Refused("timer_digests_shape")
            self.ledger.enqueue_digest(row)
            self.client.request("POST", "/timer-digests/%s/delivered" % row["id"], body={}, allowed=(200,))
        return bool(rows)

    def note_instructions_size(self, size):
        """Health warning for an oversize rules file, with one operator alert per file per day.
        The binding keeps running and the rules line is still sent."""
        self.instructions_warning = warning = instructions.warning(size)
        if warning:
            key = (self.instructions_path, time.strftime("%Y-%m-%d", time.gmtime()))
            if key not in self._oversize_alerted:
                self._oversize_alerted = {key}
                print("ALERT orkestr-v2-wa-adapter instructions_oversize conversation=%s bytes=%d soft_limit=%d path=%s"
                      % (getattr(self.client, "conversation", "?"), size, instructions.SOFT_BYTES,
                         self.instructions_path), file=sys.stderr, flush=True)

    def check_instructions(self):
        """Re-check the rules file after a binding reload (size warning only; never raises)."""
        if not self.instructions_path:
            self.instructions_warning = None
            return
        try:
            self.note_instructions_size(instructions.stat_size(self.instructions_path))
        except ValueError:
            self.instructions_warning = None

    def with_rules(self, data, text):
        """Prefix the binding's chat rules line, frozen with the input on first
        send so a retry resends exactly the same text. A missing or unreadable
        file sends without the line and is reported as `instructionsError`."""
        if "intake_rules" not in data:
            rules = ""
            if self.instructions_path:
                try:
                    rules, size = instructions.line_and_size(self.instructions_path)
                    self.instructions_error = None
                    self.note_instructions_size(size)
                except ValueError as error:
                    self.instructions_error = str(error)
                    self.instructions_warning = None
            else:
                self.instructions_error = None
                self.instructions_warning = None
            data["intake_rules"] = rules
            self.ledger.save(data)
        return data["intake_rules"] + "\n\n" + text if data["intake_rules"] else text

    def discover_posts(self):
        """Adopt conversation posts (assistant-side messages from outside a run)
        and acknowledge each once the ledger holds it. Adoption exports the post
        text unchanged as a final reply; V1 adds its own prefix and footer.
        Returns whether Rust listed any."""
        value = self.call("GET", "/posts?pending=true&limit=%d" % POST_PAGE)
        rows = value.get("posts") if isinstance(value, dict) else None
        if not isinstance(rows, list) or len(rows) > POST_PAGE:
            raise Refused("posts_shape")
        for row in rows:
            if not (isinstance(row, dict) and all(isinstance(row.get(k), str) and row[k].strip() for k in ("id", "label", "text"))
                    and row.get("author") in POST_AUTHORS and row.get("conversation_id") == self.client.conversation and
                    all(row.get(k) is None or (isinstance(row[k], str) and re.fullmatch("[A-Za-z0-9._:-]{1,64}", row[k]))
                        for k in ("provider", "model"))):
                raise Refused("posts_shape")
            uuid.UUID(row["id"])
            self.ledger.enqueue_post(row)
            self.client.request("POST", "/posts/%s/delivered" % row["id"], body={}, allowed=(200,))
        return bool(rows)

    def web_text(self, text):
        """The owner's web message for WhatsApp: app attachment notes (both
        forms) become one line (file names with `attachments`, else only the
        count) and never carry a host path; bounded. The owner's own uploads
        are named, not sent: an assistant's files go with its reply (ORK-787)."""
        files = []
        def strip(match):
            files.extend(line[2:].split(" (", 1)[0] for line in match.group(1).splitlines() if line.startswith("- "))
            return ""
        def strip_one(match):
            files.append(match.group(1))
            return ""
        body = LOCAL_FILE.sub("", APP_FILE.sub(strip_one, APP_FILES.sub(strip, text))).strip()
        if files:
            note = (("\U0001f4ce You shared in the app: " + ", ".join(files)) if self.attachments
                    else "\U0001f4ce You shared %d file(s) in the app" % len(files))
            body = (body + "\n\n" + note) if body else note
        if len(body) > WEB_TEXT_LIMIT:
            body = body[:WEB_TEXT_LIMIT].rstrip() + " \u2026"
        return body

    def discover_web(self):
        """Mirror owner messages typed in the V2 web UI to the group.

        Only snapshot rows the server marks `origin: "web"` or `"api"` qualify
        (timer, steering and thread-ask rows never do), and never a
        message this adapter admitted itself (no echo of WhatsApp input). The
        first scan of a ledger only records the current position. Returns
        whether the snapshot had any message after the cursor."""
        cursor = self.ledger.web_cursor()
        if cursor is None:
            value = self.call("GET", "")
            if not isinstance(value, dict) or type(value.get("last_sequence")) is not int:
                raise Refused("snapshot_shape")
            self.ledger.set_web_cursor(value["last_sequence"])
            return False
        own, identity = None, None
        found = False
        for _ in range(WEB_PAGES):
            value = self.call("GET", "?after=%d&limit=%d" % (cursor, WEB_PAGE))
            rows = value.get("messages") if isinstance(value, dict) else None
            if not isinstance(rows, list) or len(rows) > WEB_PAGE:
                raise Refused("snapshot_shape")
            found = found or bool(rows)
            for row in rows:
                if (not isinstance(row, dict) or type(row.get("sequence")) is not int or row["sequence"] <= cursor or
                        not isinstance(row.get("message_id"), str) or not isinstance(row.get("text"), str)):
                    raise Refused("snapshot_shape")
                notice = ((row.get("revisions") or {}).get("notice_for") or {}) if row.get("origin") == "revision" else {}
                if notice.get("agent_notified") is True:
                    # A correction is never mirrored as chat text (WhatsApp keeps
                    # its own copy); the agent's answer to it still reaches the group.
                    uuid.UUID(row["message_id"])
                    self.ledger.await_internal_context(row, excerpt="Message correction")
                if row.get("origin") in WEB_ORIGINS and row.get("actor_kind") == "owner" and row["text"].strip():
                    if own is None:
                        own = self.ledger.own_message_ids()
                    if row["message_id"] not in own:
                        uuid.UUID(row["message_id"])
                        if identity is None:
                            identity = self.provider_identity()
                        from . import internal_context
                        if internal_context.registered(self.internal_context_dir, self.client.conversation, row):
                            self.ledger.await_internal_context(row)
                            cursor = row["sequence"]
                            self.ledger.set_web_cursor(cursor)
                            continue
                        text = self.web_text(row["text"])
                        if text and self.ledger.enqueue_web(row, text, identity):
                            print("orkestr-v2-wa-adapter web_mirrored conversation=%s message=%s"
                                  % (getattr(self.client, "conversation", "?"), row["message_id"]),
                                  file=sys.stderr, flush=True)
                cursor = row["sequence"]
                self.ledger.set_web_cursor(cursor)
            if value.get("next_cursor") is None:
                break
        return found

    def web_dropped(self, watch, reason):
        self.ledger.drop_web_watch(watch["message_id"])
        print("orkestr-v2-wa-adapter web_answer_dropped conversation=%s message=%s reason=%s"
              % (getattr(self.client, "conversation", "?"), watch["message_id"], reason), file=sys.stderr, flush=True)

    def drive_web(self):
        """Deliver the accepted Deep answer of each mirrored web message.

        Never blocks the serial WhatsApp queue and never opens a window or
        accepts a run: the web UI (or owner auto-accept) does that. Runs are
        matched by the message's own source tuple and read by run ID."""
        watches = []
        for watch in self.ledger.web_watches(WEB_WATCHES_PER_PASS):
            if time.time() - watch.get("since", time.time()) > WEB_ANSWER_MAX_S:
                self.web_dropped(watch, "answer_timeout")
            else:
                watches.append(watch)
        if not watches:
            return
        # One bounded observation serves every watch. A caught-up stream used
        # to wait the full transport timeout once per watch, ahead of the
        # foreground input's accepted final. Identity proof still uses the
        # normal transport budget; only the event observation wait is shorter.
        cursor = min(w.get("cursor", w["sequence"] - 1) for w in watches)
        shared = shared_journal.shared(self).page(self.client, cursor, OBSERVE_PAGES, OBSERVE_BUDGET_S,
                                                 timeout_s=EVENT_WAIT_S)
        for watch in watches:
            try:
                self.drive_web_one(watch, shared)
            except Refused as error:
                self.web_dropped(watch, str(error))
            except Exception:
                # Transient: retried at the next pass, bounded by WEB_ANSWER_MAX_S.
                if time.time() - watch.get("since", 0) > WEB_ANSWER_MAX_S:
                    self.web_dropped(watch, "answer_timeout")

    def drive_web_one(self, watch, shared=None):
        now = time.time()
        if now - watch.get("since", now) > WEB_ANSWER_MAX_S:
            return self.web_dropped(watch, "answer_timeout")
        if "event_id" not in watch:
            first = shared_journal.shared(self).read(self.client, watch["sequence"] - 1, 1,
                                                    timeout_s=EVENT_WAIT_S)
            event = first[0] if first else None
            if (not event or event.get("sequence") != watch["sequence"] or
                    (event.get("payload_ref_or_safe_payload") or {}).get("message_id") != watch["message_id"]):
                raise Refused("web_event_mismatch")
            watch.update(event_id=event["event_id"], cursor=watch["sequence"])
            self.ledger.save_web_watch(watch)
        intake = {"message_id": watch["message_id"], "event_id": watch["event_id"]}
        if shared is None:
            events = shared_journal.shared(self).read(self.client, watch["cursor"], 100,
                                                      timeout_s=EVENT_WAIT_S)
            caught_up = len(events) < 100
        else:
            scanned, caught_up = shared
            events = [event for event in scanned if event["sequence"] > watch["cursor"]]
        ids = set(watch.get("runs", []))
        for start in range(0, len(events), 100):  # The matcher accepts at most one page.
            ids |= set(self.client.matching_run_ids(events[start:start + 100], intake))
        if len(ids) > 128:
            raise Refused("too_many_runs")
        watch["runs"] = sorted(ids)
        watch["cursor"] = max([watch["cursor"]] + [e["sequence"] for e in events])
        self.ledger.save_web_watch(watch)
        deep = []
        for run in watch["runs"]:
            status, value = self.client.request("GET", "/execution?run_id=" + run, allowed=(200, 404))
            if status == 200 and isinstance(value, dict) and value.get("run_id") == run:
                deep.append(value)
        done = [d for d in deep if d.get("phase") == "completed"]
        if done:
            return self.web_answer(watch, done[-1]["run_id"])
        live = [d for d in deep if d.get("phase") not in DEEP_TERMINAL_PHASES]
        for status in live:
            self.web_progress(watch, status)
        if live:
            return
        if deep:
            notice = policy_notice(deep[-1], ids)
            if notice:
                return self.ledger.complete_web(watch, notice["text"], notice)
            return self.web_dropped(watch, "deep_" + str(deep[-1].get("phase")))
        if not caught_up or now - watch["since"] < WEB_NO_RUN_GRACE_S:
            return
        current = self.call("GET", "/window", allowed=(200, 204))
        if isinstance(current, dict) and current.get("state") != "closed":
            return
        self.web_dropped(watch, "no_run")

    def web_progress(self, watch, status):
        if not self.progress_updates or status.get("phase") != "running":
            return
        payload_id = (status.get("progress") or {}).get("payload_id")
        seen = watch.setdefault("progress", [])
        now = time.time()
        held = watch.get("progress_hold") or {}
        if (not payload_id or payload_id in seen or len(seen) >= PROGRESS_LIMIT or
                now - watch.get("progress_at", watch["since"]) < PROGRESS_INTERVAL_S or
                (held.get("payload_id") == payload_id and now - held.get("since", now) < progress_hold_s(held))):
            return
        payload = self.call("GET", "/payloads/" + payload_id)
        if payload.get("run_id") != status["run_id"] or payload.get("payload_id") != payload_id:
            raise Refused("progress_payload_mismatch")
        text = payload.get("text")
        if (isinstance(text, str) and text.strip() and not text.startswith(QUESTION_PREFIX)
                and held.get("payload_id") != payload_id):
            watch["progress_hold"] = {"payload_id": payload_id, "since": now, "complete": complete_progress(text)}
            return self.ledger.save_web_watch(watch)
        watch.pop("progress_hold", None)
        watch["progress_at"] = now
        if not isinstance(text, str) or not text.strip() or no_reply(text) or text.startswith(QUESTION_PREFIX):
            seen.append(payload_id)
            return self.ledger.save_web_watch(watch)
        if len(text) > PROGRESS_MAX_CHARS:
            text = text[:PROGRESS_MAX_CHARS].rstrip() + " \u2026"
        self.ledger.web_progress(watch, payload_id, text, self.provider_identity(run_id=status["run_id"], status=status))

    def web_answer(self, watch, run_id):
        after, rows = watch["sequence"], []
        for _ in range(10):
            history = self.call("GET", "/accepted-results?limit=50&after_sequence=" + str(after))
            rows.extend(r for r in history.get("results", []) if r.get("run_id") == run_id)
            cursor = history.get("next_after_sequence")
            if cursor is None or rows:
                break
            if type(cursor) is not int or cursor <= after:
                raise Refused("history_cursor")
            after = cursor
        if len(rows) != 1 or rows[0].get("payload_removed") is not False or not rows[0].get("payload_id"):
            # Completed without one canonical acceptance (for example rejected).
            raise Refused("not_accepted")
        payload = self.call("GET", "/payloads/" + rows[0]["payload_id"])
        if payload.get("run_id") != run_id or not isinstance(payload.get("text"), str):
            raise Refused("payload_mismatch")
        text = self.render_final(payload["text"])
        if text is None:
            # Only watches that recorded the flag at mirror time: a watch from an
            # older release keeps the old silent drop (its excerpt is too short).
            if watch.get("operator_note") is not True:
                return self.web_dropped(watch, "no_reply")
            self.ledger.complete_web(watch, SILENT_FINAL_ACKNOWLEDGEMENT, self.provider_identity(run_id=run_id))
            print("orkestr-v2-wa-adapter web_answer_fallback conversation=%s message=%s"
                  % (getattr(self.client, "conversation", "?"), watch["message_id"]), file=sys.stderr, flush=True)
            return
        text, files = reply_files.prepare(self, text)
        reply_id = str(uuid.uuid5(WEB_NAMESPACE, "answer-reply:" + watch["message_id"]))
        footer = needs_you.prepare(self, reply_id, text)
        self.ledger.complete_web(watch, text, self.provider_identity(run_id=run_id), attachments=files, footer=footer)

    def finish_digest(self, data):
        digest = data["digest"]
        text = self.render_final(digest["text"])
        if text is None:
            self.ledger.finish_silently(data, "suppressed")
            return
        reply = {"id": str(uuid.uuid5(DIGEST_REPLY_NAMESPACE, digest["id"])), "role": "assistant", "state": "completed",
                 "phase": "final_answer", "source": "rust-v2-pilot", "parentMessageId": data["remote_id"], "text": text}
        reply.update(self.provider_identity())
        self.ledger.complete(data, reply)

    def timer_window(self, data):
        """Server-queued Deep turn for a timer occurrence. Returns True to continue."""
        sequence = data["intake"]["sequence"]
        rows = [row for row in self.timer_inputs(sequence - 1, 1) if row["message_id"] == data["intake"]["message_id"]]
        if len(rows) != 1 or rows[0]["event_id"] != data["intake"]["event_id"] or rows[0]["request_key"] != data["keys"]["message"]:
            raise Refused("timer_input_mismatch")
        row = rows[0]
        if row.get("held"):
            # A release cut's hold: Core runs it after its restart (ORK-902).
            # It waits, and never opens a window of its own meanwhile.
            if timer_cut_hold.waits(self, data, row):
                return False
            # Disabled or handed back before it ran, or another Stop holds
            # it: Core will never execute it.
            self.ledger.finish_silently(data, "held")
            return False
        timer_cut_hold.released(self, data)
        if row.get("window") == "queued":
            # Reading window status keeps the owner session current for the dispatcher.
            self.call("GET", "/window", allowed=(200, 204))
            if data.get("phase") != "waiting_for_timer_dispatch":
                data["phase"] = "waiting_for_timer_dispatch"
                self.ledger.save(data)
            return False
        if row.get("window") == "dispatched":
            data.update(window={"dispatched_by": "server_timer_queue"}, phase="running")
            self.ledger.save(data)
        # Withdrawn or never queued: open the window through the ordinary path.
        return True

    def gather_burst(self, data, now=None):
        """Decide, once, which queued inputs ride along with `data`.

        Returns False while the burst may still grow (wait for the next pass).
        Otherwise freezes the batch: every absorbed input's attachments are
        imported, the combined text is stored as `data`'s intake text, and the
        absorbed rows leave the queue in one ledger transaction."""
        if "intake" in data or "burst" in data or data.get("origin") or data.get("requeued") or data.get("continued"):
            return True
        rows = self.ledger.burst_candidates(data, BURST_MAX_INPUTS - 1)
        now = time.time() if now is None else now
        first = data.get("queued_at")
        single_text = not rows and not data.get("attachments") and bool((data.get("text") or "").strip())
        if self.burst_quiet_s and not single_text and isinstance(first, (int, float)):
            newest = max([first] + [r["queued_at"] for r in rows if isinstance(r.get("queued_at"), (int, float))])
            if now - newest < self.burst_quiet_s and now - first < max(BURST_MAX_WAIT_S, self.burst_quiet_s):
                # The next pass comes when the burst is due, not a whole pass later.
                self._burst_due = min(newest + self.burst_quiet_s, first + max(BURST_MAX_WAIT_S, self.burst_quiet_s))
                return False
        if data.get("attachments") and "attachment_receipt" not in data:
            self.import_attachments(data)
        texts, batch = [data.get("intake_text") or compose(data)], []
        for row in rows:
            try:
                if row.get("attachments") and "attachment_receipt" not in row:
                    self.import_attachments(row)
            except Exception:
                # This input runs on its own later; never fail the head for it.
                break
            text = row.get("intake_text") or compose(row)
            if len("\n\n".join(texts + [text]).encode()) > BURST_TEXT_MAX_BYTES:
                break
            texts.append(text)
            batch.append(row)
        if batch:
            data["intake_text"] = "\n\n".join([BURST_NOTE % len(texts)] + texts)
        self.ledger.absorb(data, batch)
        if batch:
            # Identifiers only, never message text.
            print("orkestr-v2-wa-adapter burst_merged conversation=%s input=%s absorbed=%d span_s=%.1f"
                  % (getattr(self.client, "conversation", "?"), data["remote_id"], len(batch),
                     max([0.0] + [r["queued_at"] - first for r in batch
                                  if isinstance(r.get("queued_at"), (int, float)) and isinstance(first, (int, float))])),
                  file=sys.stderr, flush=True)
        return True

    def step(self, data):
        if data.get("blocked"):
            return
        if data.get("digest"):
            return self.finish_digest(data)
        if auto_steer.holds(data):
            return  # Only auto_steer.drive settles a frozen steer; never admitted here.
        if not admit_input(self, data, merge_burst=not intake_ahead.eligible(self, data)):
            return
        if data.get("origin") == "timer" and "window" not in data and "window_request" not in data:
            if not self.timer_window(data):
                return
        if not admit_window(self, data):
            return
        self.observe(data)

    def window_queued(self, data, reply):
        """Track a Core-queued window request. Returns True once dispatched."""
        request = data["window_request"]
        if not isinstance(reply, dict) or any(reply.get(k) != request[k] for k in
                                              ("request_key", "input_message_id", "input_event_id", "input_request_key")):
            raise Refused("window_input_mismatch")
        state = reply.get("state")
        if state == "queued":
            if data.get("phase") != "waiting_for_window_dispatch":
                data["phase"] = "waiting_for_window_dispatch"
                self.ledger.save(data)
            return False
        if state != "dispatched" or not reply.get("window_id"):
            raise Refused("window_withdrawn")
        data.update(window={"dispatched_by": "server_window_queue", "window_id": reply["window_id"]}, phase="running")
        self.ledger.save(data)
        return True

    def window_admitted(self, data, reply):
        request, window = data["window_request"], reply.get("status", {})
        generation = request["expected_generation"] + (0 if request["window_id"] else 1)
        predecessor = ((data.get("previous_window") or {}).get("predecessor_window_id")
                       if request["window_id"] else request["predecessor_window_id"])
        if (any(reply.get(k) != request[k] for k in ("request_key", "input_message_id", "input_event_id", "input_request_key")) or
            window.get("conversation_id") != self.client.conversation or window.get("state") not in ("opening", "active") or
            window.get("generation") != generation or
            (request["window_id"] is not None and window.get("window_id") != request["window_id"]) or
            window.get("predecessor_window_id") != predecessor):
            raise Refused("window_input_mismatch")
        data.update(window=reply, phase="running")
        self.ledger.save(data)

    def observe(self, data):
        if "window" not in data:
            return
        single = execution_mode.single(self, data)
        independent_fast = isolated_fast(self, data)
        deep_only = single or independent_fast
        events, caught_up = shared_journal.shared(self).page(
            self.client, data["cursor"], OBSERVE_PAGES, OBSERVE_BUDGET_S,
            timeout_s=EVENT_WAIT_S if deep_only else None)
        # The client returns only complete validated envelopes. Advance the cursor
        # together with the exact source tuple's run IDs, before reading statuses.
        ids = set(data.get("matched_runs", []))
        for start in range(0, max(1, len(events)), 100):  # The matcher takes pages of 100.
            ids |= set(self.client.matching_run_ids(events[start:start + 100], data["intake"]))
        # A parallel slot run that deferred to the writer never answers it.
        ids -= parallel_watch.ignored(data)
        if len(ids) > 128:
            raise Refused("too_many_runs")
        deep_updates.note_runs(data, events, ids)
        data["matched_runs"] = sorted(ids)
        data["cursor"] = max([data["cursor"]] + [event["sequence"] for event in events])
        self.ledger.save(data)
        # Owner-only Fast questions/status/payload/acceptance belong solely
        # to the guarded original-source watch, including on this serial pass.
        # A later timer or browser input can replace the current views before
        # this input is observed. Match every origin to its own proven run IDs.
        statuses = self.own_statuses(ids, roles=("deep",) if deep_only else ("fast", "deep"))
        if deep_only:
            statuses = {"deep": statuses["deep"]}
        question_ids = ids
        if deep_only:
            question_ids = {statuses["deep"]["run_id"]} if statuses.get("deep") else set()
        # A grouped Deep turn answers the burst queued behind it: fold those
        # inputs into this head so they settle with its one final.
        deep_group.fold(self, data, statuses.get("deep"), ids)
        self.capture_questions(data, events, question_ids)
        record_transport_activity(data, statuses, ids)
        if independent_fast:
            evidence = data.get("first_response") or {}
            # A verified retained payload proves readiness without a fallible
            # Fast endpoint read in the Deep-only serial path.
            data["transport_activity"]["fast_ready"] = bool(evidence.get("run_id") and evidence.get("payload_id"))
        self.ledger.save(data)
        deep_status = statuses.get("deep") or {}
        if deep_status.get("run_id") in ids and deep_status.get("phase") in ("awaiting_acceptance", "completed"):
            data.setdefault("deep_final_ready_at", time.time())
            self.ledger.save(data)
        if data.get("origin") == "timer":
            # A bounded SSE read can yield one complete frame even while more
            # are buffered. Only an empty read proves this cursor caught up.
            if self.timer_without_deep(data, statuses, caught_up=caught_up):
                return
        if not single and parallel_watch.head_failed(self, data, statuses.get("deep"), ids):
            return  # A failed slot turn: the writer answers this input.
        if model_recovery.handle(self, data, statuses["deep"], ids, caught_up):
            return
        notice = policy_notice(statuses["deep"], ids)
        if notice:
            self.settle_own_fast(data, statuses.get("fast"), ids)
            self.ledger.refuse(data, "provider_policy_refusal", alert=data.get("origin") == "timer", notice=notice)
            return
        if not deep_only:
            capture_first_response(self, data, statuses, ids)
        self.capture_progress(data, statuses["deep"], ids)
        deep_updates.capture(self, data, statuses["deep"], ids)
        observe_activity(self, data, statuses)
        accepted = data.setdefault("accepted", {})
        if self.continue_after_deadline(data, statuses, ids):
            return
        # A Deep that ended without an accepted answer settles the input
        # (one silent retry, else one notice) before any Fast wait below.
        if self.deep_terminal(data, statuses, ids, caught_up=caught_up):
            return
        if self.refuse_orphaned(data, ids, caught_up):
            return
        for role, value in statuses.items():
            if role in accepted or role + "_accept_request" in data:
                continue
            if self.accepted_elsewhere(value, ids):
                # The server accepted this input's own proposal (owner
                # auto-accept): adopt that receipt below, never refuse.
                continue
            if role == "fast" and self.fast_unusable(value, ids):
                # A Fast that is gone, failed or stranded never holds the Deep
                # reply: wait for Deep, then skip Fast after a short grace.
                if not self.skip_fast(data, statuses.get("deep"), ids):
                    return
                continue
            if not value or value.get("run_id") not in ids:
                return
            if value.get("phase") in ("failed", "lost", "cancelled", "blocked", "stopped", "interrupted", "completed"):
                self.settle_own_fast(data, statuses.get("fast"), ids)
                raise Refused("execution_requires_review")
            if value.get("phase") != "awaiting_acceptance":
                return
        # Legacy bindings wait for both proposals. Isolated owner Fast has its
        # own guarded acceptance; neither path accepts another source's run.
        # Canonical results observed in this pass only; never a cross-pass cache.
        observed_results = {}
        for role in (("deep",) if deep_only else ("fast", "deep")):
            if role not in accepted:
                if not self.accept_role(data, role, ids, statuses.get(role), observed_results):
                    return
        # Confirm the canonical accepted-results view, including frozen payload.
        deep = accepted["deep"]
        retained = observed_results.get("deep")
        matches, after = ([retained] if retained is not None else []), data["intake"]["sequence"]
        for _ in range(0 if retained is not None else 10):
            history = self.call("GET", "/accepted-results?limit=50&after_sequence=" + str(after))
            matches.extend(row for row in history.get("results", []) if row.get("acceptance_event_id") == deep["acceptance_event_id"])
            cursor = history.get("next_after_sequence")
            if cursor is None or matches:
                break
            if type(cursor) is not int or cursor <= after:
                raise Refused("history_cursor")
            after = cursor
        if len(matches) != 1 or matches[0].get("payload_removed") is not False or any(matches[0].get(k) != deep[k] for k in ("run_id", "completion_event_id", "acceptance_event_id")) or matches[0].get("payload_id") != data["deep_payload"]["payload_id"]:
            raise Refused("accepted_history_mismatch")
        text = self.timer_final(data, data["deep_payload"]["text"])
        if not single and parallel_watch.deferred(self, data, deep, text, statuses.get("deep")):
            return  # The writer answers it: its own Deep run is awaited.
        if (not single and text is not None and data.get("origin") is None and not deep_group.grouped(data)
                and not held_carry.inputs(data) and repeats_fast(data, text)):
            # "Thanks" answered twice: the Fast reply already said this.
            print("orkestr-v2-wa-adapter deep_final_repeats_fast conversation=%s input=%s"
                  % (getattr(self.client, "conversation", "?"), data["remote_id"]), file=sys.stderr, flush=True)
            data["deep_final_suppressed"] = {"reason": "repeats_fast", "run_id": deep["run_id"]}
            text = None
        if independent_fast and text is not None:
            data.setdefault("substantive_deep_final_prepared", {"run_id": deep["run_id"], "at": time.time()})
            self.ledger.save(data)
        reply = {"id": deep["acceptance_event_id"], "role": "assistant", "state": "completed",
                 "phase": "final_answer", "source": "rust-v2-pilot", "parentMessageId": data["remote_id"], "text": text}
        identity_status = statuses.get("deep")
        if not isinstance(identity_status, dict) or identity_status.get("run_id") != deep["run_id"]:
            identity_status = None
        reply.update(self.provider_identity(run_id=deep["run_id"], status=identity_status))
        # The Quick of this input for the one footer layer line (V1 #389).
        try:
            if not single:
                reply.update(quick_identity(self.call, data, statuses.get("fast")))
        except Exception:
            pass  # A footer detail never holds up the final.
        deep_group.quote(data, reply)
        held_carry.quote(data, reply)
        parallel_watch.quote(data, statuses.get("deep"), reply)
        group_footer = None
        if text is None:
            # V1 never transports an exact NO_REPLY; it acknowledges it as no_reply.
            reply.update(text="NO_REPLY", noReply=True)
        else:
            # Files the turn attached with the reply-attach tool go with this reply.
            reply["text"], files = reply_files.prepare(self, text)
            if files:
                reply["attachments"] = files
            author = data.get("author") or {}
            if author.get("role") not in LOCAL_ROLES:
                needs_you.append(reply, needs_you.prepare(self, reply["id"], reply["text"]),
                                 include_work=self.ledger.routine_footer)
            elif local_reply_mirror.wanted(data, "final", reply):
                _, group_reply_id = local_reply_mirror.copy_ids(data["remote_id"], reply["id"])
                group_footer = needs_you.prepare(self, group_reply_id, reply["text"])
        self.ledger.complete(data, reply, group_footer=group_footer)

    def own_statuses(self, ids, roles=None):
        """Status of this input's own Fast and Deep runs, looked up by run ID
        (a run of the other role answers 404). Missing roles are None."""
        roles = roles or (("deep",) if execution_mode.single(self) else ("fast", "deep"))
        if execution_mode.single(self):
            roles = tuple(role for role in roles if role != "fast")
        found = {"fast": None, "deep": None}
        for run in sorted(ids):
            for role, route in (("deep", "/execution"), ("fast", "/fast/execution")):
                if role not in roles or found[role] is not None:
                    continue
                status, value = self.client.request("GET", "%s?run_id=%s" % (route, run), allowed=(200, 404))
                if status == 200 and isinstance(value, dict) and value.get("run_id") == run:
                    found[role] = value
                    break
        return found

    def timer_without_deep(self, data, statuses, caught_up):
        """Whether a timer input with no Deep run of its own must keep waiting.

        A timer occurrence is never re-sent, so an input whose window ended
        before its Deep turn ran would otherwise stay open forever and hold
        every later input of the binding behind it. While the conversation
        still has an unclosed window the run may yet start (a window past its
        deadline is a genuine stall and is alerted by the stall check); once
        every window is closed it is refused with an operator alert.
        Returns True to wait, False when a Deep run exists.
        """
        if isinstance(statuses.get("deep"), dict):
            data.pop("deep_missing_since", None)
            return False
        now = time.time()
        since = data.setdefault("deep_missing_since", now)
        if since == now:
            self.ledger.save(data)
        if not caught_up or now - since < ORPHAN_GRACE_S:
            return True
        current = self.call("GET", "/window", allowed=(200, 204))
        if isinstance(current, dict) and current.get("state") != "closed":
            return True
        if timer_cut_hold.retry_wait(self, data):
            # Core queued the occurrence again after its window failed to open
            # (nothing of it ran): wait for the retry window's Deep run.
            data["deep_missing_since"] = now
            if data.get("phase") not in (timer_cut_hold.PHASE, "waiting_for_timer_retry"):
                data["phase"] = "waiting_for_timer_retry"
            self.ledger.save(data)
            return True
        return recovery.recover(self, data, "timer_window_ended_without_run")

    def role_status(self, data, role, ids):
        return self.own_statuses(ids, roles=(role,))[role]

    @staticmethod
    def fast_unusable(value, ids):
        return (not value or value.get("run_id") not in ids or
                value.get("phase") in FAST_UNUSABLE_PHASES)

    @staticmethod
    def accepted_elsewhere(value, ids):
        """This input's own run already accepted (by the server's owner
        auto-accept or the owner's browser); its receipt is adopted."""
        return isinstance(value, dict) and value.get("run_id") in ids and value.get("phase") == "completed"

    def skip_fast(self, data, deep, ids):
        """Skip this input's unusable Fast once its Deep proposal is ready."""
        if (not isinstance(deep, dict) or deep.get("run_id") not in ids or
                deep.get("phase") not in ("awaiting_acceptance", "completed")):
            return False
        now = time.time()
        if "fast_unusable_since" not in data:
            data["fast_unusable_since"] = now
            self.ledger.save(data)
        if now - data["fast_unusable_since"] < FAST_GRACE_S:
            return False
        data["accepted"]["fast"] = {"skipped": "fast_unavailable", "at": now}
        self.ledger.save(data)
        return True

    def accept_role(self, data, role, ids, status=None, observed_results=None):
        """Freeze, then accept, this input's own proposal of one role."""
        accepted = data.setdefault("accepted", {})
        frozen_key = role + "_accept_request"
        if frozen_key not in data:
            # Completed evidence is immutable and adoption still reads Core's
            # canonical receipt. A proposal needs a fresh revision, especially
            # after a legacy companion acceptance advanced that revision.
            value = status if self.accepted_elsewhere(status, ids) else self.role_status(data, role, ids) or {}
            if self.accepted_elsewhere(value, ids):
                result = self.adopt_acceptance(data, role, value["run_id"], ids)
                if observed_results is not None:
                    observed_results[role] = result
                return True
            if value.get("run_id") not in ids or value.get("phase") != "awaiting_acceptance":
                raise Refused("proposal_replaced")
            candidate = value.get("acceptance_candidate", {})
            payload_id = (value.get("progress") or {}).get("payload_id")
            if candidate.get("run_id") != value["run_id"] or not payload_id:
                raise Refused("proposal_shape")
            payload = self.call("GET", "/payloads/" + payload_id)
            if payload.get("run_id") != value["run_id"] or payload.get("payload_id") != payload_id or not isinstance(payload.get("text"), str) or not payload["text"].strip():
                raise Refused("payload_mismatch")
            data[role + "_payload"] = payload
            data[frozen_key] = {"run_id": value["run_id"], "completion_event_id": candidate["completion_event_id"],
                                "expected_revision": value["revision"], "request_key": data["keys"][role]}
            self.ledger.save(data)
        request = data[frozen_key]
        try:
            receipt = self.call("POST", "/accept", request)
        except ClientError as error:
            if error.status != 409:
                raise
            if execution_mode.single(self, data) or isolated_fast(self, data):
                return reconcile_acceptance(self, data, role, ids)
            # Other policies keep their existing canonical-adoption path.
            self.adopt_acceptance(data, role, request["run_id"], ids)
            return True
        if receipt.get("outcome") != "succeeded" or any(receipt.get(k) != request[k] for k in ("run_id", "completion_event_id", "request_key")) or receipt.get("requested_revision") != request["expected_revision"] or not receipt.get("acceptance_event_id"):
            raise Refused("acceptance_receipt")
        accepted[role] = receipt
        self.ledger.save(data)
        return True

    def adopt_acceptance(self, data, role, run_id, ids):
        """Record the canonical acceptance of this input's own run, made by
        the server (owner auto-accept) before this adapter's own request."""
        if run_id not in ids:
            raise Refused("proposal_replaced")
        frozen = data.get(role + "_accept_request")
        if frozen is not None and frozen.get("run_id") != run_id:
            raise Refused("proposal_replaced")
        after, rows = data["intake"]["sequence"], []
        for _ in range(10):
            history = self.call("GET", "/accepted-results?limit=50&after_sequence=" + str(after))
            rows.extend(row for row in history.get("results", []) if row.get("run_id") == run_id)
            cursor = history.get("next_after_sequence")
            if cursor is None or rows:
                break
            if type(cursor) is not int or cursor <= after:
                raise Refused("history_cursor")
            after = cursor
        if not rows:
            # Completed without an acceptance: not ours to mirror.
            raise Refused("execution_requires_review")
        if len(rows) != 1:
            raise Refused("acceptance_receipt")
        row = rows[0]
        if (not all(isinstance(row.get(k), str) and row[k] for k in ("acceptance_event_id", "completion_event_id")) or
                (frozen is not None and row["completion_event_id"] != frozen["completion_event_id"])):
            raise Refused("acceptance_receipt")
        # Only the Deep reply is mirrored, so only its payload is frozen here.
        if role == "deep" and "deep_payload" not in data:
            payload_id = row.get("payload_id")
            if not payload_id or row.get("payload_removed") is not False:
                raise Refused("payload_mismatch")
            payload = self.call("GET", "/payloads/" + payload_id)
            if (payload.get("run_id") != run_id or payload.get("payload_id") != payload_id or
                    not isinstance(payload.get("text"), str) or not payload["text"].strip()):
                raise Refused("payload_mismatch")
            data[role + "_payload"] = payload
        data.setdefault("accepted", {})[role] = {
            "outcome": "succeeded", "run_id": run_id, "completion_event_id": row["completion_event_id"],
            "acceptance_event_id": row["acceptance_event_id"], "adopted": True}
        self.ledger.save(data)
        return row

    def deadline_stopped(self, data):
        """Whether this input's window ran out of work time (not an owner stop,
        a lapsed lease or a failed reconciliation): the work deadline had
        passed when the stopped Deep was first seen."""
        window = data.get("window") or {}
        own = (window.get("status") or {}).get("window_id") or window.get("window_id")
        current = self.call("GET", "/window", allowed=(200, 204))
        if not isinstance(current, dict) or (own is not None and current.get("window_id") != own):
            return False
        deadline, seen = current.get("work_deadline_ms"), data.get("deep_stop_seen_ms")
        return (current.get("state") in ("active", "retiring", "closed") and type(deadline) is int and
                isinstance(seen, int) and deadline <= seen + DEADLINE_SLACK_MS)

    def deep_terminal(self, data, statuses, ids, caught_up=True):
        """Settle an input whose own Deep ended without an accepted answer, or
        whose window ended before its Deep started. Returns True when handled.

        A Deep run of the input exists, so Core will not retire it and it is
        never retried (it may already have acted): one notice. Only an input
        whose Deep never existed goes through the retirement-gated retry
        (see recovery.py)."""
        accepted = data.get("accepted") or {}
        if "deep" in accepted or "deep_accept_request" in data:
            return False  # Its acceptance is reconciled by the ordinary path.
        deep = statuses.get("deep")
        if isinstance(deep, dict) and deep.get("run_id") in ids:
            if deep.get("phase") not in DEEP_TERMINAL_PHASES:
                data.pop("deep_missing_since", None)
                return False
            if not caught_up:
                return True  # Read the rest of the journal before deciding.
            reason = "deep_run_" + str(deep["phase"])
            failure = (deep.get("failure") or {}).get("class")
            if isinstance(failure, str) and re.fullmatch("[a-z_]{1,32}", failure):
                reason += ":" + failure  # The provider's closed failure class.
            failure_cause.note(data, deep)  # Kept if the run later reads cancelled.
            started = True
        elif data.get("origin") == "timer":
            return False  # timer_without_deep owns a timer without its Deep.
        elif ids:
            # Own runs exist (Fast) but no Deep of its own was ever seen.
            now = time.time()
            since = data.setdefault("deep_missing_since", now)
            if since == now:
                self.ledger.save(data)
            if now - since < ORPHAN_GRACE_S or not caught_up or not self.window_ended(data):
                return False
            reason, started = "window_ended_without_deep", False
        else:
            return False  # refuse_orphaned owns an input without any run.
        self.settle_own_fast(data, statuses.get("fast"), ids)
        if started and self.answered_by_progress(data, deep, reason):
            return True
        return recovery.recover(self, data, reason, started=started)

    def answered_by_progress(self, data, deep, reason):
        """Close an ended Deep whose last output already reached the chat.

        Its latest payload was exported as this input's progress and V1
        reported it delivered: the owner may already have the answer, so the
        usual "cancelled/interrupted" notice would contradict it (otcanClaw-PA
        2026-10-29, run c66a3858: the answer went out as progress, then a
        reconciliation cancelled the run and a cancel notice followed). The
        input closes with a softened final notice instead (reason
        answered_by_progress, the run's own reason in the log), logged at
        INFO. While that progress is still being sent the input waits for V1's
        report, at most PROGRESS_REPORT_WAIT_S; an uncertain, missing or late
        delivery keeps the ordinary notice.

        A timer input never qualifies: V1 does not transport a timer input's
        progress (it stays unreported until the final supersedes it), so the
        wait would never end and the input would hold every later input of
        the binding with no notice (otcanClaw-LinkedIn 2026-10-30, run
        58ef4a53: capacity failure after side effects, the chat stayed silent).
        Returns True when handled."""
        if data.get("origin") == "timer":
            return False
        payload_id = (deep.get("progress") or {}).get("payload_id")
        if not isinstance(payload_id, str) or not payload_id:
            return False
        outcome = self.ledger.progress_outcome(data, payload_id)
        if outcome == "pending":
            now = time.time()
            since = data.setdefault("progress_report_wait_since", now)
            if since == now:
                self.ledger.save(data)
            if now - since < PROGRESS_REPORT_WAIT_S:
                return True
            return False
        if outcome != "delivered":
            return False
        recovery.log(self, "input_answered_by_progress", data, reason=reason, run=deep.get("run_id"))
        self.ledger.refuse(data, "answered_by_progress", notice={"template": "stopped_after_answer"}, level="INFO")
        return True

    def settle_own_fast(self, data, fast, ids):
        """Before refusing an input, accept its own pending Fast proposal so the
        window is not held open for an answer nobody will accept."""
        if (not execution_mode.single(self, data) and isinstance(fast, dict) and fast.get("run_id") in ids and fast.get("phase") == "awaiting_acceptance"
                and "fast" not in data.get("accepted", {})):
            try:
                self.accept_role(data, "fast", ids)
            except Exception:
                pass

    def window_ended(self, data):
        """Whether this input's window is over: closed or retiring, past its work
        deadline, replaced by another window, or no window exists any more."""
        window = data.get("window") or {}
        own = (window.get("status") or {}).get("window_id") or window.get("window_id")
        current = self.call("GET", "/window", allowed=(200, 204))
        if not isinstance(current, dict) or (own is not None and current.get("window_id") != own):
            return True
        if current.get("state") in ("retiring", "closed"):
            return True
        deadline = current.get("work_deadline_ms")
        return (current.get("state") == "active" and type(deadline) is int and
                deadline <= time.time() * 1000)

    def refuse_orphaned(self, data, ids, caught_up=True):
        """Settle an unstarted input after its window ends; never clone intake.

        Re-admitting with new message keys hides setup failure behind duplicate
        owner messages. Preserve the original evidence and use the normal
        failure notice/settlement path so later inputs can proceed. Timers keep
        their separate Core-owned retry of the same occurrence.
        """
        if ids or data.get("origin") == "timer" or "window" not in data:
            return False
        if not caught_up:
            # Unread journal may still hold this input's runs (after a burst
            # its cursor can be hundreds of events behind): keep reading, and
            # never count that time toward a setup failure.
            if data.pop("unstarted_since", None) is not None:
                self.ledger.save(data)
            return True
        now = time.time()
        since = data.setdefault("unstarted_since", now)
        if since == now:
            self.ledger.save(data)
        if now - since < ORPHAN_GRACE_S or not self.window_ended(data):
            return False
        return recovery.recover(self, data, "window_setup_failed")

    def continue_after_deadline(self, data, statuses, ids):
        """Re-queue an input once when a window deadline stopped its Deep turn,
        or when Root recorded that exact Deep run as interrupted by a release.

        The owner's message is never dropped silently: it is sent again as a
        new turn of the same conversation, which resumes the same native
        session in the successor window, and the owner is told so. A second
        stop, an owner stop or any other failure still refuses.
        Returns True when the input was re-queued.
        """
        deep = statuses.get("deep")
        if ("deep" in data.get("accepted", {}) or "deep_accept_request" in data or data.get("continued") or
                data.get("readmitted") or data.get("origin") == "timer" or not isinstance(deep, dict) or
                deep.get("run_id") not in ids or deep.get("phase") not in DEADLINE_STOP_PHASES):
            return False
        if "deep_stop_seen_ms" not in data:
            data["deep_stop_seen_ms"] = int(time.time() * 1000)
            # The window's state when the stop was first seen: a server pause
            # leaves it in reconciliation until Core closes it.
            data["stop_window_state"] = self.own_window_state_now(data)
            self.ledger.save(data)
        released = release_interruption.recorded(self.release_interruption_dir,
                                                 getattr(self.client, "conversation", None), deep.get("run_id"))
        server = False
        if not released and not self.deadline_stopped(data):
            if not self.server_interrupted(data):
                return False
            server = True
        try:
            guard = continuation_guard.freeze(self.call, deep)
        except ValueError as error:
            raise Refused(str(error)) from None
        fast = statuses.get("fast")
        if (not execution_mode.single(self, data) and isinstance(fast, dict) and fast.get("run_id") in ids and fast.get("phase") == "awaiting_acceptance" and
                "fast" not in data.get("accepted", {})):
            try:
                # This input's own short reply; accepting it lets its window close.
                self.accept_role(data, "fast", ids)
            except Exception:
                pass
        # Messages of the same sender this release cut held ride along (ORK-902).
        carried = held_carry.collect(self, data, deep) if released else []
        if carried is None:
            return True  # The stopped turn's window is still closing.
        text = deep_group.carry(self.ledger, data, data.get("intake_text") or compose(data))
        text = held_carry.carry(auto_steer.carry(self.ledger, data, text), carried)
        held_carry.prepare(self, carried)
        previous = data["intake"]["message_id"]
        for key in RESET_KEYS:
            data.pop(key, None)
        for key in ("message", "window", "fast", "deep"):
            data["keys"][key] = str(uuid.uuid4())
        continued = {"previous_message_id": previous, "at": time.time()}
        if released:
            continued["cause"] = "release"
        elif server:
            continued["cause"] = "server_error"
        prefix, notice = ((RELEASE_PREFIX, RELEASE_NOTICE) if released else (SERVER_PREFIX, SERVER_NOTICE) if server
                          else (CONTINUE_PREFIX, CONTINUE_NOTICE))
        data.update(intake_text=prefix + text, phase="queued",
                    queued_at=time.time(), continued=continued, continuation_guard=guard)
        self.ledger.continue_notice(data, notice, run_identity(deep), carried=carried)
        return True

    def own_window_state_now(self, data):
        """The current state of this input's own window, or None when another
        window (or none) is current."""
        window = data.get("window") or {}
        own = (window.get("status") or {}).get("window_id") or window.get("window_id")
        current = self.call("GET", "/window", allowed=(200, 204))
        if own is None or not isinstance(current, dict) or current.get("window_id") != own:
            return None
        state = current.get("state")
        return state if isinstance(state, str) else None

    def server_interrupted(self, data):
        """Whether the server paused this input's own window while its Deep ran:
        the window was (or is) in `reconciliation_required`. An owner stop, a
        deadline or a closed window alone never is (the Deep may have finished its
        work; see deadline_stopped)."""
        return (data.get("stop_window_state") == "reconciliation_required" or
                self.own_window_state_now(data) == "reconciliation_required")

    def provider_identity(self, run_id=None, status=None, fast=False):
        """Exact-run evidence for footers; unknown models remain unreported."""
        return observed_identity(self.call, run_id=run_id, status=status, fast=fast)

    def render_final(self, text):
        """Apply the conversation's reply settings (NO_REPLY, prefix, footer)
        through Rust's canonical `settings/render`; None means silent.

        A server without the route (404) keeps the V1 NO_REPLY rule only.
        """
        try:
            value = self.call("POST", "/settings/render", {"text": text})
        except ClientError as error:
            if error.status != 404:
                raise
            return None if no_reply(text) or not text.strip() else text
        outcome = value.get("outcome") if isinstance(value, dict) else None
        if outcome == "suppressed" and value.get("reason") in ("no_reply", "empty"):
            return None
        if outcome != "deliver" or not isinstance(value.get("text"), str) or not value["text"].strip() or no_reply(value["text"]):
            raise Refused("render_shape")
        return value["text"]

    def run(self, stop, active=lambda: True):
        # This thread's passes reuse one ledger connection, closed when the
        # loop ends (ORK-772).
        keep = getattr(self.ledger, "keep_connection", None)
        with keep() if keep else contextlib.nullcontext():
            self._run_loop(stop, active)

    def _run_loop(self, stop, active):
        pause, unavailable = PASS_S, 0
        while not stop.wait(pause):
            try:
                # Expiry only touches the ledger, so it also runs while the binding
                # is paused: a re-enabled binding never runs stale input.
                self.expire_stale()
                if not active():
                    pause = IDLE_PASS_S
                elif self.run_once(stop):
                    pause = self.busy_pause()
                else:
                    pause = self.idle_pause()
            except sqlite3.OperationalError as error:
                # The ledger could not be opened or was busy (a full fd table,
                # a lock held past the timeout). The pass is retried with
                # backoff; the worker never dies of it. Other errors reach the
                # registry's supervisor, which alerts and restarts the worker.
                unavailable += 1
                pause = ledger_retry_s(unavailable)
                if unavailable == 1 or unavailable == LEDGER_ALERT_AFTER:
                    print("%s orkestr-v2-wa-adapter ledger_unavailable conversation=%s error=%s attempts=%d retry_s=%g"
                          % ("ALERT" if unavailable >= LEDGER_ALERT_AFTER else "WARN",
                             getattr(self.client, "conversation", "?"), type(error).__name__, unavailable, pause),
                          file=sys.stderr, flush=True)
                continue
            unavailable = 0

    def busy_pause(self, now=None):
        """PASS_S, or less when a waiting burst head becomes due sooner. A new
        message of the burst wakes the worker anyway and restarts the wait."""
        due, self._burst_due = self._burst_due, None
        pause = PASS_S
        if self._fast_since is not None and time.monotonic() - self._fast_since < FAST_PACE_S:
            pause = FAST_PASS_S
        if due is None:
            return pause
        now = time.time() if now is None else now
        return min(pause, max(0.05, due - now))

    def idle_pause(self, now=None):
        """Seconds until the next Rust poll is due, between PASS_S and IDLE_PASS_S."""
        now = time.monotonic() if now is None else now
        polls = self.polls
        due = [checked + interval - now for checked, interval in
               ((self._timers_checked, TIMER_POLL_S),
                (self._posts_checked, polls.interval(POST_POLL_S, POST_IDLE_POLL_S, now)),
                (self._digest_checked, polls.interval(DIGEST_POLL_S, DIGEST_IDLE_POLL_S, now))) if checked is not None]
        if self.web_mirror and self._web_checked is not None:
            due.append(self._web_checked + WEB_POLL_S - now)
        return max(PASS_S, min([IDLE_PASS_S] + due))

    @staticmethod
    def _due(checked, interval):
        # A pause ends at the due time; a few ms of early wakeup still counts.
        return checked is None or time.monotonic() - checked >= interval - 0.05

    def _discover(self, source, discover, forced):
        """One sequenced discovery poll, unless `polls` shows that it cannot
        find anything new (idle_polls.py). Never raises."""
        if not self.polls.begin(source, force=forced):
            return
        try:
            found = discover()
        except Exception:
            # Discovery is retried at the next check; it never blocks existing inputs.
            self.polls.failed(source)
        else:
            self.polls.done(source, bool(found))

    def expire_stale(self):
        try:
            self.ledger.expire_stale(self.max_input_age_s, held=lambda: native_attach.held(self))
        except Exception:
            # Retried every pass; never blocks the binding.
            pass

    def refresh_goal_footer(self):
        read = getattr(self.client, "read_whatsapp_ledger_hint", None)
        if read is None or not self._due(self._goal_footer_checked, 45):
            return
        self._goal_footer_checked = time.monotonic()
        try:
            _, settings = read("/settings?include_goal_footer=true", 1.5)
        except ClientError:
            return
        if isinstance(settings, dict):
            override = settings.get("goal_footer")
            if override is None or type(override) is bool:
                self.ledger.goal_footer_override = override

    def run_once(self, stop):
        """One pass. Authenticated intake proceeds ahead of the serial execution."""
        self.refresh_goal_footer()
        try:
            adapter_commands.drive(self, {"switch": switch_command.handle, "goals_tasks": goals_command.drive_one,
                                           "lanes": lanes_command.handle})
        except Exception:
            pass  # Retried next pass; never blocks the binding.
        # Decide steering before independent Fast intake could admit the input.
        try:
            recovery.drive(self)  # Operator re-admission requests, on this thread.
        except Exception:
            pass  # Retried next pass; never blocks the binding.
        steering = auto_steer.drive(self)
        single = execution_mode.single(self)
        fast_pending = (intake_ahead.drive(self) if single else drive_intake_fast(self)) or steering
        try:
            # Parallel Deep finals settle out of ledger order (switch on only).
            if not single:
                fast_pending = parallel_watch.drive(self) or fast_pending
        except Exception:
            pass  # Retried next pass; never blocks the binding.
        try:
            # A person's input queued behind a running turn keeps its heartbeat.
            waiting_heartbeat(self)
        except Exception:
            pass  # Retried next check; never blocks the binding.
        try:
            # The owner's terminal holds the session: one notice per hold.
            native_attach.drive(self)
        except Exception:
            pass  # Retried next check; never blocks the binding.
        if single or not fast_pending:
            self._fast_since = None
        elif self._fast_since is None:
            self._fast_since = time.monotonic()
        # The existing foreground head must publish its ready result before
        # unrelated discovery can wait on Core or a shared web watch.
        data = self.ledger.next_input()
        if data:
            drive_foreground(self, data, stop)
            if getattr(stop, "is_set", lambda: False)():
                return True  # A stopped foreground never starts new discovery.
        polls = self.polls
        # Timer occurrences, web messages and thread-ask answers advance the
        # conversation's sequence: a poll that cannot find anything is left
        # out, and a changed sequence makes it due at once (idle_polls.py).
        # A cleared check time (a fired trigger, a new worker) always polls.
        if polls.due(("timers",), self._timers_checked, TIMER_POLL_S):
            forced, self._timers_checked = self._timers_checked is None, time.monotonic()
            self._discover("timers", self.discover_timers, forced)
        # Digests are due a few times a day: look every DIGEST_POLL_S, not every
        # pass (DIGEST_IDLE_POLL_S while the binding is idle).
        if self._due(self._digest_checked, polls.interval(DIGEST_POLL_S, DIGEST_IDLE_POLL_S)):
            self._digest_checked = time.monotonic()
            try:
                if self.discover_digests():
                    polls.touch()
            except Exception:
                # A missing route (older server) or a failure is retried at the next check.
                pass
        # Posts are interactive: look every POST_POLL_S (POST_IDLE_POLL_S while
        # the binding is idle). A paused binding (run() skips run_once) leaves
        # them pending in Rust until it is enabled again.
        if self._due(self._posts_checked, polls.interval(POST_POLL_S, POST_IDLE_POLL_S)):
            self._posts_checked = time.monotonic()
            try:
                if self.discover_posts():
                    polls.touch()
            except Exception:
                # A missing route (older server) or a failure is retried at the next check.
                pass
        try:
            # The owner's edits and deletions made in WhatsApp.
            input_revisions.drive(self)
        except Exception:
            pass  # Retried next pass; never blocks the binding.
        # Web-UI owner messages: interactive, never queued behind WhatsApp input.
        if self.web_mirror and polls.due(("web", "thread_ask"), self._web_checked, WEB_POLL_S):
            forced, self._web_checked = self._web_checked is None, time.monotonic()
            self._discover("web", self.discover_web, forced)
            # Returned thread-ask answers: their turns ride the same watch.
            self._discover("thread_ask", lambda: thread_ask_relay.discover(self), forced)
            try:
                self.drive_web()
            except Exception:
                pass
        if not data:
            # Discovery may have queued a new timer/post/web input this pass.
            data = self.ledger.next_input()
            if data:
                drive_foreground(self, data, stop)
        if not getattr(stop, "is_set", lambda: False)():
            work_notices.drive(self)
        busy = bool(data) or fast_pending
        if busy:
            polls.touch()
        return busy
