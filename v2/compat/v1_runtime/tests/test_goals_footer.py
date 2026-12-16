"""The summary uses a bounded background read and the normal final exports."""
import json
from pathlib import Path
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

from v2.compat.v1_runtime import config, goals_footer, needs_you, outbound_text
from v2.compat.v1_runtime.goals_tasks_client import GOALS, TASKS, GoalsTasksClient
from v2.compat.v1_runtime.rust_client import ClientError, RustClient, RustSession
from v2.compat.v1_runtime.worker import Worker
from v2.compat.v1_runtime.tests.test_worker import Peer

from test_ledger_server import Harness, OWNER, binding_doc

SUMMARY = dict(main_goal=dict(n=1, title="Publish the draft"), extra_goals=2, open_tasks=4, open_decisions=1)
LINE = "Goal 1: Publish the draft · +2 goals · Open: 4 tasks · 1 decision"
TASK_ROWS = [dict(t_number=n, title="Example", goal_n=None, state="planned", due_ms=None) for n in range(1, 5)]


class FooterCacheTests(unittest.TestCase):
    def setUp(self):
        self.now = 10
        self.summary = dict(SUMMARY)
        self.calls, self.refreshes = [], []
        self.failure = None

    def read(self, route, remaining):
        self.calls.append((route, remaining))
        if self.failure:
            raise self.failure
        value = {"summary": self.summary} if route == GOALS else {"open_count": 4, "tasks": TASK_ROWS}
        return 200, value

    def cache(self):
        return goals_footer.FooterCache(GoalsTasksClient(None, self.read), self.read, clock=lambda: self.now)

    def fake_threads(self):
        def thread(target, args, **_):
            return type("Thread", (), {"start": lambda _: self.refreshes.append(lambda: target(*args))})()
        return patch.object(goals_footer.threading, "Thread", side_effect=thread)

    def test_composition_and_omissions(self):
        self.assertEqual(goals_footer.compose(SUMMARY), LINE)
        self.assertEqual(goals_footer.compose({}), "")
        self.assertEqual(goals_footer.compose(dict(main_goal=None, extra_goals=0, open_tasks=0, open_decisions=0)), "")
        self.assertEqual(goals_footer.compose(dict(open_tasks=1, open_decisions=2)), "Open: 1 task · 2 decisions")
        line = goals_footer.compose(dict(main_goal=dict(n=1, title=" " + "x" * 60 + "\nextra"), extra_goals=1))
        self.assertEqual(line, "Goal 1: " + "x" * 54 + "… · +1 goal")

    def test_footer_title_is_single_line_after_path_scrubbing(self):
        line = goals_footer.compose(
            {"main_goal": {"n": 1, "title": "[Plan](/tmp/plan%0A%2Aabc.pdf)\u2066"}},
            outbound_text.scrub_local_paths,
        )
        self.assertEqual(line, "Goal 1: Plan: plan ＊abc.pdf (not attached)")

    def test_ttl_single_flight_and_no_stale_line_after_expiry(self):
        cache = self.cache()
        with self.fake_threads():
            self.assertIsNone(cache.line())
            self.assertIsNone(cache.line())
            self.assertEqual(len(self.refreshes), 1)
            self.refreshes.pop()()
            self.assertEqual(self.calls, [(GOALS, 1.5)])
            self.assertEqual(cache.line(), LINE)
            self.now += 44
            self.assertEqual(cache.line(), LINE)
            self.assertEqual(self.refreshes, [])
            self.now += 1
            self.failure = ClientError("transport_failed")
            self.assertIsNone(cache.line())
            self.refreshes.pop()()
            self.assertIsNone(cache.line())
            self.now += 45
            self.failure = ClientError("unexpected_status", 404)
            self.assertIsNone(cache.line())
            self.refreshes.pop()()
            self.assertIsNone(cache.line())
            self.assertEqual(self.refreshes, [])

    def test_fallback_task_count_shares_a_hard_deadline_and_late_data_is_discarded(self):
        del self.summary["open_tasks"]

        def read(route, remaining):
            response = self.read(route, remaining)
            self.now += 1
            return response

        cache = goals_footer.FooterCache(GoalsTasksClient(None, read), read, clock=lambda: self.now)
        with self.fake_threads():
            self.assertIsNone(cache.line())
            self.refreshes.pop()()
            self.assertEqual(self.calls, [(GOALS, 1.5), (TASKS, 0.5)])
            self.assertIsNone(cache.line())
            self.assertEqual(self.refreshes, [])
            self.calls.clear()
            self.now += 45
            del self.summary["main_goal"]
            self.summary["open_tasks"] = 2
            cache.line()
            self.refreshes.pop()()
            self.assertEqual(self.calls, [(GOALS, 1.5)])
            self.assertEqual(cache.line(), "+2 goals · Open: 2 tasks · 1 decision")

    def test_cold_missing_route_and_failed_fallback_omit_the_footer(self):
        cache = self.cache()
        with self.fake_threads():
            self.failure = ClientError("unexpected_status", 404)
            cache.line()
            self.refreshes.pop()()
            self.assertIsNone(cache.line())
            self.now += 45
            del self.summary["open_tasks"]
            cache.read = lambda route, rem: (200, {"summary": self.summary} if route == GOALS else {"open_count": -1})
            cache.line()
            self.refreshes.pop()()
            self.assertIsNone(cache.line())

    def test_a_real_background_thread_cannot_hold_up_a_reply(self):
        entered, release, finished = threading.Event(), threading.Event(), threading.Event()

        def read(_route, _remaining):
            entered.set()
            release.wait(5)
            finished.set()
            return 200, {"summary": SUMMARY}

        cache = goals_footer.FooterCache(GoalsTasksClient(None, read), read, clock=lambda: self.now)
        try:
            self.assertIsNone(cache.line())
            self.assertTrue(entered.wait(2))
            self.now += 2
            self.assertIsNone(cache.line())
            self.assertFalse(finished.is_set())
        finally:
            release.set()
        self.assertTrue(finished.wait(2))

    def test_runtime_falls_back_to_each_conversations_task_count(self):
        def read(route, remaining, rows, error):
            self.calls.append((route, remaining))
            return error if route == GOALS else (200, {"tasks": rows, "open_count": len(rows)})

        client = GoalsTasksClient(None, self.read)
        caches = [
            goals_footer.FooterCache(client, lambda route, rem: read(route, rem, TASK_ROWS, (404, None)),
                                     clock=lambda: self.now),
            goals_footer.FooterCache(client, lambda route, rem: read(route, rem, TASK_ROWS[:1],
                                     (409, {"code": "ledger_not_enrolled"})), clock=lambda: self.now),
        ]
        with self.fake_threads():
            for cache in caches:
                self.assertIsNone(cache.line())
            for refresh in self.refreshes:
                refresh()
            self.assertEqual([cache.line() for cache in caches], ["Open: 4 tasks", "Open: 1 task"])
            self.assertEqual(self.calls, [(GOALS, 1.5), (TASKS, 1.5)] * 2)


