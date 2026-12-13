# SPDX-License-Identifier: MPL-2.0
"""Disposable Windows GUI + Rust CLI + real Scoop upgrade rehearsal.

This runs only on a GitHub-hosted Windows runner. It uses a test application
identity, an ephemeral Minisign key, an isolated Scoop root/config, and no
production signing secrets or campus credentials.
"""
import base64
from datetime import datetime, timezone
import functools
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
TAURI = ROOT / "src-tauri"
TARGET = "x86_64-pc-windows-msvc"
APP = "tyut-keepalive"
GUI = "tyut-keepalive.exe"
CLI = "tyut-keepalive-cli.exe"
IDENTIFIER = "com.tyut.keepalive.test"
NPM = "npm.cmd" if os.name == "nt" else "npm"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run(command, env=None, capture=False, timeout=None, display=None):
    command = [str(part) for part in command]
    print("+ " + (display or " ".join(command)), flush=True)
    result = subprocess.run(
        command,
        cwd=ROOT,
        env=env,
        check=False,
        capture_output=capture,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )
    if result.returncode:
        raise RuntimeError(
            f"Command failed ({result.returncode}): {display or command[0]}\n"
            f"{result.stdout or ''}\n{result.stderr or ''}"
        )
    return result


def next_patch(version):
    match = re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", version)
    require(match is not None, f"Expected stable X.Y.Z workspace version, got {version}")
    major, minor, patch = map(int, match.groups())
    return f"{major}.{minor}.{patch + 1}"


def versioned_workspace(original_manifest, original_lock, version):
    section = re.search(
        r"(?ms)^\[workspace\.package\]\n(.*?)(?=^\[|\Z)",
        original_manifest,
    )
    require(section is not None, "Cargo.toml has no [workspace.package] section")
    updated_section, count = re.subn(
        r'(?m)^version = "[^"]+"$',
        f'version = "{version}"',
        section.group(1),
        count=1,
    )
    require(count == 1, "Could not update workspace package version")
    manifest = (
        original_manifest[:section.start(1)]
        + updated_section
        + original_manifest[section.end(1):]
    )

    lock = original_lock
    for name in (
        "tyut-keepalive",
        "tyut-keepalive-cli",
        "tyut-keepalive-core",
        "tyut-keepalive-ipc",
    ):
        pattern = re.compile(
            rf'(?m)(^name = "{re.escape(name)}"\nversion = ")[^"]+(")'
        )
        lock, count = pattern.subn(rf"\g<1>{version}\g<2>", lock, count=1)
        require(count == 1, f"Could not update Cargo.lock entry for {name}")
    return manifest, lock


def make_manifest(version, archive, origin):
    return {
        "version": version,
        "description": "Disposable CI-only TYUT Keepalive GUI and Rust CLI fixture.",
        "homepage": "https://github.com/NoRegret-L/tyut-keepalive",
        "license": "MPL-2.0",
        "url": f"{origin}/{archive.name}",
        "hash": sha256(archive),
        "bin": "tyut-keepalive-cli.exe",
        "shortcuts": [["tyut-keepalive.exe", "TYUT Keepalive"]],
        "notes": "CI lifecycle fixture only. Not a production release.",
    }


def npm(*args, env=None, capture=False, display=None, timeout=None):
    return run([NPM, *args], env=env, capture=capture, display=display, timeout=timeout)


