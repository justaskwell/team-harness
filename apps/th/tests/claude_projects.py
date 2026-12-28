"""Inspect project declarations only. No desktop, CLI login or shared code runs."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

CLI = Path(sys.argv[1]).resolve()
PRIVATE = "private-fixture-content"
SKILLS = Path(".claude/skills")


def snapshot():
    return {p: (s.st_ino, s.st_size, s.st_mtime_ns) for p in home.rglob("*") for s in [p.lstat()]}


def th(*args, cwd=None, error=None, config=None):
    env = dict(HOME=str(home), PATH="/usr/bin:/bin:/usr/sbin:/sbin", GIT_CONFIG_NOSYSTEM="1",
               TH_AUTO_UPDATE="0", TH_TEST_MANAGER="/usr/bin/false")
    if config:
        env["CLAUDE_CONFIG_DIR"] = str(config)
    before = snapshot()
    child = subprocess.run([CLI, *args, "--json"], cwd=cwd or here, env=env,
                           stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=12)
    assert PRIVATE not in child.stdout + child.stderr
    assert child.returncode == (2 if error else 0), (args, child.stdout, child.stderr)
    result = json.loads(child.stdout)
    if error:
        assert result["code"] == error
    if args[0] != "init":
        assert snapshot() == before
    return result["data"]


def package(root, name, description="example", skills=SKILLS):
    source = root / skills / name
    source.mkdir(parents=True)
    (source / "SKILL.md").write_text(
        f"---\nname: {name}\ndescription: {description}\n---\nSee `scripts/check.py`\n")
    return source


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    base = home / "workspace"
    # With no repository, the starting directory is the only Claude project.
    outside = home / "parent"
    loose = outside / "standalone"
    package(outside, "out-of-scope", PRIVATE)
    direct = package(loose, "portable", skills=Path(".agents/skills"))
    (loose / ".claude").mkdir()
    (loose / SKILLS).symlink_to(direct.parent)
    data = th("doctor", cwd=loose)
    row, = data["skills"]
    assert row["source"] == str(direct) and not row["conflict"] and len(row["entries"]) == 2
    assert data["project_entries"] == [dict(path=str(loose / SKILLS), origin="project", status="link")]
    th("init", base, cwd=home)
    repo = base / "repositories/org/example"
    task = repo / ".worktrees/fix"
    here = task / "src"
    here.mkdir(parents=True)
    (repo / ".git").mkdir()
    (task / ".git").write_text("gitdir: ../../.git/worktrees/fix\n")
    (repo / "CLAUDE.md").write_text(PRIVATE)
    package(repo, "main-only", PRIVATE)
    personal = package(home, "personal", PRIVATE)
    project = package(task, "peer")
    (project / "scripts").mkdir()
    check = project / "scripts/check.py"
    check.write_text("#!/bin/sh\ntouch \"$HOME/ran\"\n")
    check.chmod(0o700)
    (task / "CLAUDE.md").write_text(PRIVATE)
    (task / ".claude/CLAUDE.md").write_text(PRIVATE)
    (here / "CLAUDE.md").symlink_to(task / "CLAUDE.md")
    standard = package(task, "same", skills=Path(".agents/skills"))
    (task / SKILLS / "same").symlink_to(standard)
    only = package(base, "local-only")
    (only / "schedules.yaml").write_text("invalid declaration")
    with (only / "SKILL.md").open("a") as guide:
        guide.write("[Shared](../../../README.md)\n")
    data = th("doctor")
    entries = {Path(r["path"]): (r["origin"], r["status"]) for r in data["project_entries"]}
    assert entries[task / "CLAUDE.md"] == entries[task / ".claude/CLAUDE.md"] == ("project", "file")
    assert entries[here / "CLAUDE.md"] == ("project", "link")
    assert entries[task / SKILLS] == ("project", "directory")
    assert entries[base / SKILLS] == ("workspace", "directory")
    assert repo / "CLAUDE.md" not in entries and repo / SKILLS not in entries
    assert any(r["path"] == str(home / SKILLS) for r in data["agent_entries"])
    row, = th("doctor", "--skill", "same")["skills"]
    assert not row["conflict"] and len(row["entries"]) == 2 and row["source"] == str(standard)
    result = th("doctor", "--skill", "local-only")
    assert result["schedule"]["declaration"] == "none"
    row, = result["skills"]
    assert not row["workspace_source"] and row["installation"] == "local"
    assert row["readiness"]["status"] == "blocked"
    assert {r["path"]: r["status"] for r in row["readiness"]["references"]} == {
        ".claude/skills/local-only/scripts/check.py": "missing", "README.md": "unverified"}
    row, = th("doctor", "--skill", "peer")["skills"]
    assert row["guide"] == str(project / "SKILL.md")
    assert row["readiness"]["check"] == dict(executed=False, status="available", path="scripts/check.py")
    assert row["readiness"]["references"] == [
        dict(path=".claude/skills/peer/scripts/check.py", scope="package", status="present")]
    found, = th("skill", "search", "peer")["items"]
    assert found["source"] == str(project)
    other = package(base, "peer", "second copy", Path(".agents/skills"))
    rows = th("doctor", "--skill", "peer")["skills"]
    assert len(rows) == 2 and all("source_conflict" in r["readiness"]["issues"] for r in rows)
    candidates = th("skill", "show", "peer", error="SKILL_SOURCE_REQUIRED")["candidates"]
    assert {r["source"] for r in candidates} == {str(project), str(other)}
    for source in (other, project):
        selected = th("skill", "show", "peer", "--source", source)
        assert selected["content"] == (source / "SKILL.md").read_text()

    # Directory and package aliases must never add a new external discovery root.
    (here / ".claude").symlink_to(home / ".claude")
    (task / SKILLS / "outside").symlink_to(personal)
    (task / SKILLS / "wrong-tree").symlink_to(repo / SKILLS / "main-only")
    nested = here / "nested"
    (nested / ".claude").mkdir(parents=True)
    (nested / SKILLS).symlink_to(home / SKILLS)
    assert not th("doctor", "--skill", "personal", cwd=nested)["skills"]
    assert not th("doctor", "--skill", "main-only", cwd=nested)["skills"]
    assert not th("skill", "search", "personal", cwd=nested)["items"]
    # An explicit user configuration may live in the checkout. Only expose metadata.
    config = task / ".claude"
    package(task, "profile-only", PRIVATE)
    report = th("doctor", config=config)
    assert any(r["path"] == str(config / "skills") for r in report["agent_entries"])
    assert not th("doctor", "--skill", "profile-only", config=config)["skills"]

    # Project .agents aliases cannot make a private Claude profile a source.
    custom = home / "custom-profile"
    custom.symlink_to(config)
    for case, profile, secret in (("default", None, personal),
                                  ("custom", custom, config / "skills/profile-only"),
                                  ("override", custom, personal)):
        checkout = home / case
        entries = checkout / ".agents/skills"
        entries.mkdir(parents=True)
        (entries / "alias").symlink_to(secret)
        assert not th("doctor", cwd=checkout, config=profile)["skills"]
        assert not th("skill", "search", secret.name, cwd=checkout, config=profile)["items"]
        th("skill", "show", secret.name, cwd=checkout, config=profile, error="SKILL_SOURCE_REQUIRED")

        # Block enumeration itself, including a link at the parent level.
        for linked, target in (("skills", secret.parent), ("parent", secret.parent.parent)):
            folder = checkout / linked
            alias = folder / (".agents/skills" if linked == "skills" else ".agents")
            alias.parent.mkdir(parents=True)
            alias.symlink_to(target)
            result = th("doctor", cwd=folder, config=profile)
            assert not result["skills"] and secret.name not in json.dumps(result["warnings"])
            assert dict(path=str(folder / ".agents/skills"), code="UNREADABLE_DIRECTORY") in result["warnings"]

    # An explicit user-managed .agents entry remains independently discoverable.
    opted_in = package(home, "opted-in")
    user_alias = home / ".agents/skills/opted-in"
    user_alias.parent.mkdir(parents=True, exist_ok=True)
    user_alias.symlink_to(opted_in)
    (entries / "second-alias").symlink_to(opted_in)
    row, = th("doctor", "--skill", "opted-in", cwd=checkout, config=custom)["skills"]
    assert row["installed"] and row["entries"] == [dict(path=str(user_alias), origin="user")]
