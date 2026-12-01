# SPDX-License-Identifier: MPL-2.0
"""One writer for Tauri static updater metadata; use upstream minisign for cryptography."""
import base64
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from urllib.parse import quote
from check_update_manifest import check, require

def main(folder, tag):
    cfg = json.loads(Path("src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    require(tag == "v" + cfg["version"], "tag differs from application version")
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
            (".AppImage", ["linux-x86_64"]),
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
    for suffix in (".dmg", ".deb"):
        matches = [p.name for p in files.values() if p.name.endswith(suffix)]
        require(len(matches) == 1, "missing or ambiguous " + suffix)
        expected.update(matches)
    require(set(files) == expected, "unexpected asset set")
    manifest = {"version": cfg["version"], "notes": "TYUT Keepalive " + tag, "platforms": platforms}
    check(manifest, tag, [{"name": name, "size": p.stat().st_size} for name, p in files.items()])
    (folder / "latest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    print("All three updater package signatures verified with the compiled public key; four architecture entries.")

if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
