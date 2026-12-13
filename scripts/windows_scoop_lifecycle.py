# SPDX-License-Identifier: MPL-2.0
"""Exercise the real Windows GUI -> signed manifest -> Scoop -> restart/rollback path."""

from __future__ import annotations

import base64
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import tomllib
import zipfile
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from urllib.request import urlopen

ROOT = Path(__file__).resolve().parents[1]
TAURI = ROOT / "src-tauri"
E2E_DIR = ROOT / "scripts" / "windows-scoop-e2e"
MANIFEST_URL = "https://github.com/NoRegret-L/tyut-keepalive/releases/latest/download/tyut-keepalive.json"
EXPECTED_FIELDS = {
    "version", "description", "homepage", "license", "url",
    "hash", "bin", "shortcuts", "notes",
}
PROJECT_PACKAGES = {
    "tyut-keepalive", "tyut-keepalive-cli",
    "tyut-keepalive-core", "tyut-keepalive-ipc",
}


def require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError("Windows Scoop lifecycle E2E failed: " + message)


def command(name: str) -> str:
    found = shutil.which(name)
    if found:
        return found
    if os.name == "nt" and not name.lower().endswith((".cmd", ".exe")):
        found = shutil.which(name + ".cmd") or shutil.which(name + ".exe")
        if found:
            return found
    raise RuntimeError(f"Required command not found: {name}")


def run(args: list[str], env: dict[str, str], cwd: Path = ROOT,
        timeout: int | None = None) -> subprocess.CompletedProcess[str]:
    print("+", subprocess.list2cmdline([str(item) for item in args]), flush=True)
    return subprocess.run(
        [str(item) for item in args],
        cwd=str(cwd),
        env=env,
        text=True,
        check=True,
        timeout=timeout,
    )


def captured(args: list[str], env: dict[str, str], cwd: Path = ROOT,
             timeout: int = 30) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [str(item) for item in args],
        cwd=str(cwd),
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=timeout,
        check=False,
    )


def version_from_workspace(cargo_text: str) -> str:
    cargo = tomllib.loads(cargo_text)
    return cargo["workspace"]["package"]["version"]


def bump_patch(version: str) -> str:
    major, minor, patch = (int(part) for part in version.split("."))
    return f"{major}.{minor}.{patch + 1}"


