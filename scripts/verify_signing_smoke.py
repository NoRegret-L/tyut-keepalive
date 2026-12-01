# SPDX-License-Identifier: MPL-2.0
"""Check real Tauri signer output using the upstream minisign verifier."""
import base64
import json
from pathlib import Path
import subprocess
import sys
import tempfile

def require(ok, message):
    if not ok:
        raise SystemExit("Signing smoke failed: " + message)

def main(payload):
    cfg = json.loads(Path("src-tauri/tauri.conf.json").read_text(encoding="utf-8"))
    public = base64.b64decode(cfg["plugins"]["updater"]["pubkey"], validate=True)
    encoded = payload.with_name(payload.name + ".sig").read_text(encoding="ascii").strip()
    signature = base64.b64decode(encoded, validate=True)
    trusted = [line for line in signature.decode("utf-8").splitlines() if line.startswith("trusted comment:")]
    require(len(trusted) == 1 and "version:0.0.0" in trusted[0].split("\t"),
            "missing signed fixture version")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        key = root / "trusted.pub"
        key.write_bytes(public)
        sig = root / "proof.minisig"
        sig.write_bytes(signature)
        def verify(file, pub):
            return subprocess.run(["minisign", "-V", "-m", str(file.resolve()),
                                   "-p", str(pub), "-x", str(sig)],
                                  capture_output=True).returncode == 0
        require(verify(payload, key), "Secrets do not match embedded key or signature")
        tampered = root / "tampered.txt"
        tampered.write_bytes(payload.read_bytes() + b"tampered")
        require(not verify(tampered, key), "tampered payload unexpectedly verified")
        other = root / "other.pub"
        subprocess.run(["minisign", "-G", "-W", "-p", str(other), "-s", str(root / "throwaway.key")],
                       check=True, capture_output=True)
        require(not verify(payload, other), "wrong key unexpectedly verified")
    print("Verified stored signing Secrets, version-bound fixture, tamper rejection, wrong-key rejection.")
if __name__ == "__main__":
    main(Path(sys.argv[1]))
