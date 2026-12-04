# SPDX-License-Identifier: MPL-2.0
"""Disposable CI-only native installer rehearsal using the existing locked Tauri graph."""
import argparse
import base64
import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import tempfile
import threading
import time
import uuid

IDENTIFIER = "com.tyut.keepalive.updater.rehearsal"
PRODUCT = "TYUT Updater Rehearsal"
BINARY = "tyut-updater-rehearsal"
FIRST, SECOND = "1.0.0", "1.0.1"

def require(condition, message):
    if not condition:
        raise RuntimeError(message)

def write_json(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")

def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()

def npm(*args, env=None, capture=False):
    # Invoke the actual npm entry point through its Windows command shim.
    return subprocess.run(["npm.cmd" if os.name == "nt" else "npm", *args],
                          check=True, env=env, capture_output=capture)

def one(paths):
    paths = list(paths)
    require(len(paths) == 1, f"expected one native asset, got {paths}")
    return paths[0]

def configure(version, config, original_manifest, original_lock):
    root = Path("src-tauri")
    config["version"] = version
    write_json(root / "tauri.conf.json", config)
    manifest, n = re.subn(r'(?m)^version = "0\.8\.0"$', f'version = "{version}"',
                          original_manifest, count=1)
    require(n == 1, "unexpected app manifest version")
    lock, n = re.subn(r'(?m)(^name = "tyut-keepalive"\nversion = ")0\.8\.0(")',
                      lambda m: m[1] + version + m[2], original_lock)
    require(n == 1, "unexpected root lock entry")
    (root / "Cargo.toml").write_text(manifest, encoding="utf-8")
    (root / "Cargo.lock").write_text(lock, encoding="utf-8")

def bundle_linux(args, version, env, bundle_dir):
    # Compile once; retry only the bundler, and only for an observed upstream
    # strip failure. --verbose exposes linuxdeploy's otherwise hidden stderr.
    npm("run", "tauri", "--", "build", "--target", args.target, "--no-bundle",
        "--", "--locked", env=env)
    cmd = ["npm", "run", "tauri", "--", "bundle", "--target", args.target,
           "--bundles", "appimage", "--verbose"]
    evidence = Path(env["TYUT_REHEARSAL_EVIDENCE"])
    def run_bundle(label, bundle_env):
        log = evidence / f"linux-bundle-{version}-{label}.log"
        # The rehearsal uses only temporary credentials; redact even those.
        sensitive = [bundle_env["TAURI_SIGNING_PRIVATE_KEY_PASSWORD"],
                     Path(bundle_env["TAURI_SIGNING_PRIVATE_KEY"]).read_text(encoding="ascii").strip()]
        lines = []
        with subprocess.Popen(cmd, env=bundle_env, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True,
                              encoding="utf-8", errors="replace") as proc, log.open("w", encoding="utf-8") as out:
            for line in proc.stdout:
                for secret in sensitive:
                    if secret:
                        line = line.replace(secret, "[REDACTED]")
                out.write(line)
                out.flush()
                print(line, end="", flush=True)
                lines.append(re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", line))
            status = proc.wait()
        return status, "".join(lines)
    status, output = run_bundle("initial", env)
    if status == 0:
        return
    if "Strip call failed" not in output or ".relr.dyn" not in output:
        raise RuntimeError("linuxdeploy failed without confirmed RELR strip error; see bundle log")
    # Tauri upstream #14796: old linuxdeploy strip cannot handle RELR.
    # This workaround is isolated to rehearsal artifacts; signatures are still required.
    print("Confirmed upstream RELR strip incompatibility; retry bundling only with NO_STRIP=true", flush=True)
    if bundle_dir.exists():
        shutil.rmtree(bundle_dir)
    retry = dict(env, NO_STRIP="true")
    status, _ = run_bundle("no-strip", retry)
    require(status == 0, "linuxdeploy no-strip retry failed; see bundle log")

def build(args, config, version, original_manifest, original_lock, env, dest):
    configure(version, config, original_manifest, original_lock)
    bundle_dir = Path("src-tauri/target") / args.target / "release/bundle"
    if bundle_dir.exists():
        shutil.rmtree(bundle_dir)
    if args.bundle == "appimage":
        bundle_linux(args, version, env, bundle_dir)
    else:
        npm("run", "tauri", "--", "build", "--target", args.target,
            "--bundles", args.bundle, "--", "--locked", env=env)
    suffix = {"msi": ".msi", "app": ".app.tar.gz", "appimage": ".AppImage"}[args.bundle]
    signature = one(bundle_dir.rglob("*" + suffix + ".sig"))
    payload = signature.with_name(signature.name.removesuffix(".sig"))
    require(payload.is_file() and payload.stat().st_size > 0, "missing updater payload")
    encoded = signature.read_text(encoding="ascii").strip()
    decoded = base64.b64decode(encoded, validate=True).decode("utf-8")
    require(any(x.startswith("trusted comment:") and "version:" + version in x.split("\t")
                for x in decoded.splitlines()), "CLI did not bind the version")
    dest.mkdir()
    shutil.copy2(payload, dest / payload.name)
    shutil.copy2(signature, dest / signature.name)
    if args.bundle == "app":
        app = one(p for p in bundle_dir.rglob("*.app") if p.is_dir())
        if version == FIRST:
            shutil.copytree(app, dest / app.name, symlinks=True)
    return dest / payload.name, encoded

def install_old(args, old, scratch, evidence):
    if args.bundle == "msi":
        log = evidence / "initial-msi.log"
        subprocess.run(["msiexec.exe", "/i", str(old), "/qn", "/norestart",
                        "/l*v", str(log)], check=True)
        roots = [Path(os.environ["ProgramFiles"]), Path(os.environ["LOCALAPPDATA"]) / "Programs"]
        if os.environ.get("ProgramFiles(x86)"):
            roots.append(Path(os.environ["ProgramFiles(x86)"]))
        candidates = {p / PRODUCT / (BINARY + ".exe") for p in roots}
        return one(p for p in candidates if p.is_file())
    if args.bundle == "app":
        app = one(old.parent.glob("*.app"))
        installed = scratch / app.name
        shutil.copytree(app, installed, symlinks=True)
        return installed / "Contents/MacOS" / BINARY
    installed = scratch / "installed.AppImage"
    shutil.copy2(old, installed)
    installed.chmod(0o700)
    return installed

def main(args, scratch, evidence):
    env = os.environ.copy()
    require(not any(env.get(k) for k in (
        "TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PATH",
        "TAURI_SIGNING_PRIVATE_KEY_PASSWORD")), "production signing credentials forbidden")
    require(env.get("GITHUB_ACTIONS") == "true" and env.get("RUNNER_ENVIRONMENT") == "github-hosted",
            "only disposable GitHub-hosted runners may install the rehearsal")
    root = Path("src-tauri")
    config = json.loads((root / "tauri.conf.json").read_text(encoding="utf-8"))
    require(config["identifier"] == "com.tyut.keepalive", "wrong source identity")
    original_manifest = (root / "Cargo.toml").read_text(encoding="utf-8")
    original_lock = (root / "Cargo.lock").read_text(encoding="utf-8")
    # Each platform uses a fresh local signing identity; no GitHub Secrets.
    key = scratch / "ephemeral.key"
    password = secrets.token_hex(32)
    env["TAURI_SIGNING_PRIVATE_KEY_PASSWORD"] = password
    npm("run", "tauri", "--", "signer", "generate", "--ci", "-w", str(key),
        "-p", password, env=env, capture=True)
    public = key.with_name(key.name + ".pub").read_text(encoding="ascii").strip()
    require(public != config["plugins"]["updater"]["pubkey"], "production key forbidden")
    env["TAURI_SIGNING_PRIVATE_KEY"] = str(key)
    env["TYUT_REHEARSAL_EVIDENCE"] = str(evidence)
    env["APPIMAGE_EXTRACT_AND_RUN"] = "1"
    state = {"requests": []}

    class Feed(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass
        def do_GET(self):
            state["requests"].append(self.path)
            if self.path == "/latest.json" and "manifest" in state:
                raw = json.dumps(state["manifest"]).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
            elif self.path == "/payload" and "payload" in state:
                payload = state["payload"]
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Length", str(payload.stat().st_size))
                self.end_headers()
                with payload.open("rb") as f:
                    shutil.copyfileobj(f, self.wfile)
            else:
                self.send_error(404)

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Feed) as server:
        origin = f"http://127.0.0.1:{server.server_port}"
        config.update(productName=PRODUCT, mainBinaryName=BINARY, identifier=IDENTIFIER)
        config["plugins"] = {"updater": {
            "pubkey": public, "endpoints": [origin + "/latest.json"],
            "dangerousInsecureTransportProtocol": True,
            "requireSignedVersion": True, "allowDowngrades": False,
            "windows": {"installMode": "quiet"}
        }}
        config["app"] = {"windows": [{"label": "rehearsal", "title": PRODUCT, "visible": False}],
                         "security": {"csp": "default-src 'self'", "capabilities": []}}
        config["build"] = {"frontendDist": "../dist-updater-rehearsal"}
        config["bundle"].update(targets=[args.bundle], createUpdaterArtifacts=True)
        config["bundle"].pop("resources", None)
        config["bundle"]["windows"] = {
            "wix": {"upgradeCode": str(uuid.uuid5(uuid.NAMESPACE_DNS, IDENTIFIER))},
            "webviewInstallMode": {"type": "skip"}
        }
        # The production application is neither launched nor given a test endpoint.
        # This ephemeral working tree is never committed or saved in cache.
        shutil.copyfile("tests/updater-native/main.rs", root / "src/main.rs")
        for cap in (root / "capabilities").glob("*.json"):
            cap.unlink()
        frontend = Path("dist-updater-rehearsal")
        frontend.mkdir()
        (frontend / "index.html").write_text("<!doctype html><title>Updater rehearsal</title>", encoding="utf-8")
        old, _ = build(args, config, FIRST, original_manifest, original_lock, env, scratch / "old")
        new, sig = build(args, config, SECOND, original_manifest, original_lock, env, scratch / "new")
        asset_hashes = {"old": digest(old), "new": digest(new)}
        # Private key is no longer needed, including by the test runtime.
        key.unlink()
        key.with_name(key.name + ".pub").unlink()
        for k in ("TAURI_SIGNING_PRIVATE_KEY", "TAURI_SIGNING_PRIVATE_KEY_PASSWORD"):
            env.pop(k, None)
        state["payload"] = new
        item = {"url": origin + "/payload", "signature": sig}
        state["manifest"] = {"version": SECOND, "platforms": {
            k: item for k in ("windows-x86_64", "linux-x86_64", "darwin-aarch64", "darwin-x86_64")
        }}
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        process = None
        try:
            binary = install_old(args, old, scratch, evidence)
            require(binary.is_file(), f"old executable missing: {binary}")
            with (evidence / "launch.log").open("wb") as log:
                process = subprocess.Popen([str(binary)], env=env, stdout=log, stderr=subprocess.STDOUT)
                deadline = time.monotonic() + 300
                while not (evidence / "new-version.json").exists():
                    err = evidence / "error.txt"
                    require(not err.exists(), err.read_text(encoding="utf-8") if err.exists() else "")
                    require(time.monotonic() < deadline, "new process did not report successful restart")
                    time.sleep(0.5)
            old_report = json.loads((evidence / "old-version.json").read_text(encoding="utf-8"))
            new_report = json.loads((evidence / "new-version.json").read_text(encoding="utf-8"))
            require(old_report["version"] == FIRST and new_report["version"] == SECOND
                    and old_report["identifier"] == new_report["identifier"] == IDENTIFIER
                    and old_report["data_path"] == new_report["data_path"]
                    and new_report["data_preserved"] is True, "version/data acceptance failed")
            require(state["requests"] == ["/latest.json", "/payload"], "unexpected feed requests")
            if args.bundle == "appimage":
                require(digest(binary) == asset_hashes["new"], "installed AppImage differs from signed payload")
            write_json(evidence / "result.json", {
                "source_sha": os.environ["GITHUB_SHA"], "platform": args.bundle,
                "old_version": FIRST, "new_version": SECOND, "asset_sha256": asset_hashes,
                "public_key_sha256": hashlib.sha256(public.encode()).hexdigest(),
                "requests": state["requests"], "new_process_started": True,
                "data_preserved": True, "production_secrets_used": False
            })
            print(f"{args.bundle}: signed native upgrade {FIRST} -> {SECOND}, restart and data verified", flush=True)
        finally:
            if process is not None and process.poll() is None:
                process.terminate()
                process.wait(timeout=20)
            server.shutdown()
            thread.join()
            write_json(evidence / "requests.json", state["requests"])

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", required=True)
    parser.add_argument("--bundle", choices=["msi", "app", "appimage"], required=True)
    args = parser.parse_args()
    evidence = Path(os.environ["RUNNER_TEMP"]) / "tyut-native-updater-evidence"
    evidence.mkdir()
    try:
        with tempfile.TemporaryDirectory(prefix="tyut-updater-") as temp:
            main(args, Path(temp).resolve(), evidence.resolve())
    except Exception as exc:
        (evidence / "runner-error.txt").write_text(str(exc), encoding="utf-8")
        raise
