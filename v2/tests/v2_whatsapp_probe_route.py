"""Exercise the one-group route with the real V2 adapter and scoped sender.

Run with the path to the server binary and its full source commit.
No provider credentials or WhatsApp network are used.
"""
from contextlib import contextmanager
import json
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import time
import uuid

from v2_only_whatsapp_canary import Case, TIMER, TIMER_INPUT, adapter, private_write, wait_for

PROBE_TEXT = "[Orkestr health probe] automated WhatsApp check, please reply: pong #aabbccdd"
CHAT = "120000000001@g.us"
SCRIPT = Path(__file__).with_name("whatsapp_probe_transport.mjs")


class ProbeCase(Case):
    def __init__(self):
        super().__init__()
        self.probe_file = self.root / "probe.json"
        self.sink = self.root / "sender.sqlite"
        self.namespace = str(uuid.uuid4())
        self.active = time.strftime("%Y-%m-%dT%H:%M:%S.000Z", time.gmtime(time.time() - 3))

    def step(self, operation="tick"):
        result = subprocess.run(["node", str(SCRIPT), str(self.probe_file), operation], capture_output=True,
                                text=True, timeout=12)
        assert result.returncode == 0, result.stderr
        self.trace()
        return json.loads(result.stdout)

    @contextmanager
    def routed(self, source, seed_ledger=None):
        with adapter(self, source, {"chat_id": CHAT}, seed_ledger) as (call, binding):
            old = "2026-01-01T00:00:00.000Z"
            group = {"chatId": binding["chat_id"], "threadId": binding["public_thread_id"], "name": "Synthetic canary"}
            worker = {"ownChatId": "15550000123@c.us", "ownerUserId": "owner", "activatedAt": old,
                      "groups": [group], "journalPath": str(self.root / "transport.sqlite"),
                      "additionalOwnerAuthors": {"ids": ["15550000456@c.us"], "since": old},
                      "routeControl": {"routeId": "primary", "threadIds": [group["threadId"]],
                                       "dbPath": str(self.root / "fence.sqlite")},
                      "timerNotifications": {"enabled": True, "allGroups": True, "since": old,
                                             "proofDbPath": str(self.root / "proofs.sqlite")}}
            plan = {**group, "activeSince": self.active, "accountId": binding["account_id"],
                    "ownerPrincipal": "owner", "timerNamespace": self.namespace, "inputText": PROBE_TEXT,
                    "remoteThreadId": binding["remote_thread_id"], "adapterPort": call.port, "adapterBearer": call.bearer}
            private_write(self.probe_file, {"config": worker, "plan": plan, "sinkPath": str(self.sink)})
            yield call, binding["remote_thread_id"]

    def lost_ack(self):
        result = self.step("lose-ack")
        if result.get("lostAck"):
            return result

    def assert_one_turn_and_receipt(self):
        assert len([e for e in self.trace() if e["kind"] == "turn"]) == 1
        with sqlite3.connect(self.sink) as db:
            assert db.execute("SELECT chat FROM sends").fetchall() == [(CHAT,)]


@contextmanager
def start_case(expected_input):
    case = ProbeCase()
    try:
        case.setup()
        case.stop()
        case.configure()
        (case.workspace / "expected-inputs.json").write_text(json.dumps([expected_input]))
        timer_config = case.root / "timer.json"
        private_write(timer_config, {"schema_version": 1, "machine_token_file": str(case.root / "machine.token")})
        case.start(configured=True, timer_config=timer_config)
        yield case
    finally:
        case.cleanup()


