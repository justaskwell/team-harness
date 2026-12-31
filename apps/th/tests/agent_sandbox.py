"""Reproduce nested Codex startup without credentials, personal history or model calls."""
import json
import os
import select
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import uuid

cli = Path(sys.argv[1]).resolve()
codex = shutil.which("codex")
assert codex
# A workspace on /tmp can be writable even outside the selected project.
with tempfile.TemporaryDirectory(dir=Path.cwd()) as tmp:
    root = Path(tmp).resolve()
    project, state = root / "project", root / "codex"
    for directory in (project, state):
        directory.mkdir(mode=0o700)
    env = dict(PATH=os.environ["PATH"], HOME=str(project), CODEX_HOME=str(state),
               TH_AUTO_UPDATE="0", CODEX_THREAD_ID=str(uuid.uuid4()))
    marker = project / "launched"
    log = project / "codex"
    log.write_text('#!/bin/sh\nset -eu\n: >"$HOME/launched"\nexec "$REAL_CODEX" "$@"\n')
    log.chmod(0o700)
    env.update(PATH=str(project) + ":" + env["PATH"], REAL_CODEX=codex)

    def run(cmd):
        return subprocess.run(cmd, env=env, cwd=project, timeout=18, capture_output=True,
                              text=True, input="")

    def initialize(cmd):
        # Closing stdin immediately races the server's initialize handler.
        with subprocess.Popen(cmd, env=env, cwd=project, text=True, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
            try:
                print(json.dumps(hello), file=child.stdin, flush=True)
                assert select.select([child.stdout], [], [], 12)[0]
                output, err = child.communicate(timeout=4)
                return subprocess.CompletedProcess(cmd, child.returncode, output, err)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=3)

    hello = dict(id=1, method="initialize",
                 params=dict(clientInfo=dict(name="th", version="0.6.14"),
                             capabilities=dict(experimentalApi=True)))
    host = [codex, "app-server", "--stdio"]
    assert '"userAgent"' in initialize(host).stdout
    def profile(name):
        return [codex, "sandbox", "-C", str(project), "-P", name, "--"]

    request_id = str(uuid.uuid4())
    cases = [("register", "test", "--charter", "Check permissions"),
             ("find", "--bound"), ("status", request_id), ("reply", request_id, "Test answer"),
             ("recover", request_id), ("cancel", request_id)]
    for name in (":workspace", ":read-only"):
        denied = initialize(profile(name) + host)
        assert denied.returncode and not denied.stdout and "Operation not permitted" in denied.stderr
        for verb in ("list", "find"):
            result = run(profile(name) + [cli, "--json", "agent", verb])
            assert result.returncode == 0 and json.loads(result.stdout)["data"]["items"] == []
            assert not marker.exists() and not (project / ".th/agents").exists()
        for op in cases:
            result = run(profile(name) + [cli, "--json", "agent", *op])
            report = json.loads(result.stdout)
            print(name, op[0], report.get("code"), flush=True)
            assert result.returncode == 3 and report["code"] == "AGENT_HOST_PERMISSION_REQUIRED"
            assert report["data"]["stage"] == "host_preflight" and not marker.exists()
            assert not (project / ".th/agents").exists()
    # Isolate the installation ID from parent-directory and SQLite access.
    # The sandbox denies only this file write, with the network off.
    identity = state / "installation_id"
    assert identity.exists()
    policy = ('(version 1)(allow default)(deny network*)'
              '(deny file-write* (literal ' + json.dumps(str(identity)) + '))')
    limited = ["/usr/bin/sandbox-exec", "-p", policy]
    denied = initialize(limited + host)
    assert denied.returncode and "Operation not permitted" in denied.stderr
    result = run(limited + [cli, "--json", "agent", "find", "--bound"])
    assert json.loads(result.stdout)["code"] == "AGENT_HOST_PERMISSION_REQUIRED"
    assert not marker.exists()
    # No special case for a sandbox when its own state really is writable.
    env["CODEX_HOME"] = str(project / "profile")
    Path(env["CODEX_HOME"]).mkdir(mode=0o700)
    allowed = run(profile(":workspace") + [cli, "--json", "agent", "find", "--bound"])
    assert marker.exists() and json.loads(allowed.stdout)["code"] == "AGENT_HOST_NOT_FOUND"
    marker.unlink()
    env["CODEX_HOME"] = str(state)
    # The same executable in a context allowed to start the host must still
    # verify visibility. The synthetic thread has never existed.
    report = json.loads(run([cli, "--json", "agent", "find", "--bound"]).stdout)
    assert marker.exists() and report["code"] == "AGENT_HOST_NOT_FOUND"

    # Desktop terminals can omit the user's bin. Exercise the real host with
    # the same synthetic thread and permissions, without a shell profile.
    marker.unlink()
    installed = project / ".local/bin/codex"
    installed.parent.mkdir(parents=True)
    installed.symlink_to(log)
    env["PATH"] = "/usr/bin:/bin:/usr/sbin:/sbin"
    assert shutil.which("codex", path=env["PATH"]) is None
    denied = run(limited + [cli, "--json", "agent", "find", "--bound"])
    assert json.loads(denied.stdout)["code"] == "AGENT_HOST_PERMISSION_REQUIRED"
    assert not marker.exists()
    report = json.loads(run([cli, "--json", "agent", "find", "--bound"]).stdout)
    assert marker.exists() and report["code"] == "AGENT_HOST_NOT_FOUND"
