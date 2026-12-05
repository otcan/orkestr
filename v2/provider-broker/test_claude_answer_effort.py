import json
import unittest
from unittest.mock import Mock
from urllib.request import Request, urlopen

from claude_telemetry import ClaudeAnswerEffort, effort_environment
import test_claude_protocol

SESSION = "11111111-1111-4111-8111-111111111111"
PROMPT = "22222222-2222-4222-8222-222222222222"
ANSWER = "55555555-5555-4555-8555-555555555555"
MODEL = "synthetic-claude"


def event(name, **values):
    attributes = {"session.id": SESSION, "prompt.id": PROMPT, "request_id": "req_fixture",
                  "event.name": name, **values}
    return {"attributes": [{"key": key, "value": {"stringValue": value}}
                           for key, value in attributes.items()]}


def payload(*records):
    return {"resourceLogs": [{"scopeLogs": [{"logRecords": list(records)}]}]}


class ClaudeAnswerEffortTests(unittest.TestCase):
    def test_loopback_receiver_matches_answer_and_request_without_retaining_content(self):
        receiver = ClaudeAnswerEffort(SESSION)
        endpoint = receiver.start()
        try:
            response = event("assistant_response", **{"message.uuid": ANSWER, "response": "discard"})
            request = event("api_request", model=MODEL, effort="xhigh")
            req = Request(endpoint, json.dumps(payload(request, response)).encode(),
                          {"Content-Type": "application/json"})
            with urlopen(req, timeout=1) as receipt:
                self.assertEqual(receipt.status, 200)
            self.assertEqual(receiver.answer(ANSWER, MODEL, timeout=0), "xhigh")
            self.assertIsNone(receiver.answer(ANSWER, "other-model", timeout=0))
            self.assertIsNone(receiver.answer("unobserved", MODEL, timeout=0))
            self.assertNotIn("discard", str(receiver.responses))
            env = effort_environment({"PATH": "/bin", "OTEL_LOG_RAW_API_BODIES": "1"}, endpoint)
            self.assertNotIn("OTEL_LOG_RAW_API_BODIES", env)
            self.assertEqual(env["OTEL_LOG_ASSISTANT_RESPONSES"], "0")
            self.assertEqual(env["OTEL_EXPORTER_OTLP_LOGS_ENDPOINT"], endpoint)
        finally:
            receiver.close()

    def test_unrelated_or_conflicting_effort_is_never_an_observation(self):
        receiver = ClaudeAnswerEffort(SESSION)
        receiver.observe(payload(
            event("assistant_response", **{"message.uuid": ANSWER}),
            event("api_request", model=MODEL, effort="low", **{"session.id": "other"}),
            event("api_request", model=MODEL, effort="high",
                  **{"prompt.id": "33333333-3333-4333-8333-333333333333"}),
            event("api_error", model=MODEL, effort="max"),
        ))
        self.assertIsNone(receiver.answer(ANSWER, MODEL, timeout=0))
        receiver.observe(payload(event("api_request", model=MODEL, effort="low")))
        self.assertEqual(receiver.answer(ANSWER, MODEL, timeout=0), "low")
        receiver.observe(payload(event("api_request", model=MODEL, effort="high")))
        self.assertIsNone(receiver.answer(ANSWER, MODEL, timeout=0))

    def test_broker_carries_effort_only_on_the_matching_successful_answer(self):
        for result, error, expected in (("matching answer", False, "high"),
                                        ("different answer", False, None),
                                        ("matching answer", True, None)):
            with self.subTest(result=result, error=error):
                protocol = test_claude_protocol.ClaudeProtocolTests()
                protocol.setUp()
                channel = protocol.channel
                protocol.init()
                channel.client(protocol.request(2))
                channel.effort_observer = Mock()
                channel.effort_observer.answer.return_value = "high"
                channel.provider({"type": "system", "subtype": "init", "session_id": SESSION, "model": MODEL})
                channel.provider({"type": "assistant", "session_id": SESSION, "uuid": ANSWER,
                                  "user_message_uuid": channel.input_uuid,
                                  "message": {"role": "assistant", "model": MODEL,
                                               "content": [{"type": "text", "text": "matching answer"}]}})
                final = channel.provider({"type": "result", "session_id": SESSION,
                                          "uuid": "66666666-6666-4666-8666-666666666666",
                                          "user_message_uuid": channel.input_uuid,
                                          "subtype": "error_during_execution" if error else "success",
                                          "is_error": error, "result": result})
                self.assertEqual(final["params"]["frame"].get("observed_reasoning_effort"), expected)
                if expected:
                    channel.effort_observer.answer.assert_called_once_with(ANSWER, MODEL)
                else:
                    channel.effort_observer.answer.assert_not_called()


if __name__ == "__main__":
    unittest.main()
