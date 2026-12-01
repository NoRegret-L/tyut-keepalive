# SPDX-License-Identifier: MPL-2.0
"""Promote the exact accepted v0.6.0 artifact; never build or modify assets."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import tarfile
import zipfile

REPO = "NoRegret-L/tyut-keepalive"
SHA = "fce3773f28a67ca2e06475f761dfc0d5ae8c9e27"
RUN = 46622295965
ARTIFACT = 15474152312
ZIP_HASH = "9802104618db2e6d83adb26ec989743e88bcf9cfcced9a6b49862bec672c376a"
ZIP_SIZE = 143232792
TAG = "v0.6.0"
NOTICE = "THIRD-PARTY-NOTICES-AND-SOURCES.tar.gz"
SUMS = "SHA256SUMS.txt"
PAYLOAD = {
    "TYUT-Keepalive-v0.6.0-windows-x64.msi",
    "TYUT-Keepalive-v0.6.0-macos-universal.dmg",
    "TYUT-Keepalive-v0.6.0-linux-x64.deb",
    "TYUT-Keepalive-v0.6.0-linux-x64.AppImage", NOTICE,
}
ASSETS = PAYLOAD | {SUMS}


def require(ok, message):
    if not ok:
        raise SystemExit("Promotion refused: " + message)


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def checksum_manifest(text, expected):
    entries = {}
    for line in text.splitlines():
        match = re.fullmatch(r"([a-f0-9]{64})  (.+)", line)
        require(match is not None, "invalid checksum line")
        value, name = match.groups()
        name = name.removeprefix("./")
        path = PurePosixPath(name)
        require(not path.is_absolute() and ".." not in path.parts
                and path.as_posix() == name and "\\" not in name
                and name not in entries, "unsafe or duplicate checksum path")
        entries[name] = value
    require(set(entries) == expected, "unexpected checksum manifest coverage")
    return entries


def verify_notices(path):
    with tarfile.open(path, "r:gz") as archive:
        files = {}
        for member in archive.getmembers():
            name = member.name.removeprefix("./")
            p = PurePosixPath(name)
            require(not p.is_absolute() and ".." not in p.parts and "\\" not in name,
                    "unsafe notice member")
            if member.isdir():
                continue
            require(member.isfile() and p.as_posix() == name and name not in files,
                    "unexpected notice member")
            files[name] = archive.extractfile(member).read()
    require(SUMS in files, "missing internal checksum manifest")
    entries = checksum_manifest(files[SUMS].decode("utf-8"), set(files) - {SUMS})
    require(all(hashlib.sha256(files[name]).hexdigest() == value
                for name, value in entries.items()), "notice checksum mismatch")
    identity = json.loads(files["SOURCE-ACCESS.json"])
    require(identity["commit"] == SHA, "source commit mismatch")
    require(len(identity["reviewed_crates"]) == 25, "reviewed dependency count mismatch")
    sources = identity["sources"]
    require(len(sources) == 6 and len({row["archive"] for row in sources}) == 6,
            "unexpected source archive set")
    require({row["archive"] for row in sources} == {name for name in files if name.startswith("sources/")},
            "source archive coverage mismatch")
    for row in sources:
        require(hashlib.sha256(files[row["archive"]]).hexdigest() == row["sha256"],
                "source archive checksum mismatch")
    app = [row for row in sources if row["name"] == "tyut-keepalive"]
    require(len(app) == 1 and app[0]["version"] == "0.6.0"
            and app[0]["archive"] == f"sources/tyut-keepalive-{SHA}.tar.gz",
            "application archive identity mismatch")
    print(f"Verified {len(entries)} notice entries, 25 reviewed crates, 6 source archives.")


def verify_directory(folder):
    require({p.name for p in folder.iterdir()} == ASSETS, "incorrect six-file asset set")
    require(all(p.is_file() and not p.is_symlink() and p.stat().st_size > 0
                for p in folder.iterdir()), "empty or nonregular asset")
    entries = checksum_manifest((folder / SUMS).read_text(encoding="utf-8"), PAYLOAD)
    require(all(digest(folder / name) == value for name, value in entries.items()),
            "installer/notice hash mismatch")
    verify_notices(folder / NOTICE)
    return {name: digest(folder / name) for name in sorted(ASSETS)}


def unpack_candidate(archive, folder):
    require(archive.stat().st_size == ZIP_SIZE and digest(archive) == ZIP_HASH,
            "original artifact bytes differ")
    folder.mkdir()
    with zipfile.ZipFile(archive) as z:
        members = z.infolist()
        require(len(members) == 6 and {m.filename for m in members} == ASSETS,
                "unexpected ZIP members")
        for m in members:
            require(not m.is_dir(), "unexpected ZIP directory")
            with z.open(m) as src, (folder / m.filename).open("xb") as dst:
                shutil.copyfileobj(src, dst)
    return verify_directory(folder)


def gh(*args):
    return subprocess.check_output(["gh", *args], text=True)


def api(path):
    return json.loads(gh("api", f"repos/{REPO}/{path}"))


def acquire(root):
    run = api(f"actions/runs/{RUN}")
    require(run["id"] == RUN and run["head_sha"] == SHA and run["head_branch"] == "main"
            and run["event"] == "workflow_dispatch" and run["run_attempt"] == 1
            and run["workflow_id"] == 436628581
            and run["path"] == ".github/workflows/manual-v060-candidate.yml"
            and run["status"] == "completed" and run["conclusion"] == "success",
            "candidate run identity/status changed")
    art = api(f"actions/artifacts/{ARTIFACT}")
    require(art["id"] == ARTIFACT and art["name"] == f"TYUT-Keepalive-v0.6.0-manual-candidate-{SHA}"
            and not art["expired"] and art["size_in_bytes"] == ZIP_SIZE
            and art["digest"] == "sha256:" + ZIP_HASH
            and art["workflow_run"]["id"] == RUN and art["workflow_run"]["head_sha"] == SHA,
            "artifact metadata mismatch or expired")
    archive = root / "original.zip"
    with archive.open("xb") as out:
        subprocess.run(["gh", "api", f"repos/{REPO}/actions/artifacts/{ARTIFACT}/zip"],
                       stdout=out, check=True)
    folder = root / "assets"
    hashes = unpack_candidate(archive, folder)
    print("Verified exact original six assets:", json.dumps(hashes, indent=2))
    return folder, hashes


def release_record():
    pages = json.loads(gh("api", "--paginate", "--slurp", f"repos/{REPO}/releases?per_page=100"))
    records = [r for page in pages for r in page if r["tag_name"] == TAG]
    require(len(records) <= 1, "ambiguous release")
    return records[0] if records else None


def tag_record():
    refs = api(f"git/matching-refs/tags/{TAG}")
    exact = [r for r in refs if r["ref"] == f"refs/tags/{TAG}"]
    require(len(exact) <= 1, "ambiguous tag")
    if exact:
        require(exact[0]["object"]["type"] == "commit"
                and exact[0]["object"]["sha"] == SHA, "tag points to a different object")
    return bool(exact)


def verify_release(record, hashes, root, expected_draft):
    require(record and record["tag_name"] == TAG and record["target_commitish"] == SHA
            and record["draft"] == expected_draft and not record["prerelease"],
            "release identity/state mismatch")
    assets = record["assets"]
    require(len(assets) == 6 and {a["name"] for a in assets} == ASSETS,
            "release asset set differs")
    require(all(a["state"] == "uploaded" and a["digest"] == "sha256:" + hashes[a["name"]]
                for a in assets), "remote asset digest differs")
    if expected_draft:
        folder = root / "remote-draft"
        folder.mkdir()
        subprocess.run(["gh", "release", "download", TAG, "--repo", REPO,
                        "--dir", str(folder)], check=True)
        require(verify_directory(folder) == hashes, "downloaded draft bytes differ")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("mode", choices=["verify", "draft", "publish"])
    parser.add_argument("--local-archive", type=Path)
    args = parser.parse_args()
    import tempfile
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        if args.local_archive:
            require(args.mode == "verify", "local archive cannot authorize publication")
            unpack_candidate(args.local_archive, root / "assets")
            return
        require(os.environ.get("GITHUB_REPOSITORY") == REPO, "wrong repository")
        if args.mode != "verify":
            require(os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch"
                    and os.environ.get("GITHUB_REF") == "refs/heads/main"
                    and os.environ.get("GITHUB_ACTOR") == "NoRegret-L"
                    and os.environ.get("GITHUB_TRIGGERING_ACTOR") == "NoRegret-L",
                    "mutation requires maintainer dispatch on main")
        if args.mode == "publish":
            require(os.environ.get("CONFIRM") == "PUBLISH v0.6.0 fce3773"
                    and all(os.environ.get(k) == "true" for k in
                            ("ACCEPT_RUNTIME", "ACCEPT_LICENSES", "ACCEPT_UNSIGNED")),
                    "explicit publication acceptance missing")
            evidence = os.environ.get("ACCEPTANCE_EVIDENCE", "").strip()
            require(re.fullmatch(r"https://github\.com/NoRegret-L/tyut-keepalive/issues/[1-9][0-9]*(?:#issuecomment-[0-9]+)?", evidence),
                    "acceptance evidence must be a repository issue/comment URL")
        folder, hashes = acquire(root)
        if args.mode == "verify":
            return
        record = release_record()
        existing_tag = tag_record()
        if args.mode == "draft":
            if record:
                verify_release(record, hashes, root, True)
                print("Existing exact draft verified; no changes.")
                return
            notes = (
                "v0.6.0 手动下载安装版。\n\n"
                "改进：多源网络检测与恢复、HTTP 连接池、DNS TTL 缓存、协作式取消、紧凑仪表盘。\n\n"
                "自动更新未启用，不包含 latest.json 或更新签名。系统代码签名及公证未配置；"
                "请核对 SHA256SUMS.txt。许可证及对应源码随安装包与独立附件提供。\n\n"
                f"源码提交：{SHA}\n构建： https://github.com/{REPO}/actions/runs/{RUN}\n"
                f"Artifact: {ARTIFACT}\n原始 ZIP SHA-256: {ZIP_HASH}\n"
            )
            command = ["gh", "release", "create", TAG, "--repo", REPO, "--draft", "--latest=false",
                       "--target", SHA, "--title", "TYUT Keepalive v0.6.0", "--notes", notes]
            if existing_tag:
                command.append("--verify-tag")
            subprocess.run([*command, *[str(folder / n) for n in sorted(ASSETS)]], check=True)
            verify_release(release_record(), hashes, root, True)
            print("Exact draft verified; not published.")
            return
        # Publication never creates a missing draft or replaces an uploaded asset.
        verify_release(record, hashes, root, True)
        # Keep the acceptance reference in the draft notes. Re-read before publishing.
        notes = record["body"] + "\nMaintainer acceptance evidence: " + evidence + "\n"
        subprocess.run(["gh", "release", "edit", TAG, "--repo", REPO, "--notes", notes], check=True)
        if not existing_tag:
            subprocess.run(["gh", "api", "--method", "POST", f"repos/{REPO}/git/refs",
                            "-f", f"ref=refs/tags/{TAG}", "-f", f"sha={SHA}"], check=True)
        require(tag_record(), "exact tag not found")
        fresh = release_record()
        require(fresh["id"] == record["id"] and fresh["draft"]
                and fresh["target_commitish"] == SHA and not fresh["prerelease"]
                and {a["id"]: a["digest"] for a in fresh["assets"]}
                == {a["id"]: a["digest"] for a in record["assets"]}, "draft changed during acceptance")
        subprocess.run(["gh", "release", "edit", TAG, "--repo", REPO, "--verify-tag",
                        "--draft=false", "--latest"], check=True)
        verify_release(release_record(), hashes, root, False)
        require(tag_record(), "published tag changed")
        print("Published exact v0.6.0 manual-download release.")


if __name__ == "__main__":
    main()
