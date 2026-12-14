"""Reconcile synthetic goal facts and enqueue at most one fixture job per event.

The CLI only opens its own fixture database. It cannot admit Core runs or change
goals. A real integration must take facts and dispatch authorization from Core.
"""
import argparse
from contextlib import closing
import hashlib
import json
from pathlib import Path
import sqlite3

APPLICATION_ID = 0x4F474631
COMPLETION_SCHEMA = """
CREATE TABLE IF NOT EXISTS completion_recommendation (
    owner TEXT NOT NULL, goal TEXT NOT NULL, source_event TEXT NOT NULL,
    report TEXT NOT NULL, PRIMARY KEY(owner, source_event)
) STRICT
"""
SCHEMA = """
CREATE TABLE latest_recommendation (
    owner TEXT NOT NULL, goal TEXT NOT NULL, version INTEGER NOT NULL,
    checked_ms INTEGER NOT NULL, fact_hash TEXT NOT NULL, report TEXT NOT NULL,
    PRIMARY KEY(owner, goal)
) STRICT;
CREATE TABLE fixture_job (
    owner TEXT NOT NULL, goal TEXT NOT NULL, conversation TEXT NOT NULL,
    source_event TEXT NOT NULL, action TEXT NOT NULL, state TEXT NOT NULL,
    retry_of TEXT, run_receipt TEXT,
    PRIMARY KEY(owner, goal, source_event), UNIQUE(owner, goal, action),
    UNIQUE(owner, goal, retry_of)
) STRICT;
CREATE UNIQUE INDEX fixture_one_open_job ON fixture_job(owner, goal) WHERE state='queued';
CREATE UNIQUE INDEX fixture_one_open_thread ON fixture_job(owner, conversation) WHERE state='queued';
CREATE TABLE fixture_policy (enabled INTEGER NOT NULL CHECK(enabled IN (0, 1))) STRICT;
INSERT INTO fixture_policy VALUES (0);
"""
CLOSED = ("done", "cancelled", "failed")
TRIGGERS = ("task.completed", "run.failed", "blocker.changed")


def result(state, rationale, *, action=None, party=None, receipt=None):
    return dict(state=state, rationale=rationale, action=action, party=party, receipt=receipt)


def evidenced_source(fact):
    source = fact.get("source")
    if isinstance(source, dict) and all(
        isinstance(source.get(key), str) and source[key].strip()
        for key in ("id", "kind", "actor", "evidence")
    ):
        return source
    return None


def select(fact, now_ms, max_age_ms):
    """The event path and the sweep use identical current-fact rules."""
    status = fact.get("goal_status")
    if status in ("paused", "responsive"):
        return result(status, "The goal is intentionally waiting for a trigger.")
    if status in CLOSED:
        return result("closed", "The goal has a terminal status.")
    seen_ms = fact.get("observed_ms")
    if (status != "active" or not fact.get("readable") or type(seen_ms) is not int
            or not 0 <= now_ms - seen_ms <= max_age_ms):
        return result("unknown", "Current goal facts are unavailable or stale.")
    if evidenced_source(fact) is None:
        return result("unknown", "A source event, actor, and evidence are required.")
    if fact.get("material_decision"):
        return result("needs_owner_decision", fact["material_decision"], party="owner")
    if fact.get("running"):
        if not fact.get("run_receipt"):
            return result("unknown", "Current work has no verified run receipt.")
        return result("running", "An existing run owns the next step.",
                      receipt=fact["run_receipt"])
    wait = fact.get("wait")
    if wait:
        if not (wait.get("party") and wait.get("condition")):
            return result("unknown", "The waiting party or condition is unavailable.")
        return result("waiting", wait["condition"], party=wait["party"])
    failure = fact.get("failure")
    if failure:
        action = failure.get("alternate")
        if (failure.get("attempt") == 1 and failure.get("action") and action
                and action != failure["action"]):
            return result("eligible", "The first attempt failed. Use the reviewed alternate.",
                          action=action)
        return result("waiting", failure.get("reason") or "No verified alternate remains.",
                      party=failure.get("party") or "task operator")
    if fact.get("open_task"):
        return result("unknown", "An existing task has no verified runtime or wait state.")
    if fact.get("next_action"):
        return result("eligible", "The goal has an evidenced next action and no open task.",
                      action=fact["next_action"])
    return result("unknown", "There is no sufficiently evidenced next action.")


def open_fixture(path):
    database = sqlite3.connect(path.resolve().as_uri() + "?mode=rw", uri=True, timeout=10)
    if database.execute("PRAGMA application_id").fetchone()[0] != APPLICATION_ID:
        database.close()
        raise ValueError("This database is not a goal reconciliation fixture.")
    # Older fixture databases have recommendations and claims without history.
    database.execute(COMPLETION_SCHEMA)
    return database


