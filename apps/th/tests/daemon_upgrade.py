"""Run with two debug builds of different versions, in ascending order.

The idle run covers both managers. Use --active for a live launchd worker,
or --backend systemd --active to exercise the same boundary under systemd.
Use --imminent to activate the new release just before a launchd task is due.
"""
import argparse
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


def exercise(home, active, backend, imminent):
    state = home / ".th"
    (state / "bin").mkdir(parents=True)
    old, new = [prepare(state, f) for f in sys.argv[1:3]]
    assert tuple(map(int, old.split("."))) < tuple(map(int, new.split(".")))
    (state / "current").symlink_to("releases/" + old)
    cli = state / "bin/th"
    cli.symlink_to("../current/th")
    (state / "last-check").touch()
    manager = Path(__file__).resolve().with_name("fake_manager.py")
    env = dict(HOME=str(home), TMPDIR=str(home), PATH="/usr/bin:/bin", TH_TEST_BACKEND=backend,
               TH_TEST_MANAGER=str(manager), TH_TEST_UPGRADE="1", TH_AUTO_UPDATE="1",
               GIT_CONFIG_NOSYSTEM="1")

    def run(*args, expected=0, cwd=home):
        proc = subprocess.run([cli, "--json", *args], stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, cwd=cwd, env=env, timeout=22)
        assert proc.returncode == expected, (args, proc.returncode, proc.stdout[:500])
        return json.loads(proc.stdout)["data"]

    unavailable = home / "manager-unavailable"
    unavailable.touch()
    unavailable_state = run("daemon", "status")
    assert unavailable_state["backend"] == backend
    assert unavailable_state["blockers"] == ["DAEMON_MANAGER_UNAVAILABLE"]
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
    # Exercise the currently installed build on either side of the directory change.
    if run("status", "--for", "agent.find")["prerequisites_met"]:
        assert run("agent", "find")["items"] == []
    else:
        run("agent", "find", expected=3)
    assert run("daemon", "status")["service_state"] == "stopped"
    assert (state / "pending").exists() != active and not (home / ".manager.json").exists()
    if imminent:
        # Start with time to spare, then stage within the relaunch guard.
        deadline = time.monotonic() + 65
        while not 25 <= time.localtime().tm_sec <= 42:
            assert time.monotonic() < deadline
            time.sleep(.2)
    try:
        started = run("daemon", "enable")
        if active:
            until = time.monotonic() + 70
            if imminent:
                while time.localtime().tm_sec < 51:
                    assert time.monotonic() < until
                    time.sleep(.1)
                assert time.localtime().tm_sec < 54
                (state / "pending").symlink_to("releases/" + new)
                until = time.monotonic() + 15
            while not (project / "worker").exists():
                assert time.monotonic() < until
                time.sleep(.2)
            worker = int((project / "worker").read_text())
            if not imminent:
                (state / "pending").symlink_to("releases/" + new)
            time.sleep(10)
            during = run("daemon", "status")
            assert during["pid"] == started["pid"] and during["scheduler_ready"]
            if imminent and during["running_version"] == new:
                # A client that used exec handed its PID to the new build.
                assert not during["listener_ready"] and "DAEMON_UPDATING" in during["blockers"]
            else:
                assert during["running_version"] == old and during["listener_ready"]
            if imminent:
                assert during["installed_version"] == new
            assert during["active_workers"] > 0, during
        until = time.monotonic() + 18
        while time.monotonic() < until:
            current = run("daemon", "status")
            if current["running_version"] == new and current["daemon_ready"]:
                break
            time.sleep(.2)
        assert current["running_version"] == current["installed_version"] == new, current
        manager_state = json.loads((home / ".manager.json").read_text())
        first_pid = manager_state["first_pid"]
        assert current["pid"] == manager_state["pid"] and current["autostart_enabled"]
        if backend == "launchd":
            assert current["pid"] != first_pid and manager_state["handoff_exit"] == 75, manager_state
            definition = home / "Library/LaunchAgents/io.teamharness.daemon.plist"
        else:
            assert current["pid"] == first_pid and "handoff_exit" not in manager_state
            definition = home / ".config/systemd/user/io.teamharness.daemon.service"
        assert str(cli) in definition.read_text() and "releases/" not in definition.read_text()
        assert not (state / "pending").exists()
        if active:
            assert len((project / "done").read_text().splitlines()) == 1
            probe = subprocess.run(["/bin/ps", "-p", str(worker), "-o", "ppid=,state="],
                                   text=True, capture_output=True, timeout=2)
            assert not probe.stdout.strip().startswith(str(started["pid"])), probe.stdout
            assert current["active_workers"] == 0
        print("Managed handoff", backend, old, "to", new, "PID", first_pid, "to", current["pid"])
    finally:
        stopped = run("daemon", "disable")
        assert stopped["service_state"] == "stopped" and not stopped["autostart_enabled"]
        assert not json.loads((home / ".manager.json").read_text()).get("pid")


parser = argparse.ArgumentParser(description=__doc__)
timing = parser.add_mutually_exclusive_group()
timing.add_argument("--active", action="store_true")
timing.add_argument("--imminent", action="store_true")
parser.add_argument("--backend", choices=["launchd", "systemd"])
options = parser.parse_args(sys.argv[3:])
if options.imminent and options.backend == "systemd":
    parser.error("--imminent requires launchd")
active = options.active or options.imminent
backends = [options.backend] if options.backend else ["launchd"] if active else ["launchd", "systemd"]
for backend in backends:
    with tempfile.TemporaryDirectory(dir="/tmp") as folder:
        exercise(Path(folder).resolve(), active, backend, options.imminent)
