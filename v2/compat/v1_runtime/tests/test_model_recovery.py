"""End-to-end adapter steps with a synthetic Core peer and root switch tool."""
import contextlib
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from v2.compat.v1_runtime import model_recovery as recovery
from v2.compat.v1_runtime.ledger import Ledger
from v2.compat.v1_runtime.foreground import drive
from v2.compat.v1_runtime.worker import Signal, Worker
from v2.compat.v1_runtime.tests.test_worker import Peer

BAD = "gpt-example-unavailable"
LAST = "gpt-example-previous"
DEFAULT = "gpt-example-default"


class RecoveryPeer(Peer):
    conversation = "00000000-0000-4000-8000-000000000001"

    def __init__(self):
        super().__init__()
        self.settings = dict(provider="codex", provider_generation=2, revision=3, model=BAD,
                             reasoning_effort="high", default_model=DEFAULT)
        self.kind = recovery.KIND
        self.clean = True
        self.closed = False
        self.close_next_window = None
        self.windows = 0

    def request(self, method, route, body=None, allowed=(200,)):
        if method == "GET" and route == recovery.SETTINGS:
            return 200, dict(self.settings)
        if route == "/window":
            if method == "GET":
                if self.saved_window is None:
                    return 204, None
                return 200, dict(self.saved_window["status"],
                                 state="closed" if self.closed else "reconciliation_required")
            status, admitted = super().request(method, route, body, allowed)
            self.windows += 1
            if self.close_next_window is not None:
                self.closed, self.close_next_window = self.close_next_window, None
            admitted["status"].update(window_id=f"window-{self.windows}")
            self.saved_window = admitted
            return status, admitted
        if route == "/execution?run_id=deep-run" and self.kind:
            models = dict(provider="codex", resolved_model=self.settings["model"] or DEFAULT)
            if self.clean:
                models["refused_model"] = models["resolved_model"]
            return 200, dict(run_id="deep-run", revision=10, phase="cancelled" if self.closed else "failed",
                             failure={"class": self.kind}, models=models)
        return super().request(method, route, body, allowed)


class Switcher:
    def __init__(self, peer):
        self.peer = peer
        self.calls = []
        self.apply = True
        self.records = [dict(kind="switch", layer="deep", changed=[dict(conversation=peer.conversation, revision=3,
                        after=dict(provider="codex", model=BAD, effort="high"),
                        before=dict(provider="codex", model=LAST, effort="medium"))])]

    def history(self):
        return self.records

    def call(self, args, kind):
        self.calls.append(args)
        self.assert_scope(args, kind)
        if self.apply:
            model = args[args.index("--to") + 1]
            self.peer.settings.update(model=None if model == "default" else model, revision=4)
        return 0 if self.apply else 124, "", ""

    def assert_scope(self, args, kind):
        assert kind == "recovery"
        assert args[args.index("--scope") + 1] == self.peer.conversation
        assert args[args.index("--from") + 1] == BAD
        assert "--provider" not in args and "--global-codex-default" not in args


class ModelRecoveryTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "ledger.sqlite3"
        self.scope = {"remote_thread_id": "example-chat"}
        self.ledger = Ledger(self.path, self.scope)
        self.peer = RecoveryPeer()
        self.worker = Worker(self.peer, self.ledger)
        self.worker.switcher = self.tool = Switcher(self.peer)
        self.stderr = io.StringIO()
        redirect = contextlib.redirect_stderr(self.stderr)
        redirect.__enter__()
        self.addCleanup(redirect.__exit__, None, None, None)

    def enqueue(self, key="message"):
        value, _ = self.ledger.enqueue(dict(publicMessageId=key, publicThreadId="example-chat",
                                          chatId="chat", accountId="account",
                                          text="[WhatsApp: Example chat]\n\nPlease do the task."),
                                       author=dict(role="owner", id="example-owner", label="Owner"))
        return value

    def advance(self, limit=8):
        for _ in range(limit):
            if (data := self.ledger.next_input()) is None:
                break
            drive(self.worker, data, Signal())

    def posts(self):
        return [body for route, body in self.peer.mutations if route == "/messages"]

    def alerts(self):
        return [line for line in self.stderr.getvalue().splitlines() if line.startswith("ALERT")]

    def test_recorded_previous_model_then_one_retry_via_normal_intake_and_export(self):
        self.enqueue()
        self.advance(3)
        self.assertEqual(len(self.posts()), 1)
        self.assertFalse(self.tool.calls)
        self.peer.closed = True
        self.advance(1)
        self.assertEqual(self.peer.settings["model"], LAST)
        self.assertEqual(len(self.tool.calls), 1)
        self.assertIn("Model %s is unavailable. I switched this whole chat to %s and retried your message. "
                      "The chat will keep this model setting until you change it." % (BAD, LAST),
                      [item.get("text") for item in self.ledger.messages()])
        self.peer.kind = None
        self.advance()
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual(self.posts()[0]["text"], self.posts()[1]["text"])
        self.assertEqual(self.posts()[1]["expected_provider_generation"], 2)
        self.assertNotEqual(self.posts()[0]["client_message_id"], self.posts()[1]["client_message_id"])
        self.assertEqual(self.ledger.messages()[-1]["text"], "deep result")
        self.assertEqual(self.alerts(), [])

    def test_default_and_rejected_retry_stops_with_named_alert(self):
        self.tool.records = []
        self.peer.closed = True
        self.enqueue()
        self.advance()
        self.assertIsNone(self.peer.settings["model"])
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual(len(self.tool.calls), 1)
        self.assertIsNone(self.ledger.next_input())
        self.assertEqual(len(self.alerts()), 1)
        self.assertIn('chat="Example chat"', self.alerts()[0])
        self.assertIn("model=" + DEFAULT, self.alerts()[0])
        self.assertIn("cause=retry_rejected", self.alerts()[0])

    def test_a_rejected_retry_keeps_polling_without_later_inputs(self):
        self.tool.records = []
        self.peer.closed = True
        self.enqueue()
        for _ in range(3):
            self.advance(1)
            if self.tool.calls:
                break
        self.assertEqual(len(self.tool.calls), 1)
        self.assertEqual(self.ledger.next_input()["phase"], "queued")
        self.peer.close_next_window = False
        self.advance(3)
        self.assertEqual(len(self.posts()), 2)
        self.assertIsNotNone(self.ledger.next_input())
        self.assertEqual(self.alerts(), [])
        self.peer.closed = True
        self.advance()
        self.assertIsNone(self.ledger.next_input())
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual(len(self.alerts()), 1)
        self.assertIn("cause=retry_rejected", self.alerts()[0])

    def test_window_close_deadline_settles_without_reset_or_retry(self):
        original = self.enqueue()
        now = original["queued_at"]
        handle = recovery.handle

        def observe(*args):
            return handle(*args, now=now)

        with patch.object(recovery, "handle", side_effect=observe):
            self.advance(3)
            self.assertEqual(self.ledger.next_input()["model_failure_seen_at"], now)
            now += 149
            self.advance(1)
            self.assertIsNotNone(self.ledger.next_input())
            self.assertEqual(self.alerts(), [])
            now += 1
            self.advance(1)

        self.assertIsNone(self.ledger.next_input())
        self.assertEqual(self.tool.calls, [])
        self.assertEqual(len(self.posts()), 1)
        self.assertEqual(self.peer.settings["model"], BAD)
        self.assertEqual(len(self.alerts()), 1)
        self.assertIn("cause=window_close_unconfirmed", self.alerts()[0])
        self.assertEqual(self.ledger.input(original["remote_id"])["stalled"]["failed"], recovery.KIND + ":" + BAD)

    def test_same_chat_and_model_cooldown_survives_restart(self):
        self.peer.settings["default_model"] = BAD
        self.tool.records = []
        self.peer.closed = True
        original = self.enqueue()
        self.advance()
        self.ledger = self.worker.ledger = Ledger(self.path, self.scope)
        self.assertEqual(self.ledger.input(original["remote_id"])["stalled"]["failed"], recovery.KIND + ":" + BAD)
        second = self.enqueue("another")
        self.advance()
        self.assertEqual(len(self.alerts()), 1)
        self.assertNotIn("stalled", self.ledger.input(second["remote_id"]))
        self.assertEqual(self.tool.calls, [])
        self.assertEqual(len(self.posts()), 2)
        with self.ledger.connect() as db:
            db.execute("UPDATE model_recovery_alerts SET at=at-?", (recovery.COOLDOWN_S,))
        self.enqueue("after-cooldown")
        self.advance()
        self.assertEqual(len(self.alerts()), 2)

    def test_no_retry_for_uncertain_or_other_failure(self):
        self.peer.closed = True
        self.peer.clean = False
        self.enqueue()
        self.advance()
        self.assertEqual(len(self.tool.calls), 0)
        self.assertEqual(len(self.posts()), 1)
        self.assertEqual(len(self.alerts()), 1)
        self.peer.kind = "quota"
        self.enqueue("quota")
        self.advance()
        self.assertEqual(len(self.tool.calls), 0)
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual(self.peer.settings["model"], BAD)

    def test_an_owner_edit_to_a_different_model_is_preserved(self):
        self.enqueue()
        self.advance(3)
        self.peer.closed = True
        previous_request = self.peer.request

        def request(method, route, body=None, allowed=(200,)):
            if method == "GET" and route == recovery.SETTINGS:
                return 200, dict(self.peer.settings, model="gpt-example-owner-edit", revision=4)
            return previous_request(method, route, body, allowed)

        self.peer.request = request
        self.advance()
        self.assertEqual(len(self.posts()), 1)
        self.assertEqual(self.tool.calls, [])
        self.assertIn("cause=no_safe_fallback", self.alerts()[0])

    def test_apply_commit_before_restart_uses_frozen_retry_once(self):
        self.enqueue()
        self.advance(3)
        self.peer.closed = True
        apply = self.tool.call

        class Interrupted(BaseException):
            pass

        def commit_then_interrupt(args, kind):
            apply(args, kind)
            raise Interrupted

        self.tool.call = commit_then_interrupt
        with self.assertRaises(Interrupted):
            self.advance(1)
        self.ledger = self.worker.ledger = Ledger(self.path, self.scope)
        self.tool.call = apply
        # The old run's rejection is still for the original model.
        original = self.peer.request

        def request(method, route, body=None, allowed=(200,)):
            code, result = original(method, route, body, allowed)
            if route == "/execution?run_id=deep-run" and self.peer.windows == 1:
                result["models"]["refused_model"] = BAD
            return code, result

        self.peer.request = request
        self.advance(1)
        self.assertEqual(len(self.tool.calls), 1)
        self.assertEqual(len(self.posts()), 1)
        self.peer.kind = None
        self.advance()
        self.assertEqual(len(self.posts()), 2)
        self.assertEqual(self.peer.settings["model"], LAST)

    def test_healthy_input_does_not_consult_switch_tool(self):
        self.peer.kind = None
        self.enqueue()
        self.advance()
        self.assertEqual(len(self.posts()), 1)
        self.assertEqual(self.tool.calls, [])
        self.assertEqual(self.alerts(), [])
        self.assertEqual(self.ledger.messages()[-1]["text"], "deep result")
