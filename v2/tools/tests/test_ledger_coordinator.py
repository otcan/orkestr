"""Offline custody, configuration and facade pin checks for the coordinator."""
import hashlib
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import json
from pathlib import Path
import tempfile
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