def sha256_file(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_lockfile(lock_text: str, expected_version: str) -> None:
    lock = tomllib.loads(lock_text)
    local = {
        package["name"]: package["version"]
        for package in lock["package"]
        if package["name"] in PROJECT_PACKAGES and "source" not in package
    }
    require(
        local == {name: expected_version for name in PROJECT_PACKAGES},
        f"Cargo.lock workspace versions are inconsistent: {local}",
    )


def set_build_version(version: str, env: dict[str, str]) -> None:
    cargo_path = TAURI / "Cargo.toml"
    cargo_text = cargo_path.read_text(encoding="utf-8")
    pattern = re.compile(r'(?m)^version = "\d+\.\d+\.\d+"$')
    updated, count = pattern.subn(f'version = "{version}"', cargo_text)
    require(count == 1, "could not locate the single workspace version")
    cargo_path.write_text(updated, encoding="utf-8", newline="\n")

    config_path = TAURI / "tauri.conf.json"
    config = json.loads(config_path.read_text(encoding="utf-8"))
    config["version"] = version
    config_path.write_text(
        json.dumps(config, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    # Refresh only local workspace package entries; registry dependencies remain locked.
    metadata = captured([
        command("cargo"), "metadata", "--manifest-path", str(TAURI / "Cargo.toml"),
        "--format-version", "1",
    ], env, timeout=180)
    require(metadata.returncode == 0, "cargo metadata failed: " + metadata.stdout[-2000:])
    verify_lockfile((TAURI / "Cargo.lock").read_text(encoding="utf-8"), version)


def build_msi_archive(version: str, env: dict[str, str], npm: str,
                       archive_dir: Path, temp_root: Path) -> tuple[Path, Path]:
    target = "x86_64-pc-windows-msvc"
    generated_config = TAURI / "tauri.e2e.generated.json"
    config = json.loads((TAURI / "tauri.conf.json").read_text(encoding="utf-8"))
    config["bundle"]["targets"] = ["msi"]
    config["bundle"]["createUpdaterArtifacts"] = False
    config["bundle"]["resources"] = {"license-evidence/E2E-LICENSE.txt": "licenses/E2E-LICENSE.txt"}
    generated_config.write_text(
        json.dumps(config, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )

    run([
        command("python"), str(ROOT / "scripts" / "prepare_cli_sidecar.py"),
        "--target", target, "--config", str(generated_config),
        "--scoop-e2e-test",
    ], env, timeout=1200)
    msi_dir = TAURI / "target" / target / "release" / "bundle" / "msi"
    if msi_dir.exists():
        shutil.rmtree(msi_dir)
    run([
        npm, "run", "tauri", "--", "build",
        "--config", str(generated_config),
        "--target", target, "--bundles", "msi",
        "--features", "scoop-e2e-test", "--", "--locked",
    ], env, timeout=1800)

    installers = sorted(msi_dir.rglob("*.msi"))
    require(len(installers) == 1, f"expected one MSI for {version}, found {installers}")
    extraction = temp_root / f"msi-extraction-{version}"
    extraction.mkdir(parents=True, exist_ok=True)
    log_path = temp_root / f"msiexec-{version}.log"
    result = captured([
        command("msiexec.exe"), "/a", str(installers[0]), "/qn",
        f"TARGETDIR={extraction}", "/l*v", str(log_path),
    ], env, timeout=300)
    require(result.returncode == 0, f"MSI administrative extraction failed for {version}: {result.stdout[-4000:]}")

    archive = archive_dir / f"TYUT-Keepalive-GUI-v{version}-windows-x64.zip"
    run([
        command("python"), str(ROOT / "scripts" / "package_scoop_windows.py"),
        "--directory", str(extraction), "--output", str(archive),
    ], env, timeout=120)
    return extraction, archive


def package_failed_gui(version: str, good_extraction: Path, bad_cli: Path,
                       stub_gui: Path, archive_dir: Path, temp_root: Path,
                       env: dict[str, str]) -> Path:
    gui_matches = list(good_extraction.rglob("tyut-keepalive.exe"))
    cli_matches = list(good_extraction.rglob("tyut-keepalive-cli.exe"))
    require(len(gui_matches) == 1 and len(cli_matches) == 1
            and gui_matches[0].parent == cli_matches[0].parent,
            "healthy MSI extraction does not contain adjacent GUI and CLI files")
    stage = temp_root / f"bad-package-{version}"
    shutil.copytree(gui_matches[0].parent, stage)
    shutil.copy2(stub_gui, stage / "tyut-keepalive.exe")
    shutil.copy2(bad_cli, stage / "tyut-keepalive-cli.exe")
    archive = archive_dir / f"TYUT-Keepalive-GUI-v{version}-windows-x64.zip"
    run([
        command("python"), str(ROOT / "scripts" / "package_scoop_windows.py"),
        "--directory", str(stage), "--output", str(archive),
    ], env, timeout=120)
    return archive


def write_manifest(version: str, archive: Path, web_root: Path, port: int) -> Path:
    asset = f"TYUT-Keepalive-GUI-v{version}-windows-x64.zip"
    require(archive.name == asset, "test archive name does not match its version")
    manifest = {
        "version": version,
        "description": "TYUT campus network keepalive GUI and native Rust CLI",
        "homepage": "https://github.com/NoRegret-L/tyut-keepalive",
        "license": "MPL-2.0",
        "url": f"http://127.0.0.1:{port}/archive/{asset}",
        "hash": sha256_file(archive),
        "bin": "tyut-keepalive-cli.exe",
        "shortcuts": [["tyut-keepalive.exe", "TYUT Keepalive"]],
        "notes": "Temporary signed loopback fixture used only by Windows CI.",
    }
    require(set(manifest) == EXPECTED_FIELDS, "test manifest schema drifted")
    manifest_dir = web_root / "manifest"
    manifest_dir.mkdir(parents=True, exist_ok=True)
    path = manifest_dir / "tyut-keepalive.json"
    path.write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    return path


def sign_manifest(path: Path, version: str, npm: str, env: dict[str, str]) -> None:
    signature = Path(str(path) + ".sig")
    signature.unlink(missing_ok=True)
    run([
        npm, "run", "tauri", "--", "signer", "sign",
        "--app-version", version, str(path),
    ], env, timeout=120)
    require(signature.is_file() and signature.stat().st_size > 0, "Tauri did not write the manifest signature")


def generate_test_key(npm: str, key_path: Path, env: dict[str, str]) -> str:
    run([
        npm, "run", "tauri", "--", "signer", "generate",
        "--ci", "--write-keys", str(key_path), "--force",
    ], env, timeout=120)
    public_path = Path(str(key_path) + ".pub")
    require(key_path.is_file() and public_path.is_file(), "Tauri signer did not create a keypair")
    public_key = public_path.read_text(encoding="utf-8").strip()
    decoded = base64.b64decode(public_key, validate=True).decode("ascii")
    require(decoded.startswith("untrusted comment:") and len(decoded.splitlines()) == 2,
            "Tauri generated an unexpected public key format")
    return public_key


def install_scoop(env: dict[str, str], scoop_root: Path) -> Path:
    script = (
        "$ErrorActionPreference = 'Stop'; "
        "Invoke-RestMethod -Uri 'https://get.scoop.sh' | Invoke-Expression; "
        "$shim = Join-Path $env:SCOOP 'shims\\scoop.ps1'; "
        "if (-not (Test-Path -LiteralPath $shim)) { throw 'Scoop shim missing after install' }; "
        "Write-Output $shim"
    )
    result = captured([
        command("powershell.exe"), "-NoProfile", "-NonInteractive",
        "-ExecutionPolicy", "Bypass", "-Command", script,
    ], env, timeout=300)
    require(result.returncode == 0, "official Scoop installation failed: " + result.stdout[-4000:])
    path = scoop_root / "shims" / "scoop.ps1"
    require(path.is_file(), "official Scoop shim was not installed")
    return path


def scoop_command(scoop_script: Path, args: list[str], env: dict[str, str]) -> None:
    run([
        command("powershell.exe"), "-NoProfile", "-NonInteractive",
        "-ExecutionPolicy", "Bypass", "-File", str(scoop_script), *args,
    ], env, timeout=300)


def app_paths(scoop_root: Path) -> tuple[Path, Path, Path]:
    app = scoop_root / "apps" / "tyut-keepalive"
    current = app / "current"
    return app, current / "tyut-keepalive.exe", current / "tyut-keepalive-cli.exe"


def current_manifest(scoop_root: Path) -> dict:
    path = scoop_root / "apps" / "tyut-keepalive" / "current" / "scoop-manifest.json"
    require(path.is_file(), "Scoop current manifest is missing")
    return json.loads(path.read_text(encoding="utf-8"))


def current_install_info(scoop_root: Path) -> dict:
    path = scoop_root / "apps" / "tyut-keepalive" / "current" / "scoop-install.json"
    require(path.is_file(), "Scoop current install metadata is missing")
    return json.loads(path.read_text(encoding="utf-8"))


def cli_call(scoop_root: Path, args: list[str], env: dict[str, str],
             timeout: int = 30) -> subprocess.CompletedProcess[str]:
    _, _, cli = app_paths(scoop_root)
    require(cli.is_file(), "current Scoop CLI is missing")
    return captured([str(cli), *args], env, timeout=timeout)


def read_status(scoop_root: Path, env: dict[str, str]) -> dict | None:
    result = cli_call(scoop_root, ["status", "--json"], env)
    if result.returncode != 0:
        return None
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError:
        return None


def wait_for_status(scoop_root: Path, expected_version: str,
                    env: dict[str, str], timeout: int = 90) -> dict:
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        last = read_status(scoop_root, env)
        if last and last.get("appVersion") == expected_version:
            return last
        time.sleep(0.5)
    raise RuntimeError(
        f"background service did not report {expected_version}; last status={last}"
    )


def visible_app_windows() -> list[tuple[int, int, str]]:
    user32 = ctypes.WinDLL("user32", use_last_error=True)
    user32.IsWindowVisible.argtypes = [wintypes.HWND]
    user32.IsWindowVisible.restype = wintypes.BOOL
    user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
    user32.GetWindowTextLengthW.restype = ctypes.c_int
    user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
    user32.GetWindowTextW.restype = ctypes.c_int
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.GetWindowThreadProcessId.restype = wintypes.DWORD
    windows: list[tuple[int, int, str]] = []
    callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)

    @callback_type
    def visit(hwnd: int, _parameter: int) -> bool:
        if not user32.IsWindowVisible(hwnd):
            return True
        length = user32.GetWindowTextLengthW(hwnd)
        if length <= 0:
            return True
        title = ctypes.create_unicode_buffer(length + 1)
        user32.GetWindowTextW(hwnd, title, len(title))
        if "校园网保活" in title.value:
            pid = wintypes.DWORD()
            user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            windows.append((int(hwnd), int(pid.value), title.value))
        return True

    user32.EnumWindows.argtypes = [callback_type, wintypes.LPARAM]
    user32.EnumWindows.restype = wintypes.BOOL
    user32.EnumWindows(visit, 0)
    return windows


def wait_for_gui(scoop_root: Path, expected_version: str,
                 env: dict[str, str], timeout: int = 90) -> tuple[dict, list[tuple[int, int, str]]]:
    deadline = time.monotonic() + timeout
    last_status = None
    last_windows: list[tuple[int, int, str]] = []
    while time.monotonic() < deadline:
        last_status = read_status(scoop_root, env)
        last_windows = visible_app_windows()
        if last_status and last_status.get("appVersion") == expected_version and last_windows:
            return last_status, last_windows
        time.sleep(0.5)
    raise RuntimeError(
        f"GUI/backend restart incomplete for {expected_version}; "
        f"status={last_status}, visible_windows={last_windows}"
    )


def autostart_enabled(scoop_root: Path, env: dict[str, str]) -> bool:
    result = cli_call(scoop_root, ["autostart", "status"], env)
    require(result.returncode == 0, "could not query Windows autostart: " + result.stdout)
    return result.stdout.strip().lower() == "true"


def stop_app(scoop_root: Path, env: dict[str, str]) -> None:
    result = cli_call(scoop_root, ["stop"], env)
    require(result.returncode == 0, "could not stop the Rust background service: " + result.stdout)
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline and read_status(scoop_root, env) is not None:
        time.sleep(0.25)
    require(read_status(scoop_root, env) is None, "background service did not stop")
    subprocess.run(
        ["taskkill.exe", "/F", "/IM", "tyut-keepalive.exe", "/T"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )


def run_wdio(npm: str, scoop_root: Path, expected_update: str,
             env: dict[str, str], evidence: Path, phase: str) -> int:
    _, gui, _ = app_paths(scoop_root)
    test_env = env.copy()
    test_env["TYUT_E2E_APP"] = str(gui)
    test_env["TYUT_E2E_EXPECTED_UPDATE"] = expected_update
    test_env["TYUT_E2E_SCREENSHOT"] = str(evidence / f"{phase}-gui.png")
    test_env["TYUT_E2E_LOG_DIR"] = str(evidence / f"{phase}-wdio-logs")
    log_path = evidence / f"{phase}-webdriver.log"
    result = subprocess.run(
        [npm, "exec", "--", "wdio", "run", "wdio.conf.mjs"],
        cwd=str(E2E_DIR),
        env=test_env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=600,
        check=False,
    )
    log_path.write_text(result.stdout or "", encoding="utf-8", newline="\n")
    print(result.stdout or "", flush=True)
    return result.returncode


def copy_evidence(source: Path, destination: Path) -> None:
    if source.is_file():
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)


def main() -> None:
    require(os.name == "nt", "this rehearsal must run on Windows")
    runner_temp = Path(os.environ.get("RUNNER_TEMP", tempfile.gettempdir()))
    evidence = runner_temp / "tyut-scoop-lifecycle-evidence"
    evidence.mkdir(parents=True, exist_ok=True)

    cargo_path = TAURI / "Cargo.toml"
    lock_path = TAURI / "Cargo.lock"
    config_path = TAURI / "tauri.conf.json"
    generated_config_path = TAURI / "tauri.e2e.generated.json"
    sidecar_path = TAURI / "binaries" / "tyut-keepalive-cli-x86_64-pc-windows-msvc.exe"
    license_file = TAURI / "license-evidence" / "E2E-LICENSE.txt"
    data_dir = Path(os.environ["APPDATA"]) / "com.tyut.keepalive"
    data_dir_existed = data_dir.exists()
    auxiliary_originals = {
        generated_config_path: generated_config_path.read_bytes() if generated_config_path.exists() else None,
        sidecar_path: sidecar_path.read_bytes() if sidecar_path.exists() else None,
        license_file: license_file.read_bytes() if license_file.exists() else None,
    }
    originals = {
        cargo_path: cargo_path.read_bytes(),
        lock_path: lock_path.read_bytes(),
        config_path: config_path.read_bytes(),
    }

    temp_root = Path(tempfile.mkdtemp(prefix="tyut-scoop-lifecycle-", dir=runner_temp))
    scoop_root = temp_root / "scoop"
    config_home = temp_root / "config"
    web_root = temp_root / "web"
    key_path = temp_root / "signing" / "scoop-e2e.key"
    archive_dir = web_root / "archive"
    initial_nonce = str(time.time_ns())
    initial_manifest_dir = web_root / str(os.getpid()) / initial_nonce
    for directory in (config_home, archive_dir, initial_manifest_dir, key_path.parent):
        directory.mkdir(parents=True, exist_ok=True)

    base_env = os.environ.copy()
    base_env["SCOOP"] = str(scoop_root)
    base_env["XDG_CONFIG_HOME"] = str(config_home)
    base_env["CI"] = "true"

    server = None
    server_thread = None
    result_data: dict[str, object] = {
        "status": "running",
        "base_version": None,
        "successful_update": None,
        "failed_update": None,
    }

    try:
        class QuietHandler(SimpleHTTPRequestHandler):
            def log_message(self, _format: str, *_args: object) -> None:
                return

        handler = lambda *args, **kwargs: QuietHandler(
            *args, directory=str(web_root), **kwargs
        )
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        port = int(server.server_address[1])
        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()

        manifest_endpoint = f"http://127.0.0.1:{port}/manifest/tyut-keepalive.json"
        signature_endpoint = manifest_endpoint + ".sig"
        build_env = base_env.copy()
        build_env["TYUT_E2E_SCOOP_MANIFEST_URL"] = manifest_endpoint
        build_env["TYUT_E2E_SCOOP_MANIFEST_SIGNATURE_URL"] = signature_endpoint

        npm = command("npm.cmd")
        result_data["base_version"] = version_from_workspace(originals[cargo_path].decode("utf-8"))
        base_version = str(result_data["base_version"])
        good_version = bump_patch(base_version)
        bad_version = bump_patch(good_version)
        result_data["successful_update"] = good_version
        result_data["failed_update"] = bad_version

        # Install the pinned WebdriverIO runner separately from the product dependencies.
        run([npm, "install", "--no-audit", "--no-fund", "--ignore-scripts"],
            base_env, cwd=E2E_DIR, timeout=300)

        public_key = generate_test_key(npm, key_path, base_env)
        config = json.loads(config_path.read_text(encoding="utf-8"))
        config["plugins"]["updater"]["pubkey"] = public_key
        config_path.write_text(
            json.dumps(config, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
            newline="\n",
        )
        license_file.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(ROOT / "LICENSE", license_file)

        # Build actual MSI payloads, then package the exact installed file set used by Scoop.
        run([
            command("cargo"), "test", "--manifest-path", str(TAURI / "Cargo.toml"),
            "--package", "tyut-keepalive-cli", "--release", "--locked",
            "--features", "scoop-e2e-test",
        ], build_env, timeout=1200)
        base_extraction, base_archive = build_msi_archive(
            base_version, build_env, npm, archive_dir, temp_root
        )

        set_build_version(good_version, build_env)
        good_extraction, good_archive = build_msi_archive(
            good_version, build_env, npm, archive_dir, temp_root
        )

        set_build_version(bad_version, build_env)
        target = "x86_64-pc-windows-msvc"
        run([
            command("python"), str(ROOT / "scripts" / "prepare_cli_sidecar.py"),
            "--target", target, "--scoop-e2e-test",
        ], build_env, timeout=1200)
        bad_cli = TAURI / "binaries" / f"tyut-keepalive-cli-{target}.exe"
        stub_dir = temp_root / "bad-gui"
        stub_dir.mkdir()
        bad_gui = stub_dir / "tyut-keepalive.exe"
        run([
            command("rustc"), "--edition=2021",
            str(E2E_DIR / "exit.rs"), "-o", str(bad_gui),
        ], build_env, timeout=120)
        bad_archive = package_failed_gui(
            bad_version, good_extraction, bad_cli, bad_gui,
            archive_dir, temp_root, build_env,
        )

        # A local URL matching the production updater's strict loopback recovery format
        # marks this disposable initial install as managed by TYUT Keepalive.
        initial_url = (
            f"http://127.0.0.1:{port}/{os.getpid()}/{initial_nonce}/tyut-keepalive.json"
        )
        initial_manifest_dir.mkdir(parents=True, exist_ok=True)
        initial_manifest_path = initial_manifest_dir / "tyut-keepalive.json"
        initial_data = {
            "version": base_version,
            "description": "TYUT campus network keepalive GUI and native Rust CLI",
            "homepage": "https://github.com/NoRegret-L/tyut-keepalive",
            "license": "MPL-2.0",
            "url": f"http://127.0.0.1:{port}/archive/{base_archive.name}",
            "hash": sha256_file(base_archive),
            "bin": "tyut-keepalive-cli.exe",
            "shortcuts": [["tyut-keepalive.exe", "TYUT Keepalive"]],
            "notes": "Temporary unsigned initial fixture; the update itself is signed.",
        }
        initial_manifest_path.write_text(
            json.dumps(initial_data, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
            newline="\n",
        )
        with urlopen(initial_url, timeout=10) as response:
            require(response.status == 200, "local initial manifest server is unavailable")

        scoop_script = install_scoop(base_env, scoop_root)
        scoop_command(scoop_script, ["install", initial_url], base_env)
        require(current_manifest(scoop_root).get("version") == base_version,
                "Scoop did not install the initial GUI version")
        require(current_install_info(scoop_root).get("url") == initial_url,
                "Scoop did not retain the managed local manifest URL")

        # Preserve a byte-exact user config across both the successful and failed update.
        config_path_for_scoop = scoop_root / "config.json"
        if config_path_for_scoop.is_file():
            config_path_for_scoop.unlink()
        config_path_for_scoop = config_home / "scoop" / "config.json"
        config_path_for_scoop.parent.mkdir(parents=True, exist_ok=True)
        original_config = (
            b'{ "no_junction": false, "show_update_log": false, "e2e_marker": "preserve" }\n'
        )
        config_path_for_scoop.write_bytes(original_config)

        test_env = base_env.copy()
        # All app/CLI data is captured from the runner's normal per-user data directory.
        data_dir = Path(os.environ["APPDATA"]) / "com.tyut.keepalive"
        result_data["data_dir"] = str(data_dir)

        good_manifest = write_manifest(good_version, good_archive, web_root, port)
        sign_env = build_env.copy()
        sign_env.pop("TAURI_SIGNING_PRIVATE_KEY", None)
        sign_env.pop("TAURI_SIGNING_PRIVATE_KEY_PATH", None)
        sign_env["TAURI_SIGNING_PRIVATE_KEY"] = key_path.read_text(encoding="utf-8").strip()
        sign_env["TAURI_SIGNING_PRIVATE_KEY_PASSWORD"] = ""
        sign_manifest(good_manifest, good_version, npm, sign_env)

        first_wdio_exit = run_wdio(npm, scoop_root, good_version, test_env, evidence, "success")
        result_data["success_webdriver_exit_code"] = first_wdio_exit
        success_status, success_windows = wait_for_gui(
            scoop_root, good_version, test_env, timeout=120
        )
        require(autostart_enabled(scoop_root, test_env),
                "autostart was not preserved after the successful GUI update")
        require(current_manifest(scoop_root).get("version") == good_version,
                "Scoop current junction does not point to the successful version")
        success_install_url = current_install_info(scoop_root).get("url")
        result_data["success_install_url"] = success_install_url
        require(success_install_url == MANIFEST_URL,
                "successful update left a temporary manifest URL in current install metadata")
        require(config_path_for_scoop.read_bytes() == original_config,
                "Scoop user config changed after the successful update")
        result_data["success_status"] = success_status
        result_data["success_windows"] = success_windows

        # Reset to the retained old version and publish a correctly signed package
        # whose GUI executable exits immediately after Scoop installs it.
        stop_app(scoop_root, test_env)
        scoop_command(scoop_script, ["reset", f"tyut-keepalive@{base_version}"], base_env)
        require(current_manifest(scoop_root).get("version") == base_version,
                "Scoop reset did not restore the previous version")

        bad_manifest = write_manifest(bad_version, bad_archive, web_root, port)
        sign_manifest(bad_manifest, bad_version, npm, sign_env)
        second_wdio_exit = run_wdio(npm, scoop_root, bad_version, test_env, evidence, "rollback")
        result_data["rollback_webdriver_exit_code"] = second_wdio_exit

        rollback_status, rollback_windows = wait_for_gui(
            scoop_root, base_version, test_env, timeout=120
        )
        require(current_manifest(scoop_root).get("version") == base_version,
                "failed GUI health check did not roll Scoop back to the old version")
        require(autostart_enabled(scoop_root, test_env),
                "autostart was not restored after rollback")
        rollback_install_url = current_install_info(scoop_root).get("url")
        result_data["rollback_install_url"] = rollback_install_url
        require(rollback_install_url == MANIFEST_URL,
                "rollback did not restore the official Scoop manifest URL")
        require(config_path_for_scoop.read_bytes() == original_config,
                "Scoop user config changed after failed update and rollback")

        update_log = data_dir / "scoop-update.log"
        if update_log.is_file():
            text = update_log.read_text(encoding="utf-8", errors="replace")
            require(
                "新 GUI 启动后意外退出" in text
                or "新 GUI 后台服务未能正常启动" in text,
                "failure fixture did not reach the post-install GUI health-check rollback",
            )
            copy_evidence(update_log, evidence / "scoop-update.log")
        else:
            raise RuntimeError("Scoop update log was not created")

        result_data["rollback_status"] = rollback_status
        result_data["rollback_windows"] = rollback_windows
        result_data["scoop_config_sha256"] = hashlib.sha256(original_config).hexdigest()
        result_data["status"] = "passed"
        print("Windows GUI -> signed Scoop update -> restart -> autostart -> rollback passed.")

    except Exception as error:
        result_data["status"] = "failed"
        result_data["error"] = f"{type(error).__name__}: {error}"
        raise

    finally:
        # Do not leave a background process or a Run registry entry on the runner.
        try:
            current_cli = scoop_root / "apps" / "tyut-keepalive" / "current" / "tyut-keepalive-cli.exe"
            if current_cli.is_file():
                cleanup_env = base_env.copy()
                subprocess.run([str(current_cli), "autostart", "disable"], env=cleanup_env,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
                subprocess.run([str(current_cli), "stop"], env=cleanup_env,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
            subprocess.run(
                ["taskkill.exe", "/F", "/IM", "tyut-keepalive.exe", "/T"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False,
            )
        except Exception as error:
            print("Cleanup warning:", error, flush=True)

        try:
            data_dir = Path(os.environ["APPDATA"]) / "com.tyut.keepalive"
            copy_evidence(data_dir / "scoop-update.log", evidence / "scoop-update.log")
        except Exception:
            pass

        for path, data in originals.items():
            path.write_bytes(data)
        for path, data in auxiliary_originals.items():
            if data is None:
                path.unlink(missing_ok=True)
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
        if not data_dir_existed:
            shutil.rmtree(data_dir, ignore_errors=True)
        try:
            license_file.parent.rmdir()
        except OSError:
            pass
        try:
            sidecar_path.parent.rmdir()
        except OSError:
            pass

        if server is not None:
            server.shutdown()
            server.server_close()
        if server_thread is not None:
            server_thread.join(timeout=5)

        if result_data.get("status") == "running":
            result_data["status"] = "failed"
        (evidence / "result.json").write_text(
            json.dumps(result_data, ensure_ascii=False, indent=2, default=str) + "\n",
            encoding="utf-8",
            newline="\n",
        )
        shutil.rmtree(temp_root, ignore_errors=True)


if __name__ == "__main__":
    main()