def init_fixture(path):
    path.touch(mode=0o600, exist_ok=False)
    with closing(sqlite3.connect(path)) as database:
        database.executescript(SCHEMA)
        database.execute(COMPLETION_SCHEMA)
        database.execute(f"PRAGMA application_id={APPLICATION_ID}")
        database.commit()


def identity(fact):
    values = tuple(fact[k] for k in ("owner", "goal", "conversation"))
    if not all(isinstance(value, str) and value for value in values):
        raise ValueError("A fixture fact needs an owner, goal, and conversation.")
    if type(fact["version"]) is not int or fact["version"] < 1:
        raise ValueError("A fixture fact needs a positive version.")
    return values


def applicable_facts(facts, event):
    """Only operate on the latest fact per goal, never on a historical prompt."""
    latest = {}
    for fact in facts:
        owner, goal, _ = identity(fact)
        key = (owner, goal)
        prior = latest.get(key)
        if prior and fact["version"] == prior["version"] and fact != prior:
            raise ValueError("Conflicting facts share a goal version.")
        if not prior or fact["version"] > prior["version"]:
            latest[key] = fact
    return (fact for _, fact in sorted(latest.items())
            if event is None or (evidenced_source(fact) or {}).get("id") == event)


def observe_outcome(database, fact):
    outcome = fact.get("fixture_outcome")
    if outcome is None:
        return
    event_for_outcome = {"failed": "run.failed", "completed": "task.completed"}
    if event_for_outcome.get(outcome["state"]) != (fact.get("source") or {}).get("kind"):
        raise ValueError("A fixture outcome needs its matching terminal event.")
    database.execute(
        """UPDATE fixture_job SET state=? WHERE owner=? AND goal=? AND conversation=?
           AND source_event=? AND state='queued'""",
        (outcome["state"], *identity(fact), outcome["source_event"]),
    )


def persist(database, fact, now_ms, max_age_ms):
    owner, goal, conversation = identity(fact)
    version = fact["version"]
    fact_hash = hashlib.sha256(json.dumps(fact, sort_keys=True).encode()).hexdigest()
    current = database.execute(
        """SELECT version, checked_ms, fact_hash, report FROM latest_recommendation
           WHERE owner=? AND goal=?""", (owner, goal),
    ).fetchone()
    if current and (current[0] > version or current[1] > now_ms):
        return json.loads(current[3]), False
    if current and current[0] == version and current[2] != fact_hash:
        raise ValueError("A persisted goal version cannot change its facts.")
    report = select(fact, now_ms, max_age_ms)
    progress_ms = fact.get("last_progress_ms")
    age_ms = now_ms - progress_ms if type(progress_ms) is int and progress_ms <= now_ms else None
    report.update(owner=owner, goal=goal, conversation=conversation,
                  source=evidenced_source(fact), checked_ms=now_ms, progress_age_ms=age_ms)
    database.execute(
        """INSERT INTO latest_recommendation VALUES (?, ?, ?, ?, ?, ?)
           ON CONFLICT(owner, goal) DO UPDATE SET version=excluded.version,
             checked_ms=excluded.checked_ms, fact_hash=excluded.fact_hash, report=excluded.report""",
        (owner, goal, version, now_ms, fact_hash, json.dumps(report, sort_keys=True)),
    )
    return report, True


def record_completion(database, report):
    """Keep the original report when an evidenced completion is replayed."""
    source = report["source"]
    if source is None or source["kind"] != "task.completed":
        return False
    added = database.execute(
        """INSERT INTO completion_recommendation VALUES (?, ?, ?, ?)
           ON CONFLICT(owner, source_event) DO NOTHING""",
        (report["owner"], report["goal"], source["id"], json.dumps(report, sort_keys=True)),
    ).rowcount == 1
    if not added:
        (goal,) = database.execute(
            """SELECT goal FROM completion_recommendation
               WHERE owner=? AND source_event=?""", (report["owner"], source["id"]),
        ).fetchone()
        if goal != report["goal"]:
            raise ValueError("A completion event cannot move to another goal.")
    return added


def enqueue(database, fact, report, slots):
    action = report["action"]
    if report["state"] != "eligible" or fact.get("approved_action") != action:
        return False
    if fact["source"]["kind"] not in TRIGGERS:
        return False
    if fact.get("quota_current_and_available") is not True:
        return False
    open_jobs = database.execute(
        "SELECT count(*) FROM fixture_job WHERE owner=? AND state='queued'",
        (fact["owner"],),
    ).fetchone()[0]
    if open_jobs >= slots:
        return False
    retry_of = None
    if fact.get("failure"):
        outcome = fact.get("fixture_outcome") or {}
        retry_of = outcome.get("source_event")
        # A retry needs an exact failed first job. A caller cannot turn a
        # failed retry into another first attempt by changing its facts.
        original = database.execute(
            """SELECT 1 FROM fixture_job WHERE owner=? AND goal=? AND conversation=?
               AND source_event=? AND action=? AND state='failed' AND retry_of IS NULL""",
            (*identity(fact), retry_of, fact["failure"]["action"]),
        ).fetchone()
        if original is None:
            return False
    return database.execute(
        """INSERT INTO fixture_job VALUES (?, ?, ?, ?, ?, 'queued', ?, NULL)
           ON CONFLICT DO NOTHING""",
        (*identity(fact), fact["source"]["id"], action, retry_of),
    ).rowcount == 1


