"""Exercise the real resident process under disposable manager doubles."""
import json
import os
from pathlib import Path
import signal
import stat
import subprocess
import sys
import tempfile
import time

tests = Path(__file__).resolve().parent
sys.path.insert(0, str(tests))
import schema_check

cli = Path(sys.argv[1]).resolve()
minute = sys.argv[2] == "minute"


def exercise(home, backend):
    root = home / "project"
    env = dict(HOME=str(home), TMPDIR=str(home), LANG="C", PATH="/usr/bin:/bin:/usr/sbin:/sbin",
               TH_TEST_MANAGER=str(tests / "fake_manager.py"), TH_TEST_BACKEND=backend,
               TH_AUTO_UPDATE="0", GIT_CONFIG_NOSYSTEM="1")
    (home / ".gitconfig").write_text("[user]\nname = Test\nemail = test@example.invalid\n")

    def call(*args, code=0):
        p = subprocess.run([cli, "--non-interactive", "--json", *args], env=env, text=True,
                           cwd=root if root.exists() else home, timeout=25,
                           stdin=subprocess.DEVNULL, capture_output=True)
        assert p.returncode == code, (args, p.returncode, p.stdout[:1400], p.stderr[:500])
        data = json.loads(p.stdout)["data"]
        if code == 0:
            schema_check.check(args, data)
        return data

    def daemon(action="status", **kwargs):
        return call("daemon", action, **kwargs)

    def schedule(action, *args):
        return call("schedule", action, "pulse", *args)

    marker = home / "manager-unavailable"
    marker.touch()
    assert "DAEMON_MANAGER_UNAVAILABLE" in daemon()["blockers"]
    marker.unlink()
    initial = daemon()
    assert initial["backend"] == backend and initial["service_state"] == "stopped"
    assert not initial["autostart_enabled"] and not (home / ".th").exists()
    call("init", root)
    (root / "record.sh").write_text('echo "$TH_RUN_ID" >> effects\n')
    cron = "* * * * *" if minute else "0 9 29 2 *"
    schedule("add", "--cron", cron, "--", "sh", "record.sh")
    enabled = schedule("enable", "--apply")
    assert enabled["dispatch"] == "pending" and not enabled["loaded_revision"]
    revision = enabled["saved_revision"]
    failure = home / "fail-start"
    unavailable = home / "manager-unavailable"
    try:
        started = daemon("start")
        assert started["daemon_ready"] and not started["autostart_enabled"]
        pid = started["pid"]
        assert daemon("start")["pid"] == pid
        assert not daemon()["routes"]
        assert schedule("status")["loaded_revision"] == revision
        control = home / ".th/daemon/control.sock"
        assert stat.S_ISSOCK(control.stat().st_mode) and not control.stat().st_mode & 0o077
        assert daemon("enable")["pid"] == daemon("enable")["pid"] == pid
        path = home / ("Library/LaunchAgents/io.teamharness.daemon.plist" if backend == "launchd"
                       else ".config/systemd/user/io.teamharness.daemon.service")
        definition = path.read_text()
        assert "__daemon" in definition and "pulse" not in definition and "record.sh" not in definition
        effects = root / "effects"
        if minute:
            end = time.monotonic() + 68
            while not effects.exists() and time.monotonic() < end:
                time.sleep(.2)
            assert effects.exists(), schedule("status")
            before = effects.read_text().splitlines()
            assert len(before) == 1 and before[0]
            assert daemon("restart")["pid"] != pid
            time.sleep(.5)
            logs = schedule("logs")["items"]
            assert len(logs) == 1 and logs[0]["trigger"] == "scheduled"
            assert logs[0]["run_id"] == before[0] and logs[0]["outcome"] == "success"
            return
        stopped = daemon("stop")
        assert stopped["autostart_enabled"] and stopped["unfinished_workers"] == 0
        assert daemon("stop")["service_state"] == "stopped" and not control.exists()
        assert schedule("run", "--apply")["run_id"] == effects.read_text().strip()
        resumed = daemon("restart")
        assert resumed["autostart_enabled"] and resumed["pid"] != pid
        assert resumed["gap"]["replay_missed_schedules"] is False
        assert schedule("status")["loaded_revision"] == revision
        # A crash leaves a socket. The next supervised start must replace it.
        os.kill(resumed["pid"], signal.SIGKILL)
        recovered = daemon("restart")
        assert recovered["daemon_ready"] and recovered["pid"] != resumed["pid"]
        assert not daemon("disable")["autostart_enabled"]
        assert not daemon("disable")["autostart_enabled"]
        assert schedule("status")["saved_revision"] == revision
        failure.touch()
        partial = daemon("enable", code=6)
        assert partial["autostart_enabled"] and not partial["daemon_ready"]
        failure.unlink()
        unavailable.touch()
        assert daemon()["service_state"] == "unknown"
        daemon("start", code=1)
        assert not control.exists()
        unavailable.unlink()
        assert daemon("start")["daemon_ready"]
    finally:
        unavailable.unlink(missing_ok=True)
        failure.unlink(missing_ok=True)
        daemon("disable")


for name in (["launchd"] if minute else ["launchd", "systemd"]):
    with tempfile.TemporaryDirectory(dir="/tmp") as temp:
        exercise(Path(temp).resolve(), name)
