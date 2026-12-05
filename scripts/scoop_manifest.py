# SPDX-License-Identifier: MPL-2.0
"""Create and validate the versioned payload manifest consumed by Scoop."""
import hashlib
from pathlib import Path
from urllib.parse import quote

REPOSITORY = "NoRegret-L/tyut-keepalive"
ASSET_PREFIX = "TYUT-Keepalive-GUI-v"
MANIFEST_NAME = "tyut-keepalive.json"
MANIFEST_URL = f"https://github.com/{REPOSITORY}/releases/latest/download/{MANIFEST_NAME}"

def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()

def build_manifest(version: str, tag: str, archive: Path) -> dict:
    if tag != "v" + version:
        raise ValueError("Scoop manifest tag differs from application version")
    name = f"{ASSET_PREFIX}{version}-windows-x64.zip"
    if archive.name != name or not archive.is_file() or archive.is_symlink() or archive.stat().st_size == 0:
        raise ValueError("Scoop GUI archive is missing or has an unexpected name")
    url = f"https://github.com/{REPOSITORY}/releases/download/{tag}/{quote(name, safe='')}"
    return {
        "version": version,
        "description": "TYUT campus network keepalive GUI and native Rust CLI",
        "homepage": f"https://github.com/{REPOSITORY}",
        "license": "MPL-2.0",
        "url": url,
        "hash": sha256(archive),
        "bin": "tyut-keepalive-cli.exe",
        "shortcuts": [["tyut-keepalive.exe", "TYUT Keepalive"]],
        "notes": "Requires the Microsoft Edge WebView2 Runtime on supported Windows 10/11 systems."
    }

def validate_manifest(manifest: dict, version: str, archive: Path | None = None) -> None:
    allowed = {"version", "description", "homepage", "license", "url", "hash", "bin", "shortcuts", "notes"}
    if set(manifest) != allowed:
        raise ValueError("Scoop manifest contains unreviewed fields or install scripts")
    name = f"{ASSET_PREFIX}{version}-windows-x64.zip"
    expected_url = f"https://github.com/{REPOSITORY}/releases/download/v{version}/{quote(name, safe='')}"
    if manifest.get("version") != version or manifest.get("url") != expected_url:
        raise ValueError("Scoop manifest version or URL is not trusted")
    digest = manifest.get("hash", "")
    if len(digest) != 64 or any(char not in "0123456789abcdef" for char in digest.lower()):
        raise ValueError("Scoop manifest SHA256 is invalid")
    if manifest.get("bin") != "tyut-keepalive-cli.exe":
        raise ValueError("Scoop CLI shim is invalid")
    if manifest.get("shortcuts") != [["tyut-keepalive.exe", "TYUT Keepalive"]]:
        raise ValueError("Scoop shortcut target is invalid")
    if archive is not None and sha256(archive) != digest.lower():
        raise ValueError("Scoop manifest hash differs from the packaged archive")
