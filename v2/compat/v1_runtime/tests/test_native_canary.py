"""One private destination through real HTTP, with a fake Core and sender."""
from contextlib import closing
import http.client
import json
from threading import Thread
from types import SimpleNamespace
import unittest

from v2.compat.v1_runtime.native_canary import Destination, NativeCanary, NativeCanaryServer
from v2.compat.v1_runtime.tests.test_ledger_server import Harness
from v2.compat.v1_runtime.tests.test_timer_relay import TimerPeer, occurrence, _Stop
from v2.compat.v1_runtime.worker import Worker


class Core(TimerPeer):
    def request(self, method, route, body=None, allowed=(200,)):
        if route == "/messages" and not self.timer_rows:
            return super(TimerPeer, self).request(method, route, body, allowed)
        return super().request(method, route, body, allowed)


class Sender:
    def __init__(self, destination):
        self.destination = destination
        self.receipts = {}
        self.sends = []
        self.lookups = []
        self.lose_response = False

    def send(self, destination, key, text):
        assert destination == self.destination and text
        self.sends.append(key)
        self.receipts[key] = "fake-wa-" + key
        if self.lose_response:
            self.lose_response = False
            raise ConnectionError("synthetic response lost after provider committed")
        return self.receipts[key]

    def lookup(self, destination, key):
        assert destination == self.destination
        self.lookups.append(key)
        return self.receipts.get(key)


class NativeCanaryTests(Harness):
    def setUp(self):
        super().setUp()
        legacy = self.binding(1)
        self.wakes = []
        self.binding_one = SimpleNamespace(config={**legacy.config, "local_reply_mirror": False},
                                           ledger=legacy.ledger, state="enabled",
                                           stop=SimpleNamespace(wake=lambda: self.wakes.append(True)))
        config = self.binding_one.config
        self.dest = Destination(config["conversation_id"], config["public_thread_id"],
                                config["account_id"], config["chat_id"], "owner")
        self.sender = Sender(self.dest)
        self.route = NativeCanary(self.dest, self.binding_one, self.sender)
        self.native = NativeCanaryServer(self.route, "n" * 40)
        self.native_thread = Thread(target=self.native.serve_forever)
        self.native_thread.start()
        self.addCleanup(self.close_native)
        self.core = Core()
        self.core.unique_acceptances = True
        self.event = {"account": self.dest.account, "chat": self.dest.chat, "sender": "owner",
                      "event_id": "provider-inbound-1", "text": "Private test input"}

    def close_native(self):
        self.native.shutdown()
        self.native_thread.join(3)
        self.native.server_close()

    def post(self, event, token="n" * 40, path="/input"):
        with closing(http.client.HTTPConnection("127.0.0.1", self.native.server_port, timeout=5)) as conn:
            conn.request("POST", path, json.dumps(event), {"Authorization": "Bearer " + token,
                         "Content-Type": "application/json"})
            response = conn.getresponse()
            return response.status, json.load(response)

    def test_scoped_intake_and_default_routes_survive_single_destination_rollback(self):
        legacy_route = "/threads/" + self.remote(2) + "/input"
        self.assertEqual(self.request("POST", legacy_route, self.body(2))[0], 202)
        self.assertEqual(self.request("POST", "/input", self.event)[0], 404)
        with self.assertRaisesRegex(ValueError, "exact dedicated"):
            NativeCanary(self.dest, self.binding(2), self.sender)
        self.assertEqual(self.post(self.event, token=self.config["token"])[0], 401)
        self.assertEqual(self.post(self.event, path=legacy_route)[0], 404)
        for field in ("account", "chat", "sender"):
            self.assertEqual(self.post({**self.event, field: "foreign"})[0], 403)
        self.assertEqual(self.binding_one.ledger.health()["outstandingInputs"], 0)
        self.route.close()
        self.assertEqual(self.post(self.event)[0], 503)
        self.assertEqual(self.request("POST", legacy_route, self.body(2))[0], 200)
        same_destination = "/threads/" + self.remote(1) + "/input"
        self.assertEqual(self.request("POST", same_destination, self.body(1))[0], 202)
        self.assertEqual(len(self.sender.sends), 0)

    def test_inbound_and_timer_finals_settle_once_after_lost_send_response(self):
        ledger = self.binding_one.ledger
        ledger.set_timer_cursor(0)
        status, first = self.post(self.event)
        self.assertEqual(status, 202)
        self.assertEqual(self.post(self.event), (200, {"input_id": first["input_id"], "duplicate": True}))
        self.assertEqual(self.post({**self.event, "text": "Altered retry"})[0], 409)
        self.assertEqual(self.wakes, [True])
        Worker(self.core, ledger).run_once(_Stop())
        self.assertEqual([route for route, _ in self.core.mutations].count("/window"), 1)
        self.assertEqual([route for route, _ in self.core.mutations].count("/accept"), 1)

        self.sender.lose_response = True
        with self.assertRaises(ConnectionError):
            self.route.deliver_one()
        with self.assertRaisesRegex(RuntimeError, "unsettled"):
            self.route.close()
        # Restart the native sender; the existing ledger's uncertain intent is durable.
        restarted = NativeCanary(self.dest, self.binding_one, self.sender)
        self.assertEqual(restarted.deliver_one(), "delivered")
        self.assertEqual(self.sender.lookups, self.sender.sends)
        self.assertEqual(len(self.sender.sends), 1)
        self.assertEqual(restarted.deliver_one(), "idle")

        scheduled = occurrence(2)
        self.core.accepted.clear()
        self.core.input_key = scheduled["request_key"]
        self.core.timer_rows = [scheduled]
        before = len(self.core.mutations)
        Worker(self.core, ledger).run_once(_Stop())
        routes = [route for route, _ in self.core.mutations[before:]]
        self.assertEqual(routes.count("/accept"), 1)
        self.assertNotIn("/window", routes)
        self.assertEqual(restarted.deliver_one(), "delivered")
        self.assertEqual(restarted.deliver_one(), "idle")
        self.assertEqual(len(set(self.sender.sends)), 2)
        self.assertEqual(ledger.health()["outstandingInputs"], 0)
        restarted.close()


if __name__ == "__main__":
    unittest.main()
