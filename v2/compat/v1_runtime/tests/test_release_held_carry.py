"""ORK-902: messages a release cut held ride in the stopped turn's one continuation.

The owner writes while a Deep turn works: each message joins its window. The
release train stops the turn; Core's Stop boundary holds the joined messages,
and nothing in Core runs them again. The turn continues once (ORK-792) and
now carries them, in order, retired in Core first so they run exactly once.

All IDs, texts and peers are synthetic; nothing here reaches a provider or
WhatsApp.
"""
import contextlib
import io
import json
import time
import unittest
from unittest.mock import patch
from urllib.parse import parse_qsl

from v2.compat.v1_runtime import fast_watch, held_carry, notices, recovery
from v2.compat.v1_runtime.ledger import Ledger
from v2.compat.v1_runtime.rust_client import ClientError
from v2.compat.v1_runtime.worker import RELEASE_NOTICE, RELEASE_PREFIX, Refused, Worker
from v2.compat.v1_runtime.tests.test_release_interruption import CorePeer, Recorded

CUT = "deep-run"


class HoldingPeer(CorePeer):
    """Core with per-message Stop holds (`boundary_run_id` names the stopped
    run) and its owner retire route, which retires only what its gate allows."""
    features = frozenset({recovery.HELD_LOOKUP_FEATURE})

    def __init__(self):
        super().__init__()
        self.holds = {}  # message id -> boundary run id
        self.retirable = set()
        self.retired = {}  # message id -> request key
        self.retire_calls = []

    def held_page(self, route):
        query = dict(parse_qsl(route.partition("?")[2]))
        message = query.get("message_id")
        rows = [dict(message_id=message, source_event_id=message + "-event", scope_sequence=2, reason="stop_boundary",
                     boundary_run_id=self.holds[message], boundary_event_id="boundary-event",
                     through_scope_sequence=9)] if message in self.holds else []
        return dict(schema_version=1, conversation_id=self.conversation, revision=1, observed_at_ms=1, held=rows,
                    next_after_sequence=None, eligible_input_available=False)

    def request(self, method, route, body=None, allowed=(200,)):
        if method == "POST" and route.startswith("/inputs/") and route.endswith("/retire"):
            message = route.split("/")[2]
            self.retire_calls.append((message, body["request_key"], body["reason"]))
            if message in self.retired:
                if self.retired[message] != body["request_key"]:
                    raise ClientError("unexpected_status", 409)
            elif message not in self.retirable:
                raise ClientError("unexpected_status", 409)
            self.retired[message] = body["request_key"]
            return 200, dict(message_id=message, event_id=message + "-event", state="retired",
                             retirement_id="retirement-" + message, retired_at_ms=1)
        return super().request(method, route, body=body, allowed=allowed)


class CarryCase(Recorded):
    def setUp(self):
        super().setUp()
        self.peer = HoldingPeer()
        self.peer.records_dir = str(self.records)
        self.worker = self.new_worker()
        self.sequence = 1

    def new_worker(self):
        worker = Worker(self.peer, self.ledger, legacy_companions=True)
        worker.release_interruption_dir = str(self.records)
        return worker

    def busy_turn(self):
        """The head's Deep turn runs in its window."""
        self.peer.deep_phase = "running"
        self.worker.step(self.data)
        self.assertEqual(self.ledger.next_input()["phase"], "running")

    def joined(self, public, text, held_by=CUT, retirable=True, author=None):
        """A later message admitted at once that joined the running window."""
        row, _ = self.ledger.enqueue(dict(publicMessageId=public, publicThreadId="thread", chatId="chat",
                                          accountId="account", text=text), author=author)
        self.sequence += 1
        message = "m-" + public
        row.update(intake=dict(status="accepted", message_id=message, event_id=message + "-event",
                               sequence=self.sequence), cursor=self.sequence - 1, phase="running", burst=[],
                   window=dict(request_key="join-" + public, input_message_id=message,
                               status=dict(window_id="window", state="active", conversation_id="conversation")))
        self.ledger.save(row)
        if held_by:
            self.peer.holds[message] = held_by
        if retirable:
            self.peer.retirable.add(message)
        return row

    def pending_fast(self, row):
        """The row's own Fast watch is still open."""
        with self.ledger.connect() as db:
            db.execute("INSERT INTO fast_watch(event_id,input_id,data) VALUES (?,?,?)",
                       (row["intake"]["event_id"], row["remote_id"], "{}"))
        return row

    def cut(self, window="closed", record=True):
        """The release train stops the head's Deep turn."""
        if record:
            self.record()
        self.peer.released.add(CUT)
        self.peer.deep_phase = "cancelled"
        self.peer.current = dict(window_id="window", state=window, conversation_id="conversation",
                                 work_deadline_ms=int(time.time() * 1000) + 600_000)

    def step(self, worker=None):
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            (worker or self.worker).step(self.ledger.next_input())
        return err.getvalue()

    def head(self):
        return self.ledger.input(self.data["remote_id"])

    def continuations(self):
        return [body for route, body in self.peer.mutations
                if route == "/messages" and body.get("continuation_source_run_id")]

    def finish(self):
        """The continuation turn answers; V1 delivers its one final."""
        self.peer.deep_phase, self.peer.current = None, None
        self.peer.accepted.clear()
        self.step()
        (final,) = [m for m in self.ledger.messages() if m.get("role") == "assistant" and
                    m.get("phase") == "final_answer" and m.get("parentMessageId") == self.data["remote_id"]]
        self.assertEqual(final["text"], "deep result")
        self.ledger.acknowledge(final["id"], dict(outcome="delivered", outboxJobId="job-final",
            parentPublicMessageId="public", connectorMessageIds=["synthetic"], deliveredAt="2026-01-01T00:00:00Z"))
        return final


