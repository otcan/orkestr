"""/lanes: owner-only, coordinator-chat-only, answered from the host lanes export without a model turn."""
import json
import os
from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

from v2.compat.v1_runtime import lanes_command

CONVERSATION = "00000000-0000-4000-8000-000000000001"
NOW = time.time()


def doc(**over):
    d = {"schema": 1, "available": True, "generated_at": NOW, "expires_at": NOW + 120, "shell_jobs": 2, "monitors": 0,
         "lanes": [{"name": "Idle one", "state": "Idle", "since": NOW - 900},
                   {"name": "Lane A", "state": "Working", "since": NOW - 300, "next": "merge it"},
                   {"name": "Lane B", "state": "No output", "since": NOW - 3000, "no_output_minutes": 50}]}
    d.update(over)
    return d


class LanesCommandTests(unittest.TestCase):
    def setUp(self):
        t = tempfile.TemporaryDirectory()
        self.addCleanup(t.cleanup)
        self.file = Path(t.name, "lanes.json")
        env = patch.dict(os.environ, {"ORKESTR_LANES_CONVERSATION": CONVERSATION, "ORKESTR_LANES_FILE": str(self.file)})
        env.start()
        self.addCleanup(env.stop)

    def test_capture_is_scoped_to_the_coordinator_conversation(self):
        self.assertEqual(lanes_command.capture("/lanes", CONVERSATION)["kind"], "lanes")
        self.assertEqual(lanes_command.capture("[WhatsApp: Group]\n\n/LANES ", CONVERSATION)["kind"], "lanes")
        self.assertIsNone(lanes_command.capture("/lanes", "other"))
        self.assertIsNone(lanes_command.capture("/lanes now", CONVERSATION))
        self.assertIsNone(lanes_command.capture("tell me /lanes", CONVERSATION))
        with patch.dict(os.environ, {}, clear=True):
            self.assertIsNone(lanes_command.capture("/lanes", CONVERSATION))

    def test_render_orders_by_state_and_shows_name_state_since(self):
        self.file.write_text(json.dumps(doc()))
        lines = lanes_command.render(NOW).splitlines()
        self.assertTrue(lines[0].startswith("Coordinator lanes ("))
        self.assertRegex(lines[1], r"^1 Lane A: working since \d\d:\d\d$")
        self.assertEqual(lines[2], "   Next: merge it")
        self.assertRegex(lines[3], r"^2 Lane B: no output 50m since ")
        self.assertRegex(lines[4], r"^3 Idle one: idle since ")
        self.assertEqual(lines[-1], "+2 shell jobs")

    def test_unavailable_expired_or_missing_is_never_stale(self):
        self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)
        for d in (doc(expires_at=NOW - 1), doc(available=False), doc(schema=2)):
            self.file.write_text(json.dumps(d))
            self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)

    def test_only_the_owner_is_answered(self):
        self.file.write_text(json.dumps(doc()))
        worker = Mock()
        for data, allowed in (({"author": {"role": "owner"}}, True), ({"author": {"role": "member"}}, False),
                              ({"author": {"role": "owner"}, "origin": "agent"}, False)):
            with patch.object(lanes_command.adapter_commands, "reply") as reply:
                lanes_command.handle(worker, data)
            text = reply.call_args.args[2]
            self.assertEqual(text.startswith("Coordinator lanes"), allowed, data)
            self.assertEqual(reply.call_args.args[3:], (lanes_command.NAMESPACE, lanes_command.FOOTER))


if __name__ == "__main__":
    unittest.main()
