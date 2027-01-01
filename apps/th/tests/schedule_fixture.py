"""Local schedules in an isolated HOME with a disposable user manager."""
from contextlib import contextmanager
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import pty
import select
import socketserver
import subprocess as sp
import sys
import tempfile
import threading
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import schema_check

CLI = Path(sys.argv[1]).resolve()
SECRET = "private-schedule-fixture"
CRON = "0 9 * * 1-5"


def invoke(*args, code=0, cwd=None):
    p = sp.run(args, cwd=cwd or root, env=env, capture_output=True, text=True,
               stdin=sp.DEVNULL, timeout=20)
    assert SECRET not in p.stdout + p.stderr
    assert p.returncode == code, (args, p.returncode, p.stdout[:800], p.stderr[:500])
    return p.stdout


def th(*args, code=0, error=None, cwd=None):
    result = json.loads(invoke(CLI, "--json", "--non-interactive", *args, code=code, cwd=cwd))
    if not code:
        schema_check.check(args, result["data"])
    if error:
        assert result["code"] == error, result
    return result["data"]


def job(*args, **kwargs):
    return th("schedule", *args, **kwargs)


def review(*args, confirm=None, **kwargs):
    if confirm is not None:
        return job(args[0], "--confirm", confirm, **kwargs)
    pos = args.index("--") if "--" in args else len(args)
    option = "--review" if args[0] in ("run", "enable") else "--dry-run"
    return job(*args[:pos], option, *args[pos:], **kwargs)


def apply(*args, **kwargs):
    plan = review(*args)
    assert plan["task"] == args[1] and plan["local_id"] == local_id
    if args[0] in ("run", "enable"):
        assert plan["mode"] == "review"
        return review(*args, confirm=plan["review_id"], **kwargs)
    assert plan["mode"] == "dry_run" and "review_id" not in plan
    return job(*args, **kwargs)


def cancel(*args):
    # Exercise an actual tty prompt without a human, network or daemon.
    master, slave = pty.openpty()
    try:
        attach = ("import fcntl,os,sys,termios;"
                  "fcntl.ioctl(0,termios.TIOCSCTTY,0);os.execv(sys.argv[1],sys.argv[1:])")
        os.write(master, b"yes\n")
        with sp.Popen([sys.executable, "-c", attach, CLI, "schedule", *args],
                      start_new_session=True, cwd=root, env=env, stdin=slave,
                      stdout=slave, stderr=sp.PIPE, text=True) as proc:
            try:
                # Wait for the flushed prompt before responding.
                text = b""
                deadline = time.monotonic() + 10
                while b"[y/N]" not in text:
                    assert time.monotonic() < deadline
                    if select.select([master], [], [], 0.2)[0]:
                        data = os.read(master, 4096)
                        assert data, text
                        text += data
                os.write(master, b"n\n")
                # macOS drains a controlling terminal before the session leader exits.
                while proc.poll() is None and time.monotonic() < deadline:
                    if select.select([master], [], [], 0.05)[0]:
                        try:
                            text += os.read(master, 4096)
                        except OSError:
                            break
                _, err = proc.communicate(timeout=2)
            finally:
                if proc.poll() is None:
                    proc.kill()
            assert proc.returncode == 2 and "CANCELLED" in err and b"Run once" in text and b"review_id" not in text, (text, err)
    finally:
        os.close(master)
        os.close(slave)


def commands():
    for name in "list show add enable disable remove run status logs".split():
        assert "Usage:" in invoke(CLI, "schedule", name, "--help")
        schema = th("schema", "schedule", name)["operations"][0]
        assert schema["id"] == f"schedule.{name}" and schema["authority"] == "local", schema
        if name in ("run", "enable", "logs", "show", "status", "list"):
            assert {"coverage", "verification_required", "with_secrets"} <= schema["task_report"].keys()
        if name in ("run", "enable"):
            assert "TH_RUN_ID" in schema["child_environment"]
            assert "TH_RUN_ID" in invoke(CLI, "schedule", name, "--help")
        needs = th("status", "--for", schema["id"], cwd=home)
        assert needs["blockers"][0]["code"] == "WORKSPACE_REQUIRED"
        ready = th("status", "--for", schema["id"])
        assert ready["prerequisites_met"], ready
    assert job("list")["total_items"] == 0
    logs = th("schema", "schedule.logs")["operations"][0]
    assert {tuple(v["required"]) for v in logs["unattended_forms"]} == {("task",), ("failed",)}
    assert "--failed" in invoke(CLI, "schedule", "logs", "--help")
    assert "--skill" in invoke(CLI, "doctor", "--help")
    job("logs", code=2, error="INVALID_ARGUMENT")
    job("logs", "--run", "run", code=2, error="INVALID_ARGUMENT")
    th("doctor", "--skill", "../audit", code=2, error="INVALID_SKILL")
    th("doctor", "--repo", "example/repo", "--skill", "audit", code=2, error="ARGUMENT_CONFLICT")
    assert job("logs", "--failed")["items"] == []
    assert th("doctor", "--skill", "missing", cwd=home)["schedule"]["declaration"] == "no_workspace"
    for flags in [("--cron", "not cron"), ("--cron", CRON, "--timeout", "0"),
                  ("--cron", CRON, "--timeout", "86401")]:
        review("add", "test", *flags, "--", "true", code=2)
    review("add", "shared/task", "--cron", CRON, "--", "true", code=2)
    for arg in [f"--token={SECRET}", f"https://test.invalid/?access_token={SECRET}",
                f"--header=Authorization: Bearer {SECRET}"]:
        review("add", "test", "--cron", CRON, "--", "echo", arg, code=2)
    job("list", "--limit", "0", code=2, error="INVALID_LIMIT")


