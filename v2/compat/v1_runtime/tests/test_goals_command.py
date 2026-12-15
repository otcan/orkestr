"""Adapter commands with an in-memory ledger transport and synthetic inputs."""
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import threading
import unittest
from unittest.mock import patch
import uuid

from v2.compat.v1_runtime import adapter_commands, goals_command, read_receipt_proofs, switch_command
from v2.compat.v1_runtime.ledger import Ledger
from v2.compat.v1_runtime.goals_tasks_client import GOALS, TASKS, GoalsTasksClient, command_id
from v2.compat.v1_runtime.rust_client import ClientError
from v2.compat.v1_runtime.worker import Signal, Worker

from test_ledger_server import Harness
from test_participants import HEADER, PHONE, with_participants
from test_switch_command import FakeSwitcher, chat
from test_worker import Peer

OWNER = {"role": "owner", "id": "owner", "label": "Owner"}
HANDLERS = {"switch": switch_command.handle, "goals_tasks": goals_command.drive_one}


class FakeTransport:
    def __init__(self):
        self.calls, self.applied, self.sources = [], {}, {}
        self.error = None
        self.goals_source_error = None
        self.mutation_error = None
        self.lose_mutation_receipts = 0
        self.goals = [dict(n=n, title="Example %d" % n, status="active", next_step="Next step.")
                      for n in (1, 2)]
        self.tasks = []

    def request(self, method, route, body, allowed):
        self.calls.append((method, route, body))
        if self.error:
            raise self.error
        if route in (TASKS + "/sources", GOALS + "/sources"):
            if route == GOALS + "/sources" and self.goals_source_error:
                return self.goals_source_error
            fields = {"task_n"} if route.startswith(TASKS) else {"goal_n", "fields"}
            self.assert_shape(body, fields | {"command_id", "kind"})
            key = body["command_id"]
            fresh = key not in self.sources
            self.sources.setdefault(key, str(uuid.uuid4()))
            return (201 if fresh else 200), {"message_id": self.sources[key]}
        if route == TASKS + "/commands":
            self.assert_shape(body, {"command_id", "kind", "task_n", "source_message_id"})
            key = body["command_id"]
            if self.sources[key] != body["source_message_id"]:
                raise AssertionError("missing Core owner proof")
            if self.mutation_error:
                return self.mutation_error
            replay = key in self.applied
            self.applied.setdefault(key, dict(command_id=key, kind="task.owner_edit", applied=True, event_sequence=1,
                task=dict(short_ref="T-%d" % body["task_n"], lifecycle="completed" if body["kind"] == "done" else "cancelled")))
            if self.lose_mutation_receipts:
                self.lose_mutation_receipts -= 1
                raise ClientError("transport_outcome_unknown")
            return (200 if replay else 201), dict(self.applied[key], duplicate=replay)
        if route == GOALS + "/commands":
            key = body["command_id"]
            if self.sources[key] != body["source_message_id"]:
                raise AssertionError("missing Core owner proof")
            replay = key in self.applied
            number = len(self.goals) + 1 if body["kind"] == "add" else body["goal_n"]
            receipt = self.applied.setdefault(key, dict(command_id=key, kind="goal.set", applied=True,
                                                        n=number, goal={"n": number}))
            return (200 if replay else 201), dict(receipt, duplicate=replay)
        if route == GOALS:
            return 200, {"goals": self.goals}
        if route == TASKS:
            return 200, {"tasks": self.tasks, "open_count": len(self.tasks)}
        raise AssertionError(route)

    @staticmethod
    def assert_shape(body, fields):
        if set(body) != fields:
            raise AssertionError(body)


