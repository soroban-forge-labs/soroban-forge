import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from urllib.error import URLError

SCRIPT = Path(__file__).with_name("check-soroban-sdk.py")
spec = importlib.util.spec_from_file_location("sdk_check", SCRIPT)
sdk_check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sdk_check)


def metadata(*versions):
    return {"versions": [{"num": num, "yanked": False} for num in versions]}


class SdkVersionCheckTests(unittest.TestCase):
    def test_newest_stable_is_numeric_and_excludes_prereleases_and_yanked(self):
        data = metadata("26.9.0", "26.10.0", "27.0.0-rc.1", "28.0.0-beta.1")
        data["versions"].append({"num": "29.0.0", "yanked": True})
        self.assertEqual(sdk_check.latest_stable(data), "26.10.0")

    def test_build_metadata_is_stable(self):
        self.assertEqual(sdk_check.latest_stable(metadata("26.1.0+build.1")), "26.1.0+build.1")

    def test_missing_or_unusable_release_metadata_fails_closed(self):
        for value in ({}, {"versions": None}, metadata(), metadata("27.0.0-rc.1"),
                      {"versions": [{"num": "26.1.0"}]},
                      {"versions": [{"num": "27.0.0", "yanked": True}]}):
            with self.subTest(value=value), self.assertRaises(ValueError):
                sdk_check.latest_stable(value)

    def test_reads_actual_rust_constant_without_a_second_pin(self):
        source = (sdk_check.ROOT / "crates/scaffold/src/lib.rs").read_text(encoding="utf-8")
        self.assertRegex(sdk_check.pinned_version(source), r"^\d+\.\d+\.\d+")
        with self.assertRaises(ValueError):
            sdk_check.pinned_version("// no constant")
        with self.assertRaises(ValueError):
            sdk_check.pinned_version('pub const SOROBAN_SDK_VERSION: &str = "27.0.0-rc.1";')

    def run_cli(self, pinned, releases):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, fixture, output = root / "lib.rs", root / "metadata.json", root / "output"
            source.write_text(f'pub const SOROBAN_SDK_VERSION: &str = "{pinned}";\n', encoding="utf-8")
            fixture.write_text(json.dumps(releases), encoding="utf-8")
            result = subprocess.run([sys.executable, str(SCRIPT), "--source", str(source),
                                     "--metadata", str(fixture), "--github-output", str(output)],
                                    capture_output=True, text=True)
            return result, output.read_text(encoding="utf-8") if output.exists() else ""

    def test_new_major_fails_workflow_without_exporting_a_version(self):
        result, output = self.run_cli("26.1.0", metadata("26.1.0", "27.0.0"))
        self.assertEqual(result.returncode, 1)
        self.assertIn("newer stable major", result.stderr)
        self.assertIn("SOROBAN_SDK_VERSION", result.stderr)
        self.assertEqual(output, "")

    def test_same_major_exports_latest_for_existing_template_matrix(self):
        result, output = self.run_cli("26.1.0", metadata("26.1.0", "26.2.1", "27.0.0-rc.1"))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(output, "version=26.2.1\n")

    def test_equal_and_older_major_do_not_raise_false_alerts(self):
        for latest in ("26.1.0", "25.9.0"):
            with self.subTest(latest=latest):
                result, _ = self.run_cli("26.1.0", metadata(latest))
                self.assertEqual(result.returncode, 0, result.stderr)

    def test_network_failure_is_nonzero(self):
        with patch.object(sdk_check, "urlopen", side_effect=URLError("offline")):
            self.assertEqual(sdk_check.main([]), 1)


if __name__ == "__main__":
    unittest.main()