def personal():
    script = root / "check facts.sh"
    script.write_text("""set -eu
test "$PWD" = "$TH_WORKSPACE_ROOT"
test -z "${GH_TOKEN-}"
test "$TH_AUTO_UPDATE" = 0
printf '%s' "$TH_RUN_ID" > "$HOME/child_id"
test "$#" = 3
test "$1" = --json
test "$2" = 'two words'
test "$3" = '--dry-run'
printf x >> "$HOME/count"
echo private-schedule-fixture >&2
echo '{"findings": 2, "detail": "private-schedule-fixture"}'
""")
    before = invoke("git", "status", "--porcelain")
    head = invoke("git", "rev-parse", "HEAD")
    argv = ["sh", script.name, "--json", "two words", "--dry-run"]
    add = ["add", "check", "--cron", CRON, "--timeout", "6", "--", *argv]
    def contents():
        return {p: (p.stat().st_mtime_ns, p.stat().st_size)
                for base in (root / ".git/th", home / ".th") for p in base.rglob("*")}

    untouched = contents()
    plan = review(*add)
    assert plan["plan"]["inputs"]["argv"] == argv and plan["plan"]["execution"] == "disabled"
    assert plan["mode"] == "dry_run" and "review_id" not in plan and "preview_id" not in plan
    assert contents() == untouched
    assert job("list")["total_items"] == 0 and not (home / "count").exists()
    assert not job(*add)["enabled"]
    row = job("show", "check")
    assert row["inputs"]["argv"] == argv and row["timeout"] == 6 and not row["enabled"]
    review(*add, code=4, error="TASK_EXISTS")
    job("run", "check", code=2, error="SCHEDULE_CONFIRMATION_REQUIRED")
    job("run", "check", "--dry-run", code=2)
    job("disable", "check", "--review", code=2)
    job("disable", "check", "--confirm", "bogus", code=2)
    job("run", "--confirm", "0"*64, code=4)
    cancel("run", "check")
    saved = root / ".git/th/reviews"
    assert not list(saved.glob("*.json"))
    # Keep the review ID valid so confirmation checks the incomplete request.
    for op in ("run", "enable"):
        token = review(op, "check")["review_id"]
        path = saved / f"{token}.json"
        record = json.loads(path.read_bytes())
        flag = record["data"]["request"].pop("with_secrets")
        assert flag is False
        payload = json.dumps(record).encode()
        path.write_bytes(payload)
        incomplete = "r_" + hashlib.sha256(payload).hexdigest()
        path.rename(saved / f"{incomplete}.json")
        job(op, "--confirm", incomplete, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    status = job("status", "check")
    assert not status["enabled"] and status["last_run"] is None
    preview = review("run", "check")
    assert not (home / "count").exists()
    token = preview["review_id"]
    assert preview["mode"] == "review" and "preview_id" not in preview
    assert preview["confirm_command"] == ["th", "--workspace", str(root), "schedule", "run", "--confirm", token, "--json"]
    path = saved / f"{token}.json"
    assert path.stat().st_mode & 0o777 == 0o600 and saved.stat().st_mode & 0o777 == 0o700
    job("enable", "--confirm", token, code=4)
    job("run", "check", "--confirm", token, code=2)
    job("run", "--review", "--confirm", token, code=2)
    job("enable", "--cron", CRON, "--confirm", token, code=2)
    path.chmod(0o644)
    job("run", "--confirm", token, code=4)
    path.chmod(0o600)
    assert not (home / "count").exists()
    result = review("run", "check", confirm=token)
    assert (home / "child_id").read_text() == result["run_id"]
    assert uuid.UUID(result["run_id"]).version == 4
    assert result["outcome"] == "findings" and result["exit_code"] == 0 and result["findings"] == 2
    assert result["duration_ms"] >= 0 and not result["cleanup_incomplete"]
    assert not path.exists()
    job("run", "--confirm", token, code=4)
    assert (home / "count").read_text() == "x"
    row = job("status", "check")
    assert row["last_run"]["run_id"] == result["run_id"] and not row["enabled"]
    logs = job("logs", "check", "--run", result["run_id"])
    assert logs["total_items"] == 1 and logs["items"][0]["findings"] == 2
    assert job("logs", "check", "--failed")["total_items"] == 0
    assert review("run", "check")["review_id"] != token
    recurring = review("enable", "check", "--cron", "45 8 * * *", "--timeout", "42")
    assert recurring["plan"]["overrides"] == {"cron": "45 8 * * *", "timeout": 42}
    assert not job("show", "check")["enabled"]
    assert not (home / "Library/LaunchAgents").exists()
    assert not (home / ".config/systemd").exists()
    stale = review("run", "check")["review_id"]
    direct = job("run", "check", "--apply")
    assert (home / "child_id").read_text() == direct["run_id"] != result["run_id"]
    assert direct["confirmation"] is None and direct["outcome"] == "findings"
    assert (home / "count").read_text() == "xx"
    assert not job("status", "check")["enabled"]
    job("run", "--confirm", stale, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    stale = review("run", "check")["review_id"]
    script.write_text("printf stale >> \"$HOME/count\"\n")
    review("run", "check", confirm=stale, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    job("enable", "--confirm", recurring["review_id"], code=4, error="SCHEDULE_REVIEW_REQUIRED")
    assert not job("show", "check")["enabled"]
    assert (home / "count").read_text() == "xx"
    assert not apply("disable", "check")["enabled"]
    assert apply("remove", "check")["removed"]
    job("show", "check", code=2, error="UNKNOWN_TASK")
    assert invoke("git", "status", "--porcelain") == before
    assert invoke("git", "rev-parse", "HEAD") == head



def shared():
    task = "audit/review"
    package = root / ".agents/skills/audit"
    package.mkdir()
    (package / "SKILL.md").write_text("---\nname: audit\ndescription: Audit local files\n---\n")
    assert th("doctor", "--skill", "audit")["schedule"]["declaration"] == "none"
    recipe = package / "schedules.yaml"
    recipe.write_text("""version: 1
schedules:
  - name: review
    description: Review the catalog
    cron: "0 9 * * 1-5"
    run: ["sh", "check.sh", "--audit"]
""")
    bad = root / ".agents/skills/broken"
    bad.mkdir()
    (bad / "SKILL.md").write_text("---\nname: broken\ndescription: Broken\n---\n")
    (bad / "schedules.yaml").write_text(recipe.read_text().replace("version: 1", "version: 9"))
    # A similarly named personal installation cannot override the workspace package.
    link = home / ".agents/skills/audit"
    link.parent.mkdir(parents=True)
    link.symlink_to(bad)
    found = job("list", "--source", "skill")
    assert found["total_items"] == 1 and found["items"][0]["task"] == task
    assert len(found["warnings"]) == 1 and "broken" in found["warnings"][0]["path"]
    assert not found["items"][0]["enabled"] and found["items"][0]["blockers"]
    broken = th("doctor", "--skill", "broken")["schedule"]
    assert broken["declaration"] == "invalid" and broken["error"]["data"]["field"] == "version"
    audit = th("doctor", "--skill", "audit")
    assert len(audit["skills"]) == 1 and audit["skills"][0]["source"] == str(package)
    assert audit["skills"][0]["installation"] == "conflict"
    assert audit["schedule"]["tasks"][0]["blockers"][0]["code"] == "SCHEDULE_INVALID_INPUT"
    assert all(w.get("name") != "broken" for w in audit["warnings"])
    review("run", "broken/review", code=2, error="SCHEDULE_INVALID_RECIPE")
    review("run", task, code=2, error="SCHEDULE_INVALID_INPUT")
    entry = package / "check.sh"
    entry.symlink_to(root / "check facts.sh")
    review("run", task, code=2, error="SCHEDULE_INVALID_INPUT")
    entry.unlink()
    entry.write_text("""set -eu
test "$PWD" != "$TH_WORKSPACE_ROOT"
test "$1" = "--audit"
printf '%s' "$TH_RUN_ID" > "$TH_WORKSPACE_ROOT/child_id"
cat helper >> "$TH_WORKSPACE_ROOT/observed"
""")
    helper = package / "helper"
    helper.write_text("one")
    state = snapshot()
    report = th("doctor", "--skill", "audit")["schedule"]
    assert report["declaration"] == "valid" and report["recipe"] == str(recipe)
    assert not report["available"] and report["backend"] == "daemon"
    row, = report["tasks"]
    assert row["task"] == task and not row["enabled"] and not row["blockers"]
    assert row["last_run"] is None and snapshot() == state
    recipe.chmod(0)
    try:
        if not os.access(recipe, os.R_OK):
            denied = th("doctor", "--skill", "audit")["schedule"]
            assert denied["declaration"] == "invalid" and denied["error"]["data"]["field"] == "schedules.yaml"
            assert denied["error"]["data"]["reason"] == "PERMISSION_DENIED"
    finally:
        recipe.chmod(0o600)
    token = review("run", task)["review_id"]
    helper.write_text("two")
    review("run", task, confirm=token, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    token = review("run", task)["review_id"]
    recipe.write_text(recipe.read_text().replace("--audit", "--changed"))
    review("run", task, confirm=token, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    recipe.write_text(recipe.read_text().replace("--changed", "--audit"))
    assert not (root / "observed").exists()
    run = apply("run", task)
    assert run["outcome"] == "success" and run["findings"] is None
    assert (root / "child_id").read_text() == run["run_id"]
    latest = th("doctor", "--skill", "audit")["schedule"]["tasks"][0]["last_run"]
    assert latest["run_id"] == run["run_id"] and latest["findings"] is None
    assert (root / "observed").read_text() == "two"
    assert job("show", task)["approval"] == "none"
    assert apply("disable", task)["saved_revision"]
    assert apply("remove", task)["removed"] and recipe.is_file()
    assert job("show", task)["source"] == "skill"


def resolution():
    binary = home / ".th/bin/example-command"
    binary.parent.mkdir(exist_ok=True)
    binary.symlink_to("/usr/bin/true")
    apply("add", "example", "--cron", CRON, "--", binary.name)
    unapproved = review("run", "example")["review_id"]
    binary.unlink()
    binary.symlink_to("/usr/bin/false")
    review("run", "example", confirm=unapproved, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    assert not job("logs", "example")["total_items"]
    failed = apply("run", "example", code=1, error="SCHEDULE_RUN_FAILED")
    assert failed["outcome"] == "failed" and failed["exit_code"] != 0
    assert job("status", "example")["last_run"]["outcome"] == "failed"

    cursor = job("list", "--limit", "1")["next_cursor"]
    assert cursor and job("list", "--cursor", cursor)["items"]
    # Use an actual CLI at the managed PATH location, independent of the login shell.
    (binary.parent / "th").symlink_to(CLI)
    apply("add", "health", "--cron", CRON, "--", "th", "doctor", "--json")
    assert job("show", "health")["inputs"]["program"] == str(CLI)
    assert apply("run", "health")["outcome"] == "success"
    apply("add", "nested", "--cron", CRON, "--", str(CLI), "status", "--json")
    job("list", "--cursor", cursor, code=2, error="CURSOR_EXPIRED")
    # Startup must release the checkout lock before another th command can use it.
    assert apply("run", "nested")["outcome"] == "success"


def outcomes():
    for name, body, error, outcome in [
        ("timeout", "(sleep 2 && touch leaked) &\nwait", "SCHEDULE_TIMEOUT", "timeout"),
        ("failure", "echo private-schedule-fixture >&2\nexit 7", "SCHEDULE_RUN_FAILED", "failed"),
        ("signal", "kill -TERM $$", "SCHEDULE_RUN_FAILED", "failed"),
    ]:
        path = root / f"{name}.sh"
        path.write_text('printf "%s" "$TH_RUN_ID" > child_id\n' + body + "\n")
        apply("add", name, "--cron", CRON, "--timeout", "1", "--", "sh", path.name)
        token = review("run", name)["review_id"]
        result = review("run", name, confirm=token, code=1, error=error)
        assert (root / "child_id").read_text() == result["run_id"]
        assert result["outcome"] == outcome and not result["cleanup_incomplete"]
        if name == "failure":
            assert result["exit_code"] == 7
        elif name == "signal":
            assert result["signal"] == 15 and result["exit_code"] is None
        else:
            assert 900 <= result["duration_ms"] < 6000
        job("run", "--confirm", token, code=4)
        assert job("status", name)["last_run"]["run_id"] == result["run_id"]
        assert job("logs", name)["total_items"] == 1
    assert not (root / "leaked").exists()


def snapshot():
    return {p: (p.lstat().st_mtime_ns, p.lstat().st_size) for p in home.rglob("*")}


def failed_logs():
    apply("remove", "failure")
    # A retained pre-upgrade log can outlive both the task and its recipe.
    logs = home / ".th/logs/schedules" / local_id
    task = "retired/daily"
    directory = logs / hashlib.sha256(json.dumps(task).encode()).hexdigest()
    directory.mkdir(mode=0o700)
    for n, outcome in enumerate(["failed", "findings", "skipped", "blocked", "unknown", "success"]):
        record = dict(local_id=local_id, task=task, run_id=str(uuid.uuid4()),
                      outcome=outcome, trigger="timer")
        file = directory / f"{1600000000000000+n}-{uuid.uuid4()}.json"
        file.write_text(json.dumps(record))
    for field in ("task", "local_id"):
        forged = {**record, field: "other", "outcome": "failed", "summary": SECRET}
        (directory / f"1600000000000010-{uuid.uuid4()}.json").write_text(json.dumps(forged))
    for entry in directory.iterdir():
        entry.chmod(0o600)
    state = snapshot()
    assert job("logs", task, "--run", record["run_id"])["items"] == [record]
    runs = job("logs", "--failed")
    assert [r["task"] for r in runs["items"]] == ["signal", "failure", "timeout", "example", task]
    assert {r["outcome"] for r in runs["items"]} == {"failed", "timeout"}
    first = job("logs", "--failed", "--limit", "2")
    rest = job("logs", "--failed", "--cursor", first["next_cursor"])
    assert first["items"] + rest["items"] == runs["items"] and rest["next_cursor"] is None
    job("logs", task, "--failed", "--cursor", first["next_cursor"], code=2, error="CURSOR_EXPIRED")
    for run in runs["items"]:
        args = ["--failed", "--run", run["run_id"]]
        assert job("logs", *args)["items"] == [run]
        assert job("logs", run["task"], *args)["items"] == [run]
    assert snapshot() == state
    for f in directory.iterdir():
        f.unlink()
    directory.rmdir()


def wait_for(path):
    deadline = time.monotonic() + 5
    while not path.exists() and time.monotonic() < deadline:
        time.sleep(0.02)
    assert path.exists(), path


def interrupt(crash):
    name = "crash" if crash else "hold"
    script = root / f"{name}.sh"
    script.write_text("""set -eu
printf x >> "$1.count"
i=0
while ! test -f "$1.finish"; do
  sleep 0.05
  i=$((i+1))
  test "$i" -lt 150
done
touch "$1.done"
""")
    apply("add", name, "--cron", CRON, "--timeout", "10", "--", "sh", script.name, name)
    recurring = job("enable", name, "--apply")
    token = review("run", name)["review_id"]
    cmd = [CLI, "--json", "schedule", "run", "--confirm", token]
    with sp.Popen(cmd, cwd=root, env=env, stdout=sp.PIPE, stderr=sp.PIPE, stdin=sp.DEVNULL) as proc:
        try:
            count = root / f"{name}.count"
            wait_for(count)
            active = job("status", name)["active_run_id"]
            assert active
            if crash:
                proc.kill()
                proc.wait(timeout=5)
                effect = apply("remove", name, code=4, error="SCHEDULE_BUSY")
                assert not effect["enabled"] and not effect["removed"]
                assert effect["active_run"]["run_id"] == active
            else:
                effect = job("disable", name)
                assert effect["active_run"]["run_id"] == active
                apply("remove", name, code=4, error="SCHEDULE_BUSY")
            status = job("show", name)
            assert status["active_run_id"] == active and not status["enabled"]
            assert status["saved_revision"] != recurring["saved_revision"]
            job("run", "--confirm", token, code=4)
            assert job("status", name)["active_run_id"] == active
        finally:
            (root / f"{name}.finish").touch()
        wait_for(root / f"{name}.done")
        stdout, stderr = proc.communicate(timeout=5)
    if crash:
        job("run", "--confirm", token, code=4)
        job("enable", name, "--apply", code=5, error="SCHEDULE_OUTCOME_UNKNOWN")
        assert job("status", name)["active_run_id"] == active
        assert apply("remove", name)["removed"]
        job("show", name, code=2, error="UNKNOWN_TASK")
        assert job("logs", name, "--run", active)["items"][0]["outcome"] == "unknown"
        job("run", "--confirm", token, code=4)
    else:
        assert not stderr and proc.returncode == 0 and json.loads(stdout)["data"]["run_id"] == active
        job("run", "--confirm", token, code=4)
        assert job("status", name)["last_run"]["run_id"] == active
    assert count.read_text() == "x"


@contextmanager
def worker_parent():
    # Inject old deliveries from this process. Only the worker's parent
    # identity is simulated. No manager or daemon runs in this fixture.
    sock = home / ".th/daemon/control.sock"
    sock.parent.mkdir(mode=0o700, exist_ok=True)

    class Parent(socketserver.StreamRequestHandler):
        pid = os.getpid()
        queried = threading.Event()

        def handle(self):
            assert self.rfile.read() in (b"status", b"reload")
            self.wfile.write(json.dumps(dict(pid=self.pid, protocol=1)).encode())
            self.queried.set()

    with socketserver.UnixStreamServer(str(sock), Parent) as listener:
        sock.chmod(0o600)
        thread = threading.Thread(target=listener.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield Parent
        finally:
            listener.shutdown()
            thread.join(timeout=2)
            sock.unlink()


def settings_path(identifier, name):
    digest = hashlib.sha256(json.dumps(name).encode()).hexdigest()
    return home / ".th/schedules" / identifier / (digest + ".json")


def activate_before(identifier, name, start):
    path = settings_path(identifier, name)
    # Keep the CLI grant fingerprint intact. Backdate only when permission started.
    state = json.loads(path.read_text())
    state["grant"]["activated"] = start.isoformat()
    path.write_text(json.dumps(state))
    return path


def workspace_contention(parent):
    # Exercise both sides of a collision: a due worker waiting for another
    # checkout operation, then a child calling th while a sibling starts.
    import fcntl
    import shlex

    name = "contention"
    script = root / "nested.sh"
    marker = root / "nested-started"
    command = shlex.quote(str(CLI))
    script.write_text(
        'set -eu\necho "$TH_RUN_ID" >> nested-started\n'
        'while ! test -e nested-go; do sleep 0.02; done\n'
        f'{command} sync --fetch-only --json > nested-result || test "$?" = 3\n'
        'while ! test -e diff-go; do sleep 0.02; done\n'
        f'{command} diff --json > nested-diff\n'
    )
    apply("add", name, "--cron", "* * * * *", "--timeout", "12", "--", "sh", script.name)
    settings = settings_path(local_id, name)
    disabled = settings.read_bytes()
    revision = apply("enable", name)["revision"]
    now = datetime.now(timezone.utc).replace(second=0, microsecond=0)
    activate_before(local_id, name, now - timedelta(minutes=4))
    args = [CLI, "__schedule-worker", local_id, name, revision, (now - timedelta(minutes=2)).isoformat()]
    lock = root / ".git/th/operation.lock"
    with lock.open("rb") as held:
        fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
        # Only a task in this checkout can wait. A partial or malformed hint
        # must not turn an interactive command into a long-running one.
        for hints in (
            {},
            {"TH_RUN_ID": str(uuid.uuid4())},
            {"TH_RUN_ID": "invalid", "TH_WORKSPACE_ROOT": str(root)},
            {"TH_RUN_ID": str(uuid.uuid4()), "TH_WORKSPACE_ROOT": str(home)},
        ):
            for command_args in (["sync", "--fetch-only"], ["diff"]):
                p = sp.run([CLI, *command_args, "--json"], cwd=root,
                           env=env | hints, capture_output=True, timeout=3)
                assert p.returncode == 4 and json.loads(p.stdout)["code"] == "BUSY"
        parent.queried.clear()
        with sp.Popen(args, cwd=root, env=env, stdout=sp.DEVNULL, stderr=sp.PIPE) as worker:
            try:
                assert parent.queried.wait(4)
                time.sleep(2.3)
                assert not marker.exists()
                fcntl.flock(held, fcntl.LOCK_UN)
                wait_for(marker)
                for gate, result in [("nested-go", "nested-result"), ("diff-go", "nested-diff")]:
                    fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    (root / gate).touch()
                    wait_for(root / result)
                    time.sleep(0.25)
                    assert not (root / result).read_bytes()
                    fcntl.flock(held, fcntl.LOCK_UN)
                    until = time.monotonic() + 4
                    while not (root / result).stat().st_size and time.monotonic() < until:
                        time.sleep(0.02)
                    assert (root / result).stat().st_size
                assert worker.wait(timeout=6) == 0
            finally:
                fcntl.flock(held, fcntl.LOCK_UN)
                for gate in ("nested-go", "diff-go"):
                    (root / gate).touch(exist_ok=True)
                if worker.poll() is None:
                    worker.wait(timeout=14)
    # The personal workspace has no team. Reaching that check proves the
    # command acquired the lock without granting or fabricating team access.
    assert json.loads((root / "nested-result").read_bytes())["code"] == "TEAM_REQUIRED"
    assert "items" in json.loads((root / "nested-diff").read_bytes())["data"]
    invoke(*args)
    assert len(marker.read_text().splitlines()) == 1
    assert job("logs", name)["items"][0]["reason"] == "already_claimed"
    # A checkout that stays busy must produce a skip without claiming the
    # minute or accidentally running the reviewed script after the lock drops.
    due = (now - timedelta(minutes=1)).isoformat()
    with lock.open("rb") as held:
        fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
        invoke(*args[:-1], due, code=4)
    row = job("logs", name)["items"][0]
    assert (row["scheduled_at"], row["outcome"], row["reason"]) == (due, "skipped", "BUSY")
    assert row["started_at"] is None and len(marker.read_text().splitlines()) == 1
    # Replace the grant with the exact disabled state while the worker waits.
    # Restore the isolated fixture before checking the other failure paths.
    approved = settings.read_bytes()
    with tempfile.NamedTemporaryFile(dir=settings.parent, delete=False) as tmp:
        tmp.write(disabled)
    parent.queried.clear()
    with lock.open("rb") as held:
        fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
        with sp.Popen([*args[:-1], due], cwd=root, env=env, stdout=sp.DEVNULL, stderr=sp.PIPE) as worker:
            try:
                assert parent.queried.wait(4)
                os.replace(tmp.name, settings)
                fcntl.flock(held, fcntl.LOCK_UN)
                assert worker.wait(timeout=5) == 4, worker.stderr.read()
            finally:
                settings.write_bytes(approved)
    row = job("logs", name)["items"][0]
    # The first settings read follows the parent probe. A concurrent disable
    # may win either that read or the second check after checkout admission.
    assert (row["outcome"], row["reason"]) in {
        ("skipped", "SCHEDULE_STALE_REVISION"),
        ("blocked", "SCHEDULE_REVIEW_REQUIRED"),
    }, row
    assert row["scheduled_at"] == due and row["started_at"] is None
    assert len(marker.read_text().splitlines()) == 1
    # A replaced daemon or changed script must also prevent a second launch.
    for minutes, code in [(1, 3), (0, 4)]:
        with lock.open("rb") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            late = [*args[:-1], (now - timedelta(minutes=minutes)).isoformat()]
            parent.queried.clear()
            with sp.Popen(late, cwd=root, env=env, stdout=sp.DEVNULL, stderr=sp.PIPE) as worker:
                try:
                    assert parent.queried.wait(4)
                    if minutes:
                        parent.pid = -1
                    else:
                        script.write_text("echo unexpected >> nested-started\n")
                    fcntl.flock(held, fcntl.LOCK_UN)
                    assert worker.wait(timeout=5) == code
                finally:
                    parent.pid = os.getpid()
                    fcntl.flock(held, fcntl.LOCK_UN)
        assert job("logs", name)["items"][0]["outcome"] == "blocked"
        assert len(marker.read_text().splitlines()) == 1
    assert apply("disable", name)["enabled"] is False
    assert apply("remove", name)["removed"]


def nested_checkout_timeout():
    # An inner diff may wait longer than the approved lifetime of its task.
    # The outer watchdog still owns that deadline and the whole process group.
    import fcntl
    import shlex

    name = "deadline"
    script = root / "deadline.sh"
    script.write_text(
        'set -eu\ntouch deadline-ready\n'
        'while ! test -e deadline-go; do sleep 0.02; done\n'
        f'{shlex.quote(str(CLI))} diff --json > deadline-result\n'
        'touch deadline-leaked\n'
    )
    apply("add", name, "--cron", CRON, "--timeout", "2", "--", "sh", script.name)
    token = review("run", name)["review_id"]
    with sp.Popen([CLI, "--json", "schedule", "run", "--confirm", token], cwd=root, env=env,
                  stdout=sp.PIPE, stderr=sp.PIPE) as task:
        wait_for(root / "deadline-ready")
        with (root / ".git/th/operation.lock").open("rb") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            (root / "deadline-go").touch()
            wait_for(root / "deadline-result")
            assert task.wait(timeout=8) == 1
            assert json.load(task.stdout)["code"] == "SCHEDULE_TIMEOUT"
    assert not (root / "deadline-leaked").exists()
    last, = job("logs", name)["items"]
    assert last["outcome"] == "timeout" and not last["cleanup_incomplete"]
    assert apply("remove", name)["removed"]


def recurring(parent):
    # Save approvals without a service. The current user manager is unavailable.
    name = "recurring"
    script = root / "repeat.sh"
    marker = root / "recurring-effects"
    script.write_text('echo "$TH_RUN_ID" >> recurring-effects\n')
    apply("add", name, "--cron", "* * * * *", "--", "sh", script.name)
    preview = review("enable", name)
    assert preview["daemon"]["daemon_ready"] is False and preview["next_run_at"]
    enabled = job("enable", "--confirm", preview["review_id"])
    revision = enabled["saved_revision"]
    assert revision == enabled["revision"] and enabled["enabled"]
    assert enabled["dispatch"] == "pending" and enabled["loaded_revision"] is None
    assert enabled["service_state"] == "unknown"
    assert enabled["blockers"][0]["next_command"] == ["th", "daemon", "status"]
    assert job("enable", name, "--apply")["saved_revision"] == revision
    assert not marker.exists()
    now = datetime.now(timezone.utc).replace(second=0, microsecond=0)
    path = activate_before(local_id, name, now - timedelta(minutes=4))
    before = path.read_bytes()
    status = job("status", name)
    assert status["approval"] == "current" and not status["daemon_ready"]
    assert status["dispatch"] == "pending" and status["next_run_at"] is None
    assert path.read_bytes() == before
    # Both malformed and obsolete records must be isolated from valid tasks.
    job("add", "obsolete", "--cron", CRON, "--", "true")
    obsolete = settings_path(local_id, "obsolete")
    state = json.loads(obsolete.read_bytes())
    state["timer_pending"] = False
    obsolete.write_text(json.dumps(state))
    broken = path.with_name("broken.json")
    broken.write_text("{")
    try:
        job("status", "obsolete", code=1, error="INVALID_RECORD")
        assert job("status", name)["saved_revision"] == revision
        for op in ("list", "status"):
            rows = job(op)
            tasks = {row["task"] for row in rows["items"]}
            assert name in tasks and "obsolete" not in tasks
            assert rows["warnings"].count({"source": "local", "code": "INVALID_RECORD"}) == 2
    finally:
        broken.unlink()
        obsolete.unlink()
    worker = [CLI, "__schedule-worker", local_id, name, revision]
    due = (now - timedelta(minutes=2)).isoformat()
    invoke(*worker, code=2)
    parent.pid = -1
    invoke(*worker, due, code=3)
    parent.pid = os.getpid()
    invoke(*worker, (now + timedelta(hours=1)).isoformat(), code=4)
    invoke(*worker, (now - timedelta(seconds=93)).isoformat(), code=4)
    assert not marker.exists()
    invoke(*worker, due)
    first = job("status",name)["last_run"]
    assert first["trigger"] == "scheduled" and first["scheduled_at"] == due
    assert first["revision"] == revision and first["outcome"] == "success"
    invoke(*worker, due)
    assert job("logs", name)["items"][0]["reason"] == "already_claimed"
    assert marker.read_text().splitlines() == [first["run_id"]]
    script.write_text("echo unexpected >> recurring-effects\n")
    assert job("show",name)["dispatch"] == "blocked"
    assert f"schedule enable {name}" in invoke(CLI, "schedule", "status", name)
    invoke(*worker, now.isoformat(), code=4)
    assert marker.read_text().splitlines() == [first["run_id"]]
    new = job("enable", name, "--cron","*/2 * * * *", "--apply")
    assert new["saved_revision"] != revision and new["dispatch"] == "pending"
    invoke(*worker, now.isoformat(), code=4)
    disabled = apply("disable", name)
    assert not disabled["enabled"] and disabled["dispatch"] == "disabled"
    invoke(*worker[:-1], new["revision"], now.isoformat(), code=4)
    assert job("logs", name)["items"][0]["reason"] == "SCHEDULE_STALE_REVISION"
    assert apply("remove", name)["removed"]
    assert marker.read_text().splitlines() == [first["run_id"]]
    assert job("logs", name, "--run", first["run_id"])["items"] == [first]


def coexistence():
    # Two offline connection fixtures. Real local registrations, grants and workers.
    name = "daily-check"
    roots = {"P": home / "P", "A1": home / "A1", "A2": home / "A2", "B1": home / "B1"}
    ids = {key: th("init", path, cwd=home)["local_id"] for key, path in roots.items()}
    registry = home / ".th/workspaces/index.json"
    settings = home / ".th/config.json"
    teams = {key: dict(server="https://example.invalid", workspace_id=f"workspace-{key}",
                       connection_id=key, space=key, account_id=f"member-{key}",
                       binding_id=f"binding-{key}", application_id="test", role="editor")
             for key in ("A", "B")}
    index = json.loads(registry.read_bytes())
    for key in ("A1", "A2", "B1"):
        patch = dict(mode="team", connection_id=key[0])
        binding = roots[key] / ".git/th/workspace.json"
        binding.write_text(json.dumps({**json.loads(binding.read_bytes()), **patch}))
        index[ids[key]].update(patch)
    registry.write_text(json.dumps(index))
    settings.write_text(json.dumps({"teams": teams}))

    now = datetime.now(timezone.utc).replace(second=0, microsecond=0)
    revisions = {}

    def enable(key):
        grant = job("enable", name, "--apply", cwd=roots[key])
        revisions[key] = grant["saved_revision"]
        activate_before(ids[key], name, now - timedelta(minutes=10))

    def worker(key, minutes):
        due = (now - timedelta(minutes=minutes)).isoformat()
        return [CLI, "__schedule-worker", ids[key], name, revisions[key], due]

    for key, path in roots.items():
        (path / "task.sh").write_text("""set -eu
test "$PWD" = "$TH_WORKSPACE_ROOT"
test -z "${GH_TOKEN-}"
printf '%s %s\\n' "$1" "$TH_RUN_ID" >> starts
while test -f hold; do sleep 0.05; done
""")
        job("add", name, "--cron", "* * * * *", "--timeout", "12", "--", "sh", "task.sh", key, cwd=path)
        if key != "A2":
            enable(key)
    assert len(set(revisions.values())) == 3
    assert not job("status", name, cwd=roots["A2"])["enabled"]
    hold = roots["A1"] / "hold"
    hold.touch()
    with sp.Popen(worker("A1", 7), cwd=home, env=env, stdin=sp.DEVNULL) as proc:
        try:
            wait_for(roots["A1"] / "starts")
            # The same task's manual and recurring starts contend for one lease.
            job("run", name, "--apply", cwd=roots["A1"], code=4, error="SCHEDULE_BUSY")
            invoke(*worker("A1", 6), code=4)
            invoke(*worker("B1", 7), cwd=home)
            invoke(*worker("P", 7), cwd=roots["B1"])
            assert proc.poll() is None and not (roots["A2"] / "starts").exists()
        finally:
            hold.unlink()
            assert proc.wait(timeout=10) == 0

    # Isolate damaged team details while keeping global mutations and
    # uncertain connection identities fail-closed.
    original = settings.read_bytes()
    broken = json.loads(original)
    broken["teams"]["A"]["role"] = "bad-role"
    settings.write_text(json.dumps(broken))
    invoke(*worker("A1", 6), code=4)
    invoke(*worker("B1", 6))
    invoke(*worker("P", 6))
    assert job("status", name, cwd=roots["B1"])["approval"] == "current"
    assert th("--workspace", str(roots["P"]), "schedule", "status", name)["enabled"]
    th("workspace", "forget", roots["P"], cwd=home, code=4, error="BAD_CONFIG")
    broken["teams"]["A"]["connection_id"] = "B"
    settings.write_text(json.dumps(broken))
    invoke(*worker("B1", 5), code=4)
    job("status", name, cwd=roots["P"], code=4, error="BAD_CONFIG")

    # A changed account blocks only A. B and the relocated personal checkout proceed.
    teams["A"]["account_id"] = "another-account"
    settings.write_text(json.dumps({"teams": teams}))
    assert job("status", name, cwd=roots["A1"])["approval"] == "stale"
    invoke(*worker("A1", 5), code=4)
    invoke(*worker("B1", 5))
    roots["P"] = roots["P"].rename(home / "relocated")
    invoke(*worker("P", 5), code=4)
    assert th("init", roots["P"], cwd=home)["local_id"] == ids["P"]
    invoke(*worker("P", 4))
    settings.write_bytes(original)
    assert job("status", name, cwd=roots["A1"])["approval"] == "current"

    enable("A2")
    job("disable", name, cwd=roots["A1"])
    invoke(*worker("A1", 3), code=4)
    offline = roots["A2"].rename(home / "detached-A2")
    invoke(*worker("A2", 3), code=4)
    invoke(*worker("B1", 3))
    offline.rename(roots["A2"])
    invoke(*worker("A2", 2))
    observed = set()
    for key, expected in (("P", 3), ("A1", 1), ("A2", 1), ("B1", 4)):
        runs = (roots[key] / "starts").read_text().splitlines()
        assert len(runs) == expected, (key, runs)
        for line in runs:
            prefix, run_id = line.split()
            assert prefix == key and run_id not in observed
            observed.add(run_id)
            row, = job("logs", name, "--run", run_id, cwd=roots[key])["items"]
            assert row["local_id"] == ids[key] and row["revision"] == revisions[key]
    assert th("workspace", "forget", roots["A2"], cwd=home)["forgotten"]
    invoke(*worker("A2", 1), code=4)
    assert len((roots["A2"] / "starts").read_text().splitlines()) == 1
    invoke(*worker("B1", 1))
    assert job("status", name, cwd=roots["B1"])["saved_revision"] == revisions["B1"]


def adopt_worker():
    # A supervised replacement can inherit a live claim from a previous owner.
    task = "survivor"
    now = datetime.now(timezone.utc).replace(second=0, microsecond=0)
    script = root / "survive.sh"
    script.write_text("""set -eu
printf '%s' "$TH_RUN_ID" > running
while ! test -f finish; do sleep 0.05; done
""")
    job("add", task, "--cron", "* * * * *", "--timeout", "20", "--", "sh", script.name)
    grant = job("enable", task, "--apply")
    assert grant["service_state"] == "stopped" and grant["dispatch"] == "pending"
    assert grant["blockers"][0]["next_command"] == ["th", "daemon", "start"]
    activate_before(local_id, task, now - timedelta(minutes=5))
    cmd = [CLI, "__schedule-worker", local_id, task, grant["saved_revision"], now.isoformat()]
    with worker_parent():
        proc = sp.Popen(cmd, cwd=home, env=env, stdin=sp.DEVNULL)
        wait_for(root / "running")
    try:
        service = th("daemon", "start", cwd=home)
        run_id = (root / "running").read_text()
        row, = [row for row in service["tasks"] if row["task"] == task]
        assert row["active_run_id"] == run_id and service["active_workers"] == 1
        assert job("disable", task)["active_run"]["run_id"] == run_id
    finally:
        (root / "finish").touch()
        assert proc.wait(timeout=5) == 0
    assert job("status", task)["last_run"]["run_id"] == run_id
    return service


def reused_group():
    # A retained number is not proof of ownership. An unrelated live group
    # must neither consume a worker slot nor receive a termination signal.
    task = "reused-group"
    result = job("add", task, "--cron", "0 9 29 2 *", "--", "true")
    digest = hashlib.sha256(json.dumps(task).encode()).hexdigest()
    claim = home / ".th/schedules" / local_id / (digest + ".runs")
    with sp.Popen(["sleep", "15"], cwd=home, env=env, start_new_session=True) as other:
        try:
            active = dict(local_id=local_id, task=task, trigger="scheduled",
                          run_id=str(uuid.uuid4()), revision=result["saved_revision"],
                          process_group=other.pid, outcome="running")
            claim.write_text(json.dumps(dict(active=active)))
            claim.chmod(0o600)
            job("disable", task)
            observed = th("daemon", "status", cwd=home)
            assert observed["active_workers"] == 0, observed
            assert job("status", task)["active_run"]["outcome"] == "unknown"
            assert job("remove", task)["removed"]
            assert other.poll() is None
        finally:
            other.terminate()
            other.wait(timeout=3)


def rescan():
    manager = str(Path(__file__).resolve().with_name("fake_manager.py"))
    # Require a debug CLI using our double before any service mutation.
    backend = "systemd" if sys.platform == "darwin" else "launchd"
    env.update(TH_TEST_BACKEND=backend, TH_TEST_MANAGER=manager)
    assert th("daemon", "status", cwd=home)["backend"] == backend
    task = "reconcile"
    job("add", task, "--cron", "0 9 29 2 *", "--", "true")
    try:
        service = adopt_worker()
        assert service["scheduler_ready"] and service["daemon_ready"]
        reused_group()
        loaded = job("enable", task, "--apply")
        assert loaded["dispatch"] == "loaded" and loaded["next_run_at"]
        assert loaded["saved_revision"] == loaded["loaded_revision"]

        # The write succeeds but the sender cannot reach the manager.
        env["TH_TEST_MANAGER"] = "/usr/bin/false"
        changed = job("enable", task, "--cron", "10 5 29 2 *", "--apply")
        assert changed["dispatch"] == "pending" and not changed["loaded_revision"]
        assert changed["saved_revision"] != loaded["saved_revision"]
        env["TH_TEST_MANAGER"] = manager
        broken = home / ".th/schedules" / local_id / "broken.json"
        broken.write_text("{")
        settings = home / ".th/config.json"
        saved = settings.read_bytes()
        settings.write_text(json.dumps({"teams": {"damaged": {"connection_id": "broken", "role": "bad"}}}))
        deadline = time.monotonic() + 22
        while time.monotonic() < deadline:
            current = job("status", task)
            if current["dispatch"] == "loaded":
                break
            assert current["dispatch"] == "pending"
            time.sleep(0.5)
        assert current["loaded_revision"] == changed["saved_revision"]
        assert current["next_run_at"] != loaded["next_run_at"]
        observed = th("daemon", "status", cwd=home)
        assert observed["pid"] == service["pid"] and observed["scheduler_ready"]
        assert observed["active_workers"] == 0
        assert any(b.get("local_id") == local_id for b in observed["blockers"] if isinstance(b, dict))
        assert {"connection_id": "broken", "code": "BAD_CONFIG"} in observed["blockers"]
        settings.write_bytes(saved)
        broken.unlink()
        assert th("workspace", "forget", root, cwd=home)["forgotten"]
        assert not th("daemon", "status", cwd=home)["tasks"]
    finally:
        env["TH_TEST_MANAGER"] = manager
        th("daemon", "disable", cwd=home)


def report_progress():
    path = root / "partial.sh"
    path.write_text("cat status.json\nif test -e interrupted; then exit 7; fi\n")
    apply("add", "partial", "--cron", CRON, "--", "sh", path.name)
    payload = root / "status.json"
    partial = {"coverage": "incomplete", "verification_required": True}
    complete = {"coverage": "complete", "verification_required": False}
    cases = [
        (0, partial, partial),
        (2, partial, partial),
        (47, complete, complete),
        (1, {}, {}),
        (2, {"coverage": SECRET, "verification_required": True}, {"verification_required": True}),
        (0, {"coverage": "incomplete", "verification_required": 1}, {"coverage": "incomplete"}),
        (0, {"coverage": [], "verification_required": "false"}, {}),
    ]
    for count, fields, expected in cases:
        payload.write_text(json.dumps(dict(fields, findings=count, extra=SECRET)))
        run = apply("run", "partial")
        logged, = job("logs", "partial", "--run", run["run_id"])["items"]
        for row in (run, logged, job("status", "partial")["last_run"]):
            assert row["findings"] == count
            assert row["outcome"] == ("findings" if count else "success")
            assert {k: row[k] for k in partial if k in row} == expected, row
    assert not job("logs", "partial", "--failed")["items"]
    payload.write_text('{"findings":3,"summary":"Done","coverage":"complete","coverage":"incomplete"}')
    duplicate = apply("run", "partial")
    assert duplicate["findings"] == 3 and duplicate["summary"] == "Done" and "coverage" not in duplicate
    payload.write_text(json.dumps(dict(partial, findings=0)))
    run_text = invoke(CLI, "schedule", "run", "partial", "--apply")
    assert "incomplete" in run_text and "Verify" in run_text, run_text
    status = invoke(CLI, "schedule", "status")
    assert any("partial" in line and "incomplete" in line for line in status.splitlines()), status
    logs = invoke(CLI, "schedule", "logs", "partial", "--limit", "1")
    assert "coverage" in logs and "incomplete" in logs and "verification required" in logs
    (root / "interrupted").touch()
    failed = apply("run", "partial", code=1, error="SCHEDULE_RUN_FAILED")
    assert failed["findings"] is None and not partial.keys() & failed.keys()
    assert len(job("logs", "partial", "--failed")["items"]) == 1


def findings_reports():
    path = root / "report.sh"
    path.write_text('cat report.json\nif test -e fail; then exit 7; fi\n')
    apply("add", "report", "--cron", CRON, "--", "sh", path.name)
    edge = "审" * 170 + "OK"
    full = json.dumps({"findings": 2, "summary": "Two repositories changed", "other": SECRET})
    cases = [
        (full.ljust(65536), 2, "Two repositories changed"),
        (full.ljust(65537), None, None),
        (full.ljust(512 * 1024), None, None),
        ("broken " + SECRET, None, None),
        ('[1, "not an object"]', None, None),
        ('{"findings": 4, "findings": 2}', None, None),
        ('{"findings":-1,"summary":"bad count"}', None, None),
        ('{"findings":0,"summary":"Clean"}', 0, "Clean"),
        ('{"findings":1,"summary":[]}', 1, None),
        (json.dumps({"findings": 3, "summary": edge}), 3, edge),
        (json.dumps({"findings": 3, "summary": edge + "!"}), 3, None),
    ]
    for unsafe in ["nested Authorization: Bearer ", "X-Cell-Session: ", "report api_key=",
                   "http://user:{}@example.invalid", "field\n", "changed\x1b[0m", "ghp_"]:
        text = unsafe.format(SECRET) if "{}" in unsafe else unsafe + SECRET
        cases.append((json.dumps({"findings": 4, "summary": text}), 4, None))
    for data, count, summary in cases:
        (root / "report.json").write_text(data)
        run = apply("run", "report")
        assert run["outcome"] == ("findings" if count else "success")
        logged, = job("logs", "report", "--run", run["run_id"])["items"]
        for entry in (run, logged, job("status", "report")["last_run"]):
            assert entry["findings"] == count and entry.get("summary") == summary
            assert ("summary" in entry) == (summary is not None)
    (root / "report.json").write_text(full)
    (root / "fail").touch()
    failed = apply("run", "report", code=1, error="SCHEDULE_RUN_FAILED")
    assert failed["findings"] is None and "summary" not in failed
    assert job("logs", "report", "--run", failed["run_id"])["items"][0]["outcome"] == "failed"
    assert SECRET not in json.dumps(th("doctor"))


def log_retention():
    apply("add", "logs", "--cron", CRON, "--", "true")
    run = apply("run", "logs")
    logs = home / ".th/logs/schedules" / local_id
    initial = next(f for f in logs.glob("*/*.json") if json.loads(f.read_text())["run_id"] == run["run_id"])
    assert initial.stat().st_mode & 0o077 == 0 and initial.parent.stat().st_mode & 0o077 == 0
    other = initial.parent / "notes"
    other.write_text("keep")
    for n in range(256):
        f = initial.parent / f"{1600000000000000+n}-{uuid.uuid4()}.json"
        f.write_bytes(initial.read_bytes())
        f.chmod(0o600)
    apply("run", "logs")
    assert job("logs", "logs")["total_items"] == 256 and other.read_text() == "keep"
    # Simulate a log directory going offline after review. Keep the durable attempt.
    token = review("run", "logs")["review_id"]
    moved = initial.parent.rename(home / "detached")
    initial.parent.touch()
    failed_log = review("run", "logs", confirm=token)
    assert failed_log["outcome"] == "success" and failed_log["log_warning"] == "LOG_WRITE_FAILED"
    initial.parent.unlink()
    moved.rename(initial.parent)
    job("run", "--confirm", token, code=4)
    assert job("status", "logs")["last_run"]["run_id"] == failed_log["run_id"]
    assert job("logs", "logs", "--run", failed_log["run_id"])["total_items"] == 0
    for path in (home / ".th").rglob("*"):
        if path.is_file() and not path.is_symlink():
            assert SECRET.encode() not in path.read_bytes()


with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
    home = Path(tmp).resolve()
    root = home / "workspace with spaces"
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "TMPDIR": str(home),
           "GIT_CONFIG_NOSYSTEM": "1", "GH_TOKEN": SECRET, "LANG": "C", "TH_AUTO_UPDATE": "0",
           "TH_TEST_MANAGER":"/usr/bin/false", "TH_RUN_ID": "ignore-inherited-id"}
    (home / ".gitconfig").write_text("[user]\n\tname = Test\n\temail = test@example.invalid\n")
    local_id = th("init", root, cwd=home)["local_id"]
    if sys.argv[2:] == ["--rescan"]:
        rescan()
        sys.exit(0)
    invoke(CLI, "__schedule-watch", code=125)
    commands()
    personal()
    shared()
    resolution()
    outcomes()
    interrupt(crash=False)
    interrupt(crash=True)
    failed_logs()
    nested_checkout_timeout()
    with worker_parent() as parent:
        recurring(parent)
        workspace_contention(parent)
        coexistence()
    report_progress()
    findings_reports()
    log_retention()
    assert not (root / "leaked").exists()
    assert not (home / "Library/LaunchAgents").exists()
    assert not (home / ".config/systemd").exists()