class FooterExportTests(Harness):
    def setUp(self):
        super().setUp()
        self.calls = []
        self.binding(1).ledger.goal_footer_cache = self
        self.binding(2).ledger.goal_footer_cache = self

    def line(self, _rewrite):
        self.calls.append(True)
        return LINE

    def test_summaries_default_off_and_hot_reload_only_for_the_opted_in_binding(self):
        self.assertFalse(self.binding(1).ledger.goal_footer)
        self.assertFalse(self.binding(2).ledger.goal_footer)
        for false_value in (0, "false", None):
            with self.assertRaisesRegex(ValueError, "config_activation"):
                config.binding(binding_doc(1, goal_footer=false_value), OWNER)
        worker = self.binding(1).worker
        self.finish(1)
        self.finish(2)
        self.assertEqual(self.listing(1)["messages"][-1]["text"], "deep")
        self.assertEqual(self.listing(2)["messages"][-1]["text"], "deep")
        self.assertEqual(self.calls, [])
        self.write(binding_doc(1, goal_footer=True))
        self.registry.reload()
        self.assertIs(self.binding(1).worker, worker)
        self.finish(1, public_id="opted-in")
        self.finish(2, public_id="still-off")
        self.assertEqual(self.listing(1)["messages"][-1]["text"], "deep\n\n" + LINE)
        self.assertEqual(self.listing(2)["messages"][-1]["text"], "deep")
        self.assertEqual(len(self.calls), 1)
        self.write(binding_doc(1, goal_footer=False))
        self.registry.reload()
        self.finish(1, public_id="disabled")
        self.assertEqual(self.listing(1)["messages"][-1]["text"], "deep")
        self.assertEqual(len(self.calls), 1)

    def test_disabled_summary_cache_is_not_warmed_by_intake_or_read_by_final_export(self):
        ledger = self.binding(1).ledger
        peer = Peer()
        peer.read_whatsapp_ledger_hint = lambda route, remaining: (200, {"summary": SUMMARY})
        worker = Worker(peer, ledger, legacy_companions=True)
        data, _ = ledger.enqueue(self.body(1))
        with patch.object(ledger.goal_footer_cache, "line") as line:
            worker.step(data)
            line.assert_not_called()
        self.assertEqual(self.listing(1)["messages"][-1]["text"], "deep result")

    def test_chat_settings_can_silence_a_binding_that_enabled_summaries(self):
        binding = self.binding(1)
        binding.ledger.goal_footer = True
        worker = binding.worker
        with patch.object(worker, "client") as client:
            client.read_whatsapp_ledger_hint.return_value = (200, {"goal_footer": False})
            worker.refresh_goal_footer()
        client.read_whatsapp_ledger_hint.assert_called_once_with("/settings?include_goal_footer=true", 1.5)
        self.finish(1)
        self.assertEqual(self.listing(1)["messages"][-1]["text"], "deep")
        self.assertEqual(self.calls, [])
        self.assertTrue(binding.ledger.goal_footer)

    def test_default_web_and_local_exports_keep_questions_without_routine_work(self):
        ledger = self.binding(1).ledger
        question = {"text": "Which address should I use?", "items": [{"number": 1, "revision": 1}]}
        footer = dict(question, work="Routine task summary")
        ledger.complete_web({"message_id": "web-input", "excerpt": "Question"}, "Draft ready.", footer=footer)
        web_reply = ledger.messages()[-1]
        self.assertEqual(web_reply["text"], "Draft ready.\n\n" + question["text"])

        data, _ = ledger.enqueue(self.body(1), author=dict(role="v1_agent", id="agent", label="Example",
                                                         source="cli", group_mirror=True))
        reply = dict(id="local-final", parentMessageId=data["remote_id"], role="assistant", state="completed",
                     phase="final_answer", text="Report ready.")
        ledger.complete(data, reply, group_footer=footer)
        group_reply = ledger.messages()[-1]
        self.assertTrue(group_reply["text"].endswith("Report ready.\n\n" + question["text"]))
        self.assertNotIn(footer["work"], group_reply["text"])
        self.assertEqual(self.calls, [])
        with ledger.connect() as db:
            for exported in (web_reply, group_reply):
                row = db.execute("SELECT message FROM exports WHERE export_id=?", (exported["id"],)).fetchone()
                self.assertEqual(json.loads(row[0])[needs_you.KEY], question)

    def test_export_after_needs_you_for_web_final_and_untouched_progress(self):
        ledger = self.binding(1).ledger
        ledger.goal_footer = True
        watch = {"message_id": "web-input", "excerpt": "Question"}
        ledger.web_progress(watch, "payload", "Checking this now")
        self.assertEqual(ledger.messages()[-1]["text"], "Checking this now")
        self.assertEqual(self.calls, [])
        footer = {"text": "—\n*Needs you here (4)*\n1 · A\n2 · B\n3 · C\nAll open: app.example.test",
                  "items": [{"number": 1, "revision": 1}]}
        ledger.complete_web(watch, "Draft ready.", footer=footer)
        export = ledger.messages()[-1]
        self.assertTrue(export["text"].endswith(footer["text"] + "\n\n" + LINE))
        self.assertEqual(export["ledgerFooter"], LINE)
        with ledger.connect() as db:
            row = db.execute("SELECT message FROM exports WHERE export_id=?", (export["id"],)).fetchone()
        self.assertEqual(json.loads(row[0])[needs_you.KEY], footer)
        self.finish(1, public_id="silent", text="NO_REPLY", noReply=True)
        self.assertEqual(ledger.messages()[-1]["text"], "NO_REPLY")
        self.assertEqual(len(self.calls), 1)

    def test_pseudo_timer_progress_envelopes_do_not_gain_the_line(self):
        for data in ({"deep_update": {}}, {"activity_notice": {}}, {"first_response_for": {}},
                     {"web": {"kind": "message"}}, {"web": {"kind": "progress"}},
                     {"post": {"author": "assistant_question"}}, {"post": {"author": "operator"}}):
            with self.subTest(data=data):
                message = {"text": "Still working."}
                goals_footer.append_final(self, data, message, self.binding(1).ledger.scrub)
                self.assertEqual(message["text"], "Still working.")
        self.assertEqual(self.calls, [])

    def test_only_the_group_copy_of_a_local_final_has_the_line(self):
        ledger = self.binding(1).ledger
        ledger.goal_footer = True
        data, _ = ledger.enqueue(self.body(1), author=dict(role="v1_agent", id="agent", label="Example",
                                                         source="cli", group_mirror=True))
        reply = dict(id="final-local", parentMessageId=data["remote_id"], role="assistant", state="completed",
                     phase="final_answer", text="Report ready.")
        ledger.complete(data, reply, group_footer={"text": "Existing footer", "items": []})
        messages = ledger.messages()
        self.assertEqual(next(row["text"] for row in messages if row["id"] == "final-local"), "Report ready.")
        self.assertTrue(messages[-1]["text"].endswith("\n\nExisting footer\n\n" + LINE))
        self.assertEqual(len(self.calls), 1)


