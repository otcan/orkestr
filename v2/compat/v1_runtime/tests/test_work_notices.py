"""Synthetic WhatsApp binding. No provider, external chat or owner credentials."""
from pathlib import Path
from datetime import datetime, timezone
from unittest.mock import patch
import uuid

from v2.compat.v1_runtime import work_notices as watch
from v2.compat.v1_runtime.ledger import Ledger
from v2.compat.v1_runtime.tests.test_conversation_posts import post
from v2.compat.v1_runtime.tests.test_timer_relay import Base, SCOPE, _Stop

T = 1800000000
TASK = str(uuid.UUID(int=42))


def work(state="running", **fields):
    return dict(task=TASK, state=state, title="Review samples", detail=None, actor=None,
                result=None, progress_ms=None, expires_ms=(T + 7200) * 1000) | fields


def page(*rows):
    return dict(conversation_id=SCOPE["conversation_id"], rows=list(rows))


class WorkNotices(Base):
    def setUp(self):
        super().setUp()
        self.ledger.work_notices = True

    def poll(self, seconds, *rows):
        self.now = T + seconds
        watch.observe(self.worker, page(*rows), self.now)

    def consume(self):
        parent, reply = self.ledger.messages()
        at = datetime.fromtimestamp(getattr(self,"now", T), timezone.utc).isoformat()
        self.assertEqual(parent["timerSourceId"], "work-status")
        self.assertTrue(reply["activityNotice"])
        self.assertNotIn("needsYou", reply)
        self.assertIsNone(self.ledger.next_input())
        self.ledger.acknowledge(reply["id"], dict(outcome="delivered", outboxJobId="job", deliveredAt=at, connectorMessageIds=["part"],
                                                 parentPublicMessageId=parent["publicMessageId"]))
        return reply["text"]

    def test_idle_worker_after_final_sees_running_without_another_input(self):
        self.worker.work_notices = True
        self.peer.features = {watch.FEATURE}
        original = self.peer.request

        def request(method, route, **kwargs):
            if route == "/ledger/whatsapp-activity":
                self.assertEqual(method, "GET")
                return 200, page(work())
            return original(method, route, **kwargs)

        self.peer.request = request
        self.ledger.enqueue_post(post(text="Earlier reply.", label="Coordinator · Finished"))
        parent, earlier = self.ledger.messages()
        self.ledger.acknowledge(earlier["id"], dict(outcome="delivered", outboxJobId="old",
                                                  parentPublicMessageId=parent["publicMessageId"]))
        with patch("v2.compat.v1_runtime.work_notices.time.time", return_value=T):
            self.worker.run_once(_Stop())
        self.assertIn("Started · Review samples", self.consume())

    def test_progress_requires_new_mark_lease_renewal_is_not_progress(self):
        self.poll(0, work())
        self.consume()
        self.poll(299, work(expires_ms=(T+8000)*1000))
        self.assertEqual([], self.ledger.messages())
        self.poll(300, work(progress_ms=(T+1)*1000, result="Four samples verified"))
        self.assertIn("Four samples verified", self.consume())
        self.poll(600, work(progress_ms=(T+1)*1000, result="Four samples verified"))
        self.assertIn("No new verified result", self.consume())

    def test_restart_and_pending_receipt_do_not_duplicate(self):
        self.poll(0, work())
        original = self.ledger.messages()
        self.worker.ledger = self.ledger = Ledger(Path(self.temp.name) / "ledger.sqlite3", SCOPE)
        self.ledger.work_notices = True
        self.poll(120, work())
        self.assertEqual(self.ledger.messages(), original)
        self.consume()
        self.poll(350, work("blocked", actor="Agent", detail="Import failed"))
        self.assertIn("Agent · Import failed", self.consume())
        self.poll(900, work("blocked", actor="Agent", detail="Import failed"))
        self.assertEqual(self.ledger.messages(), [])

    def test_no_backfill_or_green_from_expiry_or_missing_data(self):
        self.poll(0, work("verified", result="Old result", progress_ms=(T-30)*1000))
        self.poll(60, work(expires_ms=T*1000))
        self.poll(90)
        self.assertEqual(self.ledger.messages(), [])
        self.poll(180, work())
        self.consume()
        self.poll(240, work("waiting", detail="No active run"))
        self.assertIn("No verified completion", self.consume())
        self.poll(320, work("verified", result="Sample report delivered", progress_ms=(T+310)*1000))
        self.assertIn("Finished · Review samples · Sample report delivered", self.consume())
        self.poll(400)
        self.assertEqual([],self.ledger.messages())

    def test_disabled_shared_or_unsupported_binding_does_not_read(self):
        self.worker.work_notices = False
        self.peer.features = {watch.FEATURE}
        with patch.object(self.worker, "call") as call:
            watch.drive(self.worker)
            self.worker.work_notices = True
            self.worker.deep_heartbeat = False
            watch.drive(self.worker)
            self.worker.deep_heartbeat = True
            self.peer.features = set()
            watch.drive(self.worker)
            call.assert_not_called()

    def test_capacity_refusal_retries_soon_and_other_errors_log_code(self):
        from v2.compat.v1_runtime.rust_client import ClientError
        self.worker.work_notices = True
        self.worker.deep_heartbeat = True
        self.peer.features = {watch.FEATURE}
        with patch.object(self.worker, "call", side_effect=ClientError("outbound_capacity_refused", outcome="refused")), \
                patch("sys.stderr") as err:
            self.worker._next_work_notice = 0
            before = watch.time.monotonic()
            watch.drive(self.worker)
            # Retried within a few seconds, not after the full poll interval, and no warning logged.
            self.assertLessEqual(self.worker._next_work_notice - before, 6)
            err.write.assert_not_called()
        with patch.object(self.worker, "call", side_effect=ClientError("unexpected_status", 503)), patch("sys.stderr") as err:
            self.worker._next_work_notice = 0
            watch.drive(self.worker)
            logged = "".join(c.args[0] for c in err.write.call_args_list)
            self.assertIn("code=unexpected_status", logged)
            self.assertIn("status=503", logged)

    def test_scope_and_malformed_snapshot_fail_closed(self):
        for bad in [page(work()) | {"conversation_id":"other"}, page(work(),work()),
                    page(work(expires_ms=None)), page(work(title="unexpected\nquestion")),
                    page(work(progress_ms=(T+99)*1000)), page(work("unreadable"))]:
            with self.assertRaises(ValueError):
                watch.observe(self.worker, bad, T)
        self.assertEqual(self.ledger.messages(), [])

    def test_wait_then_verified_no_repeated_wait_or_unverified_finish(self):
        self.poll(0)
        self.poll(60, work("waiting", actor="Organizer", detail="Confirm date"))
        self.assertIn("Organizer · Confirm date", self.consume())
        self.poll(360, work("waiting", actor="Organizer", detail="Confirm date"))
        self.assertEqual([], self.ledger.messages())
        self.poll(440, work("waiting", detail="Verification pending"))
        self.assertNotIn("Finished", self.consume())
        self.poll(600, work("decision"))
        self.assertIn("Needs you", self.consume())

    def test_rollback_of_export_and_cursor_is_atomic(self):
        with patch.object(self.ledger, "_export", side_effect=RuntimeError):
            with self.assertRaises(RuntimeError):
                self.poll(0, work())
        self.assertEqual([], self.ledger.messages())
        self.poll(1, work())
        self.assertIn("Started", self.consume())

    def test_expired_or_withdrawn_evidence_never_reappears_as_running(self):
        self.poll(0, work(expires_ms=(T+45)*1000))
        parent, answer = self.ledger.messages()
        with patch("v2.compat.v1_runtime.ledger.time.time", return_value=T+46):
            self.assertEqual(self.ledger.messages(), [])
        self.poll(60, work("blocked", actor="Agent", detail="Repair needed"))
        self.ledger.acknowledge(answer["id"], dict(outcome="delivered", outboxJobId="late",
                                                  parentPublicMessageId=parent["publicMessageId"]))
        self.assertIn("Blocked", self.consume())

    def test_binding_downgrade_and_footer_opt_out(self):
        self.poll(0, work())
        self.ledger.work_notices = False
        self.assertEqual(self.ledger.messages(), [])
        watch.observe(self.worker, page() | {"rows":None}, T+1)
        self.ledger.work_notices = True
        self.assertEqual(self.ledger.messages(), [])

    def test_uncertain_delivery_blocks_duplicate(self):
        self.poll(0, work())
        parent, answer = self.ledger.messages()
        self.ledger.acknowledge(answer["id"], dict(outcome="uncertain",
                                                  parentPublicMessageId=parent["publicMessageId"]))
        self.poll(360, work())
        with self.ledger.connect() as db:
            self.assertEqual(db.execute("SELECT outcome FROM exports").fetchall(), [("uncertain",)])

    def test_definitely_unsent_transition_returns_and_spacing_uses_delivery_time(self):
        from datetime import datetime, timezone
        self.poll(0)
        block = work("blocked", detail="Import failed")
        self.poll(60, block)
        first = self.ledger.messages()[1]["id"]
        self.poll(365, block)
        self.assertNotEqual(first, self.ledger.messages()[1]["id"])
        self.assertIn("Blocked", self.consume())
        done = work("verified", progress_ms=(T+381)*1000, result="Fixed")
        self.poll(401, done)
        parent, reply = self.ledger.messages()
        self.ledger.acknowledge(reply["id"], dict(outcome="failed",parentPublicMessageId=parent["publicMessageId"]))
        self.poll(461, done)
        self.assertIn("Fixed", self.consume())
        self.poll(521, work())
        parent, reply = self.ledger.messages()
        at = datetime.fromtimestamp(T+820, timezone.utc).isoformat()
        self.ledger.acknowledge(reply["id"], dict(outcome="delivered", outboxJobId="receipt",
            deliveredAt=at, connectorMessageIds=["part"], parentPublicMessageId=parent["publicMessageId"]))
        self.poll(821, work())
        self.assertEqual(self.ledger.messages(), [])
        self.poll(1120, work())
        self.assertIn("Still working", self.consume())

    def test_expired_uncertain_never_replays_or_locks_another_transition(self):
        self.poll(0, work(expires_ms=(T+20)*1000))
        parent, reply = self.ledger.messages()
        self.ledger.acknowledge(reply["id"], dict(outcome="uncertain", parentPublicMessageId=parent["publicMessageId"]))
        with patch("time.time", return_value=T+370):
            self.poll(370, work())
            self.assertEqual(self.ledger.messages(), [])
            self.poll(430, work("blocked", detail="File missing"))
            self.assertIn("File missing", self.consume())
            self.poll(500, work("verified", progress_ms=(T+481)*1000, result="Success"))
            self.assertIn("Success", self.consume())

    def test_admission_checks_exact_current_state_and_holds_an_unacknowledged_send(self):
        from types import SimpleNamespace
        from v2.compat.v1_runtime.work_delivery import admit
        self.worker.work_notices = True
        self.worker.deep_heartbeat = True
        b = SimpleNamespace(ledger=self.ledger, worker=self.worker, state="enabled",
                            config=SCOPE | dict(owner_only_verified=True, progress_updates=True))
        self.poll(0, work())
        parent, reply = self.ledger.messages()
        req = dict(thread=SCOPE["public_thread_id"], parent=parent["id"], export=reply["id"],
                   deadline=reply["workDeadlineMs"])
        with patch("time.time", return_value=T+10), patch.object(self.worker, "call") as call:
            call.return_value = page(work())
            self.assertFalse(admit(b, req | dict(export="wrong")))
            self.assertFalse(admit(b, req | dict(deadline=req["deadline"]+1)))
            self.assertTrue(admit(b, req))
            call.return_value = page(work("waiting", detail="Permission needed"))
            self.assertFalse(admit(b, req))
            call.return_value = page(work())
            b.config["participants"] = ["member"]
            self.assertFalse(admit(b, req))
        self.poll(301, work())
        self.assertEqual(self.ledger.messages(), [])

    def test_job_without_provider_id_and_omissions_do_not_release_fence(self):
        self.poll(0, work())
        parent, reply = self.ledger.messages()
        record = dict(outcome="delivered", outboxJobId="job",
                      deliveredAt=datetime.fromtimestamp(T+299, timezone.utc).isoformat(),
                      parentPublicMessageId=parent["publicMessageId"])
        self.ledger.acknowledge(reply["id"], record)
        self.poll(300)
        watch.observe(self.worker, page() | {"rows":None}, T+310)
        with patch("time.time", return_value=T+351):
            self.poll(351, work())
            self.assertEqual([], self.ledger.messages())
            self.ledger.acknowledge(reply["id"], record | dict(connectorMessageIds=["proof"]))
            self.poll(599, work())
            self.assertIn("Still working",self.consume())

    def test_binding_clock_cannot_rewind_on_late_receipt(self):
        self.poll(0, work(expires_ms=(T+45)*1000))
        parent, reply = self.ledger.messages()
        self.poll(200, work("blocked", detail="Import failed"))
        self.consume()
        self.ledger.acknowledge(reply["id"], dict(outcome="delivered", outboxJobId="job",
            deliveredAt=datetime.fromtimestamp(T+40,timezone.utc).isoformat(), connectorMessageIds=["part"],
            parentPublicMessageId=parent["publicMessageId"]))
        with self.ledger.connect() as db:
            self.assertEqual(float(db.execute("SELECT value FROM ledger_meta WHERE key='work_delivered'").fetchone()[0]), T+200)

    def test_detached_coordinator_uses_expiring_guard_even_without_a_task(self):
        from types import SimpleNamespace
        from v2.compat.v1_runtime.work_delivery import admit
        self.worker.work_notices = self.worker.deep_heartbeat = True
        b = SimpleNamespace(ledger=self.ledger, worker=self.worker, state="enabled",
                            config=SCOPE | dict(owner_only_verified=True, progress_updates=True))
        record = post(request_key=f"codex-coordinator-background-{T}-" + "a"*32)
        with patch("time.time", return_value=T+8), patch.object(self.worker,"call") as call:
            self.ledger.enqueue_post(record)
            parent, reply = self.ledger.messages()
            self.assertEqual(parent["timerSourceId"], "work-status")
            req = dict(thread=SCOPE["public_thread_id"], parent=parent["id"], export=reply["id"],
                       deadline=reply["workDeadlineMs"])
            call.return_value = page()
            self.assertTrue(admit(b, req))
            call.return_value = page() | {"rows":None}
            self.assertFalse(admit(b, req))
        with patch("time.time", return_value=T+301):
            self.assertEqual([], self.ledger.messages())

    def test_confirmed_while_disabled_survives_absent_page(self):
        self.poll(0, work())
        parent, reply = self.ledger.messages()
        watch.observe(self.worker, page() | {"rows":None}, T+10)
        self.ledger.acknowledge(reply["id"], dict(outcome="delivered", outboxJobId="job",
            deliveredAt=datetime.fromtimestamp(T+5,timezone.utc).isoformat(), connectorMessageIds=["part"],
            parentPublicMessageId=parent["publicMessageId"]))
        self.poll(70,work())
        self.poll(90)
        self.poll(100,work())
        self.assertEqual(self.ledger.messages(), [])
        self.poll(305,work())
        self.assertIn("Still working",self.consume())
