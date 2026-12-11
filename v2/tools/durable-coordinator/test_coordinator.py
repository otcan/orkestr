import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch

import coordinator_worker as coordinator
from coordinator_journal import evidence_line, markers, scan_turn, split_reply


def fixture_coordinator(root):
    settings = coordinator.Settings(
        state=root, workspace=root, attachment=root / "attached.json", sessions=root,
        conversation="fixture", core=root / "core.sqlite3", model="test-model",
        effort="medium", whatsapp_header="[WhatsApp: Example]",
    )
    return coordinator.Coordinator(settings, root)


class CoordinatorTests(unittest.TestCase):
    def test_split_uses_utf8_byte_limit_and_preserves_characters(self):
        text = "é" * 6500 + "\n\n" + "🙂" * 1700
        parts = split_reply(text)
        self.assertEqual(parts, [f"(1/2)\n{'é' * 6500}", f"(2/2)\n{'🙂' * 1700}"])
        self.assertEqual(split_reply("hello"), ["hello"])
        self.assertTrue(all(len(part.encode()) <= 15006 for part in split_reply("🙂" * 8000)))

    def test_transcript_requires_completed_main_final_for_input(self):
        def event(kind, **fields):
            return json.dumps({"type": "event_msg", "payload": {"type": kind, **fields}}) + "\n"

        def item(thread, kind, content, phase=None):
            return event("item_completed", turn_id="turn", thread_id=thread,
                         item={"type": kind, "content": content, "phase": phase})

        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "rollout.jsonl"
            lines = [
                item("session", "UserMessage", [{"type": "text", "text": markers("input")[0]}]),
                item("subagent", "AgentMessage", [{"type": "Text", "text": "child"}], "final_answer"),
                item("session", "AgentMessage", [{"type": "Text", "text": "progress"}], "commentary"),
                item("session", "ToolOutput", [{"type": "Text", "text": "tool"}]),
                event("task_complete", turn_id="turn", root_turn_id="turn", last_agent_message="progress"),
                item("session", "AgentMessage", [{"type": "Text", "text": "main"}], "final_answer"),
            ]
            path.write_text("".join(lines))
            self.assertEqual(scan_turn(path, "session", 0, "input"), (True, None))
            complete = event("task_complete", turn_id="turn", root_turn_id="turn", last_agent_message="main")
            path.write_text("".join(lines) + complete)
            self.assertEqual(scan_turn(path, "session", 0, "unrelated"), (False, None))
            accepted, (turn, text, end) = scan_turn(path, "session", 0, "input")
            self.assertTrue(accepted)
            self.assertEqual((turn, text, evidence_line(path, end)), ("turn", "main", len(lines)))

    def test_poll_dedupes_repeated_core_reads_including_late_same_millisecond_alert(self):
        with tempfile.TemporaryDirectory() as directory:
            instance = fixture_coordinator(Path(directory))
            instance.initialize_cursors(10, 100)
            posts = [("a", 101, "Alert", "Alert body")]
            with instance.db:
                instance.set("session", "session")
            def query(kind, cursor):
                if kind == "message":
                    return [(11, "now", "[Chat rules fixture] ordinary", "web-11"),
                            (12, "now", "Orkestr update is finished", "web-12")] if cursor == 10 else []
                return [post for post in posts if post[1] >= cursor]
            instance.query = query
            instance.poll()
            instance.poll()
            posts.append(("b", 101, "Alert", "Alert body"))
            instance.poll()
            self.assertEqual(instance.get("sequence"), "12")
            self.assertEqual(instance.get("post_seen"), "101")
            self.assertEqual(
                [row[0] for row in instance.db.execute("SELECT key FROM inbox ORDER BY ordinal")],
                ["message-11", "post-a", "post-b"],
            )
            instance.db.close()

    def test_owner_priority_and_durable_coalescing(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            instance = fixture_coordinator(root)
            now = 1796300000
            with instance.db:
                instance.enqueue("web", "message", 1, "now", "web", "web fixture")
                instance.enqueue("peer", "message", 2, "now", "peer note", "peer fixture")
                instance.enqueue("post", "post", now * 1000, str(now * 1000), "Alert", "post fixture")
                instance.enqueue("later", "message", 5, "T5", "WhatsApp", "later fixture")
                instance.enqueue("earlier", "message", 4, "T4", "WhatsApp", "earlier fixture")
                instance.enqueue("connected", "message", 6, "now", "connected assistant", "assistant fixture")
                instance.enqueue("host", "message", 7, "now", "host tool result", "host fixture")
            instance.query = Mock(return_value=[])
            with patch.object(coordinator.time, "time", return_value=now):
                row = instance.claim(123)
            self.assertEqual(row["key"], "earlier")
            prompt = instance.input_body(row)
            self.assertLess(prompt.index("Time: T4"), prompt.index("Time: T5"))
            self.assertLess(prompt.index("later fixture"), prompt.index("peer fixture"))
            self.assertLess(prompt.index("peer fixture"), prompt.index("post fixture"))
            self.assertIn("assistant fixture", prompt)
            self.assertIn("host fixture", prompt)
            self.assertNotIn("web fixture", prompt)
            instance.db.close()

            with contextlib.closing(fixture_coordinator(root).db) as db:
                rows = db.execute("SELECT key, batch_key, offset, done FROM inbox ORDER BY ordinal").fetchall()
                self.assertEqual([tuple(row) for row in rows], [
                    ("web", None, None, 0), ("peer", "earlier", None, 0),
                    ("post", "earlier", None, 0), ("later", "earlier", None, 0),
                    ("earlier", "earlier", 123, 0), ("connected", "earlier", None, 0),
                    ("host", "earlier", None, 0),
                ])

    def test_preexisting_inflight_turn_keeps_its_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            instance = fixture_coordinator(Path(directory))
            with instance.db:
                instance.enqueue("old", "message", 1, "T1", "peer note", "pre-update fixture")
                instance.db.execute("UPDATE inbox SET offset=42 WHERE key='old'")
                instance.enqueue("new", "message", 2, "T2", "WhatsApp", "new fixture")
            row = instance.claim(500)
            self.assertEqual((row["key"], row["offset"], row["batch_key"]), ("old", 42, None))
            self.assertEqual(instance.input_body(row),
                             "Source: message / peer note. Time: T1.\n"
                             "BEGIN CORE INPUT\npre-update fixture\nEND CORE INPUT")
            instance.db.close()

    def test_stale_backlog_skips_only_proven_stale_items(self):
        with tempfile.TemporaryDirectory() as directory:
            instance = fixture_coordinator(Path(directory))
            now = 1796300000
            old = (now - 1801) * 1000
            fresh = (now - 1800) * 1000
            instance.initialize_cursors(0, 0)
            with instance.db:
                instance.enqueue("message-1", "message", 1, "old", "web", "legacy host result")

            def query(kind, cursor):
                if kind == "message":
                    return [
                        (1, "old", "Host tool result fixture", "automatic-host-result-1"),
                        (2, "old", "Host tool result fixture", "automatic-host-result-2"),
                        (3, "old", "[Note from thread fixture] peer", "peer-3"),
                        (4, "old", "[WhatsApp: Example] owner", "owner-4"),
                    ]
                if kind == "post":
                    return [("old", old, "Alert", "old fixture"), ("fresh", fresh, "Alert", "fresh fixture")]
                self.assertEqual(json.loads(cursor), [1, 2])
                return [(1, True), (2, False)]

            instance.query = query
            output = io.StringIO()
            instance.poll()
            with patch.object(coordinator.time, "time", return_value=now), contextlib.redirect_stdout(output):
                self.assertEqual(instance.claim(0)["key"], "message-4")
            self.assertEqual(set(output.getvalue().splitlines()), {"Skipped message-1", "Skipped post-old"})
            self.assertEqual(
                [tuple(row) for row in instance.db.execute("SELECT key, done FROM inbox ORDER BY ordinal")],
                [("message-1", 2), ("message-2", 0), ("message-3", 0), ("message-4", 0),
                 ("post-old", 2), ("post-fresh", 0)],
            )
            instance.db.close()

    def test_acknowledgement_is_rate_limited_across_restart_and_answers(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            instance = fixture_coordinator(root)
            with instance.db:
                instance.set("session", "same")
                instance.set("active", "1")
                for key in ("active", "answered", "waiting", "same-burst"):
                    instance.enqueue(key, "message", 1, "1970-01-01T00:01:40Z", "WhatsApp", "fixture")
                instance.db.execute("UPDATE inbox SET offset=0 WHERE key='active'")
                instance.db.execute("UPDATE inbox SET turn='finished' WHERE key='answered'")
            child = Mock()
            child.poll.return_value = None
            instance.child = child
            with patch.object(coordinator.time, "time", return_value=120):
                instance.write_attach("same")
                instance.acknowledge()
            self.assertIsNone(instance.get("last_ack"))
            with patch.object(coordinator.time, "time", return_value=121):
                instance.acknowledge()
            instance.db.close()

            instance = fixture_coordinator(root)
            instance.child = child
            with instance.db:
                instance.enqueue("next", "message", 2, "1970-01-01T00:01:40Z", "WhatsApp", "fixture")
            with patch.object(coordinator.time, "time", return_value=420):
                instance.write_attach("same")
                instance.acknowledge()
            self.assertEqual(instance.get("last_ack"), "121")
            with patch.object(coordinator.time, "time", return_value=421):
                instance.acknowledge()
            child.poll.return_value = 0
            with patch.object(coordinator.time, "time", return_value=721):
                instance.write_attach("same")
                instance.acknowledge()
            self.assertEqual(
                [row[0] for row in instance.db.execute("SELECT request_key FROM test_sink ORDER BY rowid")],
                ["codex-coordinator-ack-waiting", "codex-coordinator-ack-next"],
            )
            instance.db.close()

    def test_only_selected_session_owns_heartbeat(self):
        with tempfile.TemporaryDirectory() as directory:
            instance = fixture_coordinator(Path(directory))
            with instance.db:
                instance.set("session", "new")
                instance.set("active", "1")
            instance.write_attach("old")
            with self.assertRaises(RuntimeError):
                instance.beat()
            self.assertEqual(instance.attachment()["session"], "old")
            instance.write_attach("new", live=False)
            self.assertFalse(instance.live())
            instance.beat()
            self.assertTrue(instance.live())
            instance.db.close()


if __name__ == "__main__":
    unittest.main()