class CarryTests(CarryCase):
    def test_held_messages_ride_in_the_one_release_continuation_in_order(self):
        self.busy_turn()
        rows = [self.joined("p1", "first"), self.joined("p2", "second"), self.joined("p3", "third")]
        self.cut()
        log = self.step()
        head = self.head()
        self.assertEqual(head["phase"], "queued")
        self.assertEqual(head["continued"]["cause"], "release")
        text = head["intake_text"]
        self.assertTrue(text.startswith(RELEASE_PREFIX + "request\n\n" + held_carry.NOTE % 3), text)
        self.assertTrue(text.endswith("\n\n1. first\n\n2. second\n\n3. third"), text)
        self.assertEqual(head["held_carry"], dict(run_id=CUT, inputs=[r["remote_id"] for r in rows]))
        for row in rows:
            row = self.ledger.input(row["remote_id"])
            self.assertEqual(row["phase"], "completed")
            self.assertEqual(row["absorbed_into"], self.data["remote_id"])
            self.assertEqual(row["held_carry_of"]["retired"]["message_id"], row["intake"]["message_id"])
        # Core retired each original first, under the carry key.
        self.assertEqual(self.peer.retire_calls, [("m-" + p, held_carry.CARRY_KEY + "m-" + p, held_carry.CARRY_REASON)
                                                  for p in ("p1", "p2", "p3")])
        self.assertEqual([m["text"] for m in self.notices()], [RELEASE_NOTICE])
        self.assertIn("release_held_carry ", log)
        self.assertIn("carried=3", log)
        self.assertNotIn("ALERT", log)
        # One continuation reaches Core, with every message in it.
        final = self.finish()
        (sent,) = self.continuations()
        self.assertEqual(sent["continuation_source_run_id"], CUT)
        self.assertTrue(sent["text"].endswith("3. third"))
        self.assertEqual(final["sourceInputId"], rows[-1]["remote_id"])
        self.assertTrue(final["quoteSource"])
        # The one delivered final settles the head and every carried message.
        for remote_id in [self.data["remote_id"]] + [r["remote_id"] for r in rows]:
            self.assertEqual(self.ledger.input(remote_id)["settled"]["outcome"], "delivered")
        self.assertIsNone(self.ledger.next_input())

    def test_a_crash_before_the_fold_and_a_restarted_worker_carry_exactly_once(self):
        self.busy_turn()
        rows = [self.joined("p1", "first"), self.joined("p2", "second")]
        self.cut()
        def crash(ledger, *args, **kwargs):
            raise OSError("synthetic crash before the ledger commit")
        with patch.object(Ledger, "continue_notice", crash), self.assertRaises(OSError):
            self.step()
        # Core retired both; the ledger still has them open and the head uncontinued.
        self.assertEqual(sorted(self.peer.retired), ["m-p1", "m-p2"])
        self.assertNotIn("continued", self.head())
        self.assertTrue(all(self.ledger.input(r["remote_id"])["phase"] == "running" for r in rows))
        restarted = self.new_worker()
        self.step(restarted)
        head = self.head()
        self.assertEqual(head["held_carry"]["inputs"], [r["remote_id"] for r in rows])
        self.assertEqual(head["intake_text"].count("1. first"), 1)
        # Replays used the same keys: Core returned the same receipts.
        self.assertEqual({key for _, key, _ in self.peer.retire_calls},
                         {held_carry.CARRY_KEY + "m-p1", held_carry.CARRY_KEY + "m-p2"})
        # Two more passes and another restart: nothing is carried or continued again.
        calls = len(self.peer.retire_calls)
        self.peer.deep_phase = "running"
        self.step()
        self.step(self.new_worker())
        self.assertEqual(len(self.peer.retire_calls), calls)
        self.assertEqual(len(self.continuations()), 1)
        self.assertEqual(len(self.notices()), 1)

    def test_messages_after_the_cut_are_not_carried_and_keep_their_own_path(self):
        self.busy_turn()
        held = self.joined("p1", "first")
        later = self.joined("p2", "after the cut", held_by=None)
        unadmitted, _ = self.ledger.enqueue(dict(publicMessageId="p3", publicThreadId="thread", chatId="chat",
                                                 accountId="account", text="not in Core yet"))
        self.cut()
        self.step()
        self.assertEqual(self.head()["held_carry"]["inputs"], [held["remote_id"]])
        self.assertEqual([m for m, _, _ in self.peer.retire_calls], ["m-p1"])
        self.assertEqual(self.ledger.input(later["remote_id"])["phase"], "running")
        self.assertEqual(self.ledger.input(unadmitted["remote_id"])["phase"], "queued")
        self.assertNotIn("after the cut", self.head()["intake_text"])

    def test_a_refused_retirement_waits_then_carries_once_core_allows_it(self):
        self.busy_turn()
        rows = [self.joined("p1", "first"), self.pending_fast(self.joined("p2", "second", retirable=False)),
                self.joined("p3", "third")]
        self.cut()
        log = self.step() + self.step()  # Its own Fast proposal still awaits acceptance.
        self.assertNotIn("continued", self.head())
        self.assertEqual(log.count("release_held_carry_waiting"), 1)
        self.assertIn("wait=retirement_refused", log)
        self.peer.retirable.add("m-p2")
        self.step()
        self.assertEqual(self.head()["held_carry"]["inputs"], [r["remote_id"] for r in rows])
        self.assertEqual(len(self.notices()), 1)

    def test_core_refusing_a_retirement_past_the_bound_ends_the_carry_in_order_and_alerts(self):
        self.busy_turn()
        first = self.joined("p1", "first")
        kept = self.pending_fast(self.joined("p2", "second", retirable=False))
        third = self.joined("p3", "third")
        self.cut()
        with patch.object(held_carry, "CARRY_WAIT_S", 0):
            log = self.step()
        self.assertEqual(self.head()["held_carry"]["inputs"], [first["remote_id"]])
        self.assertEqual([m for m, _, _ in self.peer.retire_calls], ["m-p1", "m-p2"])
        for row in (kept, third):
            self.assertNotIn("absorbed_into", self.ledger.input(row["remote_id"]))
        self.assertIn("ALERT orkestr-v2-wa-adapter release_held_carry ", log)
        self.assertIn("stopped=core_owns_input", log)
        self.assertNotIn("third", self.head()["intake_text"])
        # The message left behind closes with an alert, not as an owner stop.
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            recovery.recover(self.worker, self.ledger.input(kept["remote_id"]), "window_ended_without_deep")
        self.assertEqual(self.ledger.input(kept["remote_id"])["settled"]["outcome"], "held")
        self.assertIn("ALERT orkestr-v2-wa-adapter input_closed_release_hold", err.getvalue())
        self.assertNotIn("input_closed_owner_stop", err.getvalue())
        self.assertIn("retired=already", err.getvalue(), "refused, no request queued: Core retired it")
        # Retired in Core too, so it never holds back the cut's later releases.
        third_row = self.ledger.input(third["remote_id"])
        with contextlib.redirect_stderr(io.StringIO()) as err:
            recovery.recover(self.worker, third_row, "window_ended_without_deep")
        self.assertEqual(self.peer.retired.get("m-p3"), "adapter-release-close:m-p3")
        self.assertIn("retired=yes", err.getvalue())

    def test_a_message_core_already_retired_is_not_waited_for(self):
        self.assertLess(held_carry.CARRY_WAIT_S, 360, "inside Core's wait for the resume")
        self.busy_turn()
        first = self.joined("p1", "first")
        self.joined("p2", "second", retirable=False)  # Core's cut-pass retired it; no Fast pending.
        self.cut()
        log = self.step()
        self.assertEqual(self.head()["held_carry"]["inputs"], [first["remote_id"]])
        self.assertNotIn("release_held_carry_waiting", log)
        self.assertIn("ALERT orkestr-v2-wa-adapter release_held_carry ", log)
        self.assertIn("stopped=core_retired", log)

    def test_a_release_held_message_core_queued_again_is_not_closed(self):
        self.busy_turn()
        row = self.joined("p1", "first", retirable=False)
        self.record()
        self.peer.window_queue = [dict(input_event_id="m-p1-event", input_message_id="m-p1", state="queued")]
        with contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertTrue(recovery.recover(self.worker, self.ledger.input(row["remote_id"]), "window_setup_failed"))
        kept = self.ledger.input(row["remote_id"])
        self.assertNotEqual(kept["phase"], "completed", "Core may still run it: keep matching it")
        self.assertIn("wait=release_hold_queued", err.getvalue())
        self.assertNotIn("input_closed_release_hold", err.getvalue())
        self.assertEqual(self.peer.retire_calls, [])

    def test_a_message_core_queued_again_runs_by_itself_without_a_wait(self):
        self.busy_turn()
        first = self.joined("p1", "first")
        self.joined("p2", "second", retirable=False)
        self.peer.window_queue = [dict(input_event_id="m-p2-event", input_message_id="m-p2", state="queued")]
        self.cut()
        log = self.step()
        self.assertEqual(self.head()["held_carry"]["inputs"], [first["remote_id"]])
        self.assertIn("stopped=core_queued", log)
        self.assertNotIn("ALERT", log)

    def test_a_pending_steer_of_the_same_sender_ends_the_carry(self):
        self.busy_turn()
        steering, _ = self.ledger.enqueue(dict(publicMessageId="p1", publicThreadId="thread", chatId="chat",
                                                accountId="account", text="steer me"))
        steering.update(phase="steering", steer=dict(at=time.time()))
        self.ledger.save(steering)
        self.joined("p2", "second")
        self.cut()
        self.step()
        self.assertNotIn("held_carry", self.head())
        self.assertEqual(self.peer.retire_calls, [])

    def test_the_refusal_notice_counts_the_carried_messages(self):
        self.busy_turn()
        self.joined("p1", "first")
        self.joined("p2", "second")
        self.cut()
        self.step()
        with contextlib.redirect_stderr(io.StringIO()):
            notice = self.ledger.refuse(self.head(), "deep_run_cancelled")
        self.assertTrue(notice["text"].endswith(notices.render("en", "steered", count=2)), notice["text"])

    def test_another_senders_message_never_rides_on_this_turn(self):
        self.busy_turn()
        member = self.joined("p1", "member text", author=dict(role="member", id="synthetic-member", label="M"))
        own = self.joined("p2", "own text")
        self.cut()
        self.step()
        self.assertEqual(self.head()["held_carry"]["inputs"], [own["remote_id"]])
        self.assertNotIn("member text", self.head()["intake_text"])
        self.assertNotIn("m-p1", self.peer.retired)
        self.assertNotIn("absorbed_into", self.ledger.input(member["remote_id"]))


