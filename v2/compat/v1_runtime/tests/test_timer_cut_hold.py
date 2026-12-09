"""ORK-902: a timer occurrence a release cut holds waits for Core's release.

Core's Stop boundary holds the queued occurrence when the release train
stops a busy Deep turn, and releases it once after its restart
(store-sqlite cut_release.rs). The adapter waits for that release instead of
closing the occurrence, so its one reply still reaches the chat; any other
hold closes it as before.

All IDs and peers are synthetic; nothing here reaches a provider or WhatsApp.
"""
import contextlib
import io
import json
import os
from pathlib import Path
import time
import unittest
from unittest.mock import patch
from urllib.parse import parse_qsl

from v2.compat.v1_runtime import recovery, release_interruption, timer_cut_hold
from v2.compat.v1_runtime.worker import Worker
from v2.compat.v1_runtime.tests.test_timer_relay import Base, TimerPeer, _Stop, occurrence

CUT = "cut-run"
SOURCE = "c" * 40


class HoldPeer(TimerPeer):
    """Core with per-message Stop holds (`boundary_run_id` names the stopped run)."""
    features = frozenset({recovery.HELD_LOOKUP_FEATURE})

    def __init__(self):
        super().__init__()
        self.holds = {}  # message id -> boundary run id

    def held_page(self, route):
        message = dict(parse_qsl(route.partition("?")[2])).get("message_id")
        rows = [dict(message_id=message, source_event_id=message + "-event", scope_sequence=2, reason="stop_boundary",
                     boundary_run_id=self.holds[message], boundary_event_id="boundary-" + self.holds[message],
                     through_scope_sequence=9)] if message in self.holds else []
        return dict(schema_version=1, conversation_id=self.conversation, revision=1, observed_at_ms=1, held=rows,
                    next_after_sequence=None, eligible_input_available=False)


class CutHoldCase(Base):
    def setUp(self):
        super().setUp()
        uid = patch.object(release_interruption, "OWNER_UID", os.geteuid())
        uid.start()
        self.addCleanup(uid.stop)
        self.records = Path(self.temp.name) / "release-interruptions"
        self.records.mkdir(mode=0o750)
        self.records.chmod(0o750)
        self.peer = HoldPeer()
        self.worker = self.new_worker()

    def new_worker(self):
        worker = Worker(self.peer, self.ledger, legacy_companions=True)
        worker.release_interruption_dir = str(self.records)
        return worker

    def record(self, run_id=CUT, stopped_s_ago=0):
        now = int(time.time() * 1000)
        at = now - stopped_s_ago * 1000
        path = self.records / (run_id + ".json")
        path.write_text(json.dumps(dict(format=release_interruption.FORMAT, conversation_id=self.peer.conversation,
                                        run_id=run_id, release_source=SOURCE, interrupted_at_ms=at,
                                        provider_generation=0, expires_at_ms=now + 30 * 60_000)))
        path.chmod(0o440)

    def queued(self, sequence=2):
        """The occurrence waits in Core's window queue behind a busy turn."""
        self.ledger.set_timer_cursor(0)
        self.peer.timer_rows = [occurrence(sequence, window="queued")]
        self.pass_once()
        self.assertEqual(self.ledger.next_input()["phase"], "waiting_for_timer_dispatch")
        return self.peer.timer_rows[0]

    def cut(self, row, run=CUT, recorded=True, window="withdrawn"):
        """The Stop holds the queued occurrence; the dispatcher withdraws its intent."""
        if recorded:
            self.record(run)
        self.peer.holds[row["message_id"]] = run
        row.update(held=True, window=window)

    def release(self, row):
        """Core releases the hold and restores the intent in one savepoint."""
        self.peer.holds.pop(row["message_id"], None)
        row.update(held=False, window="queued")

    def pass_once(self, worker=None):
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            (worker or self.worker).run_once(_Stop())
        return err.getvalue()

    def windows(self):
        return [body for route, body in self.peer.mutations if route == "/window"]

    def finals(self):
        return [m for m in self.ledger.messages() if m.get("role") == "assistant" and m.get("phase") == "final_answer"]


