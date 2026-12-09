"""V2 timer occurrences in a bound conversation are relayed like ordinary replies."""
from pathlib import Path
import tempfile
import unittest

from v2.compat.v1_runtime.ledger import Conflict, Ledger
from v2.compat.v1_runtime.rust_client import ClientError
from v2.compat.v1_runtime.worker import Refused, Worker
from v2.compat.v1_runtime.tests.test_worker import Peer

SCOPE = {"public_thread_id": "v1-thread", "chat_id": "chat@g.us", "account_id": "account", "conversation_id": "conversation"}


def occurrence(sequence, window="dispatched", held=False, label="Morning brief"):
    return {"namespace": "11111111-1111-4111-8111-111111111111", "claim_id": "c%07d-0000-4000-8000-000000000000" % sequence,
            "generation": 1, "due_ms": 1_800_000_000_000, "message_id": "m%07d-0000-4000-8000-000000000000" % sequence,
            "event_id": "e%07d-0000-4000-8000-000000000000" % sequence, "sequence": sequence,
            "request_key": "timer:c%07d-0000-4000-8000-000000000000" % sequence, "label": label,
            "source_timer_id": "305d54e89718", "held": held, "window": window}


def system_input(sequence, window="dispatched", held=False):
    """A task ledger system continuation input (ORK-896), as `include=ledger` lists it."""
    continuation = "%08d-0000-4000-8000-00000000000a" % sequence
    return {"origin": "ledger", "continuation_id": continuation, "task_id": "%08d-0000-4000-8000-00000000000b" % sequence,
            "task_ref": "T-3", "label": "Automatic continuation T-3: Buyer clarification", "due_ms": 1_800_000_000_000,
            "message_id": "m%07d-0000-4000-8000-000000000000" % sequence,
            "event_id": "e%07d-0000-4000-8000-000000000000" % sequence, "sequence": sequence,
            "request_key": "ledger-system:" + continuation, "held": held, "window": window}


class TimerPeer(Peer):
    def __init__(self):
        super().__init__()
        self.timer_rows, self.reads = [], []
        # A server before ORK-896 refuses the `include` parameter.
        self.refuse_include = False
        self.digests, self.acked = [], []
        self.posts, self.posts_acked = [], []

    def matching_run_ids(self, events, intake):
        return ["fast-run", "deep-run"]

    def request(self, method, route, body=None, allowed=(200,)):
        self.reads.append((method, route))
        if route.startswith("/timer-inputs?"):
            query = dict(part.split("=") for part in route.split("?", 1)[1].split("&"))
            if "include" in query and self.refuse_include:
                raise ClientError("invalid_timer", 400)
            after, limit = int(query["after_sequence"]), int(query["limit"])
            listed = [r for r in self.timer_rows if query.get("include") == "ledger" or r.get("origin") != "ledger"]
            rows = [dict(r) for r in listed if r["sequence"] > after][:limit]
            return 200, {"conversation_id": self.conversation, "inputs": rows}
        if route == "/messages":
            raise AssertionError("a timer occurrence is already admitted; it is never re-sent")
        if route.startswith("/timer-digests?"):
            return 200, {"conversation_id": self.conversation, "digests": [dict(d) for d in self.digests if d["id"] not in self.acked]}
        if route.startswith("/posts?"):
            return 200, {"conversation_id": self.conversation, "posts": [dict(p) for p in self.posts if p["id"] not in self.posts_acked]}
        if route.startswith("/posts/"):
            self.posts_acked.append(route.split("/")[2])
            return 200, {"id": route.split("/")[2], "delivered_ms": 1}
        if route.startswith("/timer-digests/"):
            self.acked.append(route.split("/")[2])
            return 200, {"delivered": True}
        return super().request(method, route, body, allowed)


