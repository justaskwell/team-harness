"""Offline user Skill entry checks with two independent workspaces and a private terminal."""
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import time
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import schema_check

CLI = Path(sys.argv[1]).resolve()
SKILLS = Path(".agents/skills")


def th(*args, cwd=None, code=0, error=None):
    child = subprocess.run([CLI, *args, "--json"], env=env, cwd=cwd or workspace,
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=10)
    assert child.returncode == code, (args, child.returncode, child.stdout, child.stderr)
    result = json.loads(child.stdout)
    if code == 0:
        assert result["status"] == "ok"
    if not code:
        schema_check.check(args, result["data"])
    if error:
        assert result["code"] == error, result
    return result.get("data")


def terminal(*args, reply=None, code=0):
    reader, writer = pty.openpty()
    with os.fdopen(reader, "rb+", buffering=0) as master, os.fdopen(writer, "rb+", buffering=0) as tty:
        os.set_blocking(reader, False)
        if reply is not None:
            master.write((reply + "\n").encode())
        # Drain while the CLI runs. A multi-Skill report can fill the PTY buffer.
        with subprocess.Popen([CLI, "skill", *args], env=env, cwd=workspace,
                              stdin=tty, stdout=tty, stderr=tty) as child:
            deadline = time.monotonic() + 10
            chunks = []
            while child.poll() is None:
                if time.monotonic() >= deadline:
                    child.kill()
                    raise subprocess.TimeoutExpired(child.args, 10)
                if select.select([reader], [], [], 0.05)[0]:
                    chunks.append(master.read())
            chunks.append(master.read() or b"")
            output = b"".join(chunks).decode()
        assert child.returncode == code, (args, child.returncode, output)
        return output


def package(root, name):
    directory = root / SKILLS / name
    directory.mkdir(parents=True)
    (directory / "SKILL.md").write_text(f"---\nname: {name}\ndescription: Example\n---\n# {name}\n")
    return directory


def selection():
    for action in ("install", "uninstall"):
        operation = f"skill.{action}"
        schema = th("schema", operation)["operations"][0]
        assert schema["authority"] == "local" and schema["effect"] != "inspect"
        flags = {a["flag"] for a in schema["arguments"]}
        assert {"all", "dry-run"} <= flags and ("replace-from" in flags) == (action == "install")
        form = schema["unattended_forms"][0]
        assert set(form["select_one"]) == {"names", "all"} and form["preview"] == "dry-run"
        assert th("status", "--for", operation)["prerequisites_met"]
        assert th("status", "--for", operation, cwd=home)["blockers"][0]["code"] == "WORKSPACE_REQUIRED"
        th("skill", action, "alpha", cwd=home, code=2, error="WORKSPACE_REQUIRED")
        th("skill", action, "alpha", "--all", code=2, error="ARGUMENT_CONFLICT")
        th("skill", action, code=2, error="SKILL_SELECTION_REQUIRED")
        assert json.loads(terminal(action, "--json", code=2))["code"] == "SKILL_SELECTION_REQUIRED"
        assert "SKILL_SELECTION_REQUIRED" in terminal(action, "--non-interactive", code=2)
    for args in [("--all",), ("alpha", "beta")]:
        th("skill", "install", *args, "--replace-from", other, code=2)
    assert "SKILL_SELECTION_REQUIRED" in terminal("install", reply="", code=2)
    assert not any(user.iterdir())
    output = terminal("install", reply="2")
    assert "alpha" in output and "beta" in output
    assert not (user / "alpha").is_symlink() and (user / "beta").samefile(source / "beta")
    assert th("skill", "uninstall", "beta")["changed"] == 1
    terminal("install", reply="all")
    assert th("skill", "uninstall", "--all")["changed"] == 3