class WindowClosingTests(CarryCase):
    def test_waits_while_the_cut_window_closes_then_carries(self):
        self.busy_turn()
        row = self.joined("p1", "first")
        self.cut(window="retiring")
        log = self.step() + self.step()
        self.assertNotIn("continued", self.head())
        self.assertEqual(self.peer.retire_calls, [], "Core still lists it in the closing window")
        self.assertEqual(log.count("release_held_carry_waiting"), 1)
        self.assertEqual(self.notices(), [])
        # The head's own Fast proposal is accepted first, so its window can close.
        self.assertIn("fast", self.peer.accepted)
        self.peer.current["state"] = "closed"
        self.step()
        head = self.head()
        self.assertEqual(head["held_carry"]["inputs"], [row["remote_id"]])
        self.assertNotIn("held_carry_wait", head)
        self.assertEqual(len(self.notices()), 1)

    def test_the_wait_is_bounded_then_the_turn_continues_alone(self):
        self.busy_turn()
        row = self.joined("p1", "first", retirable=False)
        self.cut(window="retiring")
        with patch.object(held_carry, "CARRY_WAIT_S", 0):
            log = self.step()
        head = self.head()
        self.assertEqual(head["continued"]["cause"], "release")
        self.assertNotIn("held_carry", head)
        self.assertIn("ALERT orkestr-v2-wa-adapter release_held_carry_window_open", log)
        self.assertNotIn("absorbed_into", self.ledger.input(row["remote_id"]))


