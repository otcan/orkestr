"""Conversation posts are adopted, exported verbatim under a V1-accepted timer parent, and acknowledged."""
from pathlib import Path
import unittest
import uuid

from v2.compat.v1_runtime.ledger import Conflict, Ledger
from v2.compat.v1_runtime.worker import Refused, Worker
from v2.compat.v1_runtime.tests.test_timer_relay import SCOPE, Base, _Stop

POST_ID = "a0000000-0000-4000-8000-000000000001"


def post(text="Deploy finished.\n\nAll checks green.", provider="claude", model="synthetic-model", **extra):
    row = {"id": POST_ID, "conversation_id": "conversation", "request_key": "coord-1", "author": "coordinator",
           "label": "Coordinator", "provider": provider, "model": model, "text": text, "after_sequence": 4,
           "created_ms": 1_800_000_000_000, "delivered_ms": None}
    row.update(extra)
    return row


class PostTests(Base):
    def test_coordinator_label_survives_delivery_without_reclassifying_timer_transport(self):
        record = post(label="Coordinator · Working", text="Checking the sample.")
        self.ledger.enqueue_post(record)
        self.assertTrue(self.ledger.enqueue_post(record)[1])
        parent, answer = self.ledger.messages()
        self.assertEqual((parent["timerSourceId"], parent["postAuthor"], parent["text"]),
                         ("post", "coordinator", "Coordinator · Working"))
        self.assertEqual((answer["layer"], answer["identitySource"], answer["phase"]),
                         ("coordinator", "post", "final_answer"))
        self.assertEqual(answer["text"], record["text"])
        self.assertFalse(self.ledger.next_input())


    def test_replayed_post_keeps_its_first_footer_when_model_metadata_changes(self):
        first, existed = self.ledger.enqueue_post(post(), {"provider": "claude", "model": "unreported"})
        self.assertFalse(existed)
        again, existed = self.ledger.enqueue_post(post(), {"provider": "claude", "model": "later-model"})
        self.assertTrue(existed)
        self.assertEqual(first, again)
        self.assertEqual(again["model"], "synthetic-model")
    def test_post_is_adopted_exported_verbatim_and_acknowledged(self):
        self.peer.reply_settings = dict(prefix="[Orkestr]", footer="dbg", honor_no_reply=True)
        self.peer.posts = [post(reasoning_effort="high")]
        self.worker.run_once(_Stop())
        self.assertEqual(self.peer.posts_acked, [POST_ID])
        user, reply = self.ledger.messages()
        # The parent is the exact timer shape V1 already materializes.
        self.assertEqual((user["role"], user["origin"], user["source"], user["connector"]),
                         ("user", "timer", "orkestr-v2-timer", "orkestr-v2-timer"))
        self.assertEqual(user["publicMessageId"], "v2timer-" + user["id"])
        self.assertEqual((user["publicThreadId"], user["chatId"], user["accountId"]), ("v1-thread", "chat@g.us", "account"))
        self.assertEqual((user["text"], user["timerSourceId"]), ("Coordinator", "post"))
        # V1 labels the post by its author, not as a timer.
        self.assertEqual(user["postAuthor"], "coordinator")
        # The reply is the post text unchanged (no Rust prefix/footer), with the post's footer fields.
        self.assertEqual(reply["text"], "Deploy finished.\n\nAll checks green.")
        self.assertEqual((reply["role"], reply["phase"], reply["state"]), ("assistant", "final_answer", "completed"))
        self.assertEqual(reply["parentMessageId"], user["id"])
        self.assertEqual((reply["provider"], reply["model"]), ("claude", "synthetic-model"))
        self.assertEqual(reply["observedReasoningEffort"], "high")
        self.assertNotIn(("POST", "/settings/render"), self.peer.reads)
        self.assertIsNone(self.ledger.next_input(), "nothing is queued for Rust")
        done = self.ledger.acknowledge(reply["id"], {"outcome": "delivered", "outboxJobId": "job",
                                                     "parentPublicMessageId": user["publicMessageId"]})
        self.assertTrue(done["settled"])
        self.assertEqual(self.ledger.messages(), [])

    def test_lost_acknowledgement_and_restart_adopt_nothing_new(self):
        self.peer.posts = [post()]
        original = self.peer.request

        def lose_ack(method, route, body=None, allowed=(200,)):
            if route.startswith("/posts/"):
                raise ConnectionError("synthetic lost acknowledgement")
            return original(method, route, body, allowed)
        self.peer.request = lose_ack
        self.worker.run_once(_Stop())
        self.assertEqual(self.peer.posts_acked, [])
        first = self.ledger.messages()
        self.peer.request = original
        restarted = Worker(self.peer, Ledger(Path(self.temp.name) / "ledger.sqlite3", SCOPE), legacy_companions=True)
        restarted.run_once(_Stop())
        self.assertEqual(self.peer.posts_acked, [POST_ID])
        self.assertEqual(self.ledger.messages(), first, "same deterministic ids, one export")

    def test_changed_post_identity_conflicts(self):
        self.ledger.enqueue_post(post())
        with self.assertRaises(Conflict):
            self.ledger.enqueue_post(post(text="Something else"))

    def test_missing_post_identity_never_borrows_the_conversation_provider(self):
        self.peer.settings = {"provider": "codex", "model": "gpt-synthetic"}
        self.peer.posts = [post(provider=None, model=None, author="operator", label="Ops alert")]
        self.worker.run_once(_Stop())
        user, reply = self.ledger.messages()
        self.assertNotIn("provider", reply)
        self.assertNotIn("model", reply)
        self.assertEqual(user["text"], "Ops alert")

    def test_task_question_keeps_agent_provenance_and_replays_once(self):
        question = post(text="R-1: Which sample address?", provider=None, model=None,
                        author="agent", label="Task question", request_key="ledger-question:sample:1")
        self.peer.posts = [question]
        self.worker.run_once(_Stop())
        user, reply = self.ledger.messages()
        self.assertEqual(user["postAuthor"], "agent")
        self.assertEqual(user["text"], "Task question")
        self.assertEqual(reply["text"], question["text"])
        self.assertNotIn("provider", reply)
        self.assertNotIn("model", reply)
        first = self.ledger.messages()
        self.worker.run_once(_Stop())
        self.assertEqual(self.ledger.messages(), first)
        self.assertIsNone(self.ledger.next_input())

    def test_post_waits_for_nothing_behind_a_running_input(self):
        self.ledger.enqueue({"publicThreadId": "v1-thread", "publicMessageId": "wa-1", "chatId": "chat@g.us",
                             "accountId": "account", "text": "long task"})
        self.ledger.enqueue_post(post())
        replies = [m for m in self.ledger.messages() if m["role"] == "assistant"]
        self.assertEqual([r["text"] for r in replies], ["Deploy finished.\n\nAll checks green."])

    def test_status_is_distinct_from_permission_to_display_requests(self):
        self.ledger.goal_footer = True
        work = "—\n*This thread*\n🔵 Working · Review report"
        row = post(label="Coordinator · Working", thread_work=work,
                   needs_you_footer={"text":"Hidden question", "items":[{"number":3,"revision":1}]})
        self.peer.posts = [row]
        self.worker.run_once(_Stop())
        _, reply = self.ledger.messages()
        self.assertEqual(reply["text"], row["text"] + "\n\n" + work)
        replay, existed = self.ledger.enqueue_post(dict(row, thread_work="newer"))
        self.assertTrue(existed)
        self.assertEqual(replay["text"], reply["text"])
        self.assertNotIn("needsYou", replay)
        other, _ = self.ledger.enqueue_post(dict(row, id=str(uuid.uuid4()), author="operator"))
        self.assertEqual(other["text"], row["text"])

    def test_default_posts_omit_routine_work_and_keep_explicit_questions(self):
        footer = {"text": "Which address?", "items": [{"number": 7, "revision": 2}]}
        work = "Routine task summary"
        first, _ = self.ledger.enqueue_post(post(thread_work=work))
        self.assertEqual(first["text"], post()["text"])
        self.assertNotIn("needsYou", first)
        reply, _ = self.ledger.enqueue_post(post(id=str(uuid.uuid4()), include_needs_you_footer=True,
                                               needs_you_footer=dict(footer, work=work)))
        self.assertEqual(reply["text"], post()["text"] + "\n\n" + footer["text"])
        self.assertEqual(reply["needsYou"], footer)

    def test_coordinator_footer_persists_delivery_evidence(self):
        footer = {"text": "—\n*Needs you here (1)*\n7 · asked by coordinator · Which address? Reply 7 + answer",
                  "items": [{"number": 7, "revision": 2}]}
        self.peer.posts = [post(include_needs_you_footer=True, needs_you_footer=footer)]
        self.worker.run_once(_Stop())
        user, reply = self.ledger.messages()
        self.assertEqual(reply["text"], post()["text"] + "\n\n" + footer["text"])
        self.assertEqual(self.peer.posts_acked, [POST_ID])
        replay, existed = self.ledger.enqueue_post(post(include_needs_you_footer=True))
        self.assertTrue(existed)
        self.assertEqual(replay["needsYou"], footer)
        done = self.ledger.acknowledge(reply["id"], {
            "outcome": "delivered", "outboxJobId": "job",
            "parentPublicMessageId": user["publicMessageId"],
            "connectorMessageIds": ["synthetic-header", "synthetic-footer"],
            "footerMessageIds": ["synthetic-footer"],
        })
        self.assertTrue(done["settled"])
        from v2.compat.v1_runtime.needs_you import capture
        data = {"public_thread_id": "v1-thread", "chat_id": "chat@g.us", "account_id": "account",
                "author": {"role": "owner"}, "text": "7 Main Street",
                "reply_to": {"message_id": "synthetic-footer", "is_own_reply": True, "unavailable": False}}
        with self.ledger.connect() as db:
            capture(db, data)
        self.assertEqual(data["whatsapp_ledger_reply"], {"text": "7 Main Street", "items": footer["items"], "quoted": True})

    def test_footer_requires_an_explicit_coordinator_flag(self):
        footer = {"text": "footer", "items": []}
        for author, flag in [("coordinator", False), ("operator", True)]:
            reply, _ = self.ledger.enqueue_post(
                post(id=str(uuid.uuid4()), author=author,
                     include_needs_you_footer=flag, needs_you_footer=footer))
            self.assertEqual(reply["text"], post()["text"])
            self.assertNotIn("needsYou", reply)

    def test_bad_shapes_are_refused_and_nothing_is_acknowledged(self):
        for bad in (post(author="owner"), post(text="  "), post(model="bad model"), post(conversation_id="other")):
            self.peer.posts = [bad]
            with self.assertRaises(Refused):
                self.worker.discover_posts()
        self.assertEqual(self.peer.posts_acked, [])
        self.assertEqual(self.ledger.messages(), [])

    def test_posts_are_polled_every_five_seconds_and_not_while_paused(self):
        self.worker.run_once(_Stop())
        self.worker.run_once(_Stop())
        polls = lambda: len([r for r in self.peer.reads if r[1].startswith("/posts?")])
        self.assertEqual(polls(), 1)
        self.worker._posts_checked -= 6
        self.worker.run_once(_Stop())
        self.assertEqual(polls(), 2)
        self.peer.posts = [post()]
        stops = iter([False, False, True])

        class Once:
            def wait(self, _):
                return next(stops)
        self.worker._posts_checked = None
        self.worker.run(Once(), active=lambda: False)
        self.assertEqual(polls(), 2, "a paused binding leaves posts pending in Rust")
        self.assertEqual(self.peer.posts_acked, [])


if __name__ == "__main__":
    unittest.main()
