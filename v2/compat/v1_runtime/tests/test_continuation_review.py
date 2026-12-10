"""A rejected continuation is durable and only the authorized Resume retries it."""
import copy
from unittest.mock import patch

from v2.compat.v1_runtime import continuation_review, intake
from v2.compat.v1_runtime.ledger import Ledger
from v2.compat.v1_runtime.tests.test_ledger_server import Harness
from v2.compat.v1_runtime.tests.test_window_continuation import Case


class HeldContinuation(Case):
    def test_409_holds_until_resume_and_reuses_the_frozen_request(self):
        data = self.data
        data.update(continued={"previous_message_id": "original", "cause": "server_error"},
                    continuation_guard={"provider": "codex", "provider_generation": 0, "source_run_id": "deep-run"})
        self.ledger.save(data)
        posted = []
        original = self.peer.request

        def request(method, route, body=None, allowed=(200,)):
            if method == "POST" and route == "/messages":
                posted.append(copy.deepcopy(body))
                if len(posted) <= 2:
                    return 409, {"code": "source_superseded", "message": "Synthetic refusal"}
            return original(method, route, body=body, allowed=allowed)

        with patch.object(self.peer, "request", request):
            self.assertFalse(intake.admit(self.worker, data, merge_burst=False))
            restarted = Ledger(self.ledger.path, {"test_scope": "one"})
            held = restarted.input(data["remote_id"])
            self.assertEqual(held["phase"], continuation_review.PHASE)
            self.assertEqual(held["continuation_request"], dict(posted[0], text=None))
            self.assertEqual(held["intake_text"], posted[0]["text"])
            self.assertNotIn("refused", held)
            self.assertIsNone(restarted.next_input())
            self.assertEqual(restarted.expire_stale(0, now=10**12), [])
            next_input, _ = restarted.enqueue(dict(publicMessageId="next", publicThreadId="thread",
                                                    chatId="chat", accountId="account", text="another request"))
            self.assertEqual(restarted.next_input()["remote_id"], next_input["remote_id"])
            self.assertEqual(len(posted), 1)
            notice = self.notices()[0]
            ack = self.ledger.acknowledge(notice["id"], {"outcome": "delivered",
                            "parentPublicMessageId": data["public_id"], "outboxJobId": "synthetic"})
            self.assertFalse(ack["settled"])
            self.assertNotIn("settled", restarted.input(data["remote_id"]))
            self.assertTrue(continuation_review.resume(restarted, data["public_id"]))
            self.assertFalse(continuation_review.resume(restarted, data["public_id"]))
            with patch.object(self.worker, "with_rules", side_effect=AssertionError("request must stay frozen")):
                self.assertFalse(intake.admit(self.worker, restarted.next_input(), merge_burst=False))
                self.assertEqual(len(self.notices()), 0)  # Only the acknowledged progress notice exists.
                self.assertTrue(continuation_review.resume(restarted, data["public_id"]))
                self.assertTrue(intake.admit(self.worker, restarted.next_input(), merge_burst=False))
            self.assertEqual(posted, [posted[0]] * 3)
            self.assertEqual(continuation_review.listing(restarted), [])
            self.assertIn("intake", restarted.input(data["remote_id"]))


class ReviewEndpoint(Harness):
    def test_review_and_resume_are_authenticated_and_binding_scoped(self):
        binding = self.binding(1)
        data, _ = binding.ledger.enqueue(self.body())
        data["continued"] = {"previous_message_id": "original"}
        data["continuation_request"] = {"client_message_id": data["keys"]["message"]}
        continuation_review.hold(binding.ledger, data, {"code": "source_superseded"})
        base = "/threads/" + self.remote(1)
        resume = {"publicMessageId": data["public_id"]}
        self.assertEqual(self.request("GET", base + "/continuation-review", token=False)[0], 401)
        self.assertEqual(self.request("POST", base + "/resume-continuation", resume, token=False)[0], 401)
        self.assertEqual(self.request("POST", "/threads/" + self.remote(2) + "/resume-continuation", resume)[0], 409)
        _, listing = self.request("GET", base + "/continuation-review")
        self.assertEqual(listing["held"][0]["publicMessageId"], data["public_id"])
        self.assertEqual(listing["held"][0]["coreCode"], "source_superseded")
        self.assertEqual(self.request("POST", base + "/resume-continuation", resume)[0], 202)
        self.assertEqual(binding.ledger.next_input()["phase"], "queued")
        self.assertEqual(self.request("GET", base + "/continuation-review")[1]["held"], [])
