"""Local schedules in an isolated HOME. Never register a native timer."""
import json
import os
from pathlib import Path
import pty
import subprocess as sp
import sys
import tempfile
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
    pos = args.index("--") if "--" in args else len(args)
    option = ["--dry-run"] if confirm is None else ["--confirm", confirm]
    return job(*args[:pos], *option, *args[pos:], **kwargs)


def apply(*args, **kwargs):
    plan = review(*args)
    assert plan["task"] == args[1] and plan["local_id"] == local_id
    return review(*args, confirm=plan["preview_id"], **kwargs)


def cancel(*args):
    # Exercise an actual tty prompt without a human, network or installed timer.
    master, slave = pty.openpty()
    try:
        with sp.Popen([CLI, "schedule", *args], cwd=root, env=env, stdin=slave,
                      stdout=slave, stderr=sp.PIPE, text=True) as proc:
            os.write(master, b"n\n")
            try:
                _, err = proc.communicate(timeout=10)
            finally:
                if proc.poll() is None:
                    proc.kill()
            assert proc.returncode == 2 and "CANCELLED" in err and "preview" in err, err
    finally:
        os.close(master)
        os.close(slave)


def commands():
    for name in "list show add enable disable remove run status logs".split():
        assert "Usage:" in invoke(CLI, "schedule", name, "--help")
        schema = th("schema", "schedule", name)["operations"][0]
        assert schema["id"] == f"schedule.{name}" and schema["authority"] == "local", schema
        needs = th("status", "--for", schema["id"], cwd=home)
        assert needs["blockers"][0]["code"] == "WORKSPACE_REQUIRED"
        ready = th("status", "--for", schema["id"])
        if name != "enable":
            assert ready["prerequisites_met"], ready
    assert job("list")["total_items"] == 0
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
    plan = review(*add)
    assert plan["plan"]["inputs"]["argv"] == argv and plan["plan"]["execution"] == "disabled"
    job(*add, code=2, error="SCHEDULE_CONFIRMATION_REQUIRED")
    cancel(*add)
    assert job("list")["total_items"] == 0 and not (home / "count").exists()
    assert not review(*add, confirm=plan["preview_id"])["enabled"]
    row = job("show", "check")
    assert row["inputs"]["argv"] == argv and row["timeout"] == 6 and not row["enabled"]
    review(*add, code=4, error="TASK_EXISTS")
    review("run", "check", confirm=plan["preview_id"], code=4, error="SCHEDULE_REVIEW_REQUIRED")
    preview = review("run", "check")
    assert not (home / "count").exists()
    token = preview["preview_id"]
    result = review("run", "check", confirm=token)
    assert result["outcome"] == "findings" and result["exit_code"] == 0 and result["findings"] == 2
    assert result["duration_ms"] >= 0 and not result["cleanup_incomplete"]
    assert review("run", "check", confirm=token)["run_id"] == result["run_id"]
    assert (home / "count").read_text() == "x"
    row = job("status", "check")
    assert row["last_run"]["run_id"] == result["run_id"] and not row["enabled"]
    logs = job("logs", "check", "--run", result["run_id"])
    assert logs["total_items"] == 1 and logs["items"][0]["findings"] == 2
    assert review("run", "check")["preview_id"] != token
    stale = review("run", "check")["preview_id"]
    script.write_text("printf stale >> \"$HOME/count\"\n")
    review("run", "check", confirm=stale, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    assert (home / "count").read_text() == "x"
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
    review("run", "broken/review", code=2, error="SCHEDULE_INVALID_RECIPE")
    review("run", task, code=2, error="SCHEDULE_INVALID_INPUT")
    entry = package / "check.sh"
    entry.symlink_to(root / "check facts.sh")
    review("run", task, code=2, error="SCHEDULE_INVALID_INPUT")
    entry.unlink()
    entry.write_text("""set -eu
test "$PWD" != "$TH_WORKSPACE_ROOT"
test "$1" = "--audit"
cat helper >> "$TH_WORKSPACE_ROOT/observed"
""")
    helper = package / "helper"
    helper.write_text("one")
    token = review("run", task)["preview_id"]
    helper.write_text("two")
    review("run", task, confirm=token, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    token = review("run", task)["preview_id"]
    recipe.write_text(recipe.read_text().replace("--audit", "--changed"))
    review("run", task, confirm=token, code=4, error="SCHEDULE_REVIEW_REQUIRED")
    recipe.write_text(recipe.read_text().replace("--changed", "--audit"))
    assert not (root / "observed").exists()
    assert apply("run", task)["outcome"] == "success"
    assert (root / "observed").read_text() == "two"
    assert job("show", task)["approval"] == "none"
    assert apply("remove", task)["removed"] and recipe.is_file()
    assert job("show", task)["source"] == "skill"


def resolution():
    binary = home / ".th/bin/example-command"
    binary.parent.mkdir(exist_ok=True)
    binary.symlink_to("/usr/bin/true")
    apply("add", "example", "--cron", CRON, "--", binary.name)
    unapproved = review("run", "example")["preview_id"]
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
        path.write_text(body + "\n")
        apply("add", name, "--cron", CRON, "--timeout", "1", "--", "sh", path.name)
        token = review("run", name)["preview_id"]
        result = review("run", name, confirm=token, code=1, error=error)
        assert result["outcome"] == outcome and not result["cleanup_incomplete"]
        if name == "failure":
            assert result["exit_code"] == 7
        elif name == "signal":
            assert result["signal"] == 15 and result["exit_code"] is None
        else:
            assert 900 <= result["duration_ms"] < 6000
        retry = review("run", name, confirm=token, code=1, error=error)
        assert retry["run_id"] == result["run_id"]
        assert job("logs", name)["total_items"] == 1
    assert not (root / "leaked").exists()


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
    token = review("run", name)["preview_id"]
    cmd = [CLI, "--json", "schedule", "run", name, "--confirm", token]
    with sp.Popen(cmd, cwd=root, env=env, stdout=sp.PIPE, stderr=sp.PIPE, stdin=sp.DEVNULL) as proc:
        try:
            count = root / f"{name}.count"
            wait_for(count)
            active = job("status", name)["active_run_id"]
            assert active
            if crash:
                proc.kill()
                proc.wait(timeout=5)
                apply("remove", name, code=4, error="SCHEDULE_BUSY")
                assert job("show", name)["active_run_id"] == active
            else:
                apply("remove", name, code=4, error="SCHEDULE_BUSY")
                assert job("show", name)["active_run_id"] == active
            pending = review("run", name, confirm=token, code=5, error="SCHEDULE_OUTCOME_UNKNOWN")
            assert pending["run_id"] == active
        finally:
            (root / f"{name}.finish").touch()
        wait_for(root / f"{name}.done")
        stdout, stderr = proc.communicate(timeout=5)
    if crash:
        review("run", name, confirm=token, code=5, error="SCHEDULE_OUTCOME_UNKNOWN")
        assert job("status", name)["active_run_id"] == active
        assert apply("remove", name)["removed"]
        job("show", name, code=2, error="UNKNOWN_TASK")
        assert job("logs", name, "--run", active)["items"][0]["outcome"] == "unknown"
        review("run", name, confirm=token, code=5, error="SCHEDULE_OUTCOME_UNKNOWN")
    else:
        assert not stderr and proc.returncode == 0 and json.loads(stdout)["data"]["run_id"] == active
        assert review("run", name, confirm=token)["run_id"] == active
    assert count.read_text() == "x"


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
    token = review("run", "logs")["preview_id"]
    moved = initial.parent.rename(home / "detached")
    initial.parent.touch()
    failed_log = review("run", "logs", confirm=token)
    assert failed_log["outcome"] == "success" and failed_log["log_warning"] == "LOG_WRITE_FAILED"
    initial.parent.unlink()
    moved.rename(initial.parent)
    assert review("run", "logs", confirm=token)["run_id"] == failed_log["run_id"]
    assert job("logs", "logs", "--run", failed_log["run_id"])["total_items"] == 0
    for path in (home / ".th").rglob("*"):
        if path.is_file() and not path.is_symlink():
            assert SECRET.encode() not in path.read_bytes()


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    root = home / "workspace with spaces"
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "TMPDIR": str(home),
           "GIT_CONFIG_NOSYSTEM": "1", "GH_TOKEN": SECRET, "LANG": "C", "TH_AUTO_UPDATE": "0"}
    local_id = th("init", root, cwd=home)["local_id"]
    commands()
    personal()
    shared()
    resolution()
    outcomes()
    interrupt(crash=False)
    interrupt(crash=True)
    log_retention()
    assert not (root / "leaked").exists()
    assert not (home / "Library/LaunchAgents").exists()
    assert not (home / ".config/systemd").exists()