def build_version(version, original_manifest, original_lock, original_test_config,
                  production_config, env, scratch, web_root, evidence):
    manifest, lock = versioned_workspace(original_manifest, original_lock, version)
    (TAURI / "Cargo.toml").write_text(manifest, encoding="utf-8")
    (TAURI / "Cargo.lock").write_text(lock, encoding="utf-8")

    test_config = json.loads(json.dumps(original_test_config))
    test_config["version"] = version
    # Keep the production file names expected by the actual Scoop helper while
    # retaining the test-only application identifier and data directory.
    test_config["productName"] = "TYUT Keepalive Test"
    test_config["mainBinaryName"] = "tyut-keepalive"
    test_config.setdefault("build", {})["frontendDist"] = "../dist"
    test_config.setdefault("app", {})["withGlobalTauri"] = True
    test_config["app"]["security"] = production_config["app"]["security"]
    test_config.setdefault("bundle", {})["targets"] = ["msi"]
    test_config["bundle"]["createUpdaterArtifacts"] = False
    test_config_path = TAURI / "tauri.test.conf.json"
    write_json(test_config_path, test_config)

    run(
        [
            sys.executable,
            "scripts/prepare_cli_sidecar.py",
            "--target", TARGET,
            "--config", "src-tauri/tauri.test.conf.json",
            "--scoop-e2e",
        ],
        env=env,
    )

    bundle_dir = TAURI / "target" / TARGET / "release" / "bundle" / "msi"
    if bundle_dir.exists():
        shutil.rmtree(bundle_dir)
    npm(
        "run", "tauri", "--", "build",
        "--target", TARGET,
        "--config", "src-tauri/tauri.test.conf.json",
        "--features", "test-build",
        "--bundles", "msi",
        "--", "--locked",
        env=env,
        timeout=1800,
    )

    installers = list(bundle_dir.glob("*.msi"))
    require(len(installers) == 1, f"Expected one test MSI for {version}, found {installers}")
    extracted = scratch / f"msi-{version}"
    extract_log = evidence / f"msi-extract-{version}.log"
    result = run(
        [
            "msiexec.exe", "/a", installers[0], "/qn",
            f"TARGETDIR={extracted}", "/l*v", extract_log,
        ],
        env=env,
        capture=True,
        timeout=180,
    )
    del result

    gui_files = list(extracted.rglob(GUI))
    cli_files = list(extracted.rglob(CLI))
    require(len(gui_files) == 1 and len(cli_files) == 1,
            f"MSI {version} must contain exactly one GUI and CLI sidecar")
    require(gui_files[0].parent == cli_files[0].parent,
            f"MSI {version} GUI and CLI sidecar are not adjacent")
    licenses = gui_files[0].parent / "licenses"
    licenses.mkdir(exist_ok=True)
    shutil.copy2(ROOT / "LICENSE", licenses / "LICENSE.txt")

    archive = web_root / f"TYUT-Keepalive-GUI-v{version}-windows-x64.zip"
    run(
        [
            sys.executable,
            "scripts/package_scoop_windows.py",
            "--directory", extracted,
            "--output", archive,
        ],
        env=env,
    )
    return archive


def powershell(command, env, timeout=120):
    return run(
        [
            "powershell.exe", "-NoProfile", "-NonInteractive",
            "-ExecutionPolicy", "Bypass", "-Command", command,
        ],
        env=env,
        capture=True,
        timeout=timeout,
        display="PowerShell isolated Scoop operation",
    )


def scoop_command(scoop_script, args, env):
    return run(
        [
            "powershell.exe", "-NoProfile", "-NonInteractive",
            "-ExecutionPolicy", "Bypass", "-File", scoop_script, *args,
        ],
        env=env,
        capture=True,
        timeout=180,
        display=f"Scoop {' '.join(args)}",
    )


def cli_status(cli, env):
    result = subprocess.run(
        [str(cli), "status", "--json"],
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=15,
    )
    if result.returncode:
        return None
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError:
        return None


def wait_for_backend(cli, version, env, timeout=60):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        status = cli_status(cli, env)
        if status and status.get("appVersion") == version:
            return status
        time.sleep(0.5)
    raise RuntimeError(f"GUI did not start a CLI backend reporting version {version}")


