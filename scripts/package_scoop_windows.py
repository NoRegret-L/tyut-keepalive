# SPDX-License-Identifier: MPL-2.0
"""Build the Scoop portable GUI package from the MSI's exact installed file set."""
import argparse
from pathlib import Path
import zipfile

def package(directory: Path, output: Path) -> None:
    root = directory.resolve()
    gui = list(root.rglob("tyut-keepalive.exe"))
    cli = list(root.rglob("tyut-keepalive-cli.exe"))
    if len(gui) != 1 or len(cli) != 1 or gui[0].parent != cli[0].parent:
        raise SystemExit("MSI extraction must contain exactly one adjacent GUI and Rust CLI")
    app_dir = gui[0].parent
    if not (app_dir / "licenses").is_dir():
        raise SystemExit("portable package is missing embedded license notices")
    files = sorted(path for path in app_dir.rglob("*") if path.is_file())
    if any(path.is_symlink() for path in files):
        raise SystemExit("portable package must not contain symlinks")
    names = {path.relative_to(app_dir).as_posix() for path in files}
    if not {"tyut-keepalive.exe", "tyut-keepalive-cli.exe"} <= names:
        raise SystemExit("portable package is missing an executable")
    if not any(name.startswith("licenses/") for name in names):
        raise SystemExit("portable package has no license evidence")
    output.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=1) as archive:
        for path in files:
            archive.write(path, path.relative_to(app_dir).as_posix())
    with zipfile.ZipFile(output) as archive:
        bad = archive.testzip()
        if bad:
            raise SystemExit("corrupt ZIP entry: " + bad)
        packed = set(archive.namelist())
        if not {"tyut-keepalive.exe", "tyut-keepalive-cli.exe"} <= packed:
            raise SystemExit("portable ZIP is missing an executable")
    print(output)

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--directory", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    package(args.directory, args.output)
