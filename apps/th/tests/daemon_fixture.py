"""Exercise the real resident process under disposable manager doubles."""
import json
import os
from pathlib import Path
import signal
import socket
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


def configure_workers(root, call):
    (root / "deadline.sh").write_text("""set -eu
printf '%s %s\\n' "$PPID" "$TH_RUN_ID" > "$1.tmp"
mv "$1.tmp" "$1.started"
if test "$1" = survivor; then
    while ! test -f release; do sleep .05; done
    echo "$TH_RUN_ID" >> survived
else
    (sleep 3 && echo leaked >> "$1.leaked") &
    wait
fi
""")
    for task in ("term", "kill", "deadline", "survivor"):
        timeout = "20" if task == "survivor" else "1"
        call("schedule", "add", task, "--cron", "* * * * *", "--timeout", timeout,
             "--", "sh", "deadline.sh", task)
        call("schedule", "enable", task, "--apply")


def expect_worker(control, task, worker):
    # Before signaling, identify this fixture's live worker by command and
    # parent. Never use a PGID or a PID from a previous attempt.
    command = subprocess.check_output(["ps", "-p", str(worker), "-o", "ppid=,command="],
                                      timeout=2, text=True).strip()
    parent, args = command.split(maxsplit=1)
    assert int(parent) == control and "__schedule-worker" in args and f" {task} " in args, command


def exercise_workers(root, call, daemon, pid):
    signals = {"term": signal.SIGTERM, "kill": signal.SIGKILL}
    attempts = {}
    deadline = time.monotonic() + 68
    while len(attempts) < 4 and time.monotonic() < deadline:
        for task in ("term", "kill", "deadline", "survivor"):
            marker = root / f"{task}.started"
            if task in attempts or not marker.exists():
                continue
            worker, run_id = marker.read_text().strip().split()
            attempts[task] = run_id
            deadline = min(deadline, time.monotonic() + 4)
            if task in signals:
                expect_worker(pid, task, int(worker))
                os.kill(int(worker), signals[task])
        time.sleep(.01)
    assert len(attempts) == 4, attempts
    try:
        time.sleep(3.2)
        escaped = list(root.glob("*.leaked"))
        assert not escaped, escaped
        assert daemon()["pid"] == pid and daemon()["active_workers"] == 1
        for task in signals:
            row = call("schedule", "status", task)
            assert row["active_run_id"] == attempts[task] and row["active_run"]["outcome"] == "unknown", row
            call("schedule", "run", task, "--apply", code=5)
        assert call("schedule", "status", "deadline")["last_run"]["outcome"] == "timeout"
        # A daemon crash is different from the loss of an execution worker.
        os.kill(pid, signal.SIGKILL)
        fresh = daemon("restart")
        assert fresh["pid"] != pid and fresh["active_workers"] == 1, fresh
    finally:
        (root / "release").touch()
    deadline = time.monotonic() + 4
    while daemon()["active_workers"] and time.monotonic() < deadline:
        time.sleep(.1)
    assert not daemon()["active_workers"]
    assert (root / "survived").read_text().splitlines() == [attempts["survivor"]]
    assert call("schedule", "status", "survivor")["last_run"]["outcome"] == "success"


def socket_boundary(home, daemon, call, limit):
    socket_path = home / ".th/daemon/control.sock"
    if len(os.fsencode(socket_path)) == limit:
        try:
            assert daemon("start")["daemon_ready"]
            assert daemon()["listener_ready"]
        finally:
            daemon("disable")
        return
    assert len(os.fsencode(socket_path)) == limit + 1
    code = "DAEMON_SOCKET_PATH_TOO_LONG"
    report = daemon()
    assert report["blockers"] == [code], report
    assert "HOME" in report["next_action"] and str(home) not in report["next_action"]
    for action in ("start", "enable", "restart"):
        check = call("status", "--for", "daemon." + action)
        assert check["prerequisites_met"] is False and check["blockers"][0]["code"] == code, check
        daemon(action, code=4, error=code)
    # A failed check must neither install a definition nor ask the
    # supervisor to stop, start or persist anything.
    for path in (".th", ".manager.json", "Library/LaunchAgents", ".config/systemd"):
        assert not (home / path).exists(), path
    for action in ("stop", "disable"):
        check = call("status", "--for", "daemon." + action)
        assert not check["blockers"], check
        assert daemon(action)["service_state"] == "stopped"


