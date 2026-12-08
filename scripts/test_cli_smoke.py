# SPDX-License-Identifier: MPL-2.0
"""Linux CLI smoke: isolated data directory and no usable Secret Service."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

binary = str(Path(sys.argv[1]).resolve())
defaults = ["202.207.240.225", "202.207.247.227"]

with tempfile.TemporaryDirectory() as directory:
    env = dict(os.environ, XDG_DATA_HOME=directory,
               DBUS_SESSION_BUS_ADDRESS="unix:path=" + directory + "/no-dbus")
    def run(*args, check=True):
        return subprocess.run([binary, *args], env=env, check=check,
                              capture_output=True, text=True, timeout=30)
    assert json.loads(run("dns", "list").stdout) == defaults
    run("dns", "set", "1.1.1.1", "8.8.8.8")
    assert json.loads(run("dns", "list").stdout) == ["1.1.1.1", "8.8.8.8"]
    run("dns", "set")
    assert json.loads(run("dns", "list").stdout) == []
    assert run("dns", "set", "not-an-ip", check=False).returncode != 0
    assert json.loads(run("dns", "list").stdout) == []
    run("dns", "set", *defaults)
    # communicate() has a timeout and leaves no hung service on failure.
    requests = [{"version": 1, "request": {"command": "dns-list"}},
                {"version": 2, "request": {"command": "status"}},
                {"version": 1, "request": {"command": "shutdown"}}]
    with subprocess.Popen([binary, "serve"], env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True) as process:
        try:
            out, err = process.communicate(
                "".join(json.dumps(r) + "\n" for r in requests), timeout=45)
        except subprocess.TimeoutExpired:
            process.kill()
            process.communicate()
            raise
        assert process.returncode == 0, err
    replies = [json.loads(line) for line in out.splitlines()]
    assert len(replies) == 3, replies
    assert replies[0] == {"version": 1, "ok": True, "data": defaults}, replies
    assert replies[1]["ok"] is False, replies
    assert replies[2]["ok"] is True, replies
    # A completed child releases the lease; an abandoned lock file is harmless.
    run("dns", "set", *defaults)
    run("start")
    try:
        assert json.loads(run("status", "--json").stdout)["appVersion"]
        run("pause")
        assert json.loads(run("status", "--json").stdout)["paused"] is True
        run("dns", "set", "1.1.1.1")
        assert json.loads(run("dns", "list").stdout) == ["1.1.1.1"]
        run("resume")
        assert json.loads(run("status", "--json").stdout)["paused"] is False
        assert run("daemon", check=False).returncode != 0
    finally:
        run("stop")
    assert run("status", check=False).returncode != 0

    # No keyring is available. Pause before saving synthetic credentials to
    # prevent a login request; on restart no real credentials are used.
    def serve(requests):
        with subprocess.Popen([binary, "serve"], env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              text=True) as process:
            try:
                out, err = process.communicate("".join(json.dumps(
                    {"version": 1, "request": r}) + "\n" for r in requests), timeout=45)
            except subprocess.TimeoutExpired:
                process.kill()
                process.communicate()
                raise
            assert process.returncode == 0, err
        replies = [json.loads(line) for line in out.splitlines()]
        assert len(replies) == len(requests) and all(r["ok"] for r in replies), replies
        return [r["data"] for r in replies]

    data = Path(directory) / "com.tyut.keepalive"
    path = data / "credentials" / "credentials.json"
    account = "synthetic-fixture"
    password = "not-a-real-campus-password"
    first = serve([{"command": "pause"},
                   {"command": "setup", "account": account, "password": password},
                   {"command": "status"}, {"command": "shutdown"}])
    assert first[2]["account"] == "s****re"
    assert path.stat().st_mode & 0o777 == 0o600
    assert path.parent.stat().st_mode & 0o777 == 0o700
    # Restart in a fresh process with the same XDG data directory and no
    # Secret Service. Pause immediately; only synthetic fixture data is used.
    second = serve([{"command": "pause"}, {"command": "status"},
                    {"command": "shutdown"}])
    assert second[1]["account"] == "s****re"
    # Clear through a new CLI process while no daemon is running.
    run("clear")
    assert not path.exists()
    # DNS-list is a scheduler round trip: it cannot complete before startup
    # has loaded credentials. Status alone can observe Initializing.
    final = serve([{"command": "dns-list"}, {"command": "status"},
                   {"command": "shutdown"}])
    assert final[1]["state"] == "need-setup", final[1]
    assert final[1]["account"] == "未配置", final[1]
print("Native CLI smoke passed; no real campus credentials or network login used.")
