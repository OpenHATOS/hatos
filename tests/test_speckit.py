"""Check the committed Spec Kit layout without installing the CLI in CI."""

import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


class SpecKitTests(unittest.TestCase):
    def test_managed_files(self):
        config = ROOT / ".specify"
        pin = json.loads((config / "init-options.json").read_text())["speckit_version"]
        state = json.loads((config / "integration.json").read_text())
        self.assertCountEqual(state["installed_integrations"], ["claude", "codex", "omp"])
        seen = set()
        for name in ("claude", "codex", "omp", "speckit"):
            manifest = config / "integrations" / f"{name}.manifest.json"
            data = json.loads(manifest.read_text())
            self.assertEqual(data["version"], pin)
            for path, digest in data["files"].items():
                with self.subTest(path=path):
                    source = (ROOT / path).resolve()
                    self.assertTrue(source.is_relative_to(ROOT))
                    self.assertNotIn(source, seen)
                    seen.add(source)
                    self.assertEqual(hashlib.sha256(source.read_bytes()).hexdigest(), digest)

    def test_shared_skills(self):
        for skill in (ROOT / ".agents/skills").glob("hatos-*"):
            self.assertTrue((ROOT / ".claude/skills" / skill.name).samefile(skill))

    def test_select_feature(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            shutil.copy(ROOT / "justfile", root)
            (root / ".specify").mkdir()
            pointer = root / ".specify/feature.json"
            for name in ("001-one", "002-two"):
                spec = root / "specs" / name
                spec.mkdir(parents=True)
                (spec / "spec.md").touch()
                subprocess.run(["just", "speckit-feature", name], cwd=root, check=True)
                self.assertEqual(json.loads(pointer.read_text()), {"feature_directory": f"specs/{name}"})
            previous = pointer.read_bytes()
            for name in ("missing", "../specs/001-one", "001-one/"):
                result = subprocess.run(["just", "speckit-feature", name], cwd=root, capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(pointer.read_bytes(), previous)