def migrate(home, daemon, schedule, revision):
    import fcntl
    import resource
    import uuid

    # Exercise a store with more historical leases than available descriptors.
    _, ceiling = resource.getrlimit(resource.RLIMIT_NOFILE)
    resource.setrlimit(resource.RLIMIT_NOFILE,
                       (128 if ceiling == resource.RLIM_INFINITY else min(128, ceiling), ceiling))
    base = home / ".th/agents"
    base.mkdir(mode=0o700)
    locks = base / "locks"
    locks.mkdir(mode=0o700)
    for _ in range(150):
        (locks / str(uuid.uuid4())).touch(mode=0o600)
    lock = locks / "registry"
    lock.touch(mode=0o600)
    path = base / "registry.json"
    first = dict(format=1, peers=[], retired=[str(uuid.uuid4())], removals=[], device=str(uuid.uuid4()))
    original = json.dumps(first).encode()
    path.touch(mode=0o600)
    path.write_bytes(original)
    with lock.open("rb") as writer:
        fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)
        daemon("start", code=6)
        blocked = daemon()
        assert not blocked["listener_ready"] and blocked["scheduler_ready"]
        assert {"AGENT_UPGRADE_BLOCKED", "BUSY"} <= set(blocked["blockers"]), blocked
        assert "Preserve" in blocked["next_action"] and not blocked["routes"]
        assert schedule("status")["loaded_revision"] == revision
        assert path.read_bytes() == original and not list(base.parent.glob("agents-before-v2-*"))
    assert daemon("restart")["daemon_ready"]
    backups = list(base.parent.glob("agents-before-v2-*"))
    assert len(backups) == 1 and (backups[0] / path.name).read_bytes() == original
    assert json.loads(path.read_bytes()) == dict(first, format=2)
    assert daemon("restart")["daemon_ready"]
    assert list(base.parent.glob("agents-before-v2-*")) == backups
    assert schedule("status")["loaded_revision"] == revision


def exercise(home, backend, limit=None):
    root = home / "project"
    env = dict(HOME=str(home), TMPDIR=str(home), LANG="C", PATH="/usr/bin:/bin:/usr/sbin:/sbin",
               TH_TEST_MANAGER=str(tests / "fake_manager.py"), TH_TEST_BACKEND=backend,
               TH_AUTO_UPDATE="0", GIT_CONFIG_NOSYSTEM="1")
    (home / ".gitconfig").write_text("[user]\nname = Test\nemail = test@example.invalid\n")

    def call(*args, code=0, umask=-1, error=None):
        p = subprocess.run([cli, "--non-interactive", "--json", *args], env=env, text=True,
                           cwd=root if root.exists() else home, timeout=25, umask=umask,
                           stdin=subprocess.DEVNULL, capture_output=True)
        assert p.returncode == code, (args, p.returncode, p.stdout[:1400], p.stderr[:500])
        doc = json.loads(p.stdout)
        if error:
            assert doc["code"] == error, doc
        data = doc["data"]
        if code == 0:
            schema_check.check(args, data)
        return data

    def daemon(action="status", **kwargs):
        return call("daemon", action, **kwargs)

    def schedule(action, *args):
        return call("schedule", action, "pulse", *args)

    if limit:
        return socket_boundary(home, daemon, call, limit)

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
    if minute:
        configure_workers(root, call)
    failure = home / "fail-start"
    unavailable = home / "manager-unavailable"
    try:
        if sys.argv[2] == "migration":
            return migrate(home, daemon, schedule, revision)
        # A group-friendly shell must not create an unsafe manager directory.
        started = daemon("start", umask=0o002)
        assert started["daemon_ready"] and not started["autostart_enabled"]
        pid = started["pid"]
        assert daemon("start")["pid"] == pid
        assert not daemon()["routes"]
        assert schedule("status")["loaded_revision"] == revision
        control = home / ".th/daemon/control.sock"
        assert stat.S_ISSOCK(control.stat().st_mode) and not control.stat().st_mode & 0o077
        # The listener can wake up before a worker has sent the first byte.
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(2)
            sock.connect(str(control))
            time.sleep(.025)
            sock.sendall(b"status")
            sock.shutdown(socket.SHUT_WR)
            with sock.makefile("rb") as stream:
                assert json.load(stream)["pid"] == pid
        assert daemon("enable", umask=0o002)["pid"] == daemon("enable")["pid"] == pid
        path = home / ("Library/LaunchAgents/io.teamharness.daemon.plist" if backend == "launchd"
                       else ".config/systemd/user/io.teamharness.daemon.service")
        assert path.parent.stat().st_mode & 0o077 == 0
        definition = path.read_text()
        assert "__daemon" in definition and "pulse" not in definition and "record.sh" not in definition
        effects = root / "effects"
        if minute:
            exercise_workers(root, call, daemon, pid)
            assert effects.exists(), schedule("status")
            before = effects.read_text().splitlines()
            assert len(before) == 1 and before[0]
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
        # Leave a pre-existing group-writable directory alone. Never relax
        # the ownership checks or chmod a user's shared configuration.
        if backend == "launchd":
            assert not path.exists()
            path.parent.chmod(0o770)
            daemon("enable", code=6)
            assert stat.S_IMODE(path.parent.stat().st_mode) == 0o770
            assert not path.exists()
            path.parent.chmod(0o700)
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
        root = Path(temp).resolve()
        if sys.argv[2] == "socket":
            # Leave space for the terminator. The OS counts bytes, including
            # the encoded non-ASCII directory name, not Unicode characters.
            limit = 103 if sys.platform == "darwin" else 107
            prefix = "测"
            n = limit - len(os.fsencode(root / prefix / ".th/daemon/control.sock"))
            for size in (n + 1, n):
                home = root / (prefix + "a" * size)
                home.mkdir(mode=0o700)
                exercise(home, name, limit)
        else:
            exercise(root, name)
