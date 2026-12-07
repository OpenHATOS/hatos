import importlib.util
from pathlib import Path
import unittest


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/snyk-cargo-sbom.py"
spec = importlib.util.spec_from_file_location("snyk_cargo_sbom", SCRIPT)
sbom = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sbom)


class ComponentTests(unittest.TestCase):
    def test_purl_is_cargo_name_and_version(self):
        component = sbom.component_for({"name": "serde", "version": "1.0.219"})
        self.assertEqual(component["purl"], "pkg:cargo/serde@1.0.219")
        self.assertEqual(component["bom-ref"], component["purl"])
        self.assertEqual(component["type"], "library")

    def test_purl_escapes_unusual_characters(self):
        component = sbom.component_for({"name": "weird name", "version": "1.0.0+build/1"})
        self.assertEqual(component["purl"], "pkg:cargo/weird%20name@1.0.0%2Bbuild%2F1")


class WorkspaceSbomTests(unittest.TestCase):
    def test_workspace_sbom_lists_registry_crates_only(self):
        document, foreign = sbom.build_sbom(
            ROOT / "Cargo.toml", sbom.DEFAULT_TARGETS, "hatos", "0.1.0"
        )
        self.assertEqual(document["bomFormat"], "CycloneDX")
        self.assertEqual(document["specVersion"], "1.5")
        self.assertEqual(foreign, [])
        purls = [component["purl"] for component in document["components"]]
        self.assertGreater(len(purls), 100)
        self.assertEqual(purls, sorted(set(purls)))
        self.assertTrue(all(purl.startswith("pkg:cargo/") for purl in purls))
        first_party = {"pkg:cargo/hatos-ui@0.1.0", "pkg:cargo/hatos-init@0.1.0"}
        self.assertFalse(first_party & set(purls))


if __name__ == "__main__":
    unittest.main()
