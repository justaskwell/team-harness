"""Local schedules in an isolated HOME. Never register a native timer."""
import hashlib
import json
import os
from pathlib import Path
import pty
import select
import shutil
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
    # Exercise an actual tty prompt without a human, network or installed timer.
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
        if name in ("run", "enable"):
            assert "TH_RUN_ID" in schema["child_environment"]
            assert "TH_RUN_ID" in invoke(CLI, "schedule", name, "--help")
        needs = th("status", "--for", schema["id"], cwd=home)
        assert needs["blockers"][0]["code"] == "WORKSPACE_REQUIRED"
        ready = th("status", "--for", schema["id"])
        if name != "enable":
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
    can_enable = th("status", "--for", "schedule.enable")["prerequisites_met"]
    if can_enable:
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
    if can_enable:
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
    assert report["available"] or report["error"]["code"] == "SCHEDULE_UNAVAILABLE"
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
        record = dict(local_id=local_id, task=task, run_id=str(uuid.uuid4()), outcome=outcome)
        file = directory / f"{1600000000000000+n}-{uuid.uuid4()}.json"
        file.write_text(json.dumps(record))
    for field in ("task", "local_id"):
        forged = {**record, field: "other", "outcome": "failed", "summary": SECRET}
        (directory / f"1600000000000010-{uuid.uuid4()}.json").write_text(json.dumps(forged))
    state = snapshot()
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
                apply("remove", name, code=4, error="SCHEDULE_BUSY")
                assert job("show", name)["active_run_id"] == active
            else:
                apply("remove", name, code=4, error="SCHEDULE_BUSY")
                assert job("show", name)["active_run_id"] == active
            job("run", "--confirm", token, code=4)
            assert job("status", name)["active_run_id"] == active
        finally:
            (root / f"{name}.finish").touch()
        wait_for(root / f"{name}.done")
        stdout, stderr = proc.communicate(timeout=5)
    if crash:
        job("run", "--confirm", token, code=4)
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


def scheduled_update(name, revision):
    # Only a matching worker may switch versions. Supply a local candidate
    # and a fresh check stamp so the fixture never contacts a release host.
    test_home = home / "upgrade"
    install = test_home / ".th"
    shutil.copytree(home / ".th/schedules", install / "schedules")
    version = invoke(CLI, "--version").split()[1]
    active = Path("releases") / version
    (install / active).mkdir(parents=True)
    shutil.copy2(CLI, install / active / "th")
    (install / "current").symlink_to(active)
    client = install / "bin/th"
    client.parent.mkdir(exist_ok=True)
    client.symlink_to("../current/th")
    (install / "last-check").touch()
    candidate = install / "releases/99.0.0"
    (candidate / "skills/th").mkdir(parents=True)
    (candidate / "VERSION").write_text("99.0.0")
    (candidate / "skills/th/SKILL.md").write_text("test")
    (candidate / "th").write_text(
        '#!/bin/sh\nif [ "$1" = --version ]; then echo "th 99.0.0"; exit 0; fi\n'
        'echo "$@" > "$HOME/resumed"\n')
    (candidate / "th").chmod(0o700)
    manifest = "".join(f"{hashlib.sha256((candidate / f).read_bytes()).hexdigest()}  {f}\n"
                       for f in ["th", "VERSION", "skills/th/SKILL.md"])
    (install / "pending").symlink_to("releases/99.0.0")
    args = ["__schedule-worker", local_id, name, revision]
    clean = {k: v for k, v in env.items() if k != "TH_AUTO_UPDATE"}

    def launch(argv, **extra):
        return sp.run([client, *argv], cwd=root, env={**clean, "HOME": str(test_home), **extra},
                      stdin=sp.DEVNULL, timeout=15).returncode

    assert launch(args) != 0 and "Activation failed" in (install / "update.log").read_text()
    (candidate / "manifest").write_text(manifest)
    assert launch(["__schedule-exec"]) == 125
    assert launch([*args[:-1], str(uuid.uuid4())]) != 0
    assert launch(args, TH_AUTO_UPDATE="0") != 0
    assert launch(args, CI="1") != 0
    assert os.readlink(install / "current") == str(active)
    assert launch(args) == 0
    assert (test_home / "resumed").read_text().strip() == " ".join(args)
    assert os.readlink(install / "current") == "releases/99.0.0"


def existing_grant():
    # Construct the v0.2.0 grant independently of the current review ID.
    # A missing timer must not be installed by inspection or a one-time review.
    name = "existing"
    task = dict(name=name, description="Personal task existing", cron=CRON,
                timeout=300, run=["true"])
    binding = json.loads((root / ".git/th/workspace.json").read_text())
    plan = review("add", name, "--cron", CRON, "--", "true")
    inputs = plan["plan"]["inputs"]

    def digest(value):
        return hashlib.sha256(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()

    fingerprint = digest([dict(sorted(binding.items())), None, task, inputs])
    grant = dict(fingerprint=fingerprint, activated="2026-12-01T00:00:00Z", cron=CRON)
    original = json.dumps(dict(name=name, revision=str(uuid.uuid4()), personal=task,
                               cron=None, timeout=None, grant=grant, timer_pending=False))
    path = home / ".th/schedules" / local_id / f"{digest(name)}.json"
    path.write_text(original)
    path.chmod(0o600)
    status = job("show", name)
    assert status["enabled"] and status["approval"] == "current", status
    assert status["timer_state"] == "missing"
    assert review("run", name)["plan"]["previously_approved"] == fingerprint
    assert path.read_text() == original
    scheduled_update(name, json.loads(original)["revision"])
    grant["fingerprint"] = "0" * 64
    path.write_text(json.dumps({**json.loads(original), "grant": grant}))
    status = job("status", name)
    assert status["approval"] == "stale"
    blocker = next(x for x in status["blockers"] if x["code"] == "SCHEDULE_REVIEW_REQUIRED")
    assert blocker["next_command"] == ["th", "--workspace", str(root), "schedule", "enable", name]
    assert f"schedule enable {name}" in invoke(CLI, "schedule", "status", name)
    path.write_text(original)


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


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    root = home / "workspace with spaces"
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home), "TMPDIR": str(home),
           "GIT_CONFIG_NOSYSTEM": "1", "GH_TOKEN": SECRET, "LANG": "C", "TH_AUTO_UPDATE": "0",
           "TH_RUN_ID": "ignore-inherited-id"}
    (home / ".gitconfig").write_text("[user]\n\tname = Test\n\temail = test@example.invalid\n")
    local_id = th("init", root, cwd=home)["local_id"]
    commands()
    personal()
    shared()
    resolution()
    outcomes()
    interrupt(crash=False)
    interrupt(crash=True)
    failed_logs()
    existing_grant()
    findings_reports()
    log_retention()
    assert not (root / "leaked").exists()
    assert not (home / "Library/LaunchAgents").exists()
    assert not (home / ".config/systemd").exists()