class ReleaseCutHoldTests(CutHoldCase):
    def test_held_by_a_release_cut_waits_then_runs_once_released(self):
        row = self.queued()
        self.cut(row)
        log = self.pass_once() + self.pass_once()
        data = self.ledger.next_input()
        self.assertEqual(data["phase"], timer_cut_hold.PHASE)
        self.assertEqual(data["cut_hold"]["run_id"], CUT)
        self.assertEqual(log.count("timer_waiting_for_cut_release"), 1, log)
        self.assertNotIn("ALERT", log)
        self.assertEqual(self.windows(), [], "never opens a window of its own")
        self.assertEqual(self.finals(), [])
        self.release(row)
        log = self.pass_once()
        self.assertIn("timer_cut_hold_released", log)
        self.assertEqual(self.ledger.next_input()["phase"], "waiting_for_timer_dispatch")
        row["window"] = "dispatched"
        self.pass_once()
        self.assertIsNone(self.ledger.next_input())
        (final,) = self.finals()
        self.assertEqual(final["text"], "deep result")
        self.assertEqual(self.windows(), [])
        self.assertEqual([route for route, _ in self.peer.mutations].count("/accept"), 2)

    def test_a_withdrawn_intent_under_a_release_hold_opens_no_window(self):
        row = self.queued()
        self.cut(row, window="withdrawn")
        for _ in range(3):
            self.pass_once()
        self.assertEqual(self.windows(), [])
        self.assertEqual(self.ledger.next_input()["phase"], timer_cut_hold.PHASE)

    def test_a_parked_intent_still_queued_waits_too(self):
        row = self.queued()
        self.cut(row, window="queued")
        self.pass_once()
        self.assertEqual(self.ledger.next_input()["phase"], timer_cut_hold.PHASE)

    def test_held_by_an_owner_stop_closes_as_before(self):
        row = self.queued()
        self.cut(row, run="owner-stopped-run", recorded=False)
        log = self.pass_once()
        self.assertIsNone(self.ledger.next_input())
        self.assertEqual(self.finals(), [])
        self.assertEqual(self.ledger.messages(), [])
        self.assertIn("timer_closed_stop_hold", log)
        self.assertNotIn("ALERT", log)

    def test_held_without_a_stop_hold_closes_as_before(self):
        # Disabled or handed back: Core lists it held, no Stop holds it.
        row = self.queued()
        row.update(held=True)
        log = self.pass_once()
        self.assertIsNone(self.ledger.next_input())
        self.assertEqual(self.ledger.messages(), [])
        self.assertNotIn("ALERT", log)

    def test_an_intent_core_cannot_restore_closes_with_an_alert(self):
        # Dispatched into the stopped window, or without any intent: Core
        # passes it over instead of releasing it.
        for window in (None, "dispatched"):
            with self.subTest(window=window):
                self.setUp()
                row = self.queued()
                self.cut(row, window=window)
                log = self.pass_once()
                self.assertIsNone(self.ledger.next_input())
                self.assertIn("ALERT orkestr-v2-wa-adapter timer_closed_release_hold", log)
                self.assertEqual(self.windows(), [])

    def test_a_cut_pass_ends_the_wait_with_an_alert_at_the_bound(self):
        # Core passed the occurrence over (retired `cut-pass:`): its hold
        # stays and the listing still reads held. The bound closes it.
        row = self.queued()
        self.cut(row)
        self.pass_once()
        data = self.ledger.next_input()
        later = data["cut_hold"]["since"] + timer_cut_hold.CUT_WAIT_S
        with patch.object(timer_cut_hold.time, "time", return_value=later - 1):
            self.pass_once()
        self.assertEqual(self.ledger.next_input()["phase"], timer_cut_hold.PHASE)
        with patch.object(timer_cut_hold.time, "time", return_value=later):
            log = self.pass_once()
        self.assertIsNone(self.ledger.next_input())
        self.assertIn("ALERT orkestr-v2-wa-adapter timer_cut_release_wait_expired", log)
        self.assertEqual(self.ledger.messages(), [])
        self.assertEqual(self.windows(), [])

    def test_the_bound_counts_from_the_stop(self):
        row = self.queued()
        self.record(stopped_s_ago=timer_cut_hold.CUT_WAIT_S + 5)
        self.peer.holds[row["message_id"]] = CUT
        row.update(held=True, window="withdrawn")
        log = self.pass_once()
        self.assertIsNone(self.ledger.next_input())
        self.assertIn("ALERT orkestr-v2-wa-adapter timer_cut_release_wait_expired", log)

    def test_core_retiring_a_waiting_occurrence_closes_it_with_an_alert(self):
        # Its Stop hold is gone yet Core lists it held: retired or disabled.
        row = self.queued()
        self.cut(row)
        self.pass_once()
        self.peer.holds.pop(row["message_id"])
        log = self.pass_once()
        self.assertIsNone(self.ledger.next_input())
        self.assertIn("ALERT orkestr-v2-wa-adapter timer_cut_hold_closed", log)

    def test_an_unreadable_hold_keeps_a_started_wait(self):
        row = self.queued()
        self.cut(row)
        self.pass_once()
        self.peer.held_page = lambda route: {"held": "broken"}
        self.pass_once()
        self.assertEqual(self.ledger.next_input()["phase"], timer_cut_hold.PHASE)

    def test_an_unreadable_hold_without_a_wait_closes_with_an_alert(self):
        row = self.queued()
        self.cut(row)
        self.peer.held_page = lambda route: {"held": "broken"}
        log = self.pass_once()
        self.assertIsNone(self.ledger.next_input())
        self.assertIn("ALERT orkestr-v2-wa-adapter timer_closed_hold_unknown", log)

    def test_an_expired_record_keeps_the_wait_it_started(self):
        row = self.queued()
        self.cut(row)
        self.pass_once()
        os.unlink(self.records / (CUT + ".json"))
        self.pass_once()
        self.assertEqual(self.ledger.next_input()["phase"], timer_cut_hold.PHASE)

    def test_an_adapter_restart_while_waiting_delivers_once(self):
        row = self.queued()
        self.cut(row)
        self.pass_once()
        restarted = self.new_worker()
        log = self.pass_once(restarted)
        self.assertNotIn("timer_waiting_for_cut_release", log, "the same wait, not a new one")
        restarted.discover_timers()
        self.assertEqual(len([m for m in self.ledger.messages() if m["role"] == "user"]), 1)
        self.release(row)
        row["window"] = "dispatched"
        self.pass_once(restarted)
        restarted.discover_timers()
        self.assertIsNone(self.ledger.next_input())
        self.assertEqual(len(self.finals()), 1)
        self.assertEqual(self.windows(), [])


class DiscoveryTests(CutHoldCase):
    def test_an_occurrence_first_seen_under_a_release_hold_is_adopted(self):
        self.ledger.set_timer_cursor(0)
        row = occurrence(2, window="withdrawn", held=True)
        self.record()
        self.peer.holds[row["message_id"]] = CUT
        self.peer.timer_rows = [row]
        self.pass_once()
        self.assertEqual(self.ledger.next_input()["phase"], timer_cut_hold.PHASE)
        self.release(row)
        row["window"] = "dispatched"
        self.pass_once()
        self.assertEqual(len(self.finals()), 1)

    def test_other_held_occurrences_are_skipped_as_before(self):
        self.ledger.set_timer_cursor(0)
        owner = occurrence(2, window="withdrawn", held=True)
        disabled = occurrence(3, window="queued", held=True)
        self.peer.holds[owner["message_id"]] = "owner-stopped-run"
        self.peer.timer_rows = [owner, disabled]
        self.worker.discover_timers()
        self.assertEqual(self.ledger.timer_cursor(), 3)
        self.assertIsNone(self.ledger.next_input())


if __name__ == "__main__":
    unittest.main()
