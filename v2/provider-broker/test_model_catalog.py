import json
import os
from pathlib import Path
import tempfile
import unittest

from codex_service.model_catalog import read_models


class ModelCatalogTests(unittest.TestCase):
    def test_projection_only_exposes_picker_ids_and_supported_efforts(self):
        with tempfile.TemporaryDirectory() as home:
            path = Path(home) / "models_cache.json"
            model = {"slug": "synthetic-model", "visibility": "list",
                     "supported_reasoning_levels": [{"effort": "xhigh", "description": "omitted"},
                                                    {"effort": "unknown"}, {"effort": "xhigh"}]}
            path.write_text(json.dumps({"models": [model, model, {"slug": "hidden", "visibility": "hide"}]}))
            self.assertEqual(read_models(path, os.getuid()), [{"id": "synthetic-model", "efforts": ["xhigh"]}])
            self.assertEqual(read_models(path, os.getuid() + 1), [])
            link = path.with_suffix(".link")
            link.symlink_to(path)
            with self.assertRaises(OSError):
                read_models(link, os.getuid())
