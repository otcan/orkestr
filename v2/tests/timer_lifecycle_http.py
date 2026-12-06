"""Natural-time ordinary durable timer process acceptance; synthetic state only."""
import hashlib
import json
import os
import select
import signal
import sqlite3
import subprocess
import sys
import time
from pathlib import Path
import owned_execution_http as ordinary


class TimerCase(ordinary.Case):
    def configure(self, conversation):
        self.conversation = conversation
        self.path = f"/api/v2/conversations/{conversation}"
        self.machine = "a1" * 32
        browser = "b2" * 32
        self.cookie = f"orkestr_v2_session={browser}"
        self.csrf = hashlib.sha256(f"orkestr-v2-browser-csrf-v1:{browser}".encode()).hexdigest()
        self.token_file = self.root / "machine.token"
        self.token_file.write_text(self.machine)
        self.token_file.chmod(0o600)
        config = self.root / "timer.json"
        config.write_text(json.dumps({"schema_version": 1, "machine_token_file": str(self.token_file)}))
        config.chmod(0o600)

    def start(self):
        environment = {"PATH": "/usr/local/bin:/usr/bin:/bin",
                       "ORKESTR_V2_HOME": str(self.home),
                       "ORKESTR_V2_BIND": f"127.0.0.1:{self.port}",
                       "ORKESTR_V2_ORIGIN": self.origin,
                       "ORKESTR_V2_BOOTSTRAP_TOKEN": self.bootstrap,
                       "ORKESTR_V2_TIMER_CONFIG": str(self.root / "timer.json"),
                       "TOKIO_WORKER_THREADS": "2"}
        self.process = subprocess.Popen([str(ordinary.binary)], env=environment,
                                        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        expected = (f"orkestr-v2-server schema=1 home={self.home} "
                    f"bind=127.0.0.1:{self.port} execution=").encode()
        self.logs = bytearray()
        self.wait_log(lambda: any(line.startswith(expected) and line.endswith(b" connections=none")
                                  for line in self.logs.split(b"\n")[:-1]),
                      "exact timer child listener readiness")

    def wait_log(self, predicate, description):
        def observed():
            if self.process.poll() is not None:
                raise AssertionError("timer server exited: " + self.process.stderr.read(16384))
            if select.select([self.process.stderr], [], [], 0.05)[0]:
                self.logs.extend(os.read(self.process.stderr.fileno(), 8192))
            return predicate()
        ordinary.wait_for(observed, description)

    def stop_server(self, *, timeout=6, retirement_refused=False):
        process = self.process
        process.send_signal(signal.SIGTERM)
        process.wait(timeout=timeout)
        self.logs.extend(process.stderr.read().encode())
        process.stderr.close()
        self.process = None
        if retirement_refused:
            assert process.returncode == 1, self.logs.decode()
            # The queued diagnostic may still be pending when the process exits.
            assert b'Error: "timer supervisor retirement failed"' in self.logs, self.logs.decode()
        else:
            assert process.returncode == 0, self.logs.decode()

    @property
    def database(self):
        return self.home / "core.sqlite3"

    def timer(self, namespace, *, browser=False):
        assert self.process.poll() is None, "authority loss stopped the ordinary server"
        auth = None if browser else {"Authorization": f"Bearer {self.machine}"}
        code, result, _ = self.request(f"/api/v2/timers/{namespace}", browser=browser, extra=auth)
        assert code == 200
        return result

    def arm(self, namespace):
        code, result, _ = self.request(f"/api/v2/timers/{namespace}/enable", "POST", {
            "expected_revision": 1, "request_key": namespace, "conversation_id": self.conversation,
            "text": "Synthetic scheduled owner input",
        })
        assert code == 200 and result["controller_armed"]

    def rows(self, sql):
        with sqlite3.connect(f"file:{self.database}?mode=ro", uri=True) as db:
            return db.execute(sql).fetchall()

    def update_row(self, sql, args=(), *, suspend=False):
        with sqlite3.connect(self.database) as db:
            db.execute("BEGIN IMMEDIATE")
            if suspend:
                # The child cannot hold SQLite's writer lock when suspended.
                self.process.send_signal(signal.SIGSTOP)
                _, status = os.waitpid(self.process.pid, os.WUNTRACED)
                assert os.WIFSTOPPED(status)
            assert db.execute(sql, args).rowcount == 1

    def expire_supervisor(self, *, suspend=False):
        self.update_row("UPDATE production_supervisors SET lease_deadline_ms=0 "
                        "WHERE namespace='orkestr:durable-timers'", suspend=suspend)

    def supervisor_generation(self):
        return self.rows("SELECT generation FROM production_supervisors "
                         "WHERE namespace='orkestr:durable-timers'")[0][0]

    def wait_for_heartbeat(self):
        deadline = self.lease_deadline()
        ordinary.wait_for(lambda: self.lease_deadline() > deadline,
                          "controller never heartbeated before the test fence")

    def lease_deadline(self):
        return self.rows("SELECT lease_deadline_ms FROM production_supervisors "
                         "WHERE namespace='orkestr:durable-timers'")[0][0]

    def make_due(self, namespace, *, suspend=False):
        self.update_row("UPDATE dormant_timers SET next_due_ms=1 "
                        "WHERE namespace=? AND state='enabled'", (namespace,), suspend=suspend)

    def intake_count(self):
        return self.rows("SELECT count(*) FROM dormant_timer_inputs")[0][0]


def expired_authority(case, namespace):
    case.start()
    case.arm(namespace)
    case.wait_for_heartbeat()
    original = case.process.pid
    generation = case.supervisor_generation()
    # Keep recovery blocked until a due occurrence has waited through backoff.
    case.token_file.write_text("ff" * 32)
    case.expire_supervisor()
    ordinary.wait_for(lambda: not case.timer(namespace)["controller_armed"],
                      "expired lease must disarm the controller")
    case.make_due(namespace)
    time.sleep(2)
    assert case.request("/api/v2/health", browser=False)[0] == 200
    assert case.supervisor_generation() == generation
    assert case.intake_count() == 0
    case.token_file.write_text(case.machine)
    ordinary.wait_for(lambda: case.timer(namespace)["state"] == "exhausted",
                      "same server must resume the due timer", seconds=12)
    assert case.process.pid == original
    assert case.supervisor_generation() == generation + 1
    assert case.intake_count() == 1
    case.stop_server()


def competing_authority(case, first, second):
    case.start()
    case.arm(first)
    case.arm(second)
    case.wait_for_heartbeat()
    successor = TimerCase()
    successor.home = case.home
    successor.configure(case.conversation)
    try:
        # Let the successor acquire the expired lease before the old task can retry.
        try:
            case.expire_supervisor(suspend=True)
            successor.start()
            generation = successor.supervisor_generation()
            successor.make_due(first, suspend=True)
        finally:
            case.process.send_signal(signal.SIGCONT)
        # With the current lease holder suspended, any intake would be from the
        # old controller. Keep the timer due across its first acquisition retry.
        ordinary.wait_for(lambda: not case.timer(first)["controller_armed"],
                          "fenced controller must disarm while the successor owns the lease")
        time.sleep(2)
        assert case.supervisor_generation() == generation
        assert case.intake_count() == 0
        successor.process.send_signal(signal.SIGCONT)
        ordinary.wait_for(lambda: successor.intake_count() == 1,
                          "only the current lease holder can fire")
        assert successor.timer(first)["controller_armed"]
        assert not case.timer(second)["controller_armed"]
        assert case.intake_count() == 1
        successor.stop_server()
        case.make_due(second)
        ordinary.wait_for(lambda: case.timer(second)["state"] == "exhausted",
                          "old server must resume after the successor retires", seconds=12)
        assert case.supervisor_generation() == generation + 1
        assert case.intake_count() == 2
        case.stop_server()
    finally:
        if successor.process is not None:
            successor.process.send_signal(signal.SIGCONT)
        successor.cleanup()


def refuse_pass_after_heartbeat(case, namespace):
    case.start()
    case.arm(namespace)
    case.wait_for_heartbeat()
    generation = case.supervisor_generation()
    deadline = case.lease_deadline()
    machine_hash = hashlib.sha256(case.machine.encode()).hexdigest()
    with sqlite3.connect(case.database) as db:
        # Heartbeat validates first. Revoke its session inside the successful
        # heartbeat transaction, so the very next pass sees Unauthorized.
        db.execute(f"""CREATE TRIGGER refuse_next_timer_pass
            AFTER UPDATE OF lease_deadline_ms ON production_supervisors
            WHEN OLD.namespace='orkestr:durable-timers'
              AND NEW.lease_deadline_ms>OLD.lease_deadline_ms
            BEGIN
                UPDATE auth_sessions SET expires_at=0 WHERE token_hash='{machine_hash}';
                UPDATE dormant_timers SET next_due_ms=1 WHERE namespace='{namespace}';
            END""")
    case.wait_log(lambda: b"authority lost on controller pass after 0s" in case.logs,
                  "a successful heartbeat must be followed by the refused pass")
    ordinary.wait_for(lambda: not case.timer(namespace, browser=True)["controller_armed"],
                      "refused pass must disarm timers")
    assert case.lease_deadline() > max(deadline, time.time() * 1000)
    assert case.supervisor_generation() == generation
    with sqlite3.connect(case.database) as db:
        db.execute("DROP TRIGGER refuse_next_timer_pass")
    return generation


def pass_authority_loss(case, namespace):
    generation = refuse_pass_after_heartbeat(case, namespace)
    pid = case.process.pid
    assert case.message()[0] == 202
    case.token_file.write_text("c3" * 32)
    time.sleep(2)  # includes the first retry with a valid replacement credential
    assert case.process.pid == pid and case.process.poll() is None
    assert not case.timer(namespace, browser=True)["controller_armed"]
    assert case.supervisor_generation() == generation and case.intake_count() == 0
    case.expire_supervisor()
    ordinary.wait_for(lambda: case.timer(namespace, browser=True)["state"] == "exhausted",
                      "same process must admit the due occurrence after takeover", seconds=12)
    assert case.process.pid == pid and case.supervisor_generation() == generation + 1
    case.wait_for_heartbeat()
    assert case.intake_count() == 1
    case.stop_server()


def shutdown_recovering(case, namespace):
    generation = refuse_pass_after_heartbeat(case, namespace)
    case.token_file.write_text("ff" * 32)
    machine_hash = hashlib.sha256(case.machine.encode()).hexdigest()
    case.update_row("UPDATE auth_sessions SET expires_at=unixepoch()+3600 WHERE token_hash=?",
                    (machine_hash,))
    case.stop_server()
    assert case.lease_deadline() == 0 and case.supervisor_generation() == generation
    case.token_file.write_text(case.machine)
    case.start()
    ordinary.wait_for(lambda: case.intake_count() == 1, "immediate restart admits due timer")
    assert case.supervisor_generation() == generation + 1
    case.stop_server()


def startup_busy(case, namespace):
    generation = refuse_pass_after_heartbeat(case, namespace)
    lease = case.lease_deadline()
    case.stop_server(retirement_refused=True)
    assert case.lease_deadline() == lease
    case.token_file.write_text("c3" * 32)
    case.start()
    assert case.message()[0] == 202
    assert not case.timer(namespace, browser=True)["controller_armed"]
    assert case.supervisor_generation() == generation and case.intake_count() == 0
    case.expire_supervisor()
    ordinary.wait_for(lambda: case.intake_count() == 1, "startup retry admits due timer")
    assert case.supervisor_generation() == generation + 1
    case.stop_server()


def shutdown_acquiring(case, namespace):
    generation = refuse_pass_after_heartbeat(case, namespace)
    case.expire_supervisor()
    case.token_file.write_text("c3" * 32)
    with sqlite3.connect(case.database) as db:
        db.execute("BEGIN IMMEDIATE")
        case.wait_log(lambda: b"timer supervisor lease acquisition retry" in case.logs,
                      "recovery must enter acquisition while the writer is held")
        time.sleep(0.25)  # Let the attempt reach SQLite before sending the signal.
        case.stop_server(timeout=2.5)
        assert case.supervisor_generation() == generation and case.lease_deadline() == 0
    assert case.intake_count() == 0


def migration_inventory(connection):
    return connection.execute(
        "SELECT version, lower(hex(checksum)), success FROM _sqlx_migrations ORDER BY version"
    ).fetchall()


def canonical_migrations():
    migrations = Path(__file__).resolve().parents[1] / "crates/store-sqlite/migrations"
    return sorted((int(path.name.split("_", 1)[0]),
                   hashlib.sha384(path.read_bytes()).hexdigest(), 1)
                  for path in migrations.glob("*.sql"))


def main():
    scenario, seed, conversation, once, interval, disabled, revoked = sys.argv[2:]
    expected_migrations = canonical_migrations()
    assert expected_migrations, "canonical migration source inventory is empty"
    case = TimerCase()
    with sqlite3.connect(f"file:{Path(seed)}?mode=ro", uri=True) as source:
        assert migration_inventory(source) == expected_migrations, "seed migration inventory/checksums differ from source"
        with sqlite3.connect(case.database) as target:
            source.backup(target)
    case.configure(conversation)
    path = lambda namespace: f"/api/v2/timers/{namespace}"
    enable = lambda key: {"expected_revision": 1, "request_key": key,
                          "conversation_id": case.conversation, "text": "Synthetic scheduled owner input"}
    db_rows = case.rows
    def ledger():
        return db_rows("SELECT * FROM dormant_timer_inputs ORDER BY owner_id,namespace,generation,claim_id")
    def detail(namespace):
        return case.timer(namespace)
    def assert_inert_provider():
        assert db_rows("SELECT count(*) FROM production_runs") == [(0,)]
        assert db_rows("SELECT count(*) FROM outbox WHERE state='delivered'") == [(0,)]
        assert not (case.home / "owned-execution").exists()
    try:
        if scenario == "expired":
            expired_authority(case, revoked)
            return
        if scenario == "contended":
            competing_authority(case, interval, revoked)
            return
        recovery = {"pass_refused": pass_authority_loss, "shutdown_recovering": shutdown_recovering,
                    "startup_busy": startup_busy, "shutdown_acquiring": shutdown_acquiring}
        if scenario in recovery:
            recovery[scenario](case, revoked)
            return
        assert scenario == "lifecycle"
        case.start()
        assert case.request(path(once), browser=False)[0] == 401
        code, paused, headers = case.request(path(once))
        assert code == 200 and paused["state"] == "paused" and not paused["controller_armed"]
        assert headers["Cache-Control"] == "no-store"
        assert case.request(path(once) + "?now_ms=0")[0] == 400
        body = enable("once")
        for extra in [{"x-orkestr-csrf": "wrong"}, {"Origin": "http://fake.invalid"},
                      {"Authorization": f"Bearer {case.machine}"}]:
            assert case.request(path(once) + "/enable", "POST", body, extra=extra)[0] in (401, 403)
        assert case.request(path(once) + "/enable", "POST", dict(body, now_ms=0))[0] == 400
        assert case.request(path(once) + "/enable", "POST", body)[1]["controller_armed"]
        interval_body = enable("weekly")
        code, armed, _ = case.request(path(interval) + "/enable", "POST", interval_body)
        assert code == 200 and armed["controller_armed"]
        assert armed["next_due_ms"] > time.time() * 1000 + 6 * 86_400_000
        disable_body = enable("disabled-once")
        code, before, _ = case.request(path(disabled) + "/enable", "POST", disable_body)
        assert code == 200
        control = {"expected_revision": before["revision"], "request_key": "disable", "action": "disable"}
        code, off, _ = case.request(path(disabled) + "/control", "POST", control)
        assert code == 200 and not off["controller_armed"]
        assert case.request(path(revoked) + "/enable", "POST", enable("revoke-before-due"))[0] == 200
        assert case.request("/api/v2/browser/session", "DELETE")[0] == 204
        assert case.request(path(interval))[0] == 401
        ordinary.wait_for(lambda: detail(once)["state"] == "exhausted",
                          "due intake survives creator logout", seconds=12)
        grant_rows = db_rows("SELECT * FROM durable_timer_authorities ORDER BY namespace,generation")
        committed = ledger()
        assert len(committed) == 1
        assert db_rows("SELECT count(*) FROM messages") == [(1,)]
        assert_inert_provider()
        # Clean process restart recreates trusted issuer but retains exact immutable grant.
        case.stop_server()
        case.start()
        resumed = detail(interval)
        assert resumed["controller_armed"] and resumed["generation"] == armed["generation"]
        assert resumed["next_due_ms"] == armed["next_due_ms"]
        # Use current machine auth, never resurrect the logged-out creator cookie.
        auth = {"Authorization": f"Bearer {case.machine}"}
        code, retry, _ = case.request(path(disabled) + "/enable", "POST", disable_body,
                                      browser=False, extra=auth)
        assert code == 200 and retry["state"] == "disabled" and not retry["controller_armed"]
        assert retry["revision"] == off["revision"]
        code, changed, _ = case.request(path(interval) + "/enable", "POST",
                                       dict(interval_body, text="Changed synthetic instruction"),
                                       browser=False, extra=auth)
        assert code == 409
        # Actual SIGKILL after committed intake, then new exec: no duplicate occurrence.
        case.process.kill()
        case.process.wait(timeout=3)
        case.process.stderr.close()
        case.process = None
        # A killed live supervisor cannot be stolen: wait for its real DB lease.
        deadline = db_rows("SELECT lease_deadline_ms FROM production_supervisors WHERE namespace='orkestr:durable-timers'")[0][0]
        while time.time() * 1000 <= deadline:
            time.sleep(min(0.5, (deadline - time.time() * 1000) / 1000 + 0.01))
        case.start()
        assert ledger() == committed
        assert db_rows("SELECT * FROM durable_timer_authorities ORDER BY namespace,generation") == grant_rows
        assert detail(interval)["controller_armed"]
        case.revoke_machine()  # controlled synthetic auth fence, no production database
        case.make_due(revoked)
        time.sleep(2)
        assert case.request("/api/v2/health", browser=False)[0] == 200
        assert case.request(path(interval), browser=False, extra=auth)[0] == 401
        assert ledger() == committed
        assert_inert_provider()
        assert db_rows("SELECT count(*) FROM durable_timer_authorities") == [(4,)]
        actual_migrations = db_rows("SELECT version, lower(hex(checksum)), success FROM _sqlx_migrations ORDER BY version")
        assert actual_migrations == expected_migrations, "final migration inventory/checksums differ from source"
        assert db_rows("PRAGMA foreign_key_check") == []
        case.stop_server(retirement_refused=True)
        print(json.dumps({"result": "PASS", "binary_sha256": hashlib.sha256(ordinary.binary.read_bytes()).hexdigest(),
                          "schema": actual_migrations[-1][0], "migration_count": len(actual_migrations), "intakes": 1, "native_runs": 0,
                          "checks": ["cookie-origin-csrf", "natural-due", "creator-logout", "weekly-restart",
                                     "disable-before-due", "historical-retry-inert", "changed-retry-refused",
                                     "sigkill-new-exec-no-duplicate", "machine-revoke-fails-closed"]}))
    finally:
        case.cleanup()


if __name__ == "__main__":
    main()