class CommandTests(Harness):
    def setUp(self):
        super().setUp()
        self.worker = self.binding(1).worker
        self.fake = FakeTransport()
        self.worker.goals_tasks = GoalsTasksClient(self.fake.request, self.fake.request)

    def send(self, text, key="message", **extra):
        status, response = self.post(1, body=self.body(1, text=text, publicMessageId=key, **extra))
        self.assertEqual(status, 202, response)
        return response["message"]["id"]

    def final(self):
        self.assertTrue(adapter_commands.drive(self.worker, HANDLERS))
        return self.listing(1)["messages"][-1]

    def test_owner_mutation_and_completed_input_replay(self):
        text = HEADER + "/GoAl ADD  Example   title"
        input_id = self.send(text)
        ledger = self.worker.ledger
        self.assertIsNone(ledger.next_input())
        self.assertEqual(ledger.input(input_id)["phase"], "completed")
        # A crash after Core applied the command but before the reply committed.
        with patch.object(adapter_commands, "reply", side_effect=OSError):
            with self.assertRaises(OSError):
                adapter_commands.drive(self.worker, HANDLERS)
        self.assertEqual(ledger.input(input_id)["command"]["state"], "started")
        reply = self.final()
        self.assertEqual(reply["text"].split("\n\n")[0],
                         "Added as goal 3. Also: /goal 3 edit …, /goal 3 pause, /goal 3 done, /goal 3 first")
        self.assertTrue(reply["text"].endswith("⚙️ /goal · handled by the adapter, no model turn"))
        self.assertEqual(reply["parentMessageId"], input_id)
        self.assertNotIn("model", reply)
        self.assertEqual(ledger.input(input_id)["command"]["state"], "answered")
        expected = command_id(self.remote(1), input_id, goals_command.parse("/goal add Example title"))
        self.assertEqual(uuid.UUID(expected).version, 5)
        body = {"command_id": expected, "kind": "add", "goal_n": None,
                "fields": {"title": "Example title", "done_when": "Complete: Example title"}}
        source = self.fake.sources[expected]
        self.assertNotEqual(source, input_id)
        self.assertEqual(self.fake.calls, [("POST", GOALS + "/sources", body),
                         ("POST", GOALS + "/commands", dict(body, source_message_id=source))] * 2)
        self.assertEqual(len(self.fake.applied), 1)
        self.assertEqual(self.post(1, body=self.body(1, text=text))[0], 200)
        self.assertFalse(adapter_commands.drive(self.worker, HANDLERS))

    def test_task_uses_core_source_and_reconciles_a_lost_receipt(self):
        self.fake.lose_mutation_receipts = 1
        input_id = self.send(HEADER + "/Task 0003 DoNe")
        reply = self.final()
        command = command_id(self.remote(1), input_id, goals_command.parse("/task 3 done"))
        source = self.fake.sources[command]
        self.assertNotEqual(source, input_id)
        fields = dict(command_id=command, kind="done", task_n=3)
        self.assertEqual(self.fake.calls, [("POST", TASKS + "/sources", fields)] +
                         [("POST", TASKS + "/commands", dict(fields, source_message_id=source))] * 2)
        self.assertEqual(len(self.fake.applied), 1)
        self.assertTrue(reply["text"].startswith("Task T-3 done."))
        self.assertIsNone(self.worker.ledger.next_input())
        self.assertFalse(adapter_commands.drive(self.worker, HANDLERS))

    def test_lost_receipts_use_one_line_and_other_statuses_are_distinct(self):
        self.fake.lose_mutation_receipts = 2
        self.send("/task 4 drop", key="uncertain")
        self.assertEqual(self.final()["text"], "I couldn't confirm whether this change was applied. Check /tasks.")
        self.assertEqual(len(self.fake.calls), 3)
        self.fake.mutation_error = 404, {"code": "ledger_not_found"}
        self.send("/task 7 done", key="missing-task")
        self.assertEqual(self.final()["text"], "Task T-7 wasn't found in this chat. Check /tasks.")
        self.fake.mutation_error = 404, None
        self.send("/task 7 done", key="missing-route")
        self.assertEqual(self.final()["text"], goals_command.TASKS_UNAVAILABLE)

    def test_runtime_lists_goals_but_skips_mutation_without_the_source_route(self):
        self.fake.goals_source_error = 404, None
        worker = Worker(self.fake, self.worker.ledger)
        self.send("/goal", key="list")
        self.assertTrue(adapter_commands.drive(worker, HANDLERS))
        self.assertTrue(self.listing(1)["messages"][-1]["text"].startswith("Goals (2)"))
        self.send("/goal 2 done", key="mutation")
        self.assertTrue(adapter_commands.drive(worker, HANDLERS))
        self.assertEqual(self.listing(1)["messages"][-1]["text"], goals_command.UNAVAILABLE)
        self.assertEqual([(method, route) for method, route, _ in self.fake.calls],
                         [("GET", GOALS), ("POST", GOALS + "/sources")])

    def test_competing_worker_and_stale_claim_cannot_answer_or_reset_the_command(self):
        seen, release = threading.Event(), threading.Event()
        input_id = self.send("/task 3 done")
        ledger = self.worker.ledger
        stale = ledger.input(input_id)
        other = Worker(Peer(), Ledger(ledger.path, ledger.scope))
        other.goals_tasks = self.worker.goals_tasks

        def wait_then_handle(worker, data, recovering):
            seen.set()
            if not release.wait(5):
                raise RuntimeError("test did not release command")
            return goals_command.drive_one(worker, data, recovering)

        with ThreadPoolExecutor() as pool:
            future = pool.submit(adapter_commands.drive, self.worker, {"goals_tasks": wait_then_handle})
            try:
                self.assertTrue(seen.wait(2))
                self.assertFalse(adapter_commands.drive(other, HANDLERS))
                self.assertFalse(adapter_commands.mark(ledger, stale, "started", claim="stale"))
                stale_claim = ledger.input(input_id)
            finally:
                release.set()
            self.assertTrue(future.result(timeout=3))
        self.assertIsNone(adapter_commands.reply(ledger, stale_claim, "stale", goals_command.NAMESPACE, ""))
        self.assertEqual(ledger.input(input_id)["command"]["state"], "answered")
        self.assertFalse(adapter_commands.drive(other, HANDLERS))
        self.assertEqual(len(self.fake.applied), 1)

    def test_answered_task_is_a_read_receipt_proof(self):
        self.send("/task 3 done")
        ledger = self.worker.ledger
        binding = dict(self.binding(1).config)
        with ledger.connect() as db:
            self.assertFalse(read_receipt_proofs.ledger_input(None, db, binding, "message", set()))
        self.final()
        with ledger.connect() as db:
            self.assertTrue(read_receipt_proofs.ledger_input(None, db, binding, "message", set()))

    def test_list_fields_are_sanitized_after_decoding_file_names(self):
        self.worker.ledger.scrub_paths = True
        self.fake.tasks = [dict(t_number=3, goal_n=None, state="waiting", due_ms=None,
                                title="*Important*\u202e [file](/tmp/plan%0A%2Aurgent.pdf) " + "x" * 400)]
        self.send("/tasks")
        text = self.final()["text"]
        self.assertIn("＊Important＊ file: plan ＊urgent.pdf", text)
        self.assertNotIn("\u202e", text)
        self.assertNotIn("/tmp/", text)
        self.assertNotIn("*", text)
        self.assertEqual(len(text.splitlines()), 5)
        self.assertLessEqual(len(text.splitlines()[1]), goals_command.MAX_TITLE_CHARS + 30)

    def test_ordinary_text_and_task_intake_pass_through_unmodified(self):
        texts = ["Task: Write a report", "tAsK : /task 4 drop", "/goalkeeper", "/taskboard",
                 "please /tasks", "not a task", "/taſks"]
        for n, text in enumerate(texts):
            original = HEADER + text
            input_id = self.send(original, key=str(n))
            row = self.worker.ledger.input(input_id)
            self.assertEqual((row["phase"], row["text"]), ("queued", original))
            self.assertNotIn("command", row)
        self.assertFalse(adapter_commands.drive(self.worker, HANDLERS))
        self.assertEqual(self.fake.calls, [])

    def test_local_and_timer_origins_are_refused(self):
        local = self.body(1, text="/tasks", inputKind="v1_local", connector="orkestr-v1", source="cli",
                          origin={"role": "owner", "label": "Example"})
        self.assertEqual(self.post(1, body=local)[0], 202)
        self.assertIn("Only the verified WhatsApp owner", self.final()["text"])
        text, note = goals_command.handle(self.worker, {"origin": "timer", "author": OWNER})
        self.assertEqual(text, "Only the verified WhatsApp owner of this chat can use goals and tasks commands.")
        self.assertEqual(note, "")
        self.assertEqual(self.fake.calls, [])

    def test_member_flags_cannot_authorize_commands(self):
        self.write(with_participants(1))
        self.registry.reload()
        principal = dict(connector="whatsapp", accountId="account", chatId="group-1", threadId="thread-1",
                         senderId=PHONE, participantId=PHONE, fromMe=False)
        self.send("/goal 1 done", senderParticipantId=PHONE, senderTrustLevel="trusted", senderEffectiveRole="trusted",
                  originOwner=True, controlAllowed=True, externalPrincipal=principal, **{"from": PHONE})
        self.assertIn("Only the verified WhatsApp owner", self.final()["text"])
        self.assertEqual(self.fake.calls, [])

    def test_invalid_refused_and_missing_routes_all_make_final_answers(self):
        cases = [
            ("/goal 0 done", None, goals_command.GOAL_USAGE),
            ("/goal add " + "é" * 101, None, "Goal title can be at most 200 UTF-8 bytes."),
            ("/goal add " + "x" * 1100, None, "Goals and tasks commands can be at most 1000 characters."),
            ("/task 3 done", ClientError("unexpected_status", 409), "Could not change that task. Check /tasks and try again."),
            ("/goal", ClientError("unexpected_status", 404), goals_command.UNAVAILABLE),
            ("/goal 1 done", ClientError("unexpected_status", 404), goals_command.UNAVAILABLE),
            ("/tasks", ClientError("transport_failed"), goals_command.TASKS_UNAVAILABLE),
        ]
        for n, (text, error, expected) in enumerate(cases):
            with self.subTest(text=text[:40]):
                self.fake.error = error
                self.send(text, key=str(n))
                self.assertEqual(self.final()["text"], expected)
        self.assertEqual(len(self.fake.calls), 4)
        self.assertIsNone(self.worker.ledger.next_input())

    def test_real_worker_drives_both_command_types_without_model_admission(self):
        self.send("/tasks", key="tasks")
        self.send("/switch status", key="switch")
        peer = Peer()
        worker = Worker(peer, self.worker.ledger)
        worker.goals_tasks = self.worker.goals_tasks
        worker.switcher = FakeSwitcher([chat(self.binding(1).config["conversation_id"])])
        worker.run_once(Signal())
        self.assertEqual(peer.mutations, [])
        answers = [m["text"] for m in self.listing(1)["messages"] if m["role"] == "assistant"]
        self.assertTrue(answers[0].startswith("Open tasks (0)"))
        self.assertIn("Agent: codex gpt-a", answers[1])


