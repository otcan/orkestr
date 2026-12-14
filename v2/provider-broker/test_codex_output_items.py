"""Item evidence survives the owned broker; it never supplies dispatch authority."""
import copy
import json
import pathlib
import unittest
from protocol import CLIPPED_NOTE, MAX_OUTPUT_FRAME, MAX_REPLY_BYTES, Refused, clip_utf8, encode
from test_protocol import opened, ready, request, turn

RUNTIME_CLIP = (pathlib.Path(__file__).resolve().parent.parent
                / "crates/orkestr-runtime/src/codex_rpc/turn/clip.rs")


def turkish_reply(size=MAX_REPLY_BYTES + 19):
    """Synthetic Turkish prose of exactly `size` UTF-8 bytes. Its letters take
    two bytes, so far fewer characters than bytes reach the 32 KiB bound; byte
    32,768 falls inside a two-byte letter."""
    sentence = "Çalışma planı güncellendi; bütçe, iş paketleri ve ölçütler şöyle sıralandı. "
    text = "."
    while len((text + sentence).encode()) <= size:
        text += sentence
    for letter in sentence:
        if len((text + letter).encode()) > size:
            break
        text += letter
    text += "." * (size - len(text.encode()))
    assert len(text.encode()) == size and len(text) < size
    return text


def active(**options):
    channel, _ = opened(**options)
    ready(channel)
    request(channel, turn(), "CommitExecution", 6)
    channel.provider({"id": 4, "result": {"turn": {"id": "synthetic-turn", "status": "inProgress"}}})
    return channel


def item(method="item/completed", phase="final_answer"):
    return {"method": method, "params": {"threadId": "synthetic-native",
        "turnId": "synthetic-turn", "item": {"type": "agentMessage",
        "id": "answer", "text": "Whole answer.", "phase": phase,
        "memoryCitation": {"unrelated": "not forwarded"}}}}


def terminal(channel, error, status="failed"):
    # App-server's wire form of the native task_complete event and its error.
    frame = {"method": "turn/completed", "params": {"threadId": "synthetic-native",
        "turn": {"id": "synthetic-turn", "status": status, "items": [],
                 "itemsView": "notLoaded", "error": error}}}
    return channel.provider(frame)["params"]["frame"]["params"]["turn"]


