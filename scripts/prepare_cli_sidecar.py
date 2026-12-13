# SPDX-License-Identifier: MPL-2.0
"""Build the exact standalone CLI and Tauri sidecar from the locked workspace."""
import argparse
import json
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parents[1]
TAURI = ROOT / "src-tauri"
p = argparse.ArgumentParser()
p.add_argument("--target", required=True, choices=["x86_64-pc-windows-msvc", "universal-apple-darwin", "x86_64-unknown-linux-gnu"])
p.add_argument("--config", type=Path)
p.add_argument("--test-build", action="store_true")
p.add_argument("--scoop-e2e", action="store_true", help="Build the disposable Windows Scoop lifecycle test helper")
a = p.parse_args()
if a.test_build and a.scoop_e2e:
    p.error("--test-build and --scoop-e2e are mutually exclusive")
if a.scoop_e2e and a.target != "x86_64-pc-windows-msvc":
    p.error("--scoop-e2e is available only for Windows x64")
targets = ["aarch64-apple-darwin", "x86_64-apple-darwin"] if a.target == "universal-apple-darwin" else [a.target]
extension = ".exe" if "windows" in a.target else ""
name = "tyut-keepalive-cli"
out = TAURI / "binaries" / (name + "-" + a.target + extension)
out.parent.mkdir(exist_ok=True)
sources = []
for target in targets:
    command = ["cargo", "build", "--manifest-path", str(TAURI / "Cargo.toml"), "-p", name,
               "--release", "--locked", "--target", target]
    if a.scoop_e2e:
        command += ["--features", "scoop-e2e"]
    elif a.test_build:
        command += ["--features", "test-build"]
    subprocess.run(command, check=True, cwd=ROOT)
    source = TAURI / "target" / target / "release" / (name + extension)
    sources.append(source)
    if len(targets) == 2:
        shutil.copy2(source, out.parent / (name + "-" + target + extension))
if len(sources) == 2:
    subprocess.run(["lipo", "-create", *map(str, sources), "-output", str(out)], check=True)
    # Apple lipo syntax places the input file before the operation.
    subprocess.run(["lipo", str(out), "-verify_arch", "arm64", "x86_64"], check=True)
else:
    shutil.copy2(sources[0], out)
if a.config:
    assert "linux" not in a.target, "Linux is CLI-only"
    config = json.loads(a.config.read_text(encoding="utf-8")) if a.config.exists() else {}
    config.setdefault("bundle", {})["externalBin"] = ["binaries/" + name]
    a.config.write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
print(out)
