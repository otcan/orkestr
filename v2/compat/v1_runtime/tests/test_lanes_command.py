"""/lanes: owner-only, coordinator-chat-only, answered from the host lanes export without a model turn."""
import json
import os
from pathlib import Path
import tempfile
import time
import unittest
import uuid
from unittest.mock import Mock, patch

from v2.compat.v1_runtime import adapter_commands, lanes_command
from test_ledger_server import Harness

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
        owners = patch.object(lanes_command, "trusted_owners", return_value={os.getuid()})
        owners.start()
        self.addCleanup(owners.stop)

    def test_capture_is_scoped_to_the_coordinator_conversation(self):
        self.assertEqual(lanes_command.capture("/lanes", CONVERSATION)["kind"], "lanes")
        self.assertEqual(lanes_command.capture("[WhatsApp: Group]\n\n/LANES ", CONVERSATION)["kind"], "lanes")
        self.assertIsNone(lanes_command.capture("/lanes", "other"))
        self.assertIsNone(lanes_command.capture("/lanes now", CONVERSATION))
        self.assertIsNone(lanes_command.capture("tell me /lanes", CONVERSATION))
        with patch.dict(os.environ, {}, clear=True):
            self.assertIsNone(lanes_command.capture("/lanes", CONVERSATION))

    def test_render_orders_by_state_and_shows_name_state_since(self):
        self.write(doc())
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
            self.write(d)
            self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)

    def test_only_the_owner_is_answered(self):
        self.write(doc())
        worker = Mock()
        for data, allowed in (({"author": {"role": "owner"}}, True), ({"author": {"role": "member"}}, False),
                              ({"author": {"role": "owner"}, "origin": "agent"}, False)):
            with patch.object(lanes_command.adapter_commands, "reply") as reply:
                lanes_command.handle(worker, data)
            text = reply.call_args.args[2]
            self.assertEqual(text.startswith("Coordinator lanes"), allowed, data)
            self.assertEqual(reply.call_args.args[3:], (lanes_command.NAMESPACE, lanes_command.FOOTER))

    def write(self, d):
        self.file.write_text(d if isinstance(d, str) else json.dumps(d))
        self.file.chmod(0o600)

    def test_non_finite_numbers_are_unavailable(self):
        for bad in ("NaN", "Infinity", "-Infinity"):
            self.write(json.dumps(doc()).replace(str(int(NOW)), bad, 1).replace('"generated_at": %s' % bad, '"generated_at": ' + bad))
            self.write('{"schema": 1, "available": true, "generated_at": %s, "expires_at": 1e999, "lanes": []}' % bad)
            self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE, bad)
        self.write(doc(generated_at=True))
        self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)

    def test_render_error_is_one_line_unavailable(self):
        self.write(doc())
        with patch.object(lanes_command, "clock", side_effect=ValueError("boom")):
            self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)
        with patch.object(lanes_command, "render", side_effect=None, return_value=lanes_command.UNAVAILABLE):
            with patch.object(lanes_command.adapter_commands, "reply") as reply:
                lanes_command.handle(Mock(), {"author": {"role": "owner"}})
            self.assertEqual(reply.call_args.args[2], lanes_command.UNAVAILABLE)

    def test_names_and_free_text_are_sanitised(self):
        evil = "\x1b[31m*bold* _it_ ~s~ `c` \u202eevil\u2066x\u2069\n> quote"
        self.write(doc(lanes=[{"name": evil, "state": "Waiting", "waiting_on": evil, "next": evil + "y" * 500}]))
        text = lanes_command.render(NOW)
        for bad in ("\x1b", "\u202e", "\u2066", "\u2069", "*", "_", "~", "`", ">"):
            self.assertNotIn(bad, text)
        self.assertEqual(len(text.splitlines()), 4)
        self.assertLessEqual(max(len(l) for l in text.splitlines()), lanes_command.MAX_TEXT_CHARS + 20)
        self.assertIn("…", text)

    def test_file_must_be_a_private_regular_file_of_a_trusted_owner(self):
        self.write(doc())
        self.assertNotEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)
        self.file.chmod(0o666)
        self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)
        self.file.chmod(0o620)
        self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)
        self.file.chmod(0o600)
        with patch.object(lanes_command, "trusted_owners", return_value={os.getuid() + 12345}):
            self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)
        link = self.file.with_name("link.json")
        link.symlink_to(self.file)
        with patch.dict(os.environ, {"ORKESTR_LANES_FILE": str(link)}):
            self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)
        self.file.write_bytes(b"{" + b" " * lanes_command.MAX_FILE_BYTES)
        self.assertEqual(lanes_command.render(NOW), lanes_command.UNAVAILABLE)

    def test_truncation_keeps_whole_lanes_and_counts_the_rest(self):
        lanes = [{"name": "Lane %03d %s" % (i, "n" * 40), "state": "Working", "since": NOW, "next": "x" * 100}
                 for i in range(60)]
        self.write(doc(lanes=lanes))
        text = lanes_command.render(NOW)
        self.assertLessEqual(len(text), lanes_command.MAX_REPLY_CHARS)
        lines = text.splitlines()
        self.assertRegex(lines[-2], r"^\(\+\d+ more\)$")
        self.assertEqual(lines[-1], "+2 shell jobs")
        shown = sum(1 for l in lines if l[:1].isdigit())
        self.assertEqual(int(lines[-2][2:-6]), 60 - shown)
        self.assertTrue(all(l.startswith(("Coordinator", "   Next: ")) or l[:1].isdigit() or l[:1] in "(+" for l in lines))


class LanesRoutingTests(Harness):
    def setUp(self):
        env = patch.dict(os.environ, {"ORKESTR_LANES_CONVERSATION": str(uuid.UUID(int=0x101))})
        env.start()
        self.addCleanup(env.stop)
        super().setUp()

    def command(self, n, text="/lanes"):
        status, _ = self.post(n, body=self.body(n, text=text, publicMessageId="m-" + text.strip("/ ")))
        self.assertIn(status, (200, 202))
        return [d["command"]["kind"] for d in adapter_commands.pending(self.binding(n).ledger)]

    def test_only_the_configured_conversation_is_captured(self):
        self.assertEqual(self.command(1), ["lanes"])
        self.assertEqual(self.command(2), [])
        self.assertEqual(self.command(1, "/lanes now"), ["lanes"])

    def test_env_unset_captures_nothing(self):
        with patch.dict(os.environ, {}, clear=True):
            self.assertEqual(self.command(1), [])


if __name__ == "__main__":
    unittest.main()
