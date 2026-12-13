# SPDX-License-Identifier: MPL-2.0
"""Resolve first-party package versions without changing license approvals."""

def workspace_package(manifest, workspace):
    package = dict(manifest["package"])
    version = workspace["workspace"]["package"]["version"]
    if package.get("version") != {"workspace": True}:
        raise SystemExit("First-party package must inherit workspace version: " + package["name"])
    if not isinstance(version, str) or not version:
        raise SystemExit("Missing workspace package version")
    package["version"] = version
    return package
