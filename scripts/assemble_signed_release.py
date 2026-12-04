# SPDX-License-Identifier: MPL-2.0
"""One writer for Tauri static updater metadata; use upstream minisign for cryptography."""
import base64
import json
import re
import unicodedata
from pathlib import Path
import subprocess
import sys
import tempfile
from urllib.parse import quote
from check_update_manifest import check, require

def normalize_asset_names(folder):
    """Match GitHub's release-asset filename sanitization before manifest creation."""
    for path in list(folder.iterdir()):
        require(path.is_file() and not path.is_symlink() and path.stat().st_size > 0, "invalid asset")
        ascii_name = unicodedata.normalize("NFKD", path.name).encode("ascii", "ignore").decode("ascii")
        name = re.sub(r"[^a-z0-9\-_+@]+", ".", ascii_name, flags=re.IGNORECASE)
        name = re.sub(r"\.{2,}", ".", name).strip(".")
        require(bool(name), "asset name becomes empty after GitHub normalization")
        target = folder / name
        if target != path:
            require(not target.exists(), "asset name collision after GitHub normalization: " + name)
            path.rename(target)

def main(folder, tag):
    cfg = json.loads(Path("src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    require(tag == "v" + cfg["version"], "tag differs from application version")
    normalize_asset_names(folder)
    files = {p.name: p for p in folder.iterdir()}
    require(all(p.is_file() and not p.is_symlink() and p.stat().st_size > 0 for p in files.values()), "invalid asset")
    platforms = {}
    expected = {"THIRD-PARTY-NOTICES-AND-SOURCES.tar.gz"}
    with tempfile.TemporaryDirectory() as tmp:
        key = Path(tmp) / "updater.pub"
        key.write_bytes(base64.b64decode(cfg["plugins"]["updater"]["pubkey"], validate=True))
        for suffix, targets in [
            (".msi", ["windows-x86_64"]),
            (".app.tar.gz", ["darwin-aarch64", "darwin-x86_64"]),
        ]:
            matches = [p for p in files.values() if p.name.endswith(suffix)]
            require(len(matches) == 1, "missing or ambiguous " + suffix)
            payload = matches[0]
            sig = files.get(payload.name + ".sig")
            require(sig is not None, "missing signature " + payload.name)
            encoded = sig.read_text(encoding="ascii").strip()
            raw = Path(tmp) / "artifact.minisig"
            raw.write_bytes(base64.b64decode(encoded, validate=True))
            subprocess.run(["minisign", "-V", "-m", str(payload.resolve()), "-p", str(key), "-x", str(raw)], check=True)
            item = {"signature": encoded, "url": "https://github.com/NoRegret-L/tyut-keepalive/releases/download/" + tag + "/" + quote(payload.name, safe="")}
            for target in targets:
                platforms[target] = item
            expected.update([payload.name, sig.name])
        for platform, suffix in [
            ("windows-x64", ".zip"),
            ("macos-universal", ".tar.gz"),
            ("linux-x64", ".tar.gz"),
            ("linux-x64", ".deb"),
        ]:
            name = f"TYUT-Keepalive-CLI-{tag}-{platform}{suffix}"
            require(name in files and name + ".sig" in files, "missing signed CLI archive " + name)
            raw = Path(tmp) / "cli.minisig"
            raw.write_bytes(base64.b64decode(files[name + ".sig"].read_text(encoding="ascii").strip(), validate=True))
            subprocess.run(["minisign", "-V", "-m", str(files[name].resolve()), "-p", str(key), "-x", str(raw)], check=True)
            comments = [l for l in raw.read_text().splitlines() if l.startswith("trusted comment:")]
            require(len(comments) == 1 and "version:" + cfg["version"] in comments[0].split("\t"), "CLI signature version mismatch")
            require("file:" + name in comments[0].split("\t"), "CLI signature filename mismatch")
            expected.update([name, name + ".sig"])
    for suffix in (".dmg",):
        matches = [p.name for p in files.values() if p.name.endswith(suffix)]
        require(len(matches) == 1, "missing or ambiguous " + suffix)
        expected.update(matches)
    require(set(files) == expected, "unexpected asset set")
    manifest = {"version": cfg["version"], "notes": "TYUT Keepalive " + tag, "platforms": platforms}
    check(manifest, tag, [{"name": name, "size": p.stat().st_size} for name, p in files.items()])
    (folder / "latest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print("All GUI and CLI package signatures verified with the compiled public key.")

if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