class ParseAndFormatTests(unittest.TestCase):
    def test_forms_and_replay_normalization(self):
        for text, expected in (
                ("/goal", (GOALS, None)), ("/TASKS", (TASKS, None)),
                ("/goal add Sample", (GOALS, dict(kind="add", goal_n=None,
                                                  fields={"title": "Sample", "done_when": "Complete: Sample"}))),
                ("/goal add Sample | DONE WHEN Public sample", (GOALS, dict(kind="add", goal_n=None,
                                                  fields={"title": "Sample", "done_when": "Public sample"}))),
                ("/Goal 03 Edit Example title", (GOALS, dict(kind="edit", goal_n=3, fields={"title": "Example title"}))),
                ("/goal 2 first", (GOALS, dict(kind="make_main", goal_n=2, fields={}))),
                ("/goal 2 pause", (GOALS, dict(kind="pause", goal_n=2, fields={}))),
                ("/goal 2 done", (GOALS, dict(kind="done", goal_n=2, fields={}))),
                ("/task 15 done", (TASKS, dict(kind="done", task_n=15))),
                ("/task 6 DROP", (TASKS, dict(kind="drop", task_n=6)))):
            self.assertEqual(goals_command.parse(text), expected)
        cmd = goals_command.parse("/Goal 03 Edit Example     title")
        key = command_id("binding", "input", cmd)
        self.assertEqual(key, command_id("binding", "input", goals_command.parse("/goal 3 edit Example title")))
        self.assertNotEqual(key, command_id("another-binding", "input", cmd))
        self.assertNotEqual(key, command_id("binding", "another-input", cmd))
        self.assertNotEqual(key, command_id("binding", "input", goals_command.parse("/goal 3 pause")))
        for text in ("/tasks 2", "/task 0 done", "/task T-15 drop", "/task 12 drop now", "/goal add",
                     "/goal add Sample | done when", "/goal add | done when Public sample",
                     "/goal 1 edit", "/goal -1 done", "/goal 2 first now", "/goal 4294967296 done",
                     "/task 9223372036854775808 done"):
            with self.subTest(text=text), self.assertRaises(goals_command.Invalid):
                goals_command.parse(text)

    def test_goal_list_shape_and_caps(self):
        rows = [dict(n=n, title="Track  %d." % n, status="active", next_step="Gather evidence")
                for n in range(1, 12)]
        rows[1].update(status="paused", next_step=None)
        self.assertEqual(goals_command.goals_list(rows[:2]),
                         "Goals (2)\n1. Track 1. Active. Next: Gather evidence.\n2. Track 2. Paused.")
        lines = goals_command.goals_list(rows).splitlines()
        self.assertEqual((len(lines), lines[0], lines[-1]), (10, "Goals (11)", "+3 more"))

    def test_task_list_wireframe_and_caps(self):
        due = int(datetime(2026, 12, 11, tzinfo=timezone.utc).timestamp() * 1000)
        rows = [
            dict(t_number=14, title="Review invitations", goal_n=1, state="due", due_ms=due),
            dict(t_number=15, title="Dinner venue", goal_n=1, state="planned", due_ms=None),
            dict(t_number=11, title="Flight options", goal_n=1, state="waiting", due_ms=None),
            dict(t_number=6, title="CRM export", goal_n=None, state="stalled", due_ms=None),
        ]
        self.assertEqual(goals_command.tasks_list(rows, 4), "Open tasks (4)\nG1 · T-14 Review invitations · Fri\n"
                         "G1 · T-15 Dinner venue · planned\nG1 · T-11 Flight options · waiting\n"
                         "– · T-6 CRM export · stalled\nAlso: /task 15 done · /task 6 drop")
        lines = goals_command.tasks_list(rows * 3, 14).splitlines()
        self.assertEqual((len(lines), lines[0], lines[-2]), (13, "Open tasks (14)", "+4 more"))

    def test_bad_wire_data_is_typed(self):
        from v2.compat.v1_runtime.goals_tasks_client import LedgerError
        def request(*_args, **_kwargs):
            return 200, {"goals": [{}], "tasks": [], "open_count": True}
        client = GoalsTasksClient(request, request)
        for call in (client.goals, client.tasks):
            with self.assertRaisesRegex(LedgerError, "invalid_response"):
                call()