def lifecycle():
    alpha = source / "alpha"
    target = user / "alpha"
    before = th("skill", "list")["items"][0]
    assert before["installation"] == "available" and not before["installed"] and not before["conflict"]
    assert before["target"] == str(target) and before["workspace_source"]
    plan = th("skill", "install", "alpha", "--dry-run")
    assert plan["dry_run"] and plan["changed"] == 0 and not user.parent.exists()
    item = plan["items"][0]
    assert item["action"] == "install" and item["name"] == "alpha" and item["current_source"] is None
    assert item["source"] == str(alpha) and item["target"] == str(target)
    result = th("--workspace", workspace, "skill", "install", "alpha", cwd=other)
    assert not result["dry_run"] and result["changed"] == 1
    assert target.is_symlink() and target.samefile(alpha)
    again = th("skill", "install", "alpha")
    assert again["changed"] == 0 and again["items"][0]["action"] == "unchanged"
    installed = th("skill", "search", "alpha")["items"]
    assert len(installed) == 1 and installed[0]["installation"] == "linked" and installed[0]["installed"]
    assert {e["origin"] for e in installed[0]["entries"]} == {"workspace", "user"}
    assert installed[0]["workspace_link"]
    assert th("doctor")["skill_summary"]["workspace_links"] == 1
    assert th("doctor")["skill_summary"]["installed"] == 1
    assert not th("skill", "show", "alpha", cwd=other)["workspace_link"]
    preview = th("skill", "uninstall", "alpha", "--dry-run")
    assert preview["dry_run"] and preview["changed"] == 0 and preview["items"][0]["action"] == "uninstall"
    assert target.is_symlink()
    assert th("skill", "uninstall", "alpha")["changed"] == 1
    assert not target.is_symlink() and (alpha / "SKILL.md").is_file()
    assert th("skill", "uninstall", "alpha")["items"][0]["action"] == "unchanged"


def conflicts():
    old = package(other, "beta")
    target = user / "beta"
    # Different workspaces share one set of user entries.
    guard = os.open(home, os.O_RDONLY)
    try:
        fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
        th("skill", "install", "beta", cwd=other, code=4, error="BUSY")
        assert not target.is_symlink()
    finally:
        os.close(guard)
    assert th("skill", "install", "beta", cwd=other)["changed"] == 1
    same = th("skill", "install", "beta", code=4, error="SKILL_CONFLICT")
    assert same["items"][0]["comparison"]["identical"] is True and target.samefile(old)
    (old / "notes").write_text("private")
    (source / "beta" / "reference").write_text("new")
    (old / "SKILL.md").write_text((old / "SKILL.md").read_text() + "Local changes\n")
    broken = user / "missing"
    broken.symlink_to(other / SKILLS / "missing")
    report = th("doctor")
    assert {w["code"] for w in report["warnings"]} == {"BROKEN_LINK", "DUPLICATE_SKILL"}
    summary = report["skill_summary"]
    assert summary["conflicts"] == summary["broken_links"] == 1 and summary["sources"] == 4
    rows = {row["source"]: row for row in th("skill", "list")["items"]}
    candidate = rows[str(source / "beta")]
    assert candidate["installation"] == "conflict" and candidate["conflict"] and not candidate["installed"]
    assert rows[str(old)]["installation"] == "linked" and rows[str(old)]["installed"]
    for flags in [("--dry-run",), ()]:
        result = th("skill", "install", "--all", *flags, code=4, error="SKILL_CONFLICT")
        conflict = next(i for i in result["items"] if i["name"] == "beta")
        assert result["changed"] == 0 and conflict["action"] == "conflict"
        assert conflict["current_source"] == str(old) and not (user / "alpha").is_symlink()
    th("skill", "install", "alpha")
    th("skill", "uninstall", "alpha", "beta", code=4, error="SKILL_CONFLICT")
    assert (user / "alpha").is_symlink() and target.samefile(old)
    # A removed workspace package leaves a dangling entry, still owned by this workspace.
    (source / "alpha").rename(workspace / "saved")
    assert th("skill", "uninstall", "--all")["changed"] == 1
    assert not (user / "alpha").is_symlink() and target.samefile(old) and broken.is_symlink()
    (workspace / "saved").rename(source / "alpha")

    replace = ("skill", "install", "beta", "--replace-from", old)
    plan = th(*replace, "--dry-run")["items"][0]
    assert plan["action"] == "replace" and target.samefile(old)
    comparison = plan["comparison"]
    assert comparison["identical"] is False and comparison["modified"] == ["SKILL.md"]
    assert comparison["only_current"] == ["notes"] and comparison["only_workspace"] == ["reference"]
    # The reviewed source may no longer own this entry by the time a caller acts.
    saved = old.rename(other / "removed")
    missing = th(*replace, code=4, error="SKILL_CONFLICT")
    assert target.is_symlink() and missing["items"][0]["comparison"]["identical"] is None
    saved.rename(old)
    target.unlink()
    alias = home / "alias"
    alias.symlink_to(old)
    target.symlink_to(alias)
    th(*replace, code=4, error="SKILL_CONFLICT")
    assert os.readlink(target) == str(alias)
    target.unlink()
    target.symlink_to(os.path.relpath(old, user))
    assert th(*replace)["changed"] == 1 and target.samefile(source / "beta")
    assert (old / "notes").read_text() == "private"
    assert th("skill", "uninstall", "--all")["changed"] == 1


