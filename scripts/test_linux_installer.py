# SPDX-License-Identifier: MPL-2.0
"""Offline installer tests using real Minisign signatures and simulated releases."""
import base64
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = (ROOT / "install.sh").read_text(encoding="utf-8")
KEY = re.search(r"public_key='([^']+)'", SCRIPT).group(1)

CLI = """#!/usr/bin/env bash
case "$1" in
 --version) echo "tyut-keepalive-cli @VERSION@" ;;
 status) if [[ -f "$HOME/running" ]]; then printf '{"appVersion":"@VERSION@"}\\n'; else exit 1; fi ;;
 stop) rm -f "$HOME/running" ;;
 start) if [[ "@VERSION@" == "${FAIL_VERSION:-}" ]]; then exit 1; fi; touch "$HOME/running" ;;
 *) exit 1 ;;
esac
"""
CURL = """#!/usr/bin/env python3
import json, os, pathlib, shutil, sys
args = sys.argv[1:]
url = args[-1]
fixtures = pathlib.Path(os.environ["FIXTURES"])
if url == "https://api.github.com/repos/NoRegret-L/tyut-keepalive/releases/latest":
    print(json.dumps({"tag_name": os.environ["TEST_TAG"], "draft": False, "prerelease": False}))
elif url.startswith("https://github.com/NoRegret-L/tyut-keepalive/releases/download/"):
    shutil.copyfile(fixtures / url.rsplit("/", 1)[-1], args[args.index("-o") + 1])
else:
    raise SystemExit("Unexpected URL " + url)
"""

