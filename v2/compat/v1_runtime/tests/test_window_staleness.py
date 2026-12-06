"""A frozen window request whose window has moved on is rebuilt, never replayed for good.

2026-12-01: a chat's input replayed one frozen POST /window every few seconds
for a day; Core answered each replay with 503 because the window the request
named had long closed. After three uncertain answers the adapter now checks
Core's current window and rebuilds only a provably outdated request.
"""
import copy
import json
import unittest

from v2.compat.v1_runtime import rust_client, window_staleness
from v2.compat.v1_runtime.rust_client import ClientError
from v2.compat.v1_runtime.tests import test_refusals as fixture


class WindowStalenessTests(unittest.TestCase):
    def setUp(self):
        self.f = fixture.RefusalTests("run")
        self.f.setUp()
        self.addCleanup(self.f.doCleanups)
        self.f.ledger.enqueue(fixture.body("first"))
        self.mode, self.current, self.posts = "unknown", None, []
        original = self.f.peer.request

        def request(method, route, body=None, allowed=(200,)):
            if route == "/window" and method == "GET" and self.current is not None:
                if self.current == "unreadable":
                    raise ClientError("unexpected_status", 503)
                return 200, copy.deepcopy(self.current)
            if method == "POST" and route == "/window":
                self.posts.append(copy.deepcopy(body))
                if self.mode == "unknown":
                    raise ClientError("unexpected_status", 503)
                if self.mode == "refused":
                    return 409, {"error": {"code": "window_fenced"}}
                if self.mode == "handoff":
                    return 409, {"error": {"code": "provider_policy_handoff_blocked"}}
                if self.mode == "queued":
                    return 202, dict(state="queued", **{k: body[k] for k in (
                        "request_key", "input_message_id", "input_event_id", "input_request_key")})
            return original(method, route, body=body, allowed=allowed)

        self.f.peer.request = request
        # The first pass admits the input and freezes its window request (first uncertain answer).
        self.f.worker.run_once(fixture.Stop())
        self.frozen = self.row()["window_request"]

    def row(self, public="first"):
        with self.f.ledger.connect() as db:
            return json.loads(db.execute("SELECT data FROM inputs WHERE public_id=?", (public,)).fetchone()[0])

    LATER = "33333333-2222-4333-8444-555555555555"

    def moved_on(self):
        # Core's current window is a later generation than the one the frozen request names.
        opened = 1_800_000_000_000
        self.current = dict(window_id=self.LATER, conversation_id=self.f.peer.conversation,
                            generation=self.frozen["expected_generation"] + 3, state="closed",
                            predecessor_window_id=None, limits=rust_client.LIMITS, opened_at_ms=opened,
                            work_deadline_ms=opened + 900000, expires_at_ms=opened + 930000)

    def passes(self, n):
        for _ in range(n):
            self.f.worker.run_once(fixture.Stop())

    def test_an_unchanged_window_keeps_the_frozen_request(self):
        self.passes(4)
        self.assertEqual(self.posts, [self.frozen] * 5)
        self.assertEqual(self.row()["window_request"], self.frozen)

    def test_a_request_whose_window_moved_on_is_rebuilt_once_and_admitted(self):
        self.moved_on()
        self.passes(2)  # second and third uncertain answer: provably outdated, dropped
        row = self.row()
        self.assertNotIn("window_request", row)
        self.assertEqual(row["superseded_window_requests"], [self.frozen["request_key"]])
        self.mode = None
        self.passes(1)
        self.assertEqual(self.posts[:3], [self.frozen] * 3)
        rebuilt = self.posts[3]
        self.assertNotEqual(rebuilt["request_key"], self.frozen["request_key"])
        self.assertEqual(rebuilt["input_event_id"], self.frozen["input_event_id"])
        self.assertEqual(rebuilt["input_message_id"], self.frozen["input_message_id"])
        # The rebuild was frozen against Core's current window (the fixture's request builder is synthetic).
        self.assertEqual(self.row()["previous_window"]["window_id"], self.LATER)
        # Nothing was posted twice and nothing retired.
        self.assertEqual(len([b for r, b in self.f.peer.mutations if r == "/messages"]), 1)
        self.assertFalse(any(route.endswith("/retire") for route, _ in self.f.peer.mutations))

    def test_an_unreadable_window_keeps_the_frozen_request(self):
        self.current = "unreadable"
        self.passes(3)
        self.assertEqual(self.row()["window_request"], self.frozen)
        self.assertEqual({b["request_key"] for b in self.posts}, {self.frozen["request_key"]})

    def test_an_input_held_for_review_is_never_rebuilt(self):
        data = self.row()
        data["window_refusal"] = {"code": "window_fenced", "observed_at": 1.0}
        self.f.ledger.save(data)
        self.moved_on()
        self.passes(4)
        row = self.row()
        self.assertEqual(row["window_request"], self.frozen)
        self.assertIn("window_refusal", row)

    def test_a_request_core_once_queued_is_never_rebuilt(self):
        # Review: Core's queue entry may still dispatch the frozen request; a new key cannot replace it.
        self.mode = "queued"
        self.passes(1)
        self.assertTrue(self.row()["window_server_queued"])
        self.mode = "unknown"
        self.moved_on()
        self.passes(4)
        self.assertEqual(self.row()["window_request"], self.frozen)
        self.assertEqual({b["request_key"] for b in self.posts}, {self.frozen["request_key"]})

    def test_a_request_queued_behind_a_provider_handoff_is_never_rebuilt(self):
        # "Input is queued" (ORK-837): Core holds the request durably, like a 202 queue row.
        self.mode = "handoff"
        self.passes(1)
        self.assertTrue(self.row()["window_server_queued"])
        self.mode = "unknown"
        self.moved_on()
        self.passes(4)
        self.assertEqual({b["request_key"] for b in self.posts}, {self.frozen["request_key"]})

    def test_a_row_queued_before_the_flag_existed_is_never_rebuilt(self):
        for phase in ("waiting_for_window_dispatch", "waiting_for_window"):
            data = self.row()
            data["phase"] = phase
            data.pop("window_server_queued", None)
            self.f.ledger.save(data)
            self.moved_on()
            for _ in range(3):
                data = self.row()
                self.assertFalse(window_staleness.note_uncertain(self.f.worker, data, ClientError("x", 503)))
            self.assertEqual(self.row()["window_request"], self.frozen)

    def test_outdated_rule(self):
        active = {"window_id": "w", "state": "active", "generation": 4}
        self.assertFalse(window_staleness.outdated({"window_id": "w", "expected_generation": 4}, active))
        self.assertTrue(window_staleness.outdated({"window_id": "w", "expected_generation": 4},
                                                  dict(active, state="closed")))
        self.assertTrue(window_staleness.outdated({"window_id": "w", "expected_generation": 4}, None))
        self.assertFalse(window_staleness.outdated({"window_id": None, "expected_generation": 4},
                                                   dict(active, state="closed")))
        self.assertTrue(window_staleness.outdated({"window_id": None, "expected_generation": 4},
                                                  dict(active, generation=5)))
        self.assertFalse(window_staleness.outdated({"window_id": None, "expected_generation": 0}, None))


if __name__ == "__main__":
    unittest.main()