def reconcile(database, facts, event, now_ms, max_age_ms, dispatch, slots):
    reports, recorded, enqueued = [], [], []
    # The kill switch read, current-fact projection and queue claim are atomic.
    with database:
        database.execute("BEGIN IMMEDIATE")
        enabled = database.execute("SELECT enabled FROM fixture_policy").fetchone()[0]
        for fact in applicable_facts(facts, event):
            report, applied = persist(database, fact, now_ms, max_age_ms)
            reports.append(report)
            if applied and record_completion(database, report):
                recorded.append(report["source"]["id"])
            if applied and report["state"] != "unknown":
                observe_outcome(database, fact)
            if applied and enabled and dispatch and enqueue(database, fact, report, slots):
                enqueued.append(fact["source"]["id"])
    return {"recommendations": reports, "completion_reports_recorded": recorded,
            "fixture_jobs_enqueued": enqueued}


def run_fixture_job(database, owner, goal, event):
    """Execute a deterministic fixture action within the claim transaction."""
    with database:
        database.execute("BEGIN IMMEDIATE")
        key = (owner, goal, event)
        job = database.execute(
            """SELECT state, run_receipt, action FROM fixture_job
               WHERE owner=? AND goal=? AND source_event=?""", key,
        ).fetchone()
        if job is None:
            return {"status": "missing", "fixture_receipt": None}
        state, receipt, action = job
        if state != "queued":
            return {"status": state, "fixture_receipt": receipt}
        enabled = database.execute("SELECT enabled FROM fixture_policy").fetchone()[0]
        current = database.execute(
            "SELECT report FROM latest_recommendation WHERE owner=? AND goal=?", (owner, goal),
        ).fetchone()
        report = json.loads(current[0])
        if (not enabled or report["state"] != "eligible" or report["source"]["id"] != event
                or report["action"] != action):
            return {"status": "held", "fixture_receipt": None}
        receipt = hashlib.sha256(json.dumps((*key, action)).encode()).hexdigest()
        database.execute(
            """UPDATE fixture_job SET state='completed', run_receipt=?
               WHERE owner=? AND goal=? AND source_event=?""", (receipt, *key),
        )
        return {"status": "completed", "fixture_receipt": receipt}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--db", type=Path, required=True)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("init")
    policy = commands.add_parser("set-fixture-dispatch")
    policy.add_argument("state", choices=("on", "off"))
    commands.add_parser("inspect")
    run = commands.add_parser("run-fixture-job")
    for field in ("owner", "goal", "event"):
        run.add_argument("--" + field, required=True)
    scan = commands.add_parser("reconcile")
    scan.add_argument("--facts", type=Path, required=True)
    scan.add_argument("--event", help="Limit to this event. Omit for a sweep.")
    scan.add_argument("--now-ms", type=int, required=True)
    scan.add_argument("--max-age-ms", type=int, required=True)
    scan.add_argument("--dispatch-fixture", action="store_true")
    scan.add_argument("--slots", type=int, default=1)
    args = parser.parse_args()
    if args.command == "init":
        init_fixture(args.db)
        return
    with closing(open_fixture(args.db)) as database:
        if args.command == "set-fixture-dispatch":
            with database:
                database.execute("UPDATE fixture_policy SET enabled=?", (args.state == "on",))
            return
        if args.command == "inspect":
            database.row_factory = sqlite3.Row
            print(json.dumps({
                "recommendations": [json.loads(row[0]) for row in database.execute(
                    "SELECT report FROM latest_recommendation ORDER BY owner, goal"
                )],
                "completion_reports": [json.loads(row[0]) for row in database.execute(
                    "SELECT report FROM completion_recommendation ORDER BY owner, goal, source_event"
                )],
                "fixture_jobs": [dict(row) for row in database.execute(
                    "SELECT * FROM fixture_job ORDER BY owner, goal, source_event"
                )],
            }, sort_keys=True))
            return
        if args.command == "run-fixture-job":
            print(json.dumps(run_fixture_job(database, args.owner, args.goal, args.event),
                             sort_keys=True))
            return
        if args.now_ms < 0 or args.max_age_ms < 1 or args.slots < 0:
            parser.error("Use a nonnegative clock and slot count and a positive freshness window.")
        facts = json.loads(args.facts.read_text())
        print(json.dumps(reconcile(database, facts, args.event, args.now_ms, args.max_age_ms,
                                   args.dispatch_fixture, args.slots), sort_keys=True))


if __name__ == "__main__":
    main()
