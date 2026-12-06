"""Policy refusal is an exact-run notice, not a retry suggestion or answer."""
import copy
import unittest

from v2.compat.v1_runtime.policy_refusal import notice
from v2.compat.v1_runtime.tests import test_worker as fixture


def failed(run="deep-run", model="synthetic-model"):
    return {"run_id": run, "phase": "failed", "failure": {"class": "policy"},
            "models": {"provider": "claude", "resolved_model": "synthetic-init",
                       "refused_model": model, "actual_model": "earlier-partial-model"}}


class NoticeTests(unittest.TestCase):
    def test_only_own_explicit_policy_failures_qualify(self):
        self.assertIsNone(notice(failed(), {"foreign"}))
        for change in ({"phase": "running"}, {"failure": {"class": "authentication"}}, {"failure": None}):
            self.assertIsNone(notice({**failed(), **change}, {"deep-run"}))
        result = notice(failed(), {"deep-run"})
        self.assertEqual(result["model"], "synthetic-model")
        self.assertIn("content policy", result["text"])
        self.assertNotIn("again", result["text"])
        self.assertNotIn("earlier-partial", result["text"])
        self.assertEqual(notice({**failed(), "phase": "cancelled"}, {"deep-run"}), result)


class PolicyWorkerTests(unittest.TestCase):
    setUp = fixture.WorkerTests.setUp

    def observe_failure(self, status):
        run = status["run_id"]
        original = self.peer.request

        def request(method, route, **kwargs):
            if method == "GET" and route in ("/execution", "/execution?run_id=" + run):
                return 200, status
            return original(method, route, **kwargs)

        self.peer.request = request
        self.peer.matching_run_ids = lambda _events, _intake: ["fast-run", run]
        self.worker.step(self.data)
        self.assertEqual(self.data["phase"], "completed")
        self.assertNotIn("deep", self.peer.accepted)

    def test_policy_failure_exports_one_frozen_notice_without_accepting_or_replaying(self):
        self.observe_failure(failed())
        reply = copy.deepcopy(self.ledger.messages()[-1])
        self.assertEqual(reply["refusal"], "provider_policy_refusal")
        self.assertEqual(reply["model"], "synthetic-model")
        self.assertIn("content policy", reply["text"])
        self.assertNotIn("again", reply["text"])
        self.ledger.refuse(self.data, "provider_policy_refusal", notice=notice(failed(model="changed"), {"deep-run"}))
        self.assertEqual(self.ledger.messages()[-1], reply)

    def assert_continuation_notice_settles(self, status):
        self.observe_failure(status)
        self.worker.step(self.data)
        reply, = [message for message in self.ledger.messages() if message["role"] == "assistant"]
        model = status["models"]["refused_model"]
        self.assertEqual(reply["refusal"], "provider_policy_refusal")
        self.assertEqual(reply["model"], model)
        self.assertEqual(reply["text"], f"The model provider declined this message under its content policy ({model}), "
                                       "so there is no answer to it.")
        ack = {"outcome": "delivered", "outboxJobId": "synthetic-job",
               "parentPublicMessageId": self.data["public_id"]}
        result = self.ledger.acknowledge(reply["id"], ack)
        self.assertTrue(result["settled"])
        self.assertEqual(result["ackedThrough"], reply["exportSequence"])
        listing = self.ledger.listing()
        self.assertEqual(listing["messages"], [])
        self.assertEqual(listing["mirrorAck"]["outstandingInputs"], 0)
        duplicate = self.ledger.acknowledge(reply["id"], ack)
        self.assertTrue(duplicate["duplicate"])
        self.assertEqual(duplicate["ackedThrough"], result["ackedThrough"])
        self.assertEqual(self.ledger.listing(), listing)


def check_continuation_notice(status):
    """Called by the Runtime fixture with its exact SQLite execution status."""
    test = PolicyWorkerTests()
    try:
        test.setUp()
        test.assert_continuation_notice_settles(status)
    finally:
        test.doCleanups()


if __name__ == "__main__":
    unittest.main()
