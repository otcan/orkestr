"""Adapter commands with an in-memory ledger transport and synthetic inputs."""
from datetime import datetime, timezone
import unittest
from unittest.mock import patch
import uuid

from v2.compat.v1_runtime import adapter_commands, goals_command, switch_command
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
        self.calls, self.applied = [], {}
        self.error = None
        self.goals = [dict(n=n, title="Example %d" % n, status="active", next_step="Next step.")
                      for n in (1, 2)]
        self.tasks = []

    def request(self, method, route, body, allowed):
        self.calls.append((method, route, body))
        if self.error:
            raise self.error
        if method == "POST":
            self.applied.setdefault(body["command_id"], {"n": len(self.goals) + 1})
            return 200, self.applied[body["command_id"]]
        if route == GOALS:
            return 200, {"goals": self.goals}
        if route == TASKS:
            return 200, {"tasks": self.tasks, "open_count": len(self.tasks)}
        raise AssertionError(route)


class CommandTests(Harness):
    def setUp(self):
        super().setUp()
        self.worker = self.binding(1).worker
        self.fake = FakeTransport()
        self.worker.goals_tasks = GoalsTasksClient(self.fake.request)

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
                         "Added as goal 3. Also: /goal 2 edit …, /goal 3 pause, /goal 1 done, /goal 3 first")
        self.assertTrue(reply["text"].endswith("⚙️ /goal · handled by the adapter, no model turn"))
        self.assertEqual(reply["parentMessageId"], input_id)
        self.assertNotIn("model", reply)
        self.assertEqual(ledger.input(input_id)["command"]["state"], "answered")
        expected = command_id(self.remote(1), input_id, goals_command.parse("/goal add Example title"))
        self.assertEqual(uuid.UUID(expected).version, 5)
        self.assertEqual(self.fake.calls, [("POST", GOALS + "/commands",
                         {"command_id": expected, "source_message_id": input_id, "kind": "add",
                          "goal_n": None, "fields": {"title": "Example title"}})] * 2)
        self.assertEqual(len(self.fake.applied), 1)
        self.assertEqual(self.post(1, body=self.body(1, text=text))[0], 200)
        self.assertFalse(adapter_commands.drive(self.worker, HANDLERS))

    def test_ordinary_text_and_task_intake_pass_through_unmodified(self):
        texts = ["Task: Write a report", "tAsK : /task 4 drop", "/goalkeeper", "/taskboard",
                 "please /tasks", "not a task"]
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
        text = goals_command.handle(self.worker, {"origin": "timer", "author": OWNER})
        self.assertEqual(text.splitlines(), ["Only the verified WhatsApp owner of this chat can use goals and tasks commands."])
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
            ("/goal add " + "x" * 250, None, "Goal text can be at most 240 characters."),
            ("/goal add " + "x" * 1100, None, "Goals and tasks commands can be at most 1000 characters."),
            ("/task 3 done", ClientError("unexpected_status", 409), "Could not change that task. Check /tasks and try again."),
            ("/goal", ClientError("unexpected_status", 404), goals_command.UNAVAILABLE),
            ("/goal 1 done", ClientError("unexpected_status", 404), goals_command.UNAVAILABLE),
            ("/tasks", ClientError("transport_failed"), goals_command.UNAVAILABLE),
        ]
        for n, (text, error, expected) in enumerate(cases):
            with self.subTest(text=text[:40]):
                self.fake.error = error
                self.send(text, key=str(n))
                self.assertEqual(self.final()["text"].split("\n\n")[0], expected)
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
                     "/goal 1 edit", "/goal -1 done", "/goal 2 first now", "/goal 9007199254740992 done"):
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
        client = GoalsTasksClient(lambda *_args, **_kwargs: (200, {"goals": [{}], "tasks": [], "open_count": True}))
        for call in (client.goals, client.tasks):
            with self.assertRaisesRegex(LedgerError, "invalid_response"):
                call()