class UnchangedTests(CarryCase):
    def test_held_host_result_stays_with_core(self):
        self.busy_turn()
        operation = "12345678-1234-1234-1234-123456789abc"
        host = self.joined("automatic-host-result-" + operation,
                           "Host tool result for operation %s. Synthetic result." % operation,
                           author=dict(role="v1_agent", id="synthetic-host"))
        user = self.joined("owner-input", "follow-up")
        self.cut()
        log = self.step()
        self.assertEqual(self.head()["held_carry"]["inputs"], [user["remote_id"]])
        self.assertNotIn(host["text"], self.head()["intake_text"])
        self.assertEqual([message for message, _, _ in self.peer.retire_calls], ["m-owner-input"])
        self.assertIn(host["intake"]["message_id"], self.peer.holds)
        self.assertNotIn("absorbed_into", self.ledger.input(host["remote_id"]))
        self.assertNotIn("ALERT", log)

    def test_an_owner_stop_carries_nothing_and_closes_held_messages_as_before(self):
        self.busy_turn()
        row = self.joined("p1", "first")
        self.cut(record=False)  # The owner's Stop: no Root record.
        with self.assertRaisesRegex(Refused, "deep_run_cancelled"):
            self.settle_terminal(self.ledger.next_input())
        self.assertEqual(self.peer.retire_calls, [])
        self.assertNotIn("continued", self.head())
        # The held message itself still closes silently as an owner stop.
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            self.assertTrue(recovery.recover(self.worker, self.ledger.input(row["remote_id"]), "window_setup_failed"))
        closed = self.ledger.input(row["remote_id"])
        self.assertEqual((closed["phase"], closed["settled"]["outcome"]), ("completed", "held"))
        self.assertIn("input_closed_owner_stop", err.getvalue())
        self.assertEqual(self.peer.retire_calls, [])

    def test_a_waiting_carry_accepts_the_messages_own_pending_fast(self):
        self.busy_turn()
        row = self.joined("p1", "first", retirable=False, author=dict(role="owner", id="synthetic-owner", label="O"))
        fast_watch.ensure(self.ledger, self.ledger.input(row["remote_id"]))
        with self.ledger.connect() as db:
            watch = json.loads(db.execute("SELECT data FROM fast_watch WHERE input_id=?", (row["remote_id"],)).fetchone()[0])
            watch["matched_runs"] = ["row-fast-run"]
            db.execute("UPDATE fast_watch SET data=? WHERE input_id=?", (json.dumps(watch), row["remote_id"]))
        accepted = []
        self.worker.own_statuses = lambda ids, roles=None: {"fast": dict(run_id="row-fast-run",
                                                                         phase="awaiting_acceptance"), "deep": None}
        self.worker.accept_role = lambda data, role, ids, *rest: accepted.append((data["remote_id"], role, sorted(ids)))
        held_carry.settle_fast(self.worker, self.ledger.input(row["remote_id"]))
        self.assertEqual(accepted, [(row["remote_id"], "fast", ["row-fast-run"])])

    def test_an_older_cuts_hold_is_never_carried(self):
        self.busy_turn()
        row = self.joined("p1", "first", held_by="older-run")
        self.cut()
        self.step()
        head = self.head()
        self.assertEqual(head["continued"]["cause"], "release")
        self.assertNotIn("held_carry", head)
        self.assertEqual(self.peer.retire_calls, [])
        self.assertEqual(self.ledger.input(row["remote_id"])["phase"], "running")

    def test_without_later_messages_the_continuation_is_unchanged(self):
        self.busy_turn()
        self.cut(window="retiring")
        self.step()
        head = self.head()
        self.assertEqual(head["intake_text"], RELEASE_PREFIX + "request")
        self.assertNotIn("held_carry", head)
        self.assertEqual(self.peer.retire_calls, [])

    def test_held_rows_are_read_page_by_page_from_an_older_server(self):
        self.peer.features = frozenset()
        self.peer.held_page = lambda route: dict(
            schema_version=1, conversation_id=self.peer.conversation, revision=1, observed_at_ms=1,
            held=[dict(message_id="m-p1", boundary_run_id=CUT, scope_sequence=2)], next_after_sequence=None,
            eligible_input_available=False)
        self.busy_turn()
        row = self.joined("p1", "first")
        self.cut()
        self.step()
        self.assertEqual(self.head()["held_carry"]["inputs"], [row["remote_id"]])


if __name__ == "__main__":
    unittest.main()
