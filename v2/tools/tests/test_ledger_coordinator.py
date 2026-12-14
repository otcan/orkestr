"""Offline custody, configuration and facade pin checks for the coordinator."""
from contextlib import nullcontext
import hashlib
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

V2 = Path(__file__).resolve().parents[2]
loader = SourceFileLoader("ledger_coordinator", str(V2 / "tools" / "orkestr-ledger-coordinator"))
spec = spec_from_loader(loader.name, loader)
coordinator = module_from_spec(spec)
loader.exec_module(coordinator)


class CoordinatorConfigTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name).resolve() / "client.json"
        self.config = {
            "runtime_directory": "/var/lib/example/runtime",
            "runtime_files": dict.fromkeys(coordinator.service_client.RUNTIME_FILES, "a" * 64),
            "credentials_path": "/etc/example/credential.json",
            "origin": "https://example.invalid",
            "loopback_url": "http://127.0.0.1:8080",
            "expected_owner": "00000000-0000-4000-8000-000000000001",
            "expected_source": "b" * 40,
            "peer_descriptor_path": "/run/example/peer.json",
            "conversation_id": "00000000-0000-4000-8000-000000000002",
        }

    def write(self, raw, mode=0o600):
        self.path.write_text(raw)
        self.path.chmod(mode)

    def assert_refused(self, raw, code, mode=0o600):
        self.write(raw, mode)
        with self.assertRaises(coordinator.service_client.ServiceError) as failure:
            coordinator.read_config(self.path)
        self.assertEqual(failure.exception.code, code)

    def test_client_reads_coordinator_config(self):
        self.write(json.dumps(self.config))
        with patch.object(coordinator, "CONFIG", self.path), patch.object(coordinator, "os") as tool_os:
            tool_os.geteuid.return_value = 0
            with self.assertRaisesRegex(coordinator.service_client.ServiceError, "credential_path_refused"):
                coordinator.CoordinatorClient()

    def test_accepts_exact_shape_and_size_limit(self):
        self.write(json.dumps(self.config).ljust(16384))
        self.assertEqual(coordinator.read_config(self.path), self.config)

    def test_refuses_wrong_fields_and_duplicate_keys(self):
        missing = dict(self.config)
        del missing["conversation_id"]
        raw = json.dumps(self.config)
        cases = {
            "extra field": json.dumps(dict(self.config, cache_path="/var/lib/example/cache")),
            "missing field": json.dumps(missing),
            "duplicate key": raw[:-1] + ', "conversation_id": null}',
            "duplicate runtime key": raw.replace('"runtime_files": {', '"runtime_files": {"__init__.py": null, '),
        }
        for shape, payload in cases.items():
            with self.subTest(shape=shape):
                self.assert_refused(payload, "service_config_shape_refused")

    def test_refuses_wrong_runtime_shape(self):
        for changes in ({"runtime_directory": []}, {"runtime_files": []}, {"runtime_files": {}}):
            with self.subTest(changes=changes):
                self.assert_refused(json.dumps(dict(self.config, **changes)), "service_runtime_shape_refused")

    def test_refuses_oversize_and_wrong_mode(self):
        raw = json.dumps(self.config)
        self.assert_refused(raw.ljust(16385), "service_config_size_refused")
        self.assert_refused(raw, "service_custody_refused", mode=0o644)

    def test_facade_matches_installed_consumer_pin(self):
        self.assertEqual(
            hashlib.sha256((V2 / "compat" / "service_client.py").read_bytes()).hexdigest(),
            "6e4c8366b2b53f707e85431bff74ac54fbd648dd647fdfa45ff4b615a49489b3",
        )


class FakePeerConnection:
    def __init__(self, host, port, *, descriptor_path, owner, source, timeout):
        self.descriptor = Path(descriptor_path).read_text()
        self.connected = False
        self.closed = False

    def connect(self):
        self.connected = True

    def request(self, method, path, *, body, headers):
        if not self.connected or self.closed:
            raise RuntimeError("request requires an open peer connection")

    def getresponse(self):
        return nullcontext(SimpleNamespace(status=200, read=lambda size: b'{"ok":true}'))

    def close(self):
        self.closed = True


class CoordinatorTransportTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.descriptor_path = Path(directory.name) / "peer.json"
        self.descriptor_path.write_text('{"generation":1}')
        self.connections = []

        def peer_connection(*args, **kwargs):
            connection = FakePeerConnection(*args, **kwargs)
            self.connections.append(connection)
            return connection

        session = SimpleNamespace(host="127.0.0.1", port=8080, owner="example-owner", source="b" * 40,
                                  authority="example.invalid", timeout_s=5,
                                  peer_descriptor_path=str(self.descriptor_path))
        config = {"credentials_path": "/etc/example/credential.json",
                  "conversation_id": "00000000-0000-4000-8000-000000000002"}
        runtime = SimpleNamespace(PeerConnection=peer_connection, RustSession=lambda **options: session,
                                  credentials=lambda path: {"service_token": "fake-token"}, decode=json.loads)
        with (
            patch.object(coordinator.os, "geteuid", return_value=0),
            patch.object(coordinator, "CREDENTIAL", config["credentials_path"]),
            patch.object(coordinator, "read_config", return_value=config),
            patch.object(coordinator.service_client, "protected"),
            patch.object(coordinator.service_client, "runtime", return_value=(runtime, None)),
        ):
            self.client = coordinator.CoordinatorClient()

    def test_connects_before_request_and_closes(self):
        self.assertEqual(self.client.request("GET", "coordinator-answers"), {"ok": True})
        connection, = self.connections
        self.assertTrue(connection.connected)
        self.assertTrue(connection.closed)

    def test_rereads_descriptor_on_each_request(self):
        self.client.request("GET", "coordinator-answers")
        self.descriptor_path.write_text('{"generation":2}')
        self.client.request("GET", "coordinator-answers")

        self.assertEqual([json.loads(conn.descriptor) for conn in self.connections],
                         [{"generation": 1}, {"generation": 2}])

    def test_closes_when_connect_fails(self):
        with patch.object(FakePeerConnection, "connect", side_effect=OSError("peer unavailable")):
            with self.assertRaisesRegex(OSError, "peer unavailable"):
                self.client.request("GET", "coordinator-answers")
        connection, = self.connections
        self.assertTrue(connection.closed)


class IterationSetupTests(unittest.TestCase):
    def test_scoped_actions_and_no_conversation_override(self):
        message = "00000000-0000-4000-8000-000000000003"
        plan = dict(goal="Evaluate", objective="Decide", task="Compare", done_when="Sample recorded")
        for mode in ("dry-run", "apply", "read"):
            argv = ["coordinator", "iteration-setup", mode]
            expected = {"operation": mode.replace("-", "_")}
            if mode != "dry-run":
                argv.extend(["--owner-message", message])
                expected["owner_message_id"] = message
            if mode != "read":
                expected["plan"] = plan
            with self.subTest(mode=mode), patch.object(coordinator, "CoordinatorClient") as client, \
                    patch("sys.argv", argv), patch("sys.stdin") as stream, patch("builtins.print"):
                stream.read.return_value = json.dumps(plan)
                client.return_value.request.return_value = {"receipt": None}
                self.assertEqual(coordinator.main(), 0)
                client.assert_called_once_with(iteration=True)
                client.return_value.request.assert_called_once_with("POST", "iteration-setup", expected)
                if mode == "read":
                    stream.read.assert_not_called()

    def test_setup_refuses_card_credential_and_never_falls_back(self):
        config = {"credentials_path": coordinator.CREDENTIAL}
        with patch.object(coordinator.os, "geteuid", return_value=0), \
                patch.object(coordinator, "read_config", return_value=config) as read, \
                self.assertRaisesRegex(coordinator.service_client.ServiceError, "credential_path_refused"):
            coordinator.CoordinatorClient(iteration=True)
        read.assert_called_once_with(coordinator.ITERATION_CONFIG)

    def test_bad_plan_fails_before_client(self):
        import io
        plan = '{"goal":"A","task":"B","objective":"C","done_when":"D"}'
        for raw in [plan[:-1] + ',"goal":"E"}', plan[:-1] + ',"conversation_id":"other"}',
                    plan.ljust(16385), '{}', 'not json']:
            with patch.object(coordinator, "CoordinatorClient") as client, \
                    patch("sys.argv", ["coordinator", "iteration-setup", "dry-run"]), \
                    patch("sys.stdin", io.StringIO(raw)), patch("builtins.print"):
                self.assertEqual(coordinator.main(), 1)
                client.assert_not_called()
