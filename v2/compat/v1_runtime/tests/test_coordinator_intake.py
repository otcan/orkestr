from v2.compat.v1_runtime.intake_ahead import drive
from v2.compat.v1_runtime.tests import intake_fixture
from v2.compat.v1_runtime.tests.test_web_mirror import WebPeer, row


class CoordinatorIntakeTests(intake_fixture.IntakeBase):
    def test_retired_whatsapp_input_settles_without_window_or_export(self):
        request = self.peer.request

        def core(method, path, body=None, allowed=(200,)):
            status, value = request(method, path, body, allowed)
            if method == "POST" and path == "/messages":
                value["disposition"] = "coordinator_attached"
            return status, value

        self.peer.request = core
        self.enqueue()
        drive(self.worker)
        saved = self.row("first")
        self.assertEqual(saved["phase"], "completed")
        self.assertEqual(saved["settled"]["outcome"], "coordinator_attached")
        self.assertIn(saved["intake"]["message_id"], self.ledger.own_message_ids())
        self.assertEqual(self.mutations("/window"), [])
        self.assertEqual(self.ledger.messages(), [])
        self.worker = self.new_worker()
        drive(self.worker)
        self.assertEqual(len(self.mutations("/messages")), 1)

    def test_snapshot_advances_over_retired_web_input_without_mirroring_it(self):
        self.peer = WebPeer()
        self.worker = self.new_worker()
        self.ledger.set_web_cursor(10)
        self.peer.snapshot = [row(origin="coordinator_attached")]
        self.assertTrue(self.worker.discover_web())
        self.assertEqual(self.ledger.web_cursor(), 11)
        self.assertEqual(self.ledger.messages(), [])
        self.assertEqual(self.ledger.web_watches(), [])