class TransportTests(unittest.TestCase):
    def test_allowlist_and_hint_use_the_conversation_verified_session(self):
        with tempfile.TemporaryDirectory() as root:
            session = RustSession(origin="https://example.test", loopback_url="http://127.0.0.1:1234",
                                  credentials_path=str(Path(root) / "fake-credential.json"), expected_owner=OWNER,
                                  expected_source="a" * 40)
            client = RustClient(conversation_id=binding_doc(1)["conversation_id"], session=session)
            for base in (TASKS, GOALS):
                self.assertEqual(client._path("GET", base), client.prefix + base)
                for leaf in ("commands", "sources"):
                    path = base + "/" + leaf
                    self.assertEqual(client._path("POST", path), client.prefix + path)
                for method, suffix in (("PUT", base), ("GET", base + "/sources"),
                                       ("GET", base + "?limit=1"), ("POST", base + "/sources?limit=1"),
                                       ("POST", base + "/sources/extra"), ("POST", base)):
                    with self.assertRaises(ClientError):
                        client._path(method, suffix)
            with self.assertRaisesRegex(ClientError, "conversation_scope_unverified"):
                client.read_whatsapp_ledger_hint(TASKS, 1.25)
            client._verified = 3
            with patch.object(session, "_wire", return_value=(200, {"open_count": 0, "tasks": []}, [])) as wire:
                self.assertEqual(client.read_whatsapp_ledger_hint(TASKS, 1.25), (200, {"open_count": 0, "tasks": []}))
                wire.assert_called_once_with("GET", client.prefix + TASKS, allowed=(200,), timeout_s=1.25,
                                             revoke=False, verified_generation=3)
                wire.return_value = (200, {"conversation_id": "other"}, [])
                with self.assertRaisesRegex(ClientError, "response_scope_mismatch"):
                    client.read_whatsapp_ledger_hint(TASKS, 1.25)

    def test_hint_session_check_does_not_log_in_or_send_on_a_mismatched_generation(self):
        session = RustSession(origin="https://example.test", loopback_url="http://127.0.0.1:1234",
                              credentials_path="/nonexistent/fake.json", expected_owner=OWNER, expected_source="a" * 40)
        session.generation = 4
        session._verified_at = time.monotonic()
        client = RustClient(conversation_id=binding_doc(1)["conversation_id"], session=session)
        client._verified = 3
        with self.assertRaisesRegex(ClientError, "session_changed"):
            client.read_whatsapp_ledger_hint(TASKS, 1.25)

    def test_hint_skips_a_contended_session_lock(self):
        session = RustSession(origin="https://example.test", loopback_url="http://127.0.0.1:1234",
                              credentials_path="/nonexistent/fake.json", expected_owner=OWNER, expected_source="a" * 40)
        client = RustClient(conversation_id=binding_doc(1)["conversation_id"], session=session)
        client._verified = session.generation
        errors = []

        def read():
            try:
                client.read_whatsapp_ledger_hint(TASKS, 1.5)
            except ClientError as error:
                errors.append(error.code)

        with session._lock:
            thread = threading.Thread(target=read)
            thread.start()
            thread.join(0.5)
            self.assertFalse(thread.is_alive())
        self.assertEqual(errors, ["session_busy"])
