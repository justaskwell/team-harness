"""Run with two debug builds of different versions, in ascending order."""
import hashlib
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


def prepare(state, binary):
    binary = Path(binary).resolve()
    assert binary.parent.name == "debug"
    version = subprocess.check_output([binary, "--version"], text=True,
                                      env={"TH_AUTO_UPDATE": "0"}, timeout=5).strip().split()[1]
    target = state / "releases" / version
    (target / "skills/th").mkdir(parents=True)
    (target / "skills/th/SKILL.md").write_text("Fixture " + version)
    (target / "VERSION").write_text(version + "\n")
    shutil.copy2(binary, target / "th")
    with (target / "manifest").open("w") as f:
        for name in ("th", "VERSION", "skills/th/SKILL.md"):
            f.write(hashlib.sha256((target / name).read_bytes()).hexdigest() + "  " + name + "\n")
    return version


def exercise(home, active):
    state = home / ".th"
    (state / "bin").mkdir(parents=True)
    old, new = [prepare(state, f) for f in sys.argv[1:3]]
    assert tuple(map(int, old.split("."))) < tuple(map(int, new.split(".")))
    (state / "current").symlink_to("releases/" + old)
    cli = state / "bin/th"
    cli.symlink_to("../current/th")
    (state / "last-check").touch()
    manager = Path(__file__).resolve().with_name("fake_manager.py")
    env = dict(HOME=str(home), TMPDIR=str(home), PATH="/usr/bin:/bin", TH_TEST_BACKEND="launchd",
               TH_TEST_MANAGER=str(manager), TH_AUTO_UPDATE="1", GIT_CONFIG_NOSYSTEM="1")

    def run(*args, expected=0, cwd=home):
        proc = subprocess.run([cli, "--json", *args], stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, cwd=cwd, env=env, timeout=22)
        assert proc.returncode == expected, (args, proc.returncode, proc.stdout[:500])
        return json.loads(proc.stdout)["data"]

    unavailable = home / "manager-unavailable"
    unavailable.touch()
    assert run("daemon", "status")["blockers"] == ["DAEMON_MANAGER_UNAVAILABLE"]
    unavailable.unlink()
    if active:
        project = home / "project"
        (home / ".gitconfig").write_text("[user]\nname = Test\nemail = test@example.invalid\n")
        run("init", str(project))
        (project / "work.sh").write_text('echo "$PPID" > worker; sleep 14; echo "$TH_RUN_ID" >> done')
        run("schedule", "add", "pulse", "--cron", "* * * * *", "--timeout", "30",
            "--", "sh", "work.sh", cwd=project)
        run("schedule", "enable", "pulse", "--apply", cwd=project)
    else:
        (state / "pending").symlink_to("releases/" + new)
    run("status", "--for", "agent.find")
    run("agent", "find", expected=3)
    assert run("daemon", "status")["service_state"] == "stopped"
    assert (state / "pending").exists() != active and not (home / ".manager.json").exists()
    try:
        started = run("daemon", "enable")
        if active:
            until = time.monotonic() + 70
            while not (project / "worker").exists():
                assert time.monotonic() < until
                time.sleep(.2)
            worker = int((project / "worker").read_text())
            (state / "pending").symlink_to("releases/" + new)
            time.sleep(10)
            during = run("daemon", "status")
            assert during["running_version"] == old and during["active_workers"] > 0, during
        until = time.monotonic() + 18
        while time.monotonic() < until:
            current = run("daemon", "status")
            if current["running_version"] == new and current["daemon_ready"]:
                break
            time.sleep(.2)
        assert current["running_version"] == current["installed_version"] == new, current
        assert current["pid"] == started["pid"] and current["autostart_enabled"]
        assert not (state / "pending").exists()
        if active:
            assert len((project / "done").read_text().splitlines()) == 1
            probe = subprocess.run(["/bin/ps", "-p", str(worker), "-o", "ppid=,state="],
                                   text=True, capture_output=True, timeout=2)
            assert not probe.stdout.strip().startswith(str(started["pid"])), probe.stdout
            assert current["active_workers"] == 0
        plist = home / "Library/LaunchAgents/io.teamharness.daemon.plist"
        assert str(cli) in plist.read_text() and "releases/" not in plist.read_text()
        print("Managed handoff", old, "to", new, "preserved one manager PID and startup policy")
    finally:
        run("daemon", "disable")


with tempfile.TemporaryDirectory(dir="/tmp") as folder:
    exercise(Path(folder).resolve(), "--active" in sys.argv[3:])