class OutputItems(unittest.TestCase):
    def test_plan_updates_are_whole_closed_snapshots_of_the_committed_turn(self):
        frame = {"method": "turn/plan/updated", "params": {"threadId": "synthetic-native",
                 "turnId": "synthetic-turn", "explanation": "discard this prose",
                 "plan": [{"step": "Check\x00 files", "status": "inProgress"},
                          {"step": "Store Bearer\t" + "example" * 5, "status": "pending"},
                          {"step": "Open <report>", "status": "completed"}]}}
        channel, _ = opened(plan_snapshots=True)
        ready(channel)
        self.assertIsNone(channel.provider(frame))
        request(channel, turn(), "CommitExecution", 6)
        self.assertIsNone(channel.provider(frame))
        channel = active(plan_snapshots=True)
        clean = channel.provider(frame)["params"]["frame"]
        self.assertEqual(clean, {"method": "turn/plan/updated", "params": {
            "threadId": "synthetic-native", "turnId": "synthetic-turn",
            "items": [{"text": "Check files", "status": "in_progress"},
                      {"text": "Store [redacted]", "status": "pending"},
                      {"text": "Open <report>", "status": "completed"}]}})
        self.assertFalse(channel.activity)
        self.assertIsNone(channel.provider(dict(frame, method="item/plan/delta")))
        self.assertFalse(channel.side_effects)
        for key in ("threadId", "turnId"):
            self.assertIsNone(channel.provider(dict(frame, params=dict(frame["params"], **{key: "foreign"}))))
        self.assertEqual(channel.provider(dict(frame, params=dict(frame["params"], plan=[])))
                         ["params"]["frame"]["params"]["items"], [])
        channel.retired_turns.add("retired-turn")
        self.assertIsNone(channel.provider(dict(frame, params=dict(frame["params"], turnId="retired-turn"))))
        self.assertEqual(channel.provider(item())["params"]["frame"]["params"]["item"]["text"],
                         "Whole answer.")
        channel.cancelled = True
        self.assertIsNone(channel.provider(frame))
        terminal(channel, None, "interrupted")
        self.assertIsNone(channel.provider(frame))

    def test_bad_plan_payloads_drop_without_refusing_the_run(self):
        def step(text, status="pending"):
            return {"step": text, "status": status}
        channel = active(plan_snapshots=True)
        self.assertIsNone(channel.provider({"method": "turn/plan/updated"}))
        for plan in (None, {}, [step("x", "unknown")], [step("good"), {}],
                     [step("\ud800")], [step(" \x00 ")]):
            with self.subTest(plan_type=type(plan)):
                self.assertIsNone(channel.provider({"method": "turn/plan/updated", "params": {
                    "threadId": "synthetic-native", "turnId": "synthetic-turn", "plan": plan}}))
        self.assertEqual(terminal(channel, None, "completed")["status"], "completed")

    def test_plan_updates_require_opt_in_and_keep_the_existing_turn_protocol(self):
        frame = {"method": "turn/plan/updated", "params": {"threadId": "synthetic-native",
                 "turnId": "synthetic-turn", "plan": [{"step": "Check sample", "status": "pending"}]}}
        for options in ({}, {"plan_snapshots": False}):
            channel = active(**options)
            self.assertIsNone(channel.provider(frame))
            self.assertEqual(channel.provider(item())["params"]["frame"]["method"], "item/completed")
            self.assertEqual(terminal(channel, None, "completed")["status"], "completed")
        with self.assertRaises(Refused):
            opened(plan_snapshots="true")

    def test_plan_projection_clips_utf8_item_count_and_encoded_bytes(self):
        channel = active(plan_snapshots=True)

        def snapshot(labels):
            frame = {"method": "turn/plan/updated", "params": {"threadId": "synthetic-native",
                     "turnId": "synthetic-turn", "plan": [
                         {"step": label, "status": "pending"} for label in labels]}}
            return channel.provider(frame)["params"]["frame"]["params"]["items"]

        label = "é" * 129
        self.assertEqual(snapshot([label, "a\u202e\u2028\u2029\u2066\u200e\u200f\u061c\u2060b"] + ["sample"] * 31),
                         [{"text": "é" * 126 + "…", "status": "pending"},
                          {"text": "ab", "status": "pending"}]
                         + [{"text": "sample", "status": "pending"}] * 30)
        items = snapshot(['"' * 256] * 33)
        self.assertEqual(len(items), 32)
        self.assertTrue(all(item["text"].endswith("…") for item in items))
        self.assertLessEqual(len(json.dumps(items, ensure_ascii=False, separators=(",", ":")).encode()), 8192)

    def test_native_policy_error_before_any_answer(self):
        for field, code in (("codexErrorInfo", "misalignmentPolicyViolation"),
                            ("codex_error_info", "misalignment_policy_violation")):
            with self.subTest(field=field):
                error = {"message": "Synthetic failure.", field: code}
                self.assertEqual(terminal(active(), error), {
                    "id": "synthetic-turn", "status": "failed", "items": [],
                    "itemsView": "notLoaded", "error": {"class": "policy"}, "sideEffects": False})
                self.assertNotIn("error", terminal(active(), {"message": code}))
                self.assertNotIn("error", terminal(active(), error, status="interrupted"))

    def test_native_policy_error_during_remote_compaction(self):
        channel = active()
        compaction = channel.provider({"method": "item/started", "params": {
            "threadId": "synthetic-native", "turnId": "synthetic-turn",
            "item": {"type": "contextCompaction", "id": "synthetic-compaction"}}})
        self.assertEqual(compaction["params"]["frame"], {"method": "turn/activity", "params": {
            "threadId": "synthetic-native", "turnId": "synthetic-turn"}})
        error = {"message": "Synthetic compaction failure.",
                 "codexErrorInfo": "misalignmentPolicyViolation", "additionalDetails": None,
                 "misalignment": None}
        self.assertIsNone(channel.provider({"method": "error", "params": {
            "threadId": "synthetic-native", "turnId": "synthetic-turn", "willRetry": False,
            "error": error}}))
        self.assertEqual(terminal(channel, error), {
            "id": "synthetic-turn", "status": "failed", "items": [],
            "itemsView": "notLoaded", "error": {"class": "policy"}, "sideEffects": False})

    def test_bound_item_identity_phase_and_text_survive_without_other_metadata(self):
        for phase in (None, "commentary", "partial_answer", "final_answer"):
            channel = active()
            clean = channel.provider(item(phase=phase))["params"]["frame"]
            self.assertEqual(clean["params"]["item"], {"type": "agentMessage",
                "id": "answer", "text": "Whole answer.", "phase": phase})
            self.assertFalse(channel.terminal)
            frame = {"method": "item/agentMessage/delta", "params": {
                "threadId": "synthetic-native", "turnId": "synthetic-turn",
                "itemId": "answer", "delta": ".", "unrelated": "discarded"}}
            clean = channel.provider(frame)["params"]["frame"]["params"]
            self.assertEqual(clean["itemId"], "answer")
            self.assertNotIn("unrelated", clean)

    def test_async_question_delivery_survives_and_unknown_delivery_refuses(self):
        frame = item()
        frame["params"]["item"]["delivery"] = "async"
        frame["params"]["item"]["questions"] = [{"title": "Which period?"}]
        clean = active().provider(frame)["params"]["frame"]["params"]["item"]
        self.assertEqual(clean, {"type": "agentMessage", "id": "answer", "text": "Whole answer.",
                                 "phase": "final_answer", "delivery": "async"})
        frame["params"]["item"]["delivery"] = "later"
        with self.assertRaises(Refused):
            active().provider(frame)

    def test_an_answer_the_provider_hides_or_blocks_is_never_forwarded(self):
        shown = {"moderated": True, "display": {"mode": "show", "version": 1, "trustedContacts": "check",
                 "annotation": {"kind": "wellbeingHelpline", "subject": "answer"}}}
        plain = {"moderated": True, "display": {"mode": "show", "version": 1, "trustedContacts": "skip"}}
        for moderation in (None, {"moderated": False}, {"moderated": False, "display": None}, shown, plain):
            frame = item()
            frame["params"]["item"]["moderation"] = moderation
            clean = active().provider(frame)["params"]["frame"]["params"]["item"]
            self.assertEqual(clean["text"], "Whole answer.")
            self.assertNotIn("moderation", clean)
        completed = {"method": "turn/completed", "params": {"threadId": "synthetic-native",
                     "turn": {"id": "synthetic-turn", "status": "completed"}}}
        for moderation in ({"moderated": True, "display": {"mode": "block", "version": 1,
                                                          "reason": {"kind": "cyber"}}},
                           {"moderated": True, "display": {"mode": "hide", "version": 1,
                                                          "replacement": {"kind": "wellbeingPromptHelpline"}}},
                           {"moderated": True, "display": {"mode": "later"}},
                           {"moderated": True, "display": {"mode": "show", "trustedContacts": "check"}},
                           {"moderated": True, "display": {"mode": "show", "version": 2, "trustedContacts": "check"}},
                           {"moderated": True, "display": {"mode": "show", "version": True, "trustedContacts": "check"}},
                           {"moderated": True, "display": {"mode": "show", "version": 1}},
                           {"moderated": True, "display": {"mode": "show", "version": 1, "trustedContacts": "check",
                                                          "annotation": {"kind": "other", "subject": "answer"}}},
                           {"moderated": True, "display": "block"}, "block",
                           {"moderated": True, "display": None}, {"moderated": True},
                           {"moderated": "yes", "display": None}, {"display": None}):
            with self.subTest(moderation=moderation):
                # Streamed: the completed item is dropped, the turn fails with the policy class.
                channel = active()
                answer = item()
                answer["params"]["item"]["moderation"] = moderation
                self.assertIsNone(channel.provider(answer))
                terminal = channel.provider(copy.deepcopy(completed))["params"]["frame"]["params"]["turn"]
                self.assertEqual(terminal, {"id": "synthetic-turn", "status": "failed",
                                            "error": {"class": "policy"}, "sideEffects": False})
                self.assertNotIn("Whole answer.", json.dumps(terminal))
                # Only in the turn summary: removed there, same policy terminal.
                summary = copy.deepcopy(completed)
                summary["params"]["turn"]["items"] = [answer["params"]["item"]]
                terminal = active().provider(summary)["params"]["frame"]["params"]["turn"]
                self.assertEqual((terminal["status"], terminal["error"], terminal["items"]),
                                 ("failed", {"class": "policy"}, []))
        # Codex's turn/moderationMetadata (experimental-API clients only) is
        # never forwarded and decides nothing: the item's own field decides.
        channel = active()
        self.assertIsNone(channel.provider({"method": "turn/moderationMetadata", "params": {
            "threadId": "synthetic-native", "turnId": "synthetic-turn", "metadata": {"final_answer_moderation": {
                "item_id": "answer", "moderated": True, "display": {"mode": "block", "version": 1}}}}}))
        self.assertEqual(channel.provider(item())["params"]["frame"]["params"]["item"]["text"], "Whole answer.")
        # An interrupted turn stays interrupted (Runtime keeps an owner stop a
        # stop) but carries the policy class, so it is never a capacity retry.
        channel = active()
        answer = item()
        answer["params"]["item"]["moderation"] = {"moderated": True}
        channel.provider(answer)
        interrupted = copy.deepcopy(completed)
        interrupted["params"]["turn"]["status"] = "interrupted"
        terminal = channel.provider(interrupted)["params"]["frame"]["params"]["turn"]
        self.assertEqual((terminal["status"], terminal["error"]), ("interrupted", {"class": "policy"}))

    def test_terminal_summary_retains_only_bounded_agent_items(self):
        channel = active()
        frame = {"method": "turn/completed", "params": {"threadId": "synthetic-native",
            "turn": {"id": "synthetic-turn", "status": "completed", "itemsView": "summary",
                "items": [item()["params"]["item"], {"type": "commandExecution", "command": "discarded"}]}}}
        clean = channel.provider(frame)["params"]["frame"]["params"]["turn"]
        self.assertEqual(clean["itemsView"], "summary")
        self.assertEqual(clean["items"], [{"type": "agentMessage", "id": "answer",
            "text": "Whole answer.", "phase": "final_answer"}])

    def test_item_metadata_does_not_bypass_commit_thread_turn_or_terminal_fences(self):
        channel, _ = opened()
        ready(channel)
        with self.assertRaises(Refused):
            channel.provider(item())
        for key in ("threadId", "turnId"):
            frame = item()
            frame["params"][key] = "foreign"
            with self.assertRaises(Refused):
                active().provider(frame)
        channel = active()
        channel.provider({"method": "turn/completed", "params": {
            "threadId": "synthetic-native", "turn": {"id": "synthetic-turn", "status": "completed"}}})
        with self.assertRaises(Refused):
            channel.provider(item())

    def test_invalid_item_fields_and_summary_bounds_refuse(self):
        for key, value in (("id", ""), ("id", "x" * 513), ("text", 1),
                           ("phase", "analysis"), ("phase", False)):
            frame = item()
            frame["params"]["item"][key] = value
            with self.subTest(key=key), self.assertRaises(Refused):
                active().provider(frame)
        for items, view in (({}, "full"), ([{}] * 129, "summary"), ([], "unknown")):
            frame = {"method": "turn/completed", "params": {"threadId": "synthetic-native",
                "turn": {"id": "synthetic-turn", "status": "completed", "items": items, "itemsView": view}}}
            with self.assertRaises(Refused):
                active().provider(frame)

    def test_reply_over_the_bound_is_cut_on_a_character_boundary_and_marked(self):
        full = turkish_reply()
        kept = full.encode()[:MAX_REPLY_BYTES].decode("utf-8", "ignore")
        frame = item()
        frame["params"]["item"]["text"] = full
        channel = active()
        output = channel.provider(frame)
        clean = output["params"]["frame"]["params"]["item"]
        self.assertEqual(clean, {"type": "agentMessage", "id": "answer", "text": kept,
                                 "phase": "final_answer", "clipped": True})
        # Byte 32,768 is inside a letter: the cut keeps the whole letters before it.
        self.assertEqual(len(clean["text"].encode()), MAX_REPLY_BYTES - 1)
        self.assertTrue(full.startswith(clean["text"]))
        self.assertFalse(channel.terminal)
        # The escaped broker frame still fits the transport bound.
        self.assertLessEqual(len(encode(output)), MAX_OUTPUT_FRAME + 1)
        terminal = {"method": "turn/completed", "params": {"threadId": "synthetic-native",
            "turn": {"id": "synthetic-turn", "status": "completed", "itemsView": "full",
                     "items": [frame["params"]["item"]]}}}
        items = channel.provider(terminal)["params"]["frame"]["params"]["turn"]["items"]
        self.assertEqual(items, [clean])

    def test_a_cut_reply_of_control_characters_still_fits_one_output_frame(self):
        # Worst case for ASCII-only JSON: every byte becomes a six-byte \u00XX.
        frame = item()
        frame["params"]["item"]["text"] = "\x01" * (MAX_REPLY_BYTES + 100)
        output = active().provider(frame)
        clean = output["params"]["frame"]["params"]["item"]
        self.assertEqual(len(clean["text"].encode()), MAX_REPLY_BYTES)
        self.assertTrue(clean["clipped"])
        raw = encode(output)
        self.assertGreater(len(raw), 6 * MAX_REPLY_BYTES)
        self.assertLessEqual(len(raw), MAX_OUTPUT_FRAME + 1)

    def test_clip_utf8_keeps_text_within_the_bound_unchanged(self):
        for text in ("", "Whole answer.", "ş" * (MAX_REPLY_BYTES // 2), "x" * MAX_REPLY_BYTES):
            self.assertEqual(clip_utf8(text), (text, False))
        sample = "aş🦀ı"  # 1 + 2 + 4 + 2 bytes
        for size, expected in ((1, "a"), (2, "a"), (3, "aş"), (6, "aş"), (7, "aş🦀"), (8, "aş🦀")):
            self.assertEqual(clip_utf8(sample, size), (expected, True))
        self.assertEqual(clip_utf8(sample, 9), (sample, False))

    def test_runtime_appends_the_same_note(self):
        if not RUNTIME_CLIP.exists():
            self.skipTest("Runtime source is not part of this tree")
        self.assertIn(json.dumps(CLIPPED_NOTE), RUNTIME_CLIP.read_text())

    def test_non_agent_items_never_become_tool_authority(self):
        channel = active()
        frame = item()
        frame["params"]["item"] = {"type": "commandExecution", "command": "untrusted"}
        # The first model item yields only a closed activity marker (no item
        # content) for Runtime's stall watchdog; later ones nothing at all.
        marker = channel.provider(frame)["params"]["frame"]
        self.assertEqual(marker, {"method": "turn/activity", "params": {
            "threadId": "synthetic-native", "turnId": "synthetic-turn"}})
        self.assertIsNone(channel.provider(frame))
        self.assertFalse(channel.terminal)
        self.assertIsNone(channel.pending)
        denied = copy.deepcopy(frame)
        denied["method"] = "item/tool/call"
        with self.assertRaises(Refused):
            channel.provider(denied)


if __name__ == "__main__":
    unittest.main()
