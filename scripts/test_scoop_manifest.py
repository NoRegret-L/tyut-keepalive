# SPDX-License-Identifier: MPL-2.0
"""Fast offline tests for the Windows Scoop package and manifest."""
import tempfile
import unittest
import zipfile
from pathlib import Path

from package_scoop_windows import package
from scoop_manifest import build_manifest, validate_manifest

class ScoopManifestTests(unittest.TestCase):
    def test_manifest_binds_exact_archive_hash_and_release_url(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "TYUT-Keepalive-GUI-v0.8.0-windows-x64.zip"
            archive.write_bytes(b"verified-package")
            manifest = build_manifest("0.8.0", "v0.8.0", archive)
            validate_manifest(manifest, "0.8.0", archive)
            bad = dict(manifest, url="https://example.org/evil.zip")
            with self.assertRaises(ValueError):
                validate_manifest(bad, "0.8.0", archive)
            bad = dict(manifest, hash="0" * 64)
            with self.assertRaises(ValueError):
                validate_manifest(bad, "0.8.0", archive)
            bad = dict(manifest, pre_install=["Remove-Item -Recurse $env:USERPROFILE"])
            with self.assertRaises(ValueError):
                validate_manifest(bad, "0.8.0", archive)

    def test_portable_package_contains_gui_cli_and_license_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            app = root / "Program Files" / "TYUT Keepalive"
            (app / "licenses").mkdir(parents=True)
            (app / "tyut-keepalive.exe").write_bytes(b"gui")
            (app / "tyut-keepalive-cli.exe").write_bytes(b"cli")
            (app / "licenses" / "LICENSE.txt").write_text("notice", encoding="utf-8")
            output = root / "portable.zip"
            package(root, output)
            with zipfile.ZipFile(output) as archive:
                self.assertEqual(archive.read("tyut-keepalive.exe"), b"gui")
                self.assertEqual(archive.read("tyut-keepalive-cli.exe"), b"cli")
                self.assertEqual(archive.read("licenses/LICENSE.txt"), b"notice")

    def test_rejects_wrong_tag_or_missing_executable(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            archive = root / "TYUT-Keepalive-GUI-v0.8.0-windows-x64.zip"
            archive.write_bytes(b"package")
            with self.assertRaises(ValueError):
                build_manifest("0.8.0", "v0.8.1", archive)
            app = root / "app"
            app.mkdir()
            with self.assertRaises(SystemExit):
                package(app, root / "bad.zip")

if __name__ == "__main__":
    unittest.main()
