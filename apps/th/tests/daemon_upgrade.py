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


def exercise(home):
    state = home / ".th"
    (state / "bin").mkdir(parents=True)
    old, new = [prepare(state, f) for f in sys.argv[1:]]
    assert tuple(map(int, old.split("."))) < tuple(map(int, new.split(".")))
    (state / "current").symlink_to("releases/" + old)
    cli = state / "bin/th"
    cli.symlink_to("../current/th")
    (state / "last-check").touch()
    manager = Path(__file__).resolve().with_name("fake_manager.py")
    env = dict(HOME=str(home), TMPDIR=str(home), PATH="/usr/bin:/bin", TH_TEST_BACKEND="launchd",
               TH_TEST_MANAGER=str(manager), TH_AUTO_UPDATE="1", GIT_CONFIG_NOSYSTEM="1")

    def run(*args, expected=0):
        proc = subprocess.run([cli, "--json", *args], stdin=subprocess.DEVNULL,
                              capture_output=True, text=True, cwd=home, env=env, timeout=22)
        assert proc.returncode == expected, (args, proc.returncode, proc.stdout[:500])
        return json.loads(proc.stdout)["data"]

    unavailable = home / "manager-unavailable"
    unavailable.touch()
    assert run("daemon", "status")["blockers"] == ["DAEMON_MANAGER_UNAVAILABLE"]
    unavailable.unlink()
    (state / "pending").symlink_to("releases/" + new)
    run("status", "--for", "agent.find")
    run("agent", "find", expected=3)
    assert run("daemon", "status")["service_state"] == "stopped"
    assert (state / "pending").exists() and not (home / ".manager.json").exists()
    try:
        started = run("daemon", "enable")
        until = time.monotonic() + 14
        while time.monotonic() < until:
            current = run("daemon", "status")
            if current["running_version"] == new and current["daemon_ready"]:
                break
            time.sleep(.2)
        assert current["running_version"] == current["installed_version"] == new, current
        assert current["pid"] == started["pid"] and current["autostart_enabled"]
        assert not (state / "pending").exists()
        plist = home / "Library/LaunchAgents/io.teamharness.daemon.plist"
        assert str(cli) in plist.read_text() and "releases/" not in plist.read_text()
        print("Managed handoff", old, "to", new, "preserved one manager PID and startup policy")
    finally:
        run("daemon", "disable")


with tempfile.TemporaryDirectory(dir="/tmp") as folder:
    exercise(Path(folder).resolve())
