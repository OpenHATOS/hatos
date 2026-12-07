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


class SourceProblemTests(unittest.TestCase):
    def package(self, source, manifest_path=None, package_id="dep 1.0.0"):
        return {
            "id": package_id,
            "name": "dep",
            "version": "1.0.0",
            "source": source,
            "manifest_path": manifest_path or str(ROOT / "vendor/dep/Cargo.toml"),
        }

    def test_registry_crate_is_mapped(self):
        self.assertIsNone(sbom.source_problem(self.package(sbom.CRATES_IO), set()))

    def test_workspace_member_is_first_party(self):
        package = self.package(None, package_id="hatos-ui 0.1.0")
        self.assertIsNone(sbom.source_problem(package, {"hatos-ui 0.1.0"}))

    def test_path_crate_inside_repository_is_first_party(self):
        package = self.package(None, str(ROOT / "crates/hatos-fsprobe/Cargo.toml"))
        self.assertIsNone(sbom.source_problem(package, set(), ROOT))

    def test_path_crate_outside_repository_fails_closed(self):
        problem = sbom.source_problem(self.package(None, "/elsewhere/dep/Cargo.toml"), set(), ROOT)
        self.assertIn("path dependency outside the repository", problem)

    def test_git_source_fails_closed(self):
        source = "git+https://example.invalid/dep?rev=abc#abc"
        self.assertIn(source, sbom.source_problem(self.package(source), set(), ROOT))


class WorkspaceSbomTests(unittest.TestCase):
    def build(self):
        manifests = tuple(ROOT / manifest for manifest in sbom.DEFAULT_MANIFESTS)
        return sbom.build_sbom(manifests, sbom.DEFAULT_TARGETS, "hatos", "0.1.0")

    def test_workspace_sbom_lists_registry_crates_only(self):
        document, foreign = self.build()
        self.assertEqual(document["bomFormat"], "CycloneDX")
        self.assertEqual(document["specVersion"], "1.5")
        self.assertEqual(foreign, [])
        purls = [component["purl"] for component in document["components"]]
        self.assertGreater(len(purls), 100)
        self.assertEqual(purls, sorted(set(purls)))
        self.assertTrue(all(purl.startswith("pkg:cargo/") for purl in purls))
        first_party = {"pkg:cargo/hatos-ui@0.1.0", "pkg:cargo/hatos-init@0.1.0"}
        self.assertFalse(first_party & set(purls))

    def test_kernel_workspace_crates_are_scanned(self):
        # smoltcp is in kernel/Cargo.lock only, so this fails if the kernel
        # workspace is dropped from the SBOM again.
        document, _ = self.build()
        purls = {component["purl"] for component in document["components"]}
        self.assertIn("pkg:cargo/smoltcp@0.13.1", purls)

    def test_repository_path_crates_are_not_components(self):
        document, _ = self.build()
        purls = {component["purl"] for component in document["components"]}
        self.assertNotIn("pkg:cargo/hatos-fsprobe@0.1.0", purls)
        self.assertNotIn("pkg:cargo/kernel-core@0.1.0", purls)


if __name__ == "__main__":
    unittest.main()
