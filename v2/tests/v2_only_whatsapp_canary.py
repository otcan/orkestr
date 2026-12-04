"""Exercise an isolated V2 Core and adapter with synthetic WhatsApp input/receipts.

Run with the path to the server binary and its full source commit as arguments.
The test creates its own Core, adapter and sender ledger, with no WhatsApp network.
"""
from contextlib import contextmanager
import http.client
import json
from pathlib import Path
import re
import secrets
import sqlite3
import sys
import threading
import uuid

from owned_execution_http import Case, wait_for

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from v2.compat.v1_runtime.registry import Registry
from v2.compat.v1_runtime.rust_client import RustClient, RustSession
from v2.compat.v1_runtime.server import Server
from v2.compat.v1_runtime.tests.test_ledger_server import binding_doc, private_write

MESSAGE = "[WhatsApp: Synthetic canary]\n\nSynthetic WhatsApp request"
TIMER = "Synthetic timer request"
TIMER_INPUT = TIMER + "\n\n[Trigger: new inbound email event]"


@contextmanager
def adapter(case, expected_source, binding_overrides=None, seed_ledger=None):
    status, owner, _ = case.request("/api/v2/browser/session")
    assert status == 200
    credentials = case.root / "isolated-owner.json"
    private_write(credentials, {"username": "synthetic-owner", "password": "synthetic-password-ordinary-http"})
    session = RustSession(origin=case.origin, loopback_url=case.origin, credentials_path=credentials,
                          expected_owner=owner["owner_id"], expected_source=expected_source)
    config = dict(listen_port=0, token=secrets.token_hex(32), expected_owner=owner["owner_id"])
    for name in ("bindings", "ledger"):
        directory = case.root / name
        directory.mkdir(mode=0o700, exist_ok=True)
        config[name + "_dir"] = str(directory)
    binding = binding_doc(1, conversation_id=case.conversation, **(binding_overrides or {}))
    route = binding["remote_thread_id"]
    private_write(Path(config["bindings_dir"]) / (route + ".json"), binding)
    registry = Registry(config, lambda conversation: RustClient(conversation_id=conversation, session=session),
                        workers=seed_ledger is None)
    if seed_ledger is not None:
        assert registry.reload()["enabled"] == 1
        seed_ledger(registry.get(route).ledger)
        registry.workers = True
    status = registry.reload()
    assert status["enabled"] == 1, registry.file_errors
    server = Server(config, registry)
    thread = threading.Thread(target=server.serve_forever)
    thread.start()

    def call(method, suffix, body=None):
        connection = http.client.HTTPConnection("127.0.0.1", server.server_port, timeout=5)
        headers = {"Authorization": "Bearer " + config["token"], "Content-Type": "application/json"}
        try:
            connection.request(method, f"/threads/{route}/{suffix}", None if body is None else json.dumps(body), headers)
            reply = connection.getresponse()
            return reply.status, json.load(reply)
        finally:
            connection.close()

    try:
        call.port = server.server_port
        call.bearer = config["token"]
        yield call, binding
    finally:
        server.shutdown()
        thread.join(5)
        server.server_close()
        registry.shutdown()


def input_body(binding):
    return dict(publicThreadId=binding["public_thread_id"], publicMessageId="synthetic-wa-input",
                chatId=binding["chat_id"], accountId=binding["account_id"], role="user",
                connector="whatsapp", source="whatsapp_inbound", text=MESSAGE,
                externalId="synthetic-provider-input", senderParticipantId="owner", senderTrustLevel="owner",
                senderEffectiveRole="owner", **{"from": "owner"},
                externalPrincipal=dict(connector="whatsapp", accountId=binding["account_id"],
                                       chatId=binding["chat_id"], threadId=binding["public_thread_id"],
                                       senderId="owner", participantId="owner"))


def find_final(call, parent_id, case):
    def final():
        status, listing = call("GET", "messages")
        assert status == 200
        case.trace()
        return next((msg for msg in listing["messages"] if msg.get("phase") == "final_answer"
                     and msg.get("parentMessageId") == parent_id), None)

    return wait_for(final, "V2 adapter final export", seconds=12)


def send_to_fixture(sink, ident, text):
    assert text and text != "NO_REPLY"
    receipt = "synthetic-wa-outbound:" + ident
    with sqlite3.connect(sink) as db:
        db.execute("INSERT OR IGNORE INTO sends VALUES(?,?,?)", (ident, text, receipt))
        assert db.execute("SELECT text, receipt FROM sends WHERE id=?", (ident,)).fetchone() == (text, receipt)
    return receipt


def deliver_to_fixture(sink, call, binding, public_input, final, acknowledge=True):
    assert final.get("kind") != "notice", final
    ident = final["id"]
    receipt = send_to_fixture(sink, ident, final["text"])
    if not acknowledge:
        return
    status, ack = call("POST", "mirror-acks", dict(remoteMessageId=ident,
                       parentPublicMessageId=public_input, localMessageId=ident,
                       publicThreadId=binding["public_thread_id"], outcome="delivered",
                       outboxJobId=ident, connectorMessageIds=[receipt]))
    assert status == 200 and ack["ok"]