def unsafe_paths():
    target = user / "alpha"
    target.write_text("keep")
    th("skill", "install", "alpha", code=4, error="SKILL_CONFLICT")
    th("skill", "uninstall", "alpha", code=4, error="SKILL_CONFLICT")
    assert target.read_text() == "keep"
    target.unlink()
    package(home, "alpha")
    assert th("skill", "show", "alpha", "--source", target)["installation"] == "user"
    th("skill", "install", "alpha", "--replace-from", target, code=4, error="SKILL_CONFLICT")
    th("skill", "uninstall", "alpha", code=4, error="SKILL_CONFLICT")
    assert not target.is_symlink() and (target / "SKILL.md").is_file()
    package(workspace, "wrong").rename(source / "mismatch")
    (package(workspace, "redirect") / "notes").symlink_to(target)
    for name in ("../alpha", "missing", "mismatch", "redirect"):
        th("skill", "install", "beta", name, code=2, error="INVALID_SKILL")
    assert not (user / "beta").is_symlink()
    package(workspace, "th")
    assert not th("skill","show","th")["workspace_source"]
    assert any(w["code"] == "SKILL_NOT_LINKABLE" for w in th("doctor")["warnings"])
    official = package(other, "th")
    (user / "th").symlink_to(official)
    th("skill", "install", "th", "--replace-from", official, code=4, error="SKILL_CONFLICT")
    th("skill", "uninstall", "th", code=4, error="SKILL_CONFLICT")
    assert (user / "th").samefile(official)
    # A redirection of the whole user Skill directory must not move writes into another workspace.
    user.rename(home / "originals")
    user.symlink_to(other / SKILLS)
    th("skill", "install", "alpha", code=4, error="SKILL_CONFLICT")
    assert not (other / SKILLS / "alpha").is_symlink()


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    (home / ".gitconfig").write_text("[user]\nname = Skill Fixture\nemail = skill@example.invalid\n")
    env = {"HOME": str(home), "PATH": os.defpath, "GIT_CONFIG_NOSYSTEM": "1", "TH_AUTO_UPDATE": "0"}
    workspace, other = home / "my workspace", home / "other"
    user, source = home / SKILLS, workspace / SKILLS
    for root in (workspace, other):
        th("init", root, cwd=home)
    session = home / ".th/credentials/local.json"
    session.parent.mkdir(parents=True)
    session.write_text("preserve")
    for name in ("alpha", "beta"):
        package(workspace, name)
    preserved = [session, home / ".th/config.json", home / ".th/workspaces/index.json", workspace / ".git/index",
                 workspace / ".git/refs/heads/main", source / "alpha/SKILL.md", source / "beta/SKILL.md"]
    before = {path: path.read_bytes() for path in preserved}
    lifecycle()
    selection()
    conflicts()
    unsafe_paths()
    assert all(path.read_bytes() == content for path, content in before.items())
