import importlib.util
import unittest
from pathlib import Path


script = Path(__file__).resolve().parents[1] / "scripts" / "release-version.py"
spec = importlib.util.spec_from_file_location("release_version", script)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
release_version = module.release_version


class ReleaseVersionTests(unittest.TestCase):
    def test_first_release_uses_the_current_version(self):
        self.assertEqual(release_version("0.1.0", []), "0.1.0")
        self.assertEqual(release_version("0.1.0", ["nightly", "vlegacy"]), "0.1.0")

    def test_same_or_older_versions_are_skipped(self):
        self.assertIsNone(release_version("0.1.0", ["v0.1.0"]))
        self.assertIsNone(release_version("0.1.0", ["v1.0.0", "v0.0.1"]))
        self.assertIsNone(release_version("0.1.0+retry", ["v0.1.0"]))

    def test_numeric_versions_and_prereleases(self):
        self.assertEqual(release_version("0.10.0", ["v0.9.0"]), "0.10.0")
        self.assertEqual(release_version("1.0.0-rc.10", ["v1.0.0-rc.9"]), "1.0.0-rc.10")
        self.assertEqual(release_version("1.0.0", ["v1.0.0-rc.10"]), "1.0.0")
        self.assertIsNone(release_version("1.0.0-rc.10", ["v1.0.0"]))
        self.assertIsNone(release_version("1.0.0-1", ["v1.0.0-alpha"]))


if __name__ == "__main__":
    unittest.main()
