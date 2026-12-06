"""Exercise a real Root control stall, Deep lease lapse, and adapter final ACK.

Run as root, with the source-stamped server from the HTTP job. The only native
and delivery sink are synthetic. Core, Root, the broker and native run as
separate processes; the real adapter worker writes a disposable delivery ledger.
"""
import argparse
import json
import os
import signal
from pathlib import Path
import sys
import time
from threading import Event

from root_stall_service import ROOT, StallService, exists, wait

sys.path.insert(0, str(ROOT))
from v2.compat.v1_runtime.foreground import drive as drive_foreground
from v2.compat.v1_runtime.ledger import Ledger
from v2.compat.v1_runtime.rust_client import ClientError, RustClient
from v2.compat.v1_runtime.worker import Worker

PUBLIC_ID = "synthetic-root-stall"
SOURCE = "synthetic ordinary HTTP input 1"
DECLINES = {
    "ambiguous": "effect_or_reply",
    "effect": "effect_or_reply",
    "direct": "native_profile_unverified",
    "stop": "owner_stopped",
}


def adapter(case):
    credentials = case.fixture.root / "adapter-credentials.json"
    credentials.write_text(json.dumps({
        "username": "synthetic-owner", "password": "synthetic-password-split-identity",
    }))
    credentials.chmod(0o600)
    client = RustClient(conversation_id=case.conversation, origin=case.origin,
                        loopback_url=case.origin, credentials_path=credentials,
                        expected_owner=case.owner, expected_source=case.server_identity["source_commit"],
                        peer_descriptor_path=str(case.peer_path))

    def ready():
        try:
            client.ensure_login()
        except ClientError as error:
            if error.code == "peer_connection_refused":
                return False
            raise
        return True

    wait(ready, "root-owned Core HTTP ready", seconds=15)
    worker = Worker(client, Ledger(case.fixture.root / "adapter.sqlite3", {"test_scope": PUBLIC_ID}))
    worker.deep_heartbeat = False
    return worker


def trace(case):
    path = case.fixture.account / "sessions/synthetic-role.jsonl"
    return [json.loads(line) for line in path.read_text().splitlines() if line] if path.exists() else []


def effects(case):
    return case.effect_log.read_text().splitlines() if case.effect_log.exists() else []


def lapses(case, run):
    return case.rows("SELECT window_id,actor,cause,prior_state,lease_deadline_ms,failed_at_ms "
                     "FROM production_run_lapses WHERE run_id=?", (run,))


def continuations(case, message):
    return case.rows("SELECT q.request_key,q.state,q.window_id,q.message_id,w.predecessor_window_id "
                     "FROM execution_window_queue q JOIN message_retries link ON link.message_id=q.message_id "
                     "LEFT JOIN execution_windows w ON w.id=q.window_id WHERE link.retry_of=?", (message,))


def finals(case, message):
    return case.rows("SELECT a.run_id,a.event_id,r.message_id,r.native_session_id "
                     "FROM production_acceptances a JOIN production_runs r ON r.id=a.run_id "
                     "LEFT JOIN message_retries link ON link.message_id=r.message_id "
                     "WHERE r.role='deep' AND (r.message_id=? OR link.retry_of=?)", (message, message))


def exports(worker):
    with worker.ledger.connect() as db:
        return [(remote, kind, json.loads(message), outcome) for remote, kind, message, outcome in db.execute(
            "SELECT input_id,kind,message,outcome FROM exports ORDER BY seq")]


def pending_deliveries(worker):
    listing = worker.ledger.listing()
    assert not listing["truncated"], listing
    return [message for message in listing["messages"] if message["role"] != "user"]


def enqueue(worker):
    return worker.ledger.enqueue(
        {"publicMessageId": PUBLIC_ID, "publicThreadId": "synthetic-thread", "chatId": "synthetic-chat",
         "accountId": "synthetic-account", "text": SOURCE},
        author={"role": "owner", "id": "synthetic-owner", "label": "Owner"},
    )


def recovery(worker, run):
    _, status = worker.client.request("GET", "/execution?run_id=" + run)
    return status.get("stall_resume")


def expect_recovery(worker, run, state, *, successor=None, reason=None, current=False):
    if current:
        _, status = worker.client.request("GET", "/execution")
        assert status["run_id"] == (successor or run), status
        value = status.get("stall_resume")
    else:
        value = recovery(worker, run)
    expected = {"state": state, "pending": state == "queued", "run_id": None if current else successor}
    if reason is not None:
        expected["reason"] = reason
    assert value == expected, (expected, value)


