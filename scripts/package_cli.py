# SPDX-License-Identifier: MPL-2.0
"""Package standalone native CLI; no Tauri/WebView runtime."""
import argparse
import json
import hashlib
from pathlib import Path
import tarfile
import zipfile

p = argparse.ArgumentParser()
p.add_argument("--target", required=True)
p.add_argument("--output", type=Path, required=True)
p.add_argument("--notices", type=Path)
a = p.parse_args()
root = Path("src-tauri")
version = json.loads((root / "tauri.conf.json").read_text(encoding="utf-8"))["version"]
platform, extension, suffix = {
    "x86_64-pc-windows-msvc": ("windows-x64", ".exe", ".zip"),
    "universal-apple-darwin": ("macos-universal", "", ".tar.gz"),
    "x86_64-unknown-linux-gnu": ("linux-x64", "", ".tar.gz"),
}[a.target]
name = "tyut-keepalive-cli"
binary = root / "binaries" / (name + "-" + a.target + extension)
assert binary.is_file() and binary.stat().st_size
a.output.mkdir(parents=True, exist_ok=True)
out = a.output / f"TYUT-Keepalive-CLI-v{version}-{platform}{suffix}"
files = [(binary, name + extension), (Path("LICENSE"), "LICENSE")]
if a.notices:
    files.extend((f, "licenses/" + f.relative_to(a.notices).as_posix()) for f in sorted(a.notices.rglob("*")) if f.is_file())
if suffix == ".zip":
    with zipfile.ZipFile(out, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for file, arcname in files:
            archive.write(file, arcname)
else:
    with tarfile.open(out, "w:gz") as archive:
        for file, arcname in files:
            archive.add(file, arcname=arcname, recursive=False)
print(out)