def main():
    require(os.name == "nt", "This rehearsal is Windows-only")
    require(os.environ.get("GITHUB_ACTIONS") == "true"
            and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted",
            "Refusing to install Scoop or launch the app outside a disposable GitHub-hosted runner")

    runner_temp = Path(os.environ["RUNNER_TEMP"])
    evidence = runner_temp / "tyut-scoop-native-evidence"
    evidence.mkdir(parents=True, exist_ok=True)
    scratch = Path(tempfile.mkdtemp(prefix="tyut-scoop-native-", dir=runner_temp))
    web_root = scratch / "web"
    web_root.mkdir()
    scoop_root = scratch / "scoop"
    config_home = scratch / "config"
    scoop_script = scoop_root / "shims" / "scoop.ps1"
    data_dir = Path(os.environ["APPDATA"]) / IDENTIFIER
    require(not data_dir.exists(), f"Refusing to overwrite existing test data directory: {data_dir}")

    files_to_restore = [
        TAURI / "Cargo.toml",
        TAURI / "Cargo.lock",
        TAURI / "tauri.conf.json",
        TAURI / "tauri.test.conf.json",
    ]
    backups = {path: path.read_bytes() for path in files_to_restore}
    server = None
    server_thread = None
    old_gui_process = None
    helper_process = None
    parent_process = None
    test_data_created = False
    key = None

    try:
        server = http.server.ThreadingHTTPServer(
            ("127.0.0.1", 0),
            functools.partial(
                type(
                    "QuietHandler",
                    (http.server.SimpleHTTPRequestHandler,),
                    {"log_message": lambda self, *_: None},
                ),
                directory=str(web_root),
            ),
        )
        origin = f"http://127.0.0.1:{server.server_port}"
        manifest_url = f"{origin}/tyut-keepalive.json"
        server_thread = threading.Thread(target=server.serve_forever, daemon=True)
        server_thread.start()

        env = os.environ.copy()
        env.update({
            "SCOOP": str(scoop_root),
            "XDG_CONFIG_HOME": str(config_home),
            "CI": "true",
            "NO_PROXY": "127.0.0.1,localhost",
            "no_proxy": "127.0.0.1,localhost",
            "TYUT_SCOOP_MANIFEST_URL": manifest_url,
        })

        original_manifest = backups[TAURI / "Cargo.toml"].decode("utf-8")
        original_lock = backups[TAURI / "Cargo.lock"].decode("utf-8")
        production_config = json.loads(backups[TAURI / "tauri.conf.json"])
        original_test_config = json.loads(backups[TAURI / "tauri.test.conf.json"])
        old_version = production_config["version"]
        workspace_version = re.search(
            r'(?ms)^\[workspace\.package\]\n(.*?)(?=^\[|\Z)',
            original_manifest,
        )
        require(workspace_version is not None, "Cargo.toml has no workspace package version")
        current_version = re.search(r'(?m)^version = "([^"]+)"
        # Create a fresh test signing identity. Production signing secrets are
        # explicitly forbidden and are never read by this workflow.
        key = scratch / "ephemeral-scoop-e2e.key"
        password = os.urandom(32).hex()
        signing_env = dict(env)
        signing_env["TAURI_SIGNING_PRIVATE_KEY_PASSWORD"] = password
        npm(
            "run", "tauri", "--", "signer", "generate", "--ci",
            "-w", key, "-p", password,
            env=signing_env,
            capture=True,
            display="Generate disposable Minisign key [password redacted]",
        )
        public_key = key.with_name(key.name + ".pub").read_text(encoding="ascii").strip()
        require(public_key != production_config["plugins"]["updater"]["pubkey"],
                "Disposable key unexpectedly matches the production public key")
        production_config["plugins"]["updater"]["pubkey"] = public_key
        write_json(TAURI / "tauri.conf.json", production_config)

        old_archive = build_version(
            old_version, original_manifest, original_lock, original_test_config,
            production_config, env, scratch, web_root, evidence,
        )
        new_archive = build_version(
            new_version, original_manifest, original_lock, original_test_config,
            production_config, env, scratch, web_root, evidence,
        )

        target_manifest = make_manifest(new_version, new_archive, origin)
        signing_dir = scratch / "signed-target"
        signing_dir.mkdir()
        signing_manifest = signing_dir / "tyut-keepalive.json"
        write_json(signing_manifest, target_manifest)
        signing_env["TAURI_SIGNING_PRIVATE_KEY"] = str(key)
        npm(
            "run", "tauri", "--", "signer", "sign",
            "--app-version", new_version, signing_manifest,
            env=signing_env,
            capture=True,
            display=f"Sign disposable Scoop manifest for {new_version}",
        )
        signature_path = Path(str(signing_manifest) + ".sig")
        encoded_signature = signature_path.read_text(encoding="ascii").strip()
        decoded_signature = base64.b64decode(encoded_signature, validate=True).decode("utf-8")
        require(any(
            line.startswith("trusted comment:")
            and f"version:{new_version}" in line.split("\t")
            and "file:tyut-keepalive.json" in line.split("\t")
            for line in decoded_signature.splitlines()
        ), "Tauri signer did not bind the expected manifest filename and version")

        # Remove the private key before installing or launching either app.
        key.unlink()
        key.with_name(key.name + ".pub").unlink()
        signing_env.pop("TAURI_SIGNING_PRIVATE_KEY", None)
        signing_env.pop("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", None)
        password = ""

        initial_manifest = make_manifest(old_version, old_archive, origin)
        web_manifest = web_root / "tyut-keepalive.json"
        write_json(web_manifest, initial_manifest)

        powershell(
            "Invoke-RestMethod -Uri 'https://get.scoop.sh' | Invoke-Expression; "
            "$a = Join-Path $env:SCOOP 'shims\\scoop.ps1'; "
            "$b = Join-Path $env:SCOOP 'apps\\scoop\\current\\bin\\scoop.ps1'; "
            "if (-not (Test-Path -LiteralPath $a) -and -not (Test-Path -LiteralPath $b)) "
            "{ throw 'Scoop bootstrap did not create a PowerShell entry point.' }",
            env,
            timeout=180,
        )
        scoop_candidates = [
            scoop_root / "shims" / "scoop.ps1",
            scoop_root / "apps" / "scoop" / "current" / "bin" / "scoop.ps1",
        ]
        scoop_script = next((candidate for candidate in scoop_candidates if candidate.is_file()), scoop_candidates[0])
        require(scoop_script.is_file(), f"Scoop shim not found under {scoop_root}")
        scoop_command(scoop_script, ["install", manifest_url], env)

        app_root = scoop_root / "apps" / APP
        current = app_root / "current"
        old_gui = current / GUI
        old_cli = current / CLI
        installed = json.loads((current / "scoop-manifest.json").read_text(encoding="utf-8"))
        install_info = json.loads((current / "scoop-install.json").read_text(encoding="utf-8"))
        require(installed.get("version") == old_version, "Scoop did not install the old test version")
        require(install_info.get("url") == manifest_url, "Scoop did not retain the test manifest URL")
        require(old_cli.is_file() and old_gui.is_file(), "Initial Scoop package is missing GUI or CLI")

        data_dir.mkdir(parents=True)
        test_data_created = True
        sentinel = data_dir / "scoop-native-e2e-sentinel.txt"
        sentinel_bytes = b"created by the old test GUI; must survive the Scoop upgrade\n"
        sentinel.write_bytes(sentinel_bytes)

        gui_log = evidence / "old-gui.log"
        with gui_log.open("wb") as output:
            old_gui_process = subprocess.Popen(
                [str(old_gui)],
                cwd=current,
                env=env,
                stdout=output,
                stderr=subprocess.STDOUT,
            )
        old_status = wait_for_backend(old_cli, old_version, env)
        write_json(evidence / "old-version.json", {
            "version": old_version,
            "gui_started": True,
            "backend_version": old_status.get("appVersion"),
            "sentinel_created": sentinel.is_file(),
        })

        # Stop the real GUI-owned service before handing the installed CLI
        # helper the update. The helper itself waits for the parent PID to exit.
        run([str(old_cli), "stop"], env=env, capture=True, display="Stop old Rust CLI service")
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline and cli_status(old_cli, env) is not None:
            time.sleep(0.25)
        require(cli_status(old_cli, env) is None, "Old Rust CLI service did not stop")
        old_gui_process.terminate()
        old_gui_process.wait(timeout=15)
        old_gui_process = None

        # A user-owned Scoop setting is deliberately present. The helper must
        # restore these exact bytes after its app-scoped update.
        config_path = (
            scoop_root / "config.json"
            if (scoop_root / "config.json").is_file()
            else config_home / "scoop" / "config.json"
        )
        config_path.parent.mkdir(parents=True, exist_ok=True)
        config_value = json.loads(config_path.read_text(encoding="utf-8")) if config_path.exists() else {}
        config_value["tyut_scoop_e2e_marker"] = "must-be-preserved"
        config_value["last_update"] = datetime.now(timezone.utc).isoformat()
        write_json(config_path, config_value)
        config_before = config_path.read_bytes()

        # Publish the target manifest to the stable test URL and stage the
        # signed bytes exactly as the GUI backend does before invoking the CLI.
        target_bytes = signing_manifest.read_bytes()
        web_manifest.write_bytes(target_bytes)
        staging = scratch / "staging"
        staging.mkdir()
        staged_manifest = staging / "tyut-keepalive.json"
        staged_signature = staging / "tyut-keepalive.json.sig"
        shutil.copy2(signing_manifest, staged_manifest)
        shutil.copy2(signature_path, staged_signature)

        # Match the production helper's app-scoped Scoop behavior: Git is not
        # available to update unrelated buckets or applications.
        helper_env = dict(env)
        helper_env["PATH"] = os.pathsep.join(
            entry for entry in helper_env.get("PATH", "").split(os.pathsep)
            if "\\git\\" not in entry.lower()
        )
        powershell(
            "if (Get-Command git -ErrorAction SilentlyContinue) "
            "{ throw 'Git must be unavailable during the isolated app update.' }",
            helper_env,
        )

        parent_process = subprocess.Popen(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 30"],
            env=helper_env,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        helper_process = subprocess.Popen(
            [
                str(old_cli), "scoop-update", str(parent_process.pid),
                new_version, str(staging), str(old_gui), "false",
            ],
            env=helper_env,
            cwd=current,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        time.sleep(0.5)
        parent_process.terminate()
        parent_process.wait(timeout=10)
        parent_process = None
        helper_output, _ = helper_process.communicate(timeout=300)
        helper_result_code = helper_process.returncode
        helper_process = None
        (evidence / "scoop-update-command.log").write_text(
            helper_output or "",
            encoding="utf-8",
        )
        require(
            helper_result_code == 0,
            f"Scoop update helper failed ({helper_result_code}); "
            f"see scoop-update-command.log and scoop-update.log",
        )

        new_gui = current / GUI
        new_cli = current / CLI
        installed = json.loads((current / "scoop-manifest.json").read_text(encoding="utf-8"))
        install_info = json.loads((current / "scoop-install.json").read_text(encoding="utf-8"))
        require(installed.get("version") == new_version, "Scoop current junction did not switch to the new version")
        require(install_info.get("url") == manifest_url, "Update did not restore the stable manifest URL")
        require(new_cli.is_file() and new_gui.is_file(), "Updated Scoop package is missing GUI or CLI")

        cli_version = run([str(new_cli), "--version"], env=env, capture=True).stdout.strip()
        require(new_version in cli_version, f"New CLI version mismatch: {cli_version}")
        new_status = wait_for_backend(new_cli, new_version, env, timeout=60)
        require(sentinel.read_bytes() == sentinel_bytes, "Application data was not preserved")
        require(config_path.read_bytes() == config_before, "Scoop user config was not restored byte-for-byte")

        tasklist = run(
            ["tasklist.exe", "/FI", f"IMAGENAME eq {GUI}", "/FO", "CSV", "/NH"],
            env=env,
            capture=True,
        ).stdout
        require(GUI.lower() in tasklist.lower(), "Updated Tauri GUI process is not running")

        scoop_log = data_dir / "scoop-update.log"
        if scoop_log.is_file():
            shutil.copy2(scoop_log, evidence / "scoop-update.log")
        write_json(evidence / "new-version.json", {
            "version": new_version,
            "gui_started": True,
            "backend_version": new_status.get("appVersion"),
            "cli_version": cli_version,
            "data_preserved": True,
            "scoop_config_restored": True,
            "manifest_url_restored": True,
        })
        write_json(evidence / "result.json", {
            "source_sha": os.environ.get("GITHUB_SHA", ""),
            "old_version": old_version,
            "new_version": new_version,
            "old_archive_sha256": sha256(old_archive),
            "new_archive_sha256": sha256(new_archive),
            "ephemeral_public_key_sha256": hashlib.sha256(public_key.encode()).hexdigest(),
            "real_scoop_install": True,
            "real_scoop_update": True,
            "cli_handoff": True,
            "gui_restart": True,
            "backend_health_check": True,
            "data_preserved": True,
            "scoop_config_restored": True,
            "production_signing_secrets_used": False,
        })
        print(
            f"Windows native Scoop rehearsal passed: {old_version} -> {new_version}; "
            "GUI, Rust CLI IPC, rollback metadata, and user config verified.",
            flush=True,
        )
    finally:
        # Stop both old/new GUI processes and the test service before deleting
        # the isolated Scoop root or test identity data.
        if parent_process is not None and parent_process.poll() is None:
            parent_process.terminate()
            try:
                parent_process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                parent_process.kill()
        if helper_process is not None and helper_process.poll() is None:
            helper_process.terminate()
            try:
                helper_process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                helper_process.kill()
        current_cli = scoop_root / "apps" / APP / "current" / CLI
        if current_cli.is_file():
            subprocess.run([str(current_cli), "stop"], env=os.environ | {
                "SCOOP": str(scoop_root),
                "XDG_CONFIG_HOME": str(config_home),
            }, capture_output=True, timeout=15, check=False)
        subprocess.run(
            ["taskkill.exe", "/IM", GUI, "/F"],
            capture_output=True,
            timeout=15,
            check=False,
        )
        subprocess.run(
            ["taskkill.exe", "/IM", CLI, "/F"],
            capture_output=True,
            timeout=15,
            check=False,
        )
        if old_gui_process is not None and old_gui_process.poll() is None:
            old_gui_process.terminate()
            try:
                old_gui_process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                old_gui_process.kill()
        if test_data_created:
            shutil.rmtree(data_dir, ignore_errors=True)
        if server is not None:
            server.shutdown()
            server.server_close()
        if server_thread is not None:
            server_thread.join(timeout=5)
        if key is not None:
            key.unlink(missing_ok=True)
            key.with_name(key.name + ".pub").unlink(missing_ok=True)
        for path, original in backups.items():
            path.write_bytes(original)
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    main()
, workspace_version.group(1))
        require(current_version is not None and current_version.group(1) == old_version,
                "Tauri and Cargo workspace versions differ")
        new_version = next_patch(old_version)

        # Create a fresh test signing identity. Production signing secrets are
        # explicitly forbidden and are never read by this workflow.
        key = scratch / "ephemeral-scoop-e2e.key"
        password = os.urandom(32).hex()
        signing_env = dict(env)
        signing_env["TAURI_SIGNING_PRIVATE_KEY_PASSWORD"] = password
        npm(
            "run", "tauri", "--", "signer", "generate", "--ci",
            "-w", key, "-p", password,
            env=signing_env,
            capture=True,
            display="Generate disposable Minisign key [password redacted]",
        )
        public_key = key.with_name(key.name + ".pub").read_text(encoding="ascii").strip()
        require(public_key != production_config["plugins"]["updater"]["pubkey"],
                "Disposable key unexpectedly matches the production public key")
        production_config["plugins"]["updater"]["pubkey"] = public_key
        write_json(TAURI / "tauri.conf.json", production_config)

        old_archive = build_version(
            old_version, original_manifest, original_lock, original_test_config,
            production_config, env, scratch, web_root, evidence,
        )
        new_archive = build_version(
            new_version, original_manifest, original_lock, original_test_config,
            production_config, env, scratch, web_root, evidence,
        )

        target_manifest = make_manifest(new_version, new_archive, origin)
        signing_dir = scratch / "signed-target"
        signing_dir.mkdir()
        signing_manifest = signing_dir / "tyut-keepalive.json"
        write_json(signing_manifest, target_manifest)
        signing_env["TAURI_SIGNING_PRIVATE_KEY"] = str(key)
        npm(
            "run", "tauri", "--", "signer", "sign",
            "--app-version", new_version, signing_manifest,
            env=signing_env,
            capture=True,
            display=f"Sign disposable Scoop manifest for {new_version}",
        )
        signature_path = Path(str(signing_manifest) + ".sig")
        encoded_signature = signature_path.read_text(encoding="ascii").strip()
        decoded_signature = base64.b64decode(encoded_signature, validate=True).decode("utf-8")
        require(any(
            line.startswith("trusted comment:")
            and f"version:{new_version}" in line.split("\t")
            and "file:tyut-keepalive.json" in line.split("\t")
            for line in decoded_signature.splitlines()
        ), "Tauri signer did not bind the expected manifest filename and version")

        # Remove the private key before installing or launching either app.
        key.unlink()
        key.with_name(key.name + ".pub").unlink()
        signing_env.pop("TAURI_SIGNING_PRIVATE_KEY", None)
        signing_env.pop("TAURI_SIGNING_PRIVATE_KEY_PASSWORD", None)
        password = ""

        initial_manifest = make_manifest(old_version, old_archive, origin)
        web_manifest = web_root / "tyut-keepalive.json"
        write_json(web_manifest, initial_manifest)

        powershell(
            "Invoke-RestMethod -Uri 'https://get.scoop.sh' | Invoke-Expression; "
            "$a = Join-Path $env:SCOOP 'shims\\scoop.ps1'; "
            "$b = Join-Path $env:SCOOP 'apps\\scoop\\current\\bin\\scoop.ps1'; "
            "if (-not (Test-Path -LiteralPath $a) -and -not (Test-Path -LiteralPath $b)) "
            "{ throw 'Scoop bootstrap did not create a PowerShell entry point.' }",
            env,
            timeout=180,
        )
        scoop_candidates = [
            scoop_root / "shims" / "scoop.ps1",
            scoop_root / "apps" / "scoop" / "current" / "bin" / "scoop.ps1",
        ]
        scoop_script = next((candidate for candidate in scoop_candidates if candidate.is_file()), scoop_candidates[0])
        require(scoop_script.is_file(), f"Scoop shim not found under {scoop_root}")
        scoop_command(scoop_script, ["install", manifest_url], env)

        app_root = scoop_root / "apps" / APP
        current = app_root / "current"
        old_gui = current / GUI
        old_cli = current / CLI
        installed = json.loads((current / "scoop-manifest.json").read_text(encoding="utf-8"))
        install_info = json.loads((current / "scoop-install.json").read_text(encoding="utf-8"))
        require(installed.get("version") == old_version, "Scoop did not install the old test version")
        require(install_info.get("url") == manifest_url, "Scoop did not retain the test manifest URL")
        require(old_cli.is_file() and old_gui.is_file(), "Initial Scoop package is missing GUI or CLI")

        data_dir.mkdir(parents=True)
        test_data_created = True
        sentinel = data_dir / "scoop-native-e2e-sentinel.txt"
        sentinel_bytes = b"created by the old test GUI; must survive the Scoop upgrade\n"
        sentinel.write_bytes(sentinel_bytes)

        gui_log = evidence / "old-gui.log"
        with gui_log.open("wb") as output:
            old_gui_process = subprocess.Popen(
                [str(old_gui)],
                cwd=current,
                env=env,
                stdout=output,
                stderr=subprocess.STDOUT,
            )
        old_status = wait_for_backend(old_cli, old_version, env)
        write_json(evidence / "old-version.json", {
            "version": old_version,
            "gui_started": True,
            "backend_version": old_status.get("appVersion"),
            "sentinel_created": sentinel.is_file(),
        })

        # Stop the real GUI-owned service before handing the installed CLI
        # helper the update. The helper itself waits for the parent PID to exit.
        run([str(old_cli), "stop"], env=env, capture=True, display="Stop old Rust CLI service")
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline and cli_status(old_cli, env) is not None:
            time.sleep(0.25)
        require(cli_status(old_cli, env) is None, "Old Rust CLI service did not stop")
        old_gui_process.terminate()
        old_gui_process.wait(timeout=15)
        old_gui_process = None

        # A user-owned Scoop setting is deliberately present. The helper must
        # restore these exact bytes after its app-scoped update.
        config_path = (
            scoop_root / "config.json"
            if (scoop_root / "config.json").is_file()
            else config_home / "scoop" / "config.json"
        )
        config_path.parent.mkdir(parents=True, exist_ok=True)
        config_value = json.loads(config_path.read_text(encoding="utf-8")) if config_path.exists() else {}
        config_value["tyut_scoop_e2e_marker"] = "must-be-preserved"
        config_value["last_update"] = datetime.now(timezone.utc).isoformat()
        write_json(config_path, config_value)
        config_before = config_path.read_bytes()

        # Publish the target manifest to the stable test URL and stage the
        # signed bytes exactly as the GUI backend does before invoking the CLI.
        target_bytes = signing_manifest.read_bytes()
        web_manifest.write_bytes(target_bytes)
        staging = scratch / "staging"
        staging.mkdir()
        staged_manifest = staging / "tyut-keepalive.json"
        staged_signature = staging / "tyut-keepalive.json.sig"
        shutil.copy2(signing_manifest, staged_manifest)
        shutil.copy2(signature_path, staged_signature)

        # Match the production helper's app-scoped Scoop behavior: Git is not
        # available to update unrelated buckets or applications.
        helper_env = dict(env)
        helper_env["PATH"] = os.pathsep.join(
            entry for entry in helper_env.get("PATH", "").split(os.pathsep)
            if "\\git\\" not in entry.lower()
        )
        powershell(
            "if (Get-Command git -ErrorAction SilentlyContinue) "
            "{ throw 'Git must be unavailable during the isolated app update.' }",
            helper_env,
        )

        parent_process = subprocess.Popen(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 30"],
            env=helper_env,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        helper_process = subprocess.Popen(
            [
                str(old_cli), "scoop-update", str(parent_process.pid),
                new_version, str(staging), str(old_gui), "false",
            ],
            env=helper_env,
            cwd=current,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        time.sleep(0.5)
        parent_process.terminate()
        parent_process.wait(timeout=10)
        helper_output, _ = helper_process.communicate(timeout=300)
        helper_result_code = helper_process.returncode
        helper_process = None
        (evidence / "scoop-update-command.log").write_text(
            helper_output or "",
            encoding="utf-8",
        )
        require(
            helper_result_code == 0,
            f"Scoop update helper failed ({helper_result_code}); "
            f"see scoop-update-command.log and scoop-update.log",
        )

        new_gui = current / GUI
        new_cli = current / CLI
        installed = json.loads((current / "scoop-manifest.json").read_text(encoding="utf-8"))
        install_info = json.loads((current / "scoop-install.json").read_text(encoding="utf-8"))
        require(installed.get("version") == new_version, "Scoop current junction did not switch to the new version")
        require(install_info.get("url") == manifest_url, "Update did not restore the stable manifest URL")
        require(new_cli.is_file() and new_gui.is_file(), "Updated Scoop package is missing GUI or CLI")

        cli_version = run([str(new_cli), "--version"], env=env, capture=True).stdout.strip()
        require(new_version in cli_version, f"New CLI version mismatch: {cli_version}")
        new_status = wait_for_backend(new_cli, new_version, env, timeout=60)
        require(sentinel.read_bytes() == sentinel_bytes, "Application data was not preserved")
        require(config_path.read_bytes() == config_before, "Scoop user config was not restored byte-for-byte")

        tasklist = run(
            ["tasklist.exe", "/FI", f"IMAGENAME eq {GUI}", "/FO", "CSV", "/NH"],
            env=env,
            capture=True,
        ).stdout
        require(GUI.lower() in tasklist.lower(), "Updated Tauri GUI process is not running")

        scoop_log = data_dir / "scoop-update.log"
        if scoop_log.is_file():
            shutil.copy2(scoop_log, evidence / "scoop-update.log")
        write_json(evidence / "new-version.json", {
            "version": new_version,
            "gui_started": True,
            "backend_version": new_status.get("appVersion"),
            "cli_version": cli_version,
            "data_preserved": True,
            "scoop_config_restored": True,
            "manifest_url_restored": True,
        })
        write_json(evidence / "result.json", {
            "source_sha": os.environ.get("GITHUB_SHA", ""),
            "old_version": old_version,
            "new_version": new_version,
            "old_archive_sha256": sha256(old_archive),
            "new_archive_sha256": sha256(new_archive),
            "ephemeral_public_key_sha256": hashlib.sha256(public_key.encode()).hexdigest(),
            "real_scoop_install": True,
            "real_scoop_update": True,
            "cli_handoff": True,
            "gui_restart": True,
            "backend_health_check": True,
            "data_preserved": True,
            "scoop_config_restored": True,
            "production_signing_secrets_used": False,
        })
        print(
            f"Windows native Scoop rehearsal passed: {old_version} -> {new_version}; "
            "GUI, Rust CLI IPC, rollback metadata, and user config verified.",
            flush=True,
        )
    finally:
        # Stop both old/new GUI processes and the test service before deleting
        # the isolated Scoop root or test identity data.
        current_cli = scoop_root / "apps" / APP / "current" / CLI
        if current_cli.is_file():
            subprocess.run([str(current_cli), "stop"], env=os.environ | {
                "SCOOP": str(scoop_root),
                "XDG_CONFIG_HOME": str(config_home),
            }, capture_output=True, timeout=15, check=False)
        subprocess.run(
            ["taskkill.exe", "/IM", GUI, "/F"],
            capture_output=True,
            timeout=15,
            check=False,
        )
        if helper_process is not None and helper_process.poll() is None:
            helper_process.terminate()
            try:
                helper_process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                helper_process.kill()
        if old_gui_process is not None and old_gui_process.poll() is None:
            old_gui_process.terminate()
            try:
                old_gui_process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                old_gui_process.kill()
        if test_data_created:
            shutil.rmtree(data_dir, ignore_errors=True)
        if server is not None:
            server.shutdown()
            server.server_close()
        if server_thread is not None:
            server_thread.join(timeout=5)
        if key is not None:
            key.unlink(missing_ok=True)
            key.with_name(key.name + ".pub").unlink(missing_ok=True)
        for path, original in backups.items():
            path.write_bytes(original)
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    main()