def send_stop(case, worker, run):
    _, latest = worker.client.request("GET", "/execution?run_id=" + run)
    path = f"/api/v2/conversations/{case.conversation}/stop"
    request = {"run_id": run, "expected_revision": latest["revision"], "request_key": "owner:stall-stop"}
    try:
        # The native control may be unavailable because the Root stall has
        # already paused the window. Core must still commit the owner veto.
        code, reply = case.request(path, "POST", request)
        assert code in (200, 409, 503), (code, reply)
    except TimeoutError:
        pass


def stall_through_lease(case, worker, remote, old, window):
    run = old["id"]

    def expired():
        row, = case.rows("SELECT state,lease_deadline_ms FROM production_runs WHERE id=?", (run,))
        assert row["state"] == "running", row
        return time.time_ns() // 1_000_000 > row["lease_deadline_ms"]

    def marked():
        return case.rows("SELECT event_id FROM execution_window_inputs WHERE window_id=? "
                         "AND json_extract(receipt_json,'$.manager_stall_run')=?", (window, run))

    started = time.monotonic()
    with case.pause_manager():
        wait(marked, "Core never marked the original Deep as stalled", seconds=90)
        if case.scenario == "resume":
            case.hold_dispatch(old)
        if case.scenario == "stop":
            send_stop(case, worker, run)
        drive_foreground(worker, worker.ledger.input(remote), Event())
        assert not pending_deliveries(worker) and not exports(worker)
        # One more Core renewal may commit before its Root control RPC fails.
        # Observe the real moving deadline without changing the lease.
        wait(expired, "running Deep lease elapsed while Root was stopped", seconds=110)
        assert "owned_managed_rpc operation=Pending outcome=TransportTimeout" in case.manager_log.read_text()
        assert exists(case.peer["core"]), "the Core process must survive the Root stall"
        assert not lapses(case, run), "Core must wait for Root cleanup evidence"
    return round(time.monotonic() - started, 2)


def seccomp_filters(pid):
    status = Path("/proc", str(pid), "status").read_text()
    return int(next(line.split()[1] for line in status.splitlines() if line.startswith("Seccomp_filters:")))