class Base(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.ledger = Ledger(Path(self.temp.name) / "ledger.sqlite3", SCOPE)
        self.peer = TimerPeer()
        self.worker = Worker(self.peer, self.ledger, legacy_companions=True)


class TimerRelayTests(Base):

    def test_first_scan_records_position_without_backfill(self):
        self.peer.timer_rows = [occurrence(3), occurrence(5)]
        self.worker.discover_timers()
        self.assertEqual(self.ledger.timer_cursor(), 5)
        self.assertIsNone(self.ledger.next_input())
        self.peer.timer_rows += [occurrence(8, held=True), occurrence(9)]
        self.worker.discover_timers()
        self.worker.discover_timers()
        self.assertEqual(self.ledger.timer_cursor(), 9)
        rows = [m for m in self.ledger.messages() if m["role"] == "user"]
        self.assertEqual(len(rows), 1, "held occurrence skipped, replay idempotent")
        self.assertEqual(rows[0]["publicMessageId"], "v2timer-" + rows[0]["id"])
        self.assertEqual(rows[0]["source"], "orkestr-v2-timer")
        self.assertEqual(rows[0]["origin"], "timer")
        self.assertEqual((rows[0]["publicThreadId"], rows[0]["chatId"], rows[0]["accountId"]),
                         ("v1-thread", "chat@g.us", "account"))
        self.assertEqual(rows[0]["timerSourceId"], "305d54e89718")
        self.assertNotIn("postAuthor", rows[0])
        self.assertEqual(rows[0]["text"], "Scheduled timer: Morning brief")

    def test_changed_occurrence_identity_conflicts(self):
        self.ledger.enqueue_timer(occurrence(4))
        changed = occurrence(4)
        changed["event_id"] = "e9999999-0000-4000-8000-000000000000"
        with self.assertRaises(Conflict):
            self.ledger.enqueue_timer(changed)

    def test_server_dispatched_turn_is_accepted_exported_and_settled_by_v1_ack(self):
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(2)]
        self.worker.run_once(_Stop())
        data = self.ledger.next_input()
        self.assertIsNone(data, "completed in one pass")
        posted = [route for route, _ in self.peer.mutations]
        self.assertNotIn("/window", posted, "server already dispatched the window")
        self.assertEqual(posted.count("/accept"), 2)
        messages = self.ledger.messages()
        user, reply = messages[0], messages[-1]
        self.assertEqual(reply["parentMessageId"], user["id"])
        self.assertEqual(reply["text"], "deep result")
        result = self.ledger.acknowledge(reply["id"], {"outcome": "delivered", "outboxJobId": "job",
                                                       "parentPublicMessageId": user["publicMessageId"]})
        self.assertTrue(result["settled"])
        self.assertEqual(self.ledger.messages(), [])

    def test_queued_turn_waits_and_keeps_dispatcher_session_fresh(self):
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(2, window="queued")]
        self.worker.run_once(_Stop())
        data = self.ledger.next_input()
        self.assertEqual(data["phase"], "waiting_for_timer_dispatch")
        self.assertIn(("GET", "/window"), self.peer.reads)
        self.assertEqual(self.peer.mutations, [])
        self.peer.timer_rows[0]["window"] = "dispatched"
        self.worker.run_once(_Stop())
        self.assertIsNone(self.ledger.next_input())

    def test_withdrawn_turn_opens_its_window_with_the_timer_input_key(self):
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(2, window="withdrawn")]
        self.worker.run_once(_Stop())
        windows = [body for route, body in self.peer.mutations if route == "/window"]
        self.assertEqual(len(windows), 1)
        self.assertEqual(windows[0]["input_request_key"], occurrence(2)["request_key"])
        self.assertEqual(windows[0]["input_message_id"], occurrence(2)["message_id"])
        self.assertIsNone(self.ledger.next_input())

    def test_held_before_running_finishes_without_any_export(self):
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(2, window="queued")]
        self.worker.run_once(_Stop())
        self.peer.timer_rows[0]["held"] = True
        self.worker.run_once(_Stop())
        self.assertIsNone(self.ledger.next_input())
        self.assertEqual(self.ledger.messages(), [])
        self.assertEqual(self.peer.mutations, [])

    def test_mismatched_server_record_blocks_for_review(self):
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(2)]
        self.worker.discover_timers()
        self.peer.timer_rows[0]["event_id"] = "e8888888-0000-4000-8000-000000000000"
        data = self.ledger.next_input()
        with self.assertRaises(Refused):
            self.worker.step(data)