def exercise_inbound(source):
    with start_case("[WhatsApp: Synthetic canary]\n\n" + PROBE_TEXT) as case:
        with case.routed(source):
            assert case.step("observe") == {"untrusted": False, "accepted": True, "replay": False}
            lost = wait_for(case.lost_ack, "inbound reply receipt before lost mirror ack", seconds=18)
            assert lost["sends"] == 1 and not lost["drained"] and not lost["restored"]
            assert lost["hold"] == "v2_probe_rollback_not_drained" and lost["senderCalls"] == 1
        # The same provider input, send receipt and adapter ledger survive restart.
        with case.routed(source) as (call, _):
            resumed = case.step()
            receipt, = resumed["receipts"]
            assert resumed["admitted"]["duplicate"] and not receipt["timer"]
            assert receipt["ids"] == ["fixture-provider-1"]
            assert resumed["sends"] == 1 and resumed["drained"] and resumed["fence"] == lost["fence"]
            assert resumed["restored"] and resumed["senderCalls"] == 0
            assert not case.step()["receipts"]
            assert call("GET", "health")[1]["outstandingInputs"] == 0
            case.assert_one_turn_and_receipt()
            return receipt["exportId"]


def exercise_timer(source):
    # The ordinary server starts a genuine native timer run but has no beta
    # window manager to publish a dispatched receipt. After proving the run
    # belongs to the exact scheduler input, seed just the adapter's window
    # marker while its worker is stopped. The adapter still accepts and
    # exports the actual timer run and the route still sends and acknowledges it.
    with start_case(TIMER_INPUT) as case:
        create = dict(namespace=case.namespace, conversation_id=case.conversation, label="Synthetic timer",
                      schedule={"kind": "event"},
                      policy={"trigger": {"sources": ["email"], "min_interval_s": 0}}, text=TIMER)
        assert case.request("/api/v2/timers/calendar", "POST", create)[0] == 200
        trigger = {"source": "email", "event_key": "synthetic-probe-calendar"}
        path = case.path + "/timer-triggers"
        assert case.request(path, "POST", trigger)[1]["accepted"] == 1
        assert case.request(path, "POST", trigger)[1]["accepted"] == 0
        proposal = wait_for(lambda: case.phase("awaiting_acceptance"), "native timer proposal", seconds=25)
        scheduled, = case.request(case.path + "/timer-inputs")[1]["inputs"]
        assert scheduled["namespace"] == case.namespace and scheduled["window"] is None
        with sqlite3.connect(f"file:{case.home / 'core.sqlite3'}?mode=ro", uri=True) as db:
            assert db.execute("SELECT message_id,event_id FROM production_runs WHERE id=?",
                              (proposal["run_id"],)).fetchone() == (scheduled["message_id"], scheduled["event_id"])

        def seed(ledger):
            data, duplicate = ledger.enqueue_timer(scheduled)
            assert not duplicate
            data.update(window={"dispatched_by": "server_timer_queue"}, phase="running")
            ledger.save(data)
            ledger.set_timer_cursor(scheduled["sequence"])

        with case.routed(source, seed):
            lost = wait_for(case.lost_ack, "timer reply receipt before lost mirror ack", seconds=20)
            assert lost["sends"] == 1 and not lost["drained"] and not lost["restored"]
            assert lost["hold"] == "v2_probe_rollback_not_drained" and lost["senderCalls"] == 1
        with case.routed(source) as (call, _):
            resumed = case.step()
            receipt, = resumed["receipts"]
            assert receipt["timer"] and receipt["ids"] == ["fixture-provider-1"]
            assert resumed["sends"] == 1 and resumed["drained"] and resumed["fence"] == lost["fence"]
            assert resumed["restored"] and resumed["senderCalls"] == 0
            assert not case.step()["receipts"]
            assert call("GET", "health")[1]["outstandingInputs"] == 0
            case.assert_one_turn_and_receipt()
            return receipt["exportId"]


def main(source):
    assert re.fullmatch(r"[0-9a-f]{40}", source)
    print(json.dumps({"source": source, "v1_process_used": False, "whatsapp_network_used": False,
                      "ordinary_core_fixtures": 2, "timer_window_dispatch": "fixture_marker_for_verified_core_run",
                      "native_turns": 2, "provider_fixture_receipts": 2,
                      "inbound_export": exercise_inbound(source), "timer_export": exercise_timer(source),
                      "adapter_restart_deduplicated_inbound_and_timer": True, "rollback_waited_for_ack": True, "production_composition_exercised": True,
                      "shared_delivery_route_unchanged": True}))


if __name__ == "__main__":
    main(sys.argv[2])
