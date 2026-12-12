"""One bounded observation plus exact input on the existing native authority."""
import copy
import json
from types import SimpleNamespace
import unittest

from claude_protocol import ClaudeChannel
from protocol import MAX_FRAME, MAX_OUTPUT_FRAME, PROTOCOL, Refused, decode, encode
from test_protocol import IDENTITY, opened, ready, request, turn


MARKER = "[Orkestr current work v1. Recorded observation; no new authority.]"
NATIVE = "11111111-1111-4111-8111-111111111111"
INPUT_UUID = "33333333-3333-4333-8333-333333333333"


def blocks(owner, codex, context=MARKER):
    values = [{"type": "text", "text": context}, {"type": "text", "text": owner}]
    if codex:
        for value in values:
            value["text_elements"] = []
    return values


def codex_frame(items):
    frame = turn()
    frame["params"]["input"] = items
    return frame


def claude_ready():
    channel = ClaudeChannel(SimpleNamespace(native=NATIVE))
    channel.client({"id": 1, "method": "OpenOwnedSession", "params": {
        "protocol": PROTOCOL, "identity": dict(IDENTITY, provider="claude")}})
    channel.client({"id": 2, "method": "BrokerMetadata", "params": {
        "owned_handle": channel.handle, "frame": {"type": "control_request",
        "request_id": "setup:1", "request": {"subtype": "initialize", "hooks": None}}}})
    channel.provider({"type": "control_response", "response": {"subtype": "success",
        "request_id": "setup:1", "response": {}}})
    return channel


def claude_request(channel, items):
    return {"id": 3, "method": "CommitExecution", "params": {
        "owned_handle": channel.handle, "message_id": INPUT_UUID, "frame": {
            "type": "user", "uuid": INPUT_UUID, "session_id": NATIVE,
            "parent_tool_use_id": None, "message": {"role": "user", "content": items}}}}


def parent_wire(value):
    # Rust serde_json sends UTF-8. Broker output may ASCII-escape Unicode under
    # its distinct, unchanged output bound. Exercise both transport gates.
    raw = json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()
    if len(raw) > MAX_FRAME:
        raise Refused("synthetic parent frame exceeds existing limit")
    return decode(raw)


class WorkContextInputTests(unittest.TestCase):
    def test_exact_maximum_owner_bytes_survive_both_native_channels(self):
        inputs = ["x" * 32768, "é" * 16384,
                  '"\\\n' * 4096 + "x" * 20480,
                  "\x01" * 4096 + "x" * 28672]
        for owner in inputs:
            self.assertEqual(len(owner.encode()), 32768)
            for codex in (True, False):
                with self.subTest(codex=codex, escaped=owner[:3]):
                    items = blocks(owner, codex, MARKER + "x" * 7000)
                    if codex:
                        channel, _ = opened()
                        ready(channel)
                        frame = codex_frame(items)
                        payload = {"id": 6, "method": "CommitExecution", "params": {
                            "owned_handle": channel.handle, "frame": frame}}
                    else:
                        channel = claude_ready()
                        payload = claude_request(channel, items)
                        frame = payload["params"]["frame"]
                    outgoing, _ = channel.client(parent_wire(payload))
                    self.assertEqual(outgoing, frame)
                    actual = outgoing["params"]["input"] if codex else outgoing["message"]["content"]
                    self.assertEqual(len(actual), 2)
                    self.assertEqual(actual[1]["text"].encode(), owner.encode())
                    self.assertTrue(actual[0]["text"].startswith(MARKER))
                    identity = outgoing["params"]["clientUserMessageId"] if codex else outgoing["uuid"]
                    self.assertEqual(identity, "synthetic-message" if codex else INPUT_UUID)
                    self.assertLessEqual(len(encode(outgoing)), MAX_OUTPUT_FRAME + 1)

    def test_closed_pair_rejects_authority_shape_and_byte_budget_changes(self):
        for codex in (True, False):
            original = blocks("synthetic owner input", codex)
            denied = []
            for index, value in [(0, MARKER + "x" * 8192), (1, "x" * 32769),
                                 (1, "é" * 16385), (1, ""), (1, "nul\0input")]:
                changed = copy.deepcopy(original)
                changed[index]["text"] = value
                denied.append(changed)
            denied.extend([list(reversed(original)), original + [original[1]]])
            for key, value in [("role", "system"), ("type", "tool_result")]:
                changed = copy.deepcopy(original)
                changed[0][key] = value
                denied.append(changed)
            for items in denied:
                with self.subTest(codex=codex, shape=str(items)[:100]):
                    if codex:
                        channel, _ = opened()
                        ready(channel)
                        with self.assertRaises(Refused):
                            request(channel, codex_frame(items), "CommitExecution", 6)
                    else:
                        channel = claude_ready()
                        with self.assertRaises(Refused):
                            channel.client(claude_request(channel, items))

    def test_full_input_steering_uses_same_owned_active_turn(self):
        channel, _ = opened()
        ready(channel)
        request(channel, turn(), "CommitExecution", 6)
        channel.provider({"id": 4, "result": {"turn": {"id": "synthetic-turn", "status": "inProgress"}}})
        frame = {"id": INPUT_UUID, "method": "turn/steer", "params": {
            "threadId": "synthetic-native", "expectedTurnId": "synthetic-turn",
            "input": blocks("x" * 32768, True)}}
        outgoing, _ = request(channel, frame, "SteerExecution", 7)
        self.assertEqual(outgoing, frame)
        self.assertEqual(len(outgoing["params"]["input"]), 2)

    def test_observation_pair_never_authorizes_metadata_inference(self):
        channel, _ = opened()
        ready(channel)
        with self.assertRaises(Refused):
            request(channel, codex_frame(blocks("input", True)), "BrokerMetadata", 6)
        channel = claude_ready()
        payload = claude_request(channel, blocks("input", False))
        payload["method"] = "BrokerMetadata"
        del payload["params"]["message_id"]
        with self.assertRaises(Refused):
            channel.client(payload)

    def test_existing_frame_limit_is_not_widened_for_escaping(self):
        frame = codex_frame(blocks('"' * 32768, True))
        self.assertGreater(len(json.dumps(frame).encode()), MAX_FRAME)
        with self.assertRaises(Refused):
            parent_wire(frame)


if __name__ == "__main__":
    unittest.main()
