import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from v2.compat.v1_runtime import needs_you, outbound_text, worker as worker_module
from v2.compat.v1_runtime.ledger import Ledger
from v2.compat.v1_runtime.worker import Worker
from v2.compat.v1_runtime.tests.test_worker import Peer

FOOTER = "—\n*Needs you here (1)*\n2 · Publish the draft? Reply 2 yes / 2 no"
OWNER = {"role": "owner", "id": "owner@example.test", "label": "Owner", "labelled": True}


class NeedsYouTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "ledger.sqlite3"
        self.ledger = Ledger(self.path, {"test_scope": "needs-you"})
        self.peer = Peer(unique_acceptances=True)
        self.peer.features = {needs_you.FEATURE, "message_author"}
        self.worker = Worker(self.peer, self.ledger, progress_updates=True, legacy_companions=True)
        self.footer = {"text": FOOTER, "items": [{"number": 2, "revision": 1}]}
        self.reads = []

    def enqueue(self, message_id, text="Draft the report.", author=OWNER, **fields):
        body = dict(publicMessageId=message_id, publicThreadId="thread", chatId="chat",
                    accountId="account", text=text)
        data, _ = self.ledger.enqueue(dict(body, **fields), author=author)
        return data

    def request(self, method, route, **kwargs):
        if route == "/ledger/whatsapp-footer":
            self.reads.append(kwargs["body"]["text"])
            return 200, {"footer": self.footer}
        return self.original(method, route, **kwargs)

    def test_opted_in_work_has_no_answer_binding_and_keeps_numbered_suffix_last(self):
        work = "—\n*This thread*\n🟡 Waiting · Report · Review scheduled"
        for footer in [dict(text="", items=[], work=work), dict(self.footer, work=work)]:
            reply = {"text":"Update"}
            needs_you.append(reply, footer, include_work=True)
            self.assertTrue(reply["text"].startswith("Update\n\n" + work))
            self.assertEqual(reply["text"].count(work), 1)
            if footer["text"]:
                self.assertTrue(reply["text"].endswith(FOOTER))
                self.assertEqual(reply[needs_you.KEY]["items"], self.footer["items"])
            else:
                self.assertNotIn("items", reply[needs_you.KEY])

    def test_default_final_omits_work_but_retains_exact_question_and_binding(self):
        self.original = self.peer.request
        self.peer.request = self.request
        self.footer["work"] = "Routine task summary"
        self.worker.step(self.enqueue("question"))
        final = self.ledger.messages()[-1]
        self.assertEqual(final["text"], "deep result\n\n" + FOOTER)
        with self.ledger.connect() as db:
            row = db.execute("SELECT message FROM exports WHERE export_id=?", (final["id"],)).fetchone()
        self.assertEqual(json.loads(row[0])[needs_you.KEY],
                         {"text": FOOTER, "items": [{"number": 2, "revision": 1}]})
        self.assertEqual(self.footer["work"], "Routine task summary", "the source receipt is unchanged")

    def test_default_work_only_footer_leaves_the_answer_and_binding_unchanged(self):
        self.original = self.peer.request
        self.peer.request = self.request
        self.footer = dict(text="", items=[], work="Routine task summary")
        self.worker.step(self.enqueue("ordinary"))
        final = self.ledger.messages()[-1]
        self.assertEqual(final["text"], "deep result")
        with self.ledger.connect() as db:
            row = db.execute("SELECT message FROM exports WHERE export_id=?", (final["id"],)).fetchone()
        self.assertNotIn(needs_you.KEY, json.loads(row[0]))

    def test_progress_has_no_footer_and_final_reuses_its_journaled_text(self):
        self.original = self.peer.request
        phase = ["running"]

        def request(method, route, **kwargs):
            if route.split("?")[0] == "/execution" and phase[0] == "running":
                return 200, dict(run_id="deep-run", revision=1, phase="running", progress={"payload_id": "progress"})
            if route == "/payloads/progress":
                return 200, dict(run_id="deep-run", payload_id="progress", text="Checking the draft.")
            return self.request(method, route, **kwargs)

        self.peer.request = request
        data = self.enqueue("p1")
        with patch.object(worker_module, "PROGRESS_INTERVAL_S", 0), patch.object(outbound_text, "PROGRESS_SETTLE_S", 0):
            self.worker.step(data)
            self.worker.step(self.ledger.next_input())
            self.assertEqual(self.ledger.messages()[-1]["text"], "Checking the draft.")
            self.assertEqual(self.reads, [])
            phase[0] = "finished"
            self.worker.step(self.ledger.next_input())

        final = self.ledger.messages()[-1]
        self.assertEqual(final["text"], "deep result\n\n" + FOOTER)
        self.assertEqual(self.reads, ["deep result"])
        self.assertNotIn(needs_you.KEY, final)
        self.worker.ledger = Ledger(self.path, {"test_scope": "needs-you"})
        self.footer = None  # The latest Core state changed before transport replay.
        self.assertEqual(needs_you.prepare(self.worker, final["id"], "deep result")["text"], FOOTER)
        self.assertEqual(self.worker.ledger.messages()[-1]["text"], final["text"])
        self.assertEqual(self.reads, ["deep result"])

    def test_no_reply_and_suppressed_final_skip_footer_lookup(self):
        self.original = self.peer.request

        def request(method, route, **kwargs):
            status, value = self.request(method, route, **kwargs)
            return (status, dict(value, text="NO_REPLY")) if route == "/payloads/deep-payload" else (status, value)

        self.peer.request = request
        self.worker.step(self.enqueue("silent"))
        self.assertTrue(self.ledger.messages()[-1]["noReply"])
        self.peer.request = self.request
        with patch.object(worker_module, "repeats_fast", return_value=True):
            self.worker.step(self.enqueue("suppressed"))
        self.assertEqual(self.ledger.messages()[-1]["text"], "NO_REPLY")
        self.assertEqual(self.reads, [])

    def test_no_footer_from_core_leaves_the_final_alone(self):
        self.original = self.peer.request
        self.peer.request = self.request
        self.footer = None
        self.worker.step(self.enqueue("ordinary"))
        self.assertEqual(self.ledger.messages()[-1]["text"], "deep result")
        self.assertEqual(self.reads, ["deep result"])

    def export(self, key, number=None):
        data = self.enqueue(key)
        reply = dict(id=key + "-reply", text="Final", parentMessageId=data["remote_id"],
                     role="assistant", state="completed", phase="final_answer")
        if number is not None:
            needs_you.append(reply, dict(text=FOOTER, items=[dict(number=number, revision=1)]))
        self.ledger.complete(data, reply)

    def ack(self, key, at, outcome="delivered", **extra):
        self.ledger.acknowledge(key + "-reply", dict(outcome=outcome, deliveredAt=at,
            parentPublicMessageId=key, outboxJobId=key + "-outbox", **extra))

    def test_latest_final_without_a_footer_blocks_unquoted_numbers_but_preserves_exact_quotes(self):
        self.export("older", 2)
        self.ack("older", "2026-01-02T03:04:01Z",
                 connectorMessageIds=["footer-id"], footerMessageIds=["footer-id"])
        self.export("latest")
        self.assertEqual(self.enqueue("pending", "2 yes")["whatsapp_ledger_reply"]["items"], [])
        self.ack("latest", "2026-01-02T03:04:02Z", connectorMessageIds=["final-id"])
        self.assertEqual(self.enqueue("unquoted", "2 yes")["whatsapp_ledger_reply"]["items"], [])
        quoted = self.enqueue("quoted", "2 yes", replyTo=dict(messageId="footer-id", isOwnReply=True))
        self.assertEqual(quoted["whatsapp_ledger_reply"],
                         dict(text="2 yes", items=[dict(number=2, revision=1)], quoted=True))

    def test_only_delivery_in_this_chat_supplies_evidence_and_intake_freezes_it(self):
        for key, number in (("earlier", 2), ("later", 7), ("suppressed", 8)):
            self.export(key, number)
        self.ack("later", "2026-01-02T03:04:02Z", connectorMessageIds=["later-id"])
        self.ack("earlier", "2026-01-02T03:04:01Z",
                 connectorMessageIds=["true_chat_FIRST", "true_chat_FOOTER"], footerMessageIds=["true_chat_FOOTER"])
        self.ack("suppressed", "2026-01-02T03:04:03Z", outcome="suppressed")

        def quote(message_id):
            return dict(messageId=message_id, isOwnReply=True, text="Earlier excerpt")

        data = self.enqueue("owner-answer", "[WhatsApp: Example]\n\n7 yes")
        self.assertEqual(data["whatsapp_ledger_reply"], dict(text="7 yes", items=[dict(number=7, revision=1)], quoted=False))
        earlier = self.enqueue("quoted", "[WhatsApp: Example]\n\n[Replying to Orkestr message]\n\nyes",
                               replyTo=quote("FOOTER"))
        self.assertEqual(earlier["whatsapp_ledger_reply"], dict(text="yes", items=[dict(number=2, revision=1)], quoted=True))
        wrong = self.enqueue("wrong-chunk", "2 yes", replyTo=quote("FIRST"))
        self.assertEqual(wrong["whatsapp_ledger_reply"]["items"], [])
        self.assertEqual(self.enqueue("another-chat", "7 yes", chatId="other")["whatsapp_ledger_reply"]["items"], [])
        self.assertNotIn("whatsapp_ledger_reply", self.enqueue("member", "7 yes", author=dict(OWNER, role="member")))

        self.export("unsent", 9)
        self.assertEqual(self.enqueue("in-flight", "7 yes")["whatsapp_ledger_reply"]["items"], [])
        self.ack("unsent", "2026-01-02T03:04:04Z", connectorMessageIds=["unsent-id"])
        self.assertEqual(self.enqueue("owner-answer", "[WhatsApp: Example]\n\n7 yes"), data)
        self.original = self.peer.request
        self.peer.request = self.request
        self.worker.step(data)
        sent = next(body for route, body in self.peer.mutations if route == "/messages")
        self.assertEqual(sent["text"], "[WhatsApp: Example]\n\nOwner: 7 yes")
        self.assertEqual(sent["whatsapp_ledger_reply"], data["whatsapp_ledger_reply"])
        with self.ledger.connect() as db:
            exported = db.execute("SELECT message FROM exports WHERE export_id='earlier-reply'").fetchone()[0]
        self.assertEqual(json.loads(exported)[needs_you.KEY]["text"], FOOTER)
