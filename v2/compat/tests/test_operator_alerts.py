"""Synthetic producer and notify handoff checks, with no protected configuration."""
from contextlib import redirect_stderr
import http.client
from io import StringIO
import json
import os
from pathlib import Path
import runpy
import socket
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

V2 = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(V2))
from compat import operator_alerts_client as client
from compat import operator_alerts_import as importer
from compat import operator_alerts_notify as notify

AT = 1_767_225_600.125
PROD_RULES = [
    {"match": {"environment": "development", "severity": "critical"}, "action": False, "route": "digest"},
    {"match": {"environment": "production", "severity": "warning"}, "action": True, "route": "immediate"},
]


def item(**overrides):
    return {"key": "example:prod:capacity", "severity": "warn", "title": "Capacity",
            "at": AT, **overrides}


def authority(server):
    host, port = server.getsockname()
    session = SimpleNamespace(host=host, port=port, peer_descriptor_path="synthetic",
                              owner="synthetic", source="synthetic", authority=f"{host}:{port}")

    def connect(host, port, *, timeout, **_):
        # The real pinned-peer handshake is covered by test_service_peer.
        return http.client.HTTPConnection(host, port, timeout=timeout)

    return connect, session, "synthetic-token"


class OperatorAlerts(unittest.TestCase):
    def test_notify_policy_and_untrusted_fields(self):
        default = item(summary="One\nTwo", link="https://example.invalid", case_id="C-1")
        row = notify.event(default, PROD_RULES, "example")
        self.assertEqual((row["source"], row["name"]), ("example:prod", "capacity"))
        self.assertEqual(row["what"], "One Two")
        self.assertEqual(row["case_id"], "#C-1")
        self.assertTrue(row["action_item"])
        self.assertEqual(row["event_id"], notify.event(default, PROD_RULES, "example")["event_id"])
        self.assertNotEqual(row["event_id"], notify.event(item(at=AT + 0.0001), PROD_RULES, "example")["event_id"])
        for overrides, expected in [
            ({"key": "example:dev:capacity", "severity": "crit"}, False),
            ({"key": "example:dev:capacity", "route": "immediate", "alert_action": "ACTION ITEM: yes - check"}, True),
            ({"alert_action": "ACTION ITEM: no (flapping)"}, False),
            ({"key": "usage-daily", "title": "Increase the limit?"}, True),
            ({"key": "usage-daily", "title": "Usage summary"}, False),
            ({"key": "usage-daily", "alert_action_item": True}, True),
            ({"key": "usage-daily", "severity": "crit"}, True),
            ({"severity": "info", "alert_action_item": True}, False),
            ({"severity": "ok", "title": "Resolved?"}, False),
            ({"alert_class": "daily", "title": "Decision?"}, False),
            ({"route": "digest", "severity": "crit"}, False),
        ]:
            with self.subTest(overrides=overrides):
                result = notify.event(item(**overrides), PROD_RULES, "example")
                self.assertIs(result["action_item"], expected)
        for link in ("http://example.invalid", "https://good:bad@example.invalid", "https:///bad", "javascript:void(0)"):
            self.assertIsNone(notify.event(item(link=link), [])["link"])
        capped = notify.event(item(title="é" * 300, key="q" * 200 + ":foo"), [])
        self.assertEqual(len(capped["title"].encode()), 256)
        self.assertLessEqual(len(capped["source"].encode()), 128)

    def test_dead_core_handoff_is_consumed_and_logs_one_safe_line(self):
        with tempfile.TemporaryDirectory() as temp, socket.socket() as dead:
            directory = Path(temp) / "spool"
            directory.mkdir()
            # A bound port with no listening process gives a real refusal.
            dead.bind(("127.0.0.1", 0))
            with patch.object(notify, "SPOOL", directory):
                notify.queue([item()])
            self.assertEqual(len(list(directory.glob("*.json"))), 1)
            drain = runpy.run_path(str(V2 / "tools/orkestr-alerts-drain"))["drain"]
            stderr = StringIO()
            with patch.object(client, "_authority", return_value=authority(dead)), redirect_stderr(stderr):
                drain(directory)
            self.assertFalse(list(directory.glob("*.json")))
            self.assertEqual(stderr.getvalue(), "orkestr-alerts-drain: Core request failed\n")

    @unittest.skipUnless(os.environ.get("ORKESTR_NOTIFY_PATCHED_COPY"), "requires a patched notify scratch copy")
    def test_patched_notify_delivery_and_retry_are_isolated_from_dead_core(self):
        patched = Path(os.environ["ORKESTR_NOTIFY_PATCHED_COPY"])
        namespace = runpy.run_path(str(patched))["flush"].__globals__
        flush = namespace["flush"]
        drain = runpy.run_path(str(V2 / "tools/orkestr-alerts-drain"))["drain"]
        with tempfile.TemporaryDirectory() as temp, socket.socket() as dead:
            dead.bind(("127.0.0.1", 0))
            root = Path(temp)
            spool, retry, core, log = (root / name for name in ("spool", "retry", "core", "log"))
            spool.mkdir()
            core.mkdir()
            calls = []
            outcomes = {"email": True}

            def delivery(transport, ok):
                calls.append(transport)
                return ok, "synthetic test"

            def handoff(items, *_):
                self.assertEqual(calls, ["v2", "wa", "email"])
                self.assertFalse(list((root / "inflight").glob("*.json")))
                self.assertEqual(bool(list(retry.glob("*.json"))), not outcomes["email"])
                notify.queue(items)

            overrides = {
                "LIB": root, "SPOOL": spool, "RETRY": retry, "LOCK": root / "lock", "LOG": log,
                "render_batch": lambda _: "synthetic", "record_direct": lambda *_: None,
                "mark_items": lambda *_, **__: None,
                "send_v2": lambda *_: delivery("v2", False),
                "send_whatsapp": lambda *_: delivery("wa", False),
                "send_email": lambda *_: delivery("email", outcomes["email"]),
            }
            with patch.dict(namespace, overrides), patch("runpy.run_path", return_value={"queue": handoff, "read_rules": lambda _: []}), \
                 patch.object(notify, "SPOOL", core), patch.object(client, "_authority", return_value=authority(dead)):
                (spool / "alert.json").write_text(json.dumps(item()))
                self.assertEqual(flush({}, 0, False), 0)
                self.assertFalse(list(spool.glob("*.json")))
                self.assertTrue(list(core.glob("*.json")), "flush hands off without contacting the dead Core")
                stderr = StringIO()
                with redirect_stderr(stderr):
                    drain(core)
                self.assertEqual(stderr.getvalue(), "orkestr-alerts-drain: Core request failed\n")
                self.assertFalse(list(retry.glob("*.json")))

                calls.clear()
                outcomes["email"] = False
                (spool / "alert.json").write_text(json.dumps(item(at=AT + 1)))
                self.assertEqual(flush({}, 0, False), 1)
                self.assertTrue((retry / "alert.json").exists(), "email failure still uses its original retry queue")
                with redirect_stderr(StringIO()):
                    drain(core)
                self.assertTrue((retry / "alert.json").exists(), "Core failure cannot change the delivery retry")
                self.assertFalse(list(core.glob("*.json")))
                self.assertNotIn("core_alert_handoff_failed", log.read_text())

    def test_import_reads_active_episode_and_preserves_a_stable_event_id(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            key = "example:prod:capacity"
            rows = {key: {"active": True, "severity": "warn", "title": "Capacity", "updated_at": AT},
                    "clear": {"active": False, "severity": "warn"},
                    "notice": {"active": True, "severity": "info"}}
            (path / "state.json").write_text(json.dumps(rows))
            (path / "log.jsonl").write_text("\n".join(json.dumps({
                "key": key, "event": "queued", "severity": severity, "at": at,
                "title": "Capacity", "route": "immediate",
            }) for severity, at in [
                ("warn", "2025-12-30T12:00:00+00:00"), ("ok", "2025-12-30T15:00:00+00:00"),
                ("warn", "2025-12-31T12:00:00+00:00"), ("warn", "2026-01-01T00:00:00+00:00"),
            ]))
            with patch.object(notify, "read_rules", return_value=PROD_RULES):
                first, = importer.read_events(path, rules_source="example")
                again, = importer.read_events(path, rules_source="example")
            self.assertEqual(first, again)
            self.assertEqual(first["first_seen"], 1_767_182_400_000)
            self.assertEqual(first["occurred_at"], 1_767_225_600_125)
            self.assertEqual(first["event_id"], notify.event(item(), PROD_RULES, "example")["event_id"])
            self.assertTrue(first["action_item"])
