"""Provider model rejection is closed, correlated evidence."""
import unittest

from protocol import Refused, unavailable_model_error
from test_capacity_evidence import failed, item
from test_protocol import opened, ready, request, turn

MODEL = "gpt-example"
UNAVAILABLE = {"code": -32602, "message":
               "The 'gpt-example' model is not supported when using Codex with a ChatGPT account",
               "data": {"private": "never forwarded"}}


def started(ack=True):
    channel, _ = opened()
    ready(channel)
    frame = turn()
    frame["params"]["model"] = MODEL
    request(channel, frame, "CommitExecution", 6)
    if ack:
        channel.provider({"id": 4, "result": {"turn": {"id": "t1", "status": "inProgress"}}})
    return channel


class ModelRejectionTests(unittest.TestCase):
    def test_classifies_model_errors_only(self):
        for error in (UNAVAILABLE, {"code": "model_not_found"}, {"message": "Unknown model gpt-example"},
                      {"message": "model_not_found"}, {"data": {"error": {"code": "model_not_found"}}}):
            self.assertTrue(unavailable_model_error(error, MODEL), error)
        for error in (None, {"message": "Tool output is not supported"}, {"message": "model is at capacity"},
                      {"message": "The 'other-model' model is not supported"}, {"code": "insufficient_quota"}):
            self.assertFalse(unavailable_model_error(error, MODEL), error)

    def test_immediate_rpc_error_preserves_only_closed_evidence(self):
        channel = started(ack=False)
        with self.assertRaises(Refused):
            channel.provider({"id": 5, "error": UNAVAILABLE})
        clean = channel.provider({"id": 4, "error": UNAVAILABLE})
        self.assertEqual(clean["result"]["frame"]["error"],
                         {"code": 0, "message": "Model unavailable", "class": "model_unavailable", "model": MODEL})
        self.assertTrue(channel.terminal)
        self.assertIsNone(channel.pending)

    def test_completed_failure_has_model_evidence_only_before_activity(self):
        self.assertEqual(failed(started(), UNAVAILABLE)["error"], {"class": "model_unavailable", "model": MODEL})
        channel = started()
        channel.provider(item("commandExecution"))
        self.assertEqual(failed(channel, UNAVAILABLE)["error"], {"class": "model_unavailable"})

    def test_final_error_notification_only_applies_to_its_own_turn(self):
        for turn_id, classified in (("t1", True), ("other", False)):
            channel = started()
            channel.provider({"method": "error", "params": {"threadId": "synthetic-native", "turnId": turn_id,
                                                            "willRetry": False, "error": UNAVAILABLE}})
            self.assertEqual("error" in failed(channel), classified)