def check_native_timer(case, sink):
    create = dict(namespace=str(uuid.uuid4()), conversation_id=case.conversation,
                  label="Synthetic timer", schedule={"kind": "event"},
                  policy={"trigger": {"sources": ["email"], "min_interval_s": 0}},
                  text=TIMER)
    status, receipt, _ = case.request("/api/v2/timers/calendar", "POST", create)
    assert status == 200, receipt
    trigger_path = case.path + "/timer-triggers"
    trigger = {"source": "email", "event_key": "synthetic-direct-timer"}
    assert case.request(trigger_path, "POST", trigger)[1]["accepted"] == 1
    assert case.request(trigger_path, "POST", trigger)[1]["accepted"] == 0

    def timer_input():
        return next((row for row in case.request(case.path + "/timer-inputs")[1]["inputs"]
                     if row["namespace"] == create["namespace"]), None)

    scheduled = wait_for(timer_input, "native timer occurrence in Core", seconds=25)
    proposal = wait_for(lambda: case.phase("awaiting_acceptance"), "native timer proposal", seconds=20)
    run = proposal["run_id"]
    with sqlite3.connect(f"file:{case.home / 'core.sqlite3'}?mode=ro", uri=True) as db:
        assert db.execute("SELECT message_id,event_id FROM production_runs WHERE id=?", (run,)).fetchone() == (
            scheduled["message_id"], scheduled["event_id"])
    accept = dict(proposal["acceptance_candidate"], expected_revision=proposal["revision"],
                  request_key="synthetic-timer-accept")
    status, result, _ = case.request(case.path + "/accept", "POST", accept)
    assert status == 200 and result["outcome"] == "succeeded", result
    assert case.request(case.path + "/accept", "POST", accept)[:2] == (200, result)
    accepted = case.request(case.path + "/accepted-results?limit=20")[1]["results"]
    reply, = (row for row in accepted if row["run_id"] == run)
    payload = case.request(case.path + "/payloads/" + reply["payload_id"])[1]
    assert payload["run_id"] == run
    policy = {"claim_id": scheduled["claim_id"], "text": payload["text"]}
    status, outcome, _ = case.request(case.path + "/timer-outcomes", "POST", policy)
    assert status == 200 and outcome["deliver"], outcome
    assert case.request(case.path + "/timer-outcomes", "POST", policy)[1]["replay"]
    ident = reply["acceptance_event_id"]
    assert send_to_fixture(sink, ident, payload["text"]) == send_to_fixture(sink, ident, payload["text"])


def main(source):
    assert re.fullmatch(r"[0-9a-f]{40}", source), "pin the exact server source commit"
    case = Case()
    try:
        case.setup()
        case.stop()
        case.configure()
        (case.workspace / "expected-inputs.json").write_text(json.dumps([MESSAGE, TIMER_INPUT]))
        timer_config = case.root / "timer.json"
        private_write(timer_config, {"schema_version": 1, "machine_token_file": str(case.root / "machine.token")})
        case.start(configured=True, timer_config=timer_config)
        sink = case.root / "synthetic-whatsapp.sqlite3"
        with sqlite3.connect(sink) as db:
            db.execute("CREATE TABLE sends(id TEXT PRIMARY KEY, text TEXT NOT NULL, receipt TEXT NOT NULL)")

        with adapter(case, source) as (call, binding):
            event = input_body(binding)
            assert call("POST", "input", dict(event, chatId="foreign-group"))[0] == 403
            assert call("POST", "input", dict(event, senderParticipantId="outsider"))[0] == 403
            status, admitted = call("POST", "input", event)
            assert status == 202, admitted
            parent = admitted["message"]
            status, duplicate = call("POST", "input", event)
            assert status == 200 and duplicate["message"]["id"] == parent["id"]
            assert call("POST", "input", dict(event, text="mutated replay"))[0] == 409
            final = find_final(call, parent["id"], case)
            assert len([row for row in case.trace() if row["kind"] == "turn"]) == 1
            deliver_to_fixture(sink, call, binding, event["publicMessageId"], final, acknowledge=False)

        with adapter(case, source) as (call, binding):
            recovered = find_final(call, parent["id"], case)
            assert (recovered["id"], recovered["text"]) == (final["id"], final["text"])
            deliver_to_fixture(sink, call, binding, event["publicMessageId"], recovered)
            deliver_to_fixture(sink, call, binding, event["publicMessageId"], final)
            status, duplicate = call("POST", "input", event)
            assert status == 200 and duplicate["message"]["id"] == parent["id"]
            assert not call("GET", "messages")[1]["messages"]

        # This ordinary fixture does not install the production window dispatcher.
        # Exercise its native timer through Core directly, separate from the adapter route.
        check_native_timer(case, sink)
        assert len([row for row in case.trace() if row["kind"] == "turn"]) == 2
        with sqlite3.connect(sink) as db:
            assert db.execute("SELECT count(*) FROM sends").fetchone()[0] == 2
        print(json.dumps({"source": source, "v1_process_used": False, "native_turns": 2,
                          "synthetic_deliveries": 2, "whatsapp_network_used": False,
                          "timer_delivery_path": "direct_core_to_fixture",
                          "checks": ["foreign_group_refused", "foreign_author_refused", "inbound_replay",
                                     "changed_input_conflict", "adapter_restart_before_ack",
                                     "delivery_ack_replay", "native_timer_trigger_replay"]}))
    finally:
        case.cleanup()


if __name__ == "__main__":
    main(sys.argv[2])