def run(case):
    scenario = case.scenario
    case.initialize_core()
    case.start_manager("manager")
    worker = adapter(case)
    data, duplicate = enqueue(worker)
    assert not duplicate
    remote = data["remote_id"]
    worker.step(data)
    data = worker.ledger.input(remote)
    message = data["intake"]["message_id"]
    window = data["window"]["status"]["window_id"]

    def started():
        events = trace(case)
        turns = [row for row in events if row["kind"] == "turn"]
        case.read_direct_delivery()
        if not turns:
            return None
        if scenario == "effect" and not any(row["kind"] == "desk-result" for row in events):
            return None
        if scenario == "direct" and not any(row["kind"] == "direct-send" for row in events):
            return None
        rows = case.rows("SELECT id,state,native_session_id,session_id,binding_generation "
                         "FROM production_runs WHERE message_id=? AND role='deep'", (message,))
        return (turns[0], rows[0]) if rows and rows[0]["state"] == "running" else None

    original, old = wait(started, "original Deep native running with the requested tool evidence", seconds=30)
    native = {"pid": original["pid"], "start": original["process_start"], "uid": case.package.executor_uid}
    claim, = case.claims()
    proxy = {"pid": claim["proxy_pid"], "start": claim["proxy_start"], "uid": case.package.authority_uid}
    broker = {"pid": claim["broker_pid"], "start": claim["broker_start"], "uid": case.package.executor_uid}
    assert not original["resumed"] and all(map(exists, (native, proxy, broker))), (original, claim)
    assert case.package.endpoint.is_socket() and claim["window_id"] == window
    run_id = old["id"]
    old_filters = seccomp_filters(native["pid"])
    expected_effects = ["synthetic-login"] if scenario == "effect" else []
    expected_direct = ["synthetic-root-stall:direct answer"] if scenario == "direct" else []
    assert effects(case) == expected_effects and case.direct_deliveries == expected_direct
    if scenario == "effect":
        assert case.rows("SELECT state FROM managed_operations WHERE run_id=?", (run_id,)) == [
            {"state": "helper_completed"}]
    def progress():
        return case.rows("SELECT event_id FROM production_observations WHERE run_id=? AND kind='progress'",
                         (run_id,))

    if scenario == "ambiguous":
        wait(progress, "Core observed possible prior output", seconds=20)
    else:
        assert not progress()
    case.attest_fixture_profile(window, data["intake"]["event_id"])
    assert finals(case, message) == [] and exports(worker) == []

    stalled_seconds = stall_through_lease(case, worker, remote, old, window)

    def retired():
        rows = case.rows("SELECT state,outcome,run_id FROM windows WHERE id=?", (window,), manager=True)
        return rows if rows and rows[0]["state"] == "retired" else None

    # Authenticated exact-run watchers wake the dispatcher. They do not
    # directly reconcile the old window or submit continuation inputs.
    def settled():
        recovery(worker, run_id)
        case.read_direct_delivery()
        rows = lapses(case, run_id)
        old_window = case.rows("SELECT state FROM execution_windows WHERE id=?", (window,))
        return rows if rows and retired() and old_window == [{"state": "closed"}] else None

    lapse, = wait(settled, "Core lapsed the original run and Root retired its exact window", seconds=55)
    assert (lapse["window_id"], lapse["actor"], lapse["cause"], lapse["prior_state"]) == (
        window, "server", "lease_expired_process_gone", "running"), lapse
    assert lapse["failed_at_ms"] > lapse["lease_deadline_ms"], lapse
    assert retired() == [{"state": "retired", "outcome": "failed", "run_id": run_id}]
    assert not any(map(exists, (native, proxy, broker))), (native, proxy, broker)
    wait(lambda: any(row.get("proxy_pid") == proxy["pid"] and row.get("proxy_start") == proxy["start"]
                     and row["state"] in ("exited", "quarantined") and "exit_code" in row
                     for row in case.claims()), "Root reaped the original broker and proxy", seconds=10)

    expected_finals = []
    delivery_ack = None
    transported = []
    decline = DECLINES.get(scenario)
    if decline:
        assert continuations(case, message) == [], "a declined input queued a continuation"
        expect_recovery(worker, run_id, "blocked", reason=decline)
        expect_recovery(worker, run_id, "blocked", reason=decline, current=True)
        stop = Event()

        def adapter_settled():
            data = worker.ledger.input(remote)
            drive_foreground(worker, data, stop)
            assert not pending_deliveries(worker) and not exports(worker), (
                "adapter tried to send after recovery was declined")
            return worker.ledger.input(remote).get("settled")

        wait(adapter_settled, "adapter settled the declined input", seconds=20)
        assert finals(case, message) == []

    else:
        pending = continuations(case, message)
        assert len(pending) == 1, ("expected exactly one queued continuation", pending)
        queued, = pending
        assert queued["state"] == "queued" and queued["window_id"] is None, queued
        expect_recovery(worker, run_id, "queued")
        expect_recovery(worker, run_id, "queued", current=True)
        worker.run_once(Event())
        assert not pending_deliveries(worker) and not exports(worker)
        case.attach_record.unlink()

        def running():
            status = recovery(worker, run_id)
            turns = [row for row in trace(case) if row["kind"] == "turn" and row["resumed"]]
            if status["state"] != "running" or not turns:
                return None
            successor, = turns
            if seccomp_filters(successor["pid"]) <= old_filters:
                return None
            return status["run_id"]

        successor_run = wait(running, "the restricted successor is running on its saved session", seconds=40)
        expect_recovery(worker, run_id, "running", successor=successor_run)
        expect_recovery(worker, run_id, "running", successor=successor_run, current=True)
        worker.run_once(Event())
        assert not pending_deliveries(worker) and not exports(worker) and not finals(case, message)
        (case.mapped / "release-1").touch()

        def exported():
            worker.run_once(Event())
            return pending_deliveries(worker)

        reply, = wait(exported, "adapter listed the continued Deep answer for delivery", seconds=40)
        parent, kind, stored, outcome = exports(worker)[0]
        assert (parent, kind, stored["id"], outcome) == (remote, "final", reply["id"], None)
        assert reply["parentMessageId"] == remote and reply["source"] == "rust-v2-pilot", reply
        assert reply["text"] == "synthetic deep answer", reply
        expected_finals = finals(case, message)
        accepted, = expected_finals
        retry, = continuations(case, message)
        assert retry["request_key"] == "stall-resume:" + run_id and retry["state"] == "dispatched", retry
        assert retry["predecessor_window_id"] == window and retry["message_id"] == accepted["message_id"], retry
        assert accepted["run_id"] == successor_run and accepted["native_session_id"] == old["native_session_id"], accepted
        assert accepted["event_id"] == reply["id"], (accepted, reply)
        launch, = (row for row in case.claims() if row["window_id"] == retry["window_id"])
        assert launch["mode"] == "resume" and launch["setup"]["native_session_id"] == old["native_session_id"], launch
        # The synthetic connector consumes the same listing V1 polls, then
        # acknowledges its one send. Its send count survives the Core restart.
        transported.append(reply["id"])
        delivery_ack = {
            "outcome": "delivered", "parentPublicMessageId": PUBLIC_ID, "outboxJobId": "synthetic-outbox",
            "connectorMessageIds": ["synthetic-receipt"], "deliveredAt": "2026-01-01T00:00:00Z",
        }
        result = worker.ledger.acknowledge(reply["id"], delivery_ack)
        assert result["settled"] and not result["duplicate"], result
        assert not pending_deliveries(worker)

        expect_recovery(worker, run_id, "completed", successor=successor_run)

    # Restart Core and Root using the same state and open a fresh adapter
    # session. Exact-run watchers drive the dispatcher's restart sweep.
    queued = continuations(case, message)
    delivered = exports(worker)
    assert [outcome for _, _, _, outcome in delivered] == ["delivered"] * len(expected_finals)
    assert transported == [row["event_id"] for row in expected_finals]
    input_ids = {message, *(row["message_id"] for row in expected_finals)}
    run_ids = {run_id, *(row["run_id"] for row in expected_finals)}
    case.stop_manager()
    old_core = case.peer["core"]
    case.start_manager("manager-restarted")
    assert case.peer["core"] != old_core
    worker = adapter(case)
    # Authenticate a window read so Core can sweep windows left by the old
    # process. Replay the inbound request and ACK through the reopened ledger.
    worker.client.request("GET", "/window")
    replayed, duplicate = enqueue(worker)
    assert duplicate and replayed["remote_id"] == remote and replayed.get("settled"), replayed
    if delivery_ack is not None:
        replay_ack = worker.ledger.acknowledge(transported[0], delivery_ack)
        assert replay_ack["duplicate"] and replay_ack["ackedThrough"] == reply["exportSequence"], replay_ack
    until = time.monotonic() + 3
    while time.monotonic() < until:
        worker.run_once(Event())
        assert not pending_deliveries(worker), "the reopened adapter offered another delivery"
        case.read_direct_delivery()
        if decline:
            expect_recovery(worker, run_id, "blocked", reason=decline)
        else:
            expect_recovery(worker, run_id, "completed", successor=successor_run)
        assert continuations(case, message) == queued
        assert finals(case, message) == expected_finals
        assert exports(worker) == delivered
        assert effects(case) == expected_effects
        assert case.direct_deliveries == expected_direct
        assert {row["id"] for row in case.rows("SELECT id FROM messages")} == input_ids
        assert {row["id"] for row in case.rows("SELECT id FROM production_runs")} == run_ids
        time.sleep(0.2)
    assert [row["resumed"] for row in trace(case) if row["kind"] == "turn"] == (
        [False] if decline else [False, True])
    return {"stalled_seconds": stalled_seconds, "lapse": lapse,
            "states": ["blocked"] if decline else ["queued", "running", "completed"],
            "continuations": len(queued), "adapter_deliveries": len(transported),
            "direct_deliveries": len(case.direct_deliveries), "effect_executions": len(expected_effects),
            "decline_reason": decline}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--fixture-server", type=Path, help="server built with the isolated Store fixture controls")
    parser.add_argument("--case", choices=("resume", *DECLINES), help="run one case for mutation checks")
    args = parser.parse_args()
    assert os.geteuid() == 0
    os.umask(0o077)

    def interrupted(number, _frame):
        raise SystemExit(128 + number)

    signal.signal(signal.SIGTERM, interrupted)
    for name in (args.case,) if args.case else ("resume", *DECLINES):
        binary = args.binary if name == "direct" else args.fixture_server
        assert binary is not None, "the selected case requires --fixture-server"
        case = StallService(binary, name)
        try:
            proof = run(case)
        except BaseException as error:
            if case.manager_log is not None:
                print(case.manager_log.read_text()[-16000:], file=sys.stderr)
            try:
                case.close()
            except Exception as cleanup:
                error.add_note(f"fixture cleanup failed: {cleanup}")
            raise
        else:
            case.close()
            print(json.dumps({"case": name, **proof}), flush=True)


if __name__ == "__main__":
    main()
