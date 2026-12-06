"""Real blocked discovery and exact canonical-receipt reuse regressions."""
import copy
import threading
import time
from unittest.mock import patch

from v2.compat.v1_runtime.foreground import drive as drive_foreground
from v2.compat.v1_runtime.worker import Worker, Refused
from v2.compat.v1_runtime.tests import intake_fixture as fixture
from v2.compat.v1_runtime.tests.test_single_agent import SingleIntakePeer


class ForegroundFinalTests(fixture.IntakeBase):
    def setUp(self):
        super().setUp()
        self.peer = SingleIntakePeer()
        self.worker = self.new_worker()

    def new_worker(self):
        worker = Worker(self.peer, self.ledger)
        worker.web_mirror = False
        worker._timers_checked = worker._posts_checked = worker._digest_checked = time.monotonic()
        return worker

    def canonical_final(self):
        self.enqueue()
        self.worker.run_once(fixture.Stop())
        data = self.ledger.next_input()
        run = self.peer.runs[0, "deep"]
        run["phase"] = "awaiting_acceptance"
        run["models"] = {"provider": "codex", "actual_model": "synthetic-model"}
        self.peer.request("POST", "/accept", body={
            "run_id": run["run_id"],
            "completion_event_id": run["acceptance_candidate"]["completion_event_id"],
            "expected_revision": self.peer.revision,
            "request_key": "synthetic-core-auto-accept",
        })
        self.peer.mutations.clear()
        return data

    def test_durable_final_is_visible_while_background_discovery_is_blocked(self):
        self.canonical_final()
        entered, release = threading.Event(), threading.Event()
        errors = []

        def discovery():
            entered.set()
            if not release.wait(2):
                raise RuntimeError("bounded synthetic discovery wait expired")

        self.worker._timers_checked = None
        self.worker.discover_timers = discovery

        def run():
            try:
                self.worker.run_once(fixture.Stop())
            except BaseException as error:
                errors.append(error)

        thread = threading.Thread(target=run)
        thread.start()
        try:
            self.assertTrue(entered.wait(1), "the background pass must still run")
            finals = [m for m in self.ledger.messages() if m["role"] == "assistant"]
            self.assertEqual(len(finals), 1, "canonical final must commit before background waits")
            self.assertEqual(finals[0]["runId"], self.peer.runs[0, "deep"]["run_id"])
        finally:
            release.set()
            thread.join(2)
        self.assertFalse(thread.is_alive())
        self.assertEqual(errors, [])
        self.assertFalse(self.mutations("/accept"), "Core acceptance is adopted, never repeated")

    def test_one_pass_reuses_only_exact_status_and_canonical_result(self):
        data = self.canonical_final()
        original = self.peer.request
        reads = []

        def request(method, route, **kwargs):
            if method == "GET":
                reads.append(route)
            return original(method, route, **kwargs)

        self.peer.request = request
        self.worker.step(data)
        run = self.peer.runs[0, "deep"]["run_id"]
        self.assertEqual(reads.count("/execution?run_id=" + run), 1)
        self.assertEqual(sum(route.startswith("/accepted-results?") for route in reads), 1)
        finals = [m for m in self.ledger.messages() if m["role"] == "assistant"]
        self.assertEqual(len(finals), 1)
        self.assertEqual(finals[0]["runId"], run)
        self.assertEqual(finals[0]["model"], "synthetic-model")
        self.assertFalse(self.mutations("/accept"))

    def test_stop_during_foreground_does_not_start_background_discovery(self):
        self.canonical_final()
        stop = threading.Event()
        original = self.worker.step

        def finishing(data):
            original(data)
            stop.set()

        self.worker.step = finishing
        self.worker._timers_checked = None
        with patch.object(self.worker, "discover_timers") as discovery:
            self.worker.run_once(stop)
        discovery.assert_not_called()
        self.assertEqual(len([m for m in self.ledger.messages() if m["role"] == "assistant"]), 1)

    def test_a_later_pass_revalidates_canonical_evidence_after_unexported_result(self):
        data = self.canonical_final()
        with patch.object(self.ledger, "complete", return_value=False):
            self.worker.step(data)
        self.assertEqual(self.ledger.messages()[-1]["role"], "user")
        original = self.peer.request

        def removed(method, route, **kwargs):
            status, value = original(method, route, **kwargs)
            if route.startswith("/accepted-results?"):
                value = copy.deepcopy(value)
                for row in value["results"]:
                    row["payload_removed"] = True
            return status, value

        self.peer.request = removed
        with self.assertRaisesRegex(Refused, "accepted_history_mismatch"):
            self.worker.step(self.ledger.next_input())
        self.assertFalse([m for m in self.ledger.messages() if m["role"] == "assistant"])
        self.assertFalse(self.mutations("/accept"))

    def test_interrupted_turn_waits_for_core_then_delivers_only_successor_final(self):
        data = self.canonical_final()
        successor = self.peer.runs[0, "deep"]["run_id"]
        original_run = "12029870-1ff3-4110-ba8c-ce3f2d85f519"
        data["matched_runs"] = []
        self.ledger.save(data)
        waiting = True
        request = self.peer.request

        def read(method, route, **kwargs):
            if (method, route) == ("GET", "/execution?run_id=" + original_run):
                value = {"run_id": original_run, "phase": "failed"}
                if waiting:
                    value["stall_resume"] = {"pending": True, "run_id": None}
                else:
                    value["stall_resume"] = {"pending": False, "run_id": successor}
                return 200, value
            return request(method, route, **kwargs)

        with patch.object(self.peer, "request", side_effect=read), patch.object(
            self.peer, "matching_run_ids", return_value=[original_run],
        ):
            self.worker.step(data)
            self.assertEqual(self.ledger.messages()[-1]["role"], "user")
            waiting = False
            self.worker.step(self.ledger.next_input())
            self.worker.run_once(fixture.Stop())
        finals = [m for m in self.ledger.messages() if m["role"] == "assistant"]
        self.assertEqual([m["runId"] for m in finals], [successor])
        self.assertFalse(self.mutations("/accept"))

    def test_core_stall_skip_cannot_fall_back_to_adapter_reexecution(self):
        data = self.canonical_final()
        run = self.peer.runs[0, "deep"]["run_id"]
        deep = {"run_id": run, "phase": "cancelled", "stall_resume": {"pending": False, "run_id": None}}
        with patch.object(self.worker, "own_window_state_now", return_value="reconciliation_required"), patch.object(
            self.worker, "server_interrupted", return_value=True,
        ) as legacy_recovery:
            self.assertFalse(self.worker.continue_after_deadline(data, {"deep": deep}, {run}))
        legacy_recovery.assert_not_called()
        self.assertNotIn("continued", self.ledger.next_input())

    def test_stall_decline_takes_precedence_over_the_legacy_release_retry(self):
        data = self.canonical_final()
        run = self.peer.runs[0, "deep"]["run_id"]
        deep = {"run_id": run, "phase": "cancelled",
                "stall_resume": {"pending": False, "run_id": None, "state": "blocked",
                                 "reason": "platform_release"}}
        with patch.object(self.worker, "own_window_state_now", return_value="reconciliation_required"), patch(
            "v2.compat.v1_runtime.worker.release_interruption.recorded", return_value=True,
        ), patch("v2.compat.v1_runtime.worker.continuation_guard.freeze", return_value={"source_run_id": run}):
            self.assertFalse(self.worker.continue_after_deadline(data, {"deep": deep}, {run}))
        self.assertNotIn("continued", self.ledger.next_input())

    def test_stalled_head_detaches_durably_and_exports_its_exact_late_reply_once(self):
        for unresolved in ("pending", "missing_original", "running_successor"):
            with self.subTest(unresolved=unresolved):
                self.setUp()
                self.detached_late_final(unresolved)

    def detached_late_final(self, unresolved):
        data = self.canonical_final()
        successor = self.peer.runs[0, "deep"]["run_id"]
        original = "a0000000-0000-4000-8000-000000000001"
        data["matched_runs"] = []
        self.ledger.save(data)
        request = self.peer.request
        phase = "pending"

        def read(method, route, **kwargs):
            if (method, route) == ("GET", "/execution?run_id=" + original):
                if phase == "missing_original":
                    return 404, {}
                return 200, {"run_id": original, "phase": "failed",
                             "stall_resume": {"pending": phase == "pending",
                                              "state": "queued" if phase == "pending" else phase if phase == "completed" else "running",
                                              "run_id": None if phase == "pending" else successor}}
            if (method, route) == ("GET", "/execution?run_id=" + successor) and phase == "running_successor":
                return 200, {"run_id": successor, "phase": "running"}
            return request(method, route, **kwargs)

        with patch.object(self.peer, "request", side_effect=read), patch.object(
            self.peer, "matching_run_ids", return_value=[original],
        ):
            self.worker.step(data)
            data = self.ledger.next_input()
            self.assertEqual(data["stall_watch"]["run_id"], original)
            data["stall_watch"]["since"] -= 120
            self.ledger.save(data)
            later = self.enqueue("later")["remote_id"]
            phase = unresolved
            self.worker.step(data)
            self.worker = self.new_worker()
            self.assertEqual(self.ledger.next_input()["remote_id"], later)
            self.assertEqual(len(self.ledger.detached_stall_watches(time.time(), 1)), 1)
            self.assertFalse([m for m in self.ledger.messages() if m["role"] == "assistant"])
            phase = "completed"
            from v2.compat.v1_runtime import stall_watch
            stall_watch.drive(self.worker)
            self.worker = self.new_worker()
            stall_watch.drive(self.worker)

        finals = [m for m in self.ledger.messages() if m["role"] == "assistant"]
        self.assertEqual([m["runId"] for m in finals], [successor])
        self.assertEqual(self.ledger.next_input()["remote_id"], later)
        self.assertFalse(self.mutations("/accept"))

    def test_unfinished_decline_can_detach_without_retrying(self):
        self.enqueue()
        self.worker.run_once(fixture.Stop())
        data = self.ledger.next_input()
        original = self.peer.runs[0, "deep"]["run_id"]
        request = self.peer.request

        def read(method, route, **kwargs):
            if (method, route) == ("GET", "/execution?run_id=" + original):
                return 200, {"run_id": original, "phase": "running",
                             "stall_resume": {"pending": False, "run_id": None, "state": "blocked",
                                              "reason": "native_profile_unverified"}}
            return request(method, route, **kwargs)

        with patch.object(self.peer, "request", side_effect=read):
            self.worker.step(data)
            data = self.ledger.next_input()
            data["stall_watch"]["since"] -= 120
            self.ledger.save(data)
            self.worker.step(data)
        self.assertIsNone(self.ledger.next_input())
        self.assertEqual(len(self.ledger.detached_stall_watches(time.time(), 1)), 1)
        self.assertEqual(len(self.mutations("/messages")), 1)
        self.assertFalse(self.mutations("/accept"))

    def test_stall_release_declines_do_not_export_a_cancellation_notice(self):
        for reason in ("platform_release", "release_publication_unserialized"):
            with self.subTest(reason=reason):
                self.setUp()
                self.enqueue()
                self.worker.run_once(fixture.Stop())
                self.peer.runs[0, "deep"].update(
                    phase="cancelled",
                    stall_resume={"pending": False, "run_id": None, "state": "blocked", "reason": reason},
                )
                self.worker.run_once(fixture.Stop())
                self.assertFalse([message for message in self.ledger.messages() if message["role"] == "assistant"])
                self.assertEqual(self.row("first")["settled"]["outcome"], "suppressed")
                self.assertEqual(len(self.mutations("/messages")), 1)

    def test_stall_release_decline_preserves_the_timer_failure_notice(self):
        for reason in ("platform_release", "release_publication_unserialized"):
            with self.subTest(reason=reason):
                self.setUp()
                data, _ = self.ledger.enqueue_timer({
                    "message_id": fixture.identity(7), "event_id": fixture.identity(8), "sequence": 1,
                    "request_key": "timer:synthetic", "namespace": "synthetic", "claim_id": "claim",
                    "label": "Synthetic timer",
                })
                run = fixture.identity(9)
                deep = {
                    "run_id": run, "phase": "cancelled",
                    "stall_resume": {"pending": False, "run_id": None, "state": "blocked", "reason": reason},
                }
                with patch.object(self.worker, "step", side_effect=lambda item:
                                  self.worker.deep_terminal(item, {"deep": deep}, {run})):
                    drive_foreground(self.worker, data, fixture.Stop())
                notices = [message for message in self.ledger.messages() if message["role"] == "assistant"]
                self.assertEqual(len(notices), 1, notices)
                self.assertEqual(notices[0]["kind"], "notice")
                self.assertIn("Synthetic timer was interrupted", notices[0]["text"])
                self.assertTrue(self.ledger.input(data["remote_id"]).get("stalled"))

    def test_adapter_accepts_the_exact_successor_in_either_uuid_order(self):
        for original_run, sorts_before in (("00000000-0000-0000-0000-000000000001", True),
                                           ("ffffffff-ffff-4fff-8fff-ffffffffffff", False)):
            with self.subTest(original_run=original_run):
                self.setUp()
                self.enqueue()
                self.worker.run_once(fixture.Stop())
                data = self.ledger.next_input()
                run = self.peer.runs[0, "deep"]
                run["phase"] = "awaiting_acceptance"
                successor = run["run_id"]
                self.assertEqual(original_run < successor, sorts_before)
                data["matched_runs"] = []
                reads_after_conflict = []
                conflicted = False

                def bump(body):
                    nonlocal conflicted
                    self.assertEqual(body["run_id"], successor)
                    if not conflicted:
                        conflicted = True
                        self.peer.revision += 1

                self.peer.before_accept = bump
                request = self.peer.request

                def read(method, route, **kwargs):
                    if conflicted and method == "GET" and route.startswith("/execution?run_id="):
                        reads_after_conflict.append(route)
                    if (method, route) == ("GET", "/execution?run_id=" + original_run):
                        return 200, {"run_id": original_run, "phase": "cancelled",
                                     "stall_resume": {"pending": False, "run_id": successor}}
                    return request(method, route, **kwargs)

                with patch.object(self.peer, "request", side_effect=read), patch.object(
                    self.peer, "matching_run_ids", return_value=[original_run],
                ):
                    self.worker.step(data)
                    self.worker.run_once(fixture.Stop())
                finals = [m for m in self.ledger.messages() if m["role"] == "assistant"]
                self.assertEqual([m["runId"] for m in finals], [successor])
                self.assertEqual(len(self.mutations("/accept")), 2)
                self.assertIn("/execution?run_id=" + successor, reads_after_conflict)
