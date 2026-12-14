"""Exercise the reconciliation CLI across separate, concurrent processes."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

TOOL = Path(__file__).resolve().parents[1] / "goal_reconcile_fixture.py"


def fact(goal="sample-goal", event=None, **changes):
    event = event or ("completed-1" if goal == "sample-goal" else f"completed-{goal}")
    return dict(
        dict(owner="fixture-owner", goal=goal, conversation=f"thread-{goal}",
             version=1, goal_status="active", observed_ms=1000, readable=True,
             source={"id": event, "kind": "task.completed", "actor": "agent",
                     "evidence": "receipt-1"},
             last_progress_ms=950, next_action="measure-sample",
             approved_action="measure-sample", quota_current_and_available=True),
        **changes,
    )


class GoalReconcileFixture(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.database = self.directory / "fixture.sqlite3"
        self.facts = self.directory / "facts.json"
        self.call("init")

    def call(self, *args, check=True, database=None):
        completed = subprocess.run(
            [sys.executable, "-I", "-S", "-B", str(TOOL), "--db",
             str(database or self.database), *args],
            text=True, capture_output=True, check=check, timeout=15,
        )
        return json.loads(completed.stdout) if completed.stdout else completed

    def scan(self, *args, now="1050"):
        return self.call("reconcile", "--facts", str(self.facts), "--now-ms", now,
                         "--max-age-ms", "120", *args)

    def publish(self, *facts):
        self.facts.write_text(json.dumps(facts))

    def test_report_only_completion_is_immutable_across_sweep_and_restart(self):
        self.call("set-fixture-dispatch", "on")
        self.publish(fact())
        first = self.scan("--event", "completed-1")
        self.assertEqual(first["completion_reports_recorded"], ["completed-1"])
        self.assertEqual(first["fixture_jobs_enqueued"], [])
        self.assertEqual(self.scan(now="1060")["completion_reports_recorded"], [])
        self.publish(fact(event="completed-2", version=2, next_action="measure-second-sample"))
        with ThreadPoolExecutor(max_workers=2) as executor:
            results = list(executor.map(
                lambda args: self.scan(*args, now="1070"), [(), ("--event", "completed-2")],
            ))
        self.assertEqual(sum(len(item["completion_reports_recorded"]) for item in results), 1)
        stored = self.call("inspect")
        self.assertEqual(len(stored["recommendations"]), 1)
        self.assertEqual(stored["completion_reports"][0], first["recommendations"][0])
        self.assertEqual(stored["completion_reports"][1]["action"], "measure-second-sample")
        self.assertEqual(stored["fixture_jobs"], [])

    def test_completed_task_with_wait_or_pause_records_no_runnable_action(self):
        self.call("set-fixture-dispatch", "on")
        self.publish(
            fact("waiting", wait={"party": "reviewer", "condition": "Verify source evidence"}),
            fact("paused", goal_status="paused"),
        )
        self.scan()
        self.assertEqual(self.scan()["completion_reports_recorded"], [])
        stored = self.call("inspect")
        self.assertEqual(
            [(item["state"], item["action"], item["source"]["evidence"])
             for item in stored["completion_reports"]],
            [("paused", None, "receipt-1"), ("waiting", None, "receipt-1")],
        )
        self.assertEqual(stored["fixture_jobs"], [])

    def test_completion_cannot_move_across_goal_or_reenqueue_after_schema_upgrade(self):
        self.call("set-fixture-dispatch", "on")
        self.publish(fact())
        self.scan("--dispatch-fixture")
        # Older fixtures already contain a claim and a current recommendation.
        with sqlite3.connect(self.database) as connection:
            connection.execute("DROP TABLE completion_recommendation")
        upgraded = self.scan("--dispatch-fixture")
        self.assertEqual(upgraded["completion_reports_recorded"], ["completed-1"])
        self.assertEqual(upgraded["fixture_jobs_enqueued"], [])
        self.publish(fact("other-goal", event="completed-1"))
        conflict = self.call("reconcile", "--facts", str(self.facts), "--now-ms", "1050",
                             "--max-age-ms", "120", check=False)
        self.assertNotEqual(conflict.returncode, 0)
        self.assertIn("cannot move to another goal", conflict.stderr)
        stored = self.call("inspect")
        self.assertEqual(len(stored["completion_reports"]), 1)
        self.assertEqual(len(stored["recommendations"]), 1)
        self.assertEqual(len(stored["fixture_jobs"]), 1)

    def test_completion_and_sweep_persist_one_recommendation_and_one_job(self):
        self.publish(fact())
        report = self.scan("--event", "completed-1", "--dispatch-fixture")
        self.assertEqual(report["fixture_jobs_enqueued"], [])
        item = report["recommendations"][0]
        self.assertEqual((item["state"], item["progress_age_ms"]), ("eligible", 100))
        self.assertEqual(item["source"]["actor"], "agent")
        self.assertEqual(item["source"]["evidence"], "receipt-1")
        self.call("set-fixture-dispatch", "on")
        with ThreadPoolExecutor(max_workers=4) as executor:
            scans = list(executor.map(
                lambda mode: self.scan("--dispatch-fixture", *mode),
                [("--event", "completed-1"), (), (), ("--event", "completed-1")],
            ))
        self.assertEqual(sum(len(scan["fixture_jobs_enqueued"]) for scan in scans), 1)
        self.assertEqual(self.scan("--dispatch-fixture")["fixture_jobs_enqueued"], [])
        persisted = self.call("inspect")
        self.assertEqual(len(persisted["recommendations"]), 1)
        self.assertEqual(len(persisted["fixture_jobs"]), 1)
        self.assertEqual(persisted["fixture_jobs"][0]["source_event"], "completed-1")
        run = ("run-fixture-job", "--owner", "fixture-owner", "--goal", "sample-goal",
               "--event", "completed-1")
        self.call("set-fixture-dispatch", "off")
        self.assertEqual(self.call(*run)["status"], "held")
        self.call("set-fixture-dispatch", "on")
        with ThreadPoolExecutor(max_workers=2) as executor:
            results = list(executor.map(lambda _: self.call(*run), range(2)))
        self.assertEqual(results[0], results[1])
        self.assertEqual(results[0]["status"], "completed")
        self.assertEqual(len(results[0]["fixture_receipt"]), 64)
        self.assertEqual(self.scan("--dispatch-fixture")["fixture_jobs_enqueued"], [])

    def test_failed_attempt_uses_one_distinct_alternate_then_waits(self):
        self.call("set-fixture-dispatch", "on")
        self.publish(fact())
        self.assertEqual(self.scan("--dispatch-fixture")["fixture_jobs_enqueued"], ["completed-1"])
        failure = fact(
            event="failed-2", version=2, open_task=True,
            source={"id": "failed-2", "kind": "run.failed", "actor": "system", "evidence": "run-1"},
            failure={"attempt": 1, "action": "measure-sample", "alternate": "check-fixture-input"},
            fixture_outcome={"source_event": "completed-1", "state": "failed"},
            approved_action="check-fixture-input",
        )
        self.publish(failure)
        self.assertEqual(self.scan("--dispatch-fixture")["fixture_jobs_enqueued"], ["failed-2"])
        self.assertEqual(self.scan("--dispatch-fixture")["fixture_jobs_enqueued"], [])
        exhausted = dict(failure, version=3, source=dict(failure["source"], id="failed-3"),
                         failure={"attempt": 2, "reason": "Fixture input missing", "party": "operator"},
                         fixture_outcome={"source_event": "failed-2", "state": "failed"})
        self.publish(exhausted)
        report = self.scan("--dispatch-fixture")
        self.assertEqual(report["fixture_jobs_enqueued"], [])
        self.assertEqual(report["recommendations"][0]["party"], "operator")
        self.assertEqual(report["recommendations"][0]["state"], "waiting")

    def test_paused_responsive_human_gate_and_unreadable_never_dispatch(self):
        self.call("set-fixture-dispatch", "on")
        self.publish(
            fact("paused", goal_status="paused"),
            fact("responsive", goal_status="responsive"),
            fact("decision", material_decision="Release requires approval"),
            fact("waiting", wait={"party": "reviewer", "condition": "Evidence review"}),
            fact("unreadable", readable=False),
            fact("stale", observed_ms=0),
            fact("running", running=True, run_receipt="run-1"),
            fact("missing-receipt", running=True),
        )
        report = self.scan("--dispatch-fixture", "--slots", "10")
        self.assertEqual(report["fixture_jobs_enqueued"], [])
        states = {item["goal"]: item["state"] for item in report["recommendations"]}
        self.assertEqual(states, {
            "paused": "paused", "responsive": "responsive",
            "decision": "needs_owner_decision", "waiting": "waiting", "unreadable": "unknown",
            "stale": "unknown", "running": "running", "missing-receipt": "unknown",
        })

    def test_blocker_change_clears_a_wait_but_kill_switch_holds_dispatch(self):
        self.publish(fact(wait={"party": "reviewer", "condition": "Await receipt"}))
        self.assertEqual(self.scan()["recommendations"][0]["state"], "waiting")
        resolved = fact(
            version=2, source={"id": "blocker-2", "kind": "blocker.changed",
                               "actor": "agent", "evidence": "receipt-2"},
        )
        self.call("set-fixture-dispatch", "on")
        self.call("set-fixture-dispatch", "off")
        self.publish(resolved)
        report = self.scan("--event", "blocker-2", "--dispatch-fixture")
        self.assertEqual(report["recommendations"][0]["state"], "eligible")
        self.assertEqual(report["fixture_jobs_enqueued"], [])
        self.assertEqual(self.call("inspect")["fixture_jobs"], [])

    def test_stale_replay_version_conflict_and_scope_are_rejected(self):
        self.publish(fact(version=2, wait={"party": "reviewer", "condition": "Await receipt"}))
        self.scan()
        self.publish(fact())
        report = self.scan("--dispatch-fixture")
        self.assertEqual(report["recommendations"][0]["state"], "waiting")
        self.publish(fact(version=2))
        failure = self.call("reconcile", "--facts", str(self.facts), "--now-ms", "1050",
                            "--max-age-ms", "120", check=False)
        self.assertNotEqual(failure.returncode, 0)
        self.assertIn("cannot change its facts", failure.stderr)
        unrelated = self.directory / "unrelated.sqlite3"
        with sqlite3.connect(unrelated) as connection:
            connection.execute("CREATE TABLE unrelated (id INTEGER)")
        failure = self.call("inspect", database=unrelated, check=False)
        self.assertNotEqual(failure.returncode, 0)
        self.assertIn("not a goal reconciliation fixture", failure.stderr)

    def test_quota_authorization_and_thread_concurrency_limit_admissions(self):
        self.call("set-fixture-dispatch", "on")
        self.publish(
            fact("a-eligible", conversation="shared-thread"),
            fact("b-same-thread", conversation="shared-thread"),
            fact("c-other-thread"),
            fact("d-no-quota", quota_current_and_available=False),
            fact("e-no-approval", approved_action=None),
        )
        self.scan("--dispatch-fixture", "--slots", "2")
        self.assertEqual([job["goal"] for job in self.call("inspect")["fixture_jobs"]],
                         ["a-eligible", "c-other-thread"])


if __name__ == "__main__":
    unittest.main()