class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / "home"
        self.home.mkdir()
        self.fixtures = self.root / "fixtures"
        self.fixtures.mkdir()
        self.mock = self.root / "mock"
        self.mock.mkdir()
        self.executable(self.mock / "curl", CURL)
        self.executable(self.mock / "systemctl", "#!/bin/sh\nexit 1\n")
        self.env = dict(os.environ, HOME=str(self.home),
                        XDG_DATA_HOME=str(self.home / ".local/share"),
                        PATH=str(self.mock) + ":" + os.environ["PATH"],
                        SHELL="/bin/bash", FIXTURES=str(self.fixtures), TEST_TAG="v0.9.2")
        self.pub = self.root / "key.pub"
        self.sec = self.root / "key.sec"
        subprocess.run(["minisign", "-G", "-W", "-p", str(self.pub), "-s", str(self.sec)],
                       check=True, capture_output=True)
        self.script = SCRIPT.replace(KEY, base64.b64encode(self.pub.read_bytes()).decode("ascii"))
        self.target = self.home / ".local/bin/tyut-keepalive-cli"
        self.make_release("0.9.2")

    def executable(self, path, data):
        path.write_text(data, encoding="utf-8")
        path.chmod(0o755)

    def make_release(self, version, wrong_comment=False):
        name = "TYUT-Keepalive-CLI-v" + version + "-linux-x64.tar.gz"
        archive = self.fixtures / name
        with tarfile.open(archive, "w:gz") as tar:
            for filename, data, mode in [
                ("tyut-keepalive-cli", CLI.replace("@VERSION@", version).encode(), 0o755),
                ("LICENSE", b"test license", 0o644),
                ("licenses/NOTICE", b"test notice", 0o644),
            ]:
                entry = tarfile.TarInfo(filename)
                entry.size = len(data)
                entry.mode = mode
                tar.addfile(entry, io.BytesIO(data))
        raw = self.root / "sig"
        if raw.exists():
            raw.unlink()
        comment = "timestamp:0\tfile:" + name + "\tversion:" + ("0.0.0" if wrong_comment else version)
        subprocess.run(["minisign", "-S", "-s", str(self.sec), "-m", str(archive),
                        "-x", str(raw), "-t", comment], check=True, capture_output=True)
        Path(str(archive) + ".sig").write_bytes(base64.b64encode(raw.read_bytes()))
        return archive

    def run_installer(self, ok=True):
        result = subprocess.run(["bash"], input=self.script, text=True, env=self.env,
                                capture_output=True, timeout=80)
        if ok:
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        else:
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        return result

    def version(self):
        return subprocess.check_output([str(self.target), "--version"], text=True).strip()

    def test_install_idempotent_and_preserves_data(self):
        data = self.home / ".local/share/com.tyut.keepalive"
        data.mkdir(parents=True)
        record = data / "fixture"
        record.write_text("keep")
        self.run_installer()
        self.run_installer()
        self.assertEqual(self.version(), "tyut-keepalive-cli 0.9.2")
        self.assertEqual(record.read_text(), "keep")
        self.assertEqual((self.home / ".bashrc").read_text().count("export PATH="), 1)
        self.assertTrue((self.home / ".local/share/tyut-keepalive-install/v0.9.2"
                         / "TYUT-Keepalive-CLI-v0.9.2-linux-x64.tar.gz").exists())

    def test_bad_signature_never_installs(self):
        archive = self.fixtures / "TYUT-Keepalive-CLI-v0.9.2-linux-x64.tar.gz"
        with archive.open("ab") as out:
            out.write(b"tampered")
        self.run_installer(ok=False)
        self.assertFalse(self.target.exists())

    def test_wrong_signed_version_rejected(self):
        self.make_release("0.9.2", wrong_comment=True)
        self.run_installer(ok=False)
        self.assertFalse(self.target.exists())

    def test_upgrade_and_rollback_keep_running_state(self):
        self.run_installer()
        (self.home / "running").touch()
        self.make_release("0.9.3")
        self.env["TEST_TAG"] = "v0.9.3"
        self.env["FAIL_VERSION"] = "0.9.3"
        self.run_installer(ok=False)
        self.assertEqual(self.version(), "tyut-keepalive-cli 0.9.2")
        self.assertTrue((self.home / "running").exists())
        del self.env["FAIL_VERSION"]
        self.run_installer()
        self.assertEqual(self.version(), "tyut-keepalive-cli 0.9.3")
        self.assertTrue((self.home / "running").exists())
        self.env["TEST_TAG"] = "v0.9.2"
        self.run_installer(ok=False)
        self.assertEqual(self.version(), "tyut-keepalive-cli 0.9.3")

    def test_systemd_upgrade_preserves_launch_mode(self):
        self.run_installer()
        self.executable(self.mock / "systemctl", """#!/usr/bin/env bash
case "$2" in
 show)
    case "$4" in
     -p) case "$5" in
        ExecStart) printf '{ path=%s ; argv[]=daemon ; }\\n' "$HOME/.local/bin/tyut-keepalive-cli" ;;
        ActiveState) if [[ -f "$HOME/running" ]]; then echo active; else echo inactive; fi ;;
     esac ;;
    esac ;;
 stop) rm -f "$HOME/running" ;;
 start) "$HOME/.local/bin/tyut-keepalive-cli" start ;;
 *) exit 1 ;;
esac
""")
        (self.home / "running").touch()
        self.make_release("0.9.3")
        self.env["TEST_TAG"] = "v0.9.3"
        self.run_installer()
        self.assertEqual(self.version(), "tyut-keepalive-cli 0.9.3")
        self.assertTrue((self.home / "running").exists())

    def test_truncated_stream_does_not_install(self):
        truncated = self.script.split('main "$@"')[0]
        result = subprocess.run(["bash"], input=truncated, text=True,
                                env=self.env, capture_output=True, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(self.target.exists())

    def test_refuse_held_service_lock(self):
        self.run_installer()
        self.make_release("0.9.3")
        self.env["TEST_TAG"] = "v0.9.3"
        import fcntl
        data = self.home / ".local/share/com.tyut.keepalive"
        data.mkdir(parents=True)
        with (data / "service.lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.run_installer(ok=False)
        self.assertEqual(self.version(), "tyut-keepalive-cli 0.9.2")

class KeyTests(unittest.TestCase):
    def test_key_matches_release_config(self):
        config = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(KEY, config["plugins"]["updater"]["pubkey"])

if __name__ == "__main__":
    unittest.main()