class SystemContinuationRelayTests(Base):
    """Task ledger system continuations ride the timer-input path (ORK-896)."""

    def test_queued_continuation_keeps_the_dispatcher_fresh_and_is_exported_without_a_timer_outcome(self):
        self.peer.outcome = lambda body: {"outcome": "silent", "deliver": False, "summary": "x", "replay": False}
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [system_input(2, window="queued")]
        self.worker.run_once(_Stop())
        self.assertIn(("GET", "/timer-inputs?after_sequence=0&limit=50&include=ledger"), self.peer.reads)
        data = self.ledger.next_input()
        self.assertEqual(data["phase"], "waiting_for_timer_dispatch")
        self.assertEqual(data["ledger_system"], {"continuation_id": system_input(2)["continuation_id"], "task_ref": "T-3"})
        self.assertIn(("GET", "/window"), self.peer.reads, "the window watch refreshes the dispatcher credential")
        self.assertEqual(self.peer.mutations, [])
        self.peer.timer_rows[0]["window"] = "dispatched"
        self.worker.run_once(_Stop())
        self.assertIsNone(self.ledger.next_input())
        messages = self.ledger.messages()
        user, reply = messages[0], messages[-1]
        self.assertEqual((user["origin"], user["timerSourceId"], user["text"]),
                         ("timer", "ledger", "Automatic continuation T-3: Buyer clarification"))
        self.assertEqual((reply["parentMessageId"], reply["text"]), (user["id"], "deep result"))
        self.assertEqual(getattr(self.peer, "outcomes", []), [], "no timer outcome: the reply is never silenced as a timer's")

    def test_timer_rows_keep_their_order_and_behaviour_beside_ledger_rows(self):
        self.peer.timer_rows = [occurrence(3), system_input(4)]
        self.worker.discover_timers()
        self.assertEqual(self.ledger.timer_cursor(), 4)
        self.peer.timer_rows += [system_input(6), occurrence(7), system_input(8, held=True)]
        self.worker.discover_timers()
        rows = [m for m in self.ledger.messages() if m["role"] == "user"]
        self.assertEqual([r["timerSourceId"] for r in rows], ["ledger", "305d54e89718"])
        self.assertEqual(self.ledger.timer_cursor(), 8)

    def test_a_server_before_the_ledger_rows_is_asked_for_timers_only(self):
        self.peer.refuse_include = True
        self.peer.timer_rows = [occurrence(3)]
        self.worker.discover_timers()
        self.worker.discover_timers()
        listings = [route for _, route in self.peer.reads if route.startswith("/timer-inputs?")]
        self.assertEqual(listings, ["/timer-inputs?after_sequence=0&limit=50&include=ledger",
                                    "/timer-inputs?after_sequence=0&limit=50",
                                    "/timer-inputs?after_sequence=3&limit=50"])
        self.assertEqual(self.ledger.timer_cursor(), 3)
        # Probed again later: an updated server lists ledger rows from then on.
        self.worker._ledger_probe_at -= 601
        self.peer.refuse_include = False
        self.peer.timer_rows.append(system_input(5))
        self.worker.discover_timers()
        self.assertTrue(self.peer.reads[-1][1].endswith("&include=ledger"))
        self.assertIsNone(self.worker._ledger_probe_at)
        self.assertEqual(self.ledger.timer_cursor(), 5)

    def test_malformed_ledger_rows_are_refused_and_identity_is_fixed(self):
        broken = system_input(2)
        broken["request_key"] = "timer:" + broken["continuation_id"]
        self.peer.timer_rows = [broken]
        with self.assertRaises(Refused):
            self.worker.discover_timers()
        self.ledger.enqueue_timer(system_input(4))
        changed = system_input(4)
        changed["event_id"] = "e9999999-0000-4000-8000-000000000000"
        with self.assertRaises(Conflict):
            self.ledger.enqueue_timer(changed)


class SilentTimerTests(Base):
    """Rust classifies each timer answer; silent ones are acknowledged as no_reply."""

    def run_occurrence(self, deliver, summary="x"):
        self.peer.outcome = lambda body: {"outcome": "delivered" if deliver else "silent", "deliver": deliver,
                                          "summary": summary, "replay": False}
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(2)]
        self.worker.run_once(_Stop())
        return [m for m in self.ledger.messages() if m["role"] == "assistant"]

    def test_silent_answer_is_exported_as_no_reply_and_reports_the_raw_text(self):
        replies = self.run_occurrence(False)
        self.assertEqual(len(replies), 1)
        self.assertTrue(replies[0]["noReply"])
        self.assertEqual(replies[0]["text"], "NO_REPLY")
        self.assertEqual(self.peer.outcomes, [{"claim_id": occurrence(2)["claim_id"], "text": "deep result"}])
        user = [m for m in self.ledger.messages() if m["role"] == "user"][0]
        result = self.ledger.acknowledge(replies[0]["id"], {"outcome": "no_reply", "parentPublicMessageId": user["publicMessageId"]})
        self.assertTrue(result["settled"])

    def test_answer_with_news_is_delivered_normally(self):
        replies = self.run_occurrence(True)
        self.assertEqual(replies[0]["text"], "deep result")
        self.assertNotIn("noReply", replies[0])

    def test_server_without_the_route_keeps_the_ordinary_reply_rules(self):
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(2)]
        self.worker.run_once(_Stop())
        replies = [m for m in self.ledger.messages() if m["role"] == "assistant"]
        self.assertEqual(replies[0]["text"], "deep result")

    def test_malformed_outcome_is_refused_not_guessed(self):
        self.peer.outcome = lambda body: {"deliver": "yes"}
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(2)]
        self.worker.run_once(_Stop())
        replies = [m for m in self.ledger.messages() if m["role"] == "assistant"]
        self.assertEqual(replies[0]["kind"], "notice")


class DigestTests(Base):
    def digest(self, text="Digest: Jobs - 3 quiet runs since the last digest."):
        return {"id": "d0000000-0000-4000-8000-000000000001", "namespace": occurrence(1)["namespace"],
                "slot_ms": 1_800_000_000_000, "text": text, "item_count": 3}

    def test_digest_is_adopted_acknowledged_and_exported_once(self):
        self.peer.digests = [self.digest()]
        self.worker.run_once(_Stop())
        self.assertEqual(self.peer.acked, ["d0000000-0000-4000-8000-000000000001"])
        messages = self.ledger.messages()
        user, reply = messages[0], messages[-1]
        self.assertEqual((user["role"], user["origin"]), ("user", "timer"))
        self.assertEqual(reply["text"], "Digest: Jobs - 3 quiet runs since the last digest.")
        self.assertEqual(reply["parentMessageId"], user["id"])
        # A replay (lost acknowledgement) adopts nothing new.
        self.peer.acked.clear()
        self.worker.run_once(_Stop())
        self.assertEqual(len([m for m in self.ledger.messages() if m["role"] == "assistant"]), 1)
        done = self.ledger.acknowledge(reply["id"], {"outcome": "delivered", "outboxJobId": "job",
                                                     "parentPublicMessageId": user["publicMessageId"]})
        self.assertTrue(done["settled"])
        self.assertEqual(self.ledger.messages(), [])

    def test_digests_are_polled_every_thirty_seconds_not_every_pass(self):
        self.worker.run_once(_Stop())
        self.worker.run_once(_Stop())
        polls = [r for r in self.peer.reads if r[1].startswith("/timer-digests?")]
        self.assertEqual(len(polls), 1)
        self.worker._digest_checked -= 31
        self.worker.run_once(_Stop())
        self.assertEqual(len([r for r in self.peer.reads if r[1].startswith("/timer-digests?")]), 2)

    def test_changed_digest_identity_conflicts(self):
        self.ledger.enqueue_digest(self.digest())
        with self.assertRaises(Conflict):
            self.ledger.enqueue_digest(self.digest("Something else"))

    def test_digest_honours_reply_settings(self):
        self.peer.reply_settings = dict(prefix="[Orkestr]", footer=None, honor_no_reply=True)
        self.peer.digests = [self.digest()]
        self.worker.run_once(_Stop())
        reply = self.ledger.messages()[-1]
        self.assertTrue(reply["text"].startswith("[Orkestr] Digest"))


class TriggerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.ledger = Ledger(Path(self.temp.name) / "ledger.sqlite3", SCOPE)
        self.peer = Peer()
        self.worker = Worker(self.peer, self.ledger, legacy_companions=True)

    def inbound(self, public_id="wa-msg-1"):
        return self.ledger.enqueue({"publicThreadId": "v1-thread", "publicMessageId": public_id, "chatId": "chat@g.us",
                                    "accountId": "account", "text": "hello"})[0]

    def test_inbound_message_fires_one_idempotent_trigger(self):
        data = self.inbound()
        self.worker.fire_trigger(data)
        self.worker.fire_trigger(data)
        self.assertEqual(self.peer.triggers, [{"source": "message", "event_key": "wa-msg-1"}])

    def test_a_normal_step_fires_it_before_running(self):
        data = self.inbound()
        self.worker.step(data)
        self.assertEqual(self.peer.triggers, [{"source": "message", "event_key": "wa-msg-1"}])

    def test_trigger_failure_never_blocks_the_input_and_is_retried(self):
        data = self.inbound()
        original = self.peer.request
        failures = [True]

        def flaky(method, route, body=None, allowed=(200,)):
            if route == "/timer-triggers" and failures:
                failures.pop()
                raise ClientError("unreachable")
            return original(method, route, body, allowed)
        self.peer.request = flaky
        self.worker.fire_trigger(data)
        self.assertFalse(data.get("trigger_sent"))
        self.worker.fire_trigger(data)
        self.assertTrue(data["trigger_sent"])
        self.assertEqual(len(self.peer.triggers), 1)

    def test_timer_and_agent_inputs_do_not_trigger(self):
        timer = self.ledger.enqueue_timer(occurrence(2))[0]
        self.worker.fire_trigger(timer)
        data = self.inbound("agent-1")
        data["author"] = {"role": "v1_agent", "id": "a", "label": "agent"}
        self.worker.fire_trigger(data)
        self.assertEqual(self.peer.triggers, [])


class _Stop:
    def wait(self, _):
        return False


if __name__ == "__main__":
    unittest.main()
