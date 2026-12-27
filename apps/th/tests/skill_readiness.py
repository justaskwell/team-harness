"""Offline doctor checks in a disposable home, without running any shared code."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import schema_check

CLI = Path(sys.argv[1]).resolve()
SKILLS = Path(".agents/skills")
PRIVATE = "private-readiness-marker"
TRAP = "#!/usr/bin/env python3\nfrom pathlib import Path\n(Path.home() / 'ran').touch()\n"


def snapshot():
    return {p: (s.st_ino, s.st_mode, s.st_size, s.st_mtime_ns)
            for p in home.rglob("*") for s in [p.lstat()]}


def run(*args, cwd=None):
    child = subprocess.run([CLI, *args], cwd=cwd or workspace, stdin=subprocess.DEVNULL,
                           text=True, capture_output=True, timeout=12)
    assert PRIVATE not in child.stdout + child.stderr
    assert not (home / "ran").exists(), "doctor ran a fixture executable"
    assert child.returncode == 0, (args, child.returncode, child.stderr)
    return child.stdout


def doctor(name=None, *, cwd=None, human=False):
    args = ["doctor"] if name is None else ["doctor", "--skill", name]
    before = snapshot()
    output = run(*args, "--non-interactive" if human else "--json", cwd=cwd)
    assert snapshot() == before, "doctor changed local state"
    if human:
        return output
    result = json.loads(output)
    assert result["status"] == "ok"
    schema_check.check(args, result["data"])
    return result["data"]


def package(root, name, body="", metadata=""):
    folder = root / SKILLS / name
    folder.mkdir(parents=True)
    if metadata:
        metadata = f"metadata:\n  {metadata}\n"
    (folder / "SKILL.md").write_text(
        f"---\nname: {name}\ndescription: Offline example\n{metadata}---\n{body}\n")
    return folder


def executable(path):
    path.write_text(TRAP)
    path.chmod(0o700)


def without_workspace():
    package(home, "personal", """[Section](#example) [Contact](mailto:local@example.invalid)
```md
[Example](references/not-a-dependency.md)
```
""")
    result = doctor("personal", cwd=home)
    assert result["schedule"]["declaration"] == "no_workspace"
    assert result["workspace"] is None and "secret_requirements" not in result
    row, = result["skills"]
    state = row["readiness"]
    assert state["status"] == "unverified"
    assert state["check"] == dict(status="not_found", path=None, executed=False)
    assert state["references"] == state["tools"] == []
    assert not (home / ".th").exists()


def project_entries():
    # A fresh conversation may start in a task worktree and have no host-specific
    # instructions, links or chat history. Exercise both the folder and CLI routes.
    guide = workspace / "AGENTS.md"
    original = guide.read_text()
    assert "AGENTS.md" in (workspace / "README.md").read_text()
    assert "th skill search" in original and "docs/<project>/" in original
    assert not (workspace / "GEMINI.md").exists()
    # Inspection never launches either desktop or a related CLI.
    for binary in ("codex", "gemini", "agy"):
        executable(tools / binary)
    repo = workspace / "repositories/example/site"
    project = repo / ".worktrees/change"
    here = project / "src"
    here.mkdir(parents=True)
    (repo / ".git").mkdir()
    (repo / "GEMINI.md").write_text(PRIVATE)
    (project / ".git").write_text("gitdir: ../.git/worktrees/change\n")
    (project / "README.md").write_text(PRIVATE)
    (project / "GEMINI.md").write_text(PRIVATE)
    (project / "AGENTS.override.md").write_text(PRIVATE)
    (project / "AGENTS.md").write_text(PRIVATE)
    (project / "docs").symlink_to(home / PRIVATE)
    (here / "GEMINI.md").symlink_to(project / "GEMINI.md")
    (workspace / "GEMINI.md").write_text(PRIVATE)
    # A customized older workspace keeps its own guidance intact.
    guide.write_text(PRIVATE)
    try:
        result = doctor(cwd=here)
        observed = {Path(row["path"]): (row["origin"], row["status"])
                    for row in result["project_entries"]}
        assert observed == {
            here / "GEMINI.md": ("project", "link"),
            project / "GEMINI.md": ("project", "file"),
            project / "AGENTS.override.md": ("project", "file"),
            project / "AGENTS.md": ("project", "file"),
            project / "README.md": ("project", "file"),
            project / "docs": ("project", "link"),
            workspace / "GEMINI.md": ("workspace", "file"),
            guide: ("workspace", "file"),
            workspace / "README.md": ("workspace", "file"),
            workspace / "repositories.yaml": ("workspace", "file"),
            workspace / "docs": ("workspace", "directory"),
        }, observed
        assert result["instructions"] == [str(project / "AGENTS.override.md"), str(guide)]
        text = doctor(cwd=here, human=True)
        assert str(project / "GEMINI.md") in text and str(guide) in text
        root_entries = doctor()["project_entries"]
        assert all(e["origin"] == "workspace" for e in root_entries)
        explicit = json.loads(run("--workspace", workspace, "doctor", "--json", cwd=home))
        assert explicit["data"]["project_entries"] == root_entries
        name = "check-release-notes"
        source = workspace / SKILLS / name
        selected, = doctor(name, cwd=here)["skills"]
        assert selected["guide"] == str(source / "SKILL.md")
        assert selected["workspace_source"] and not selected["installed"]
        readiness = selected["readiness"]
        assert any(r["path"].endswith("/check.py") and r["status"] == "present"
                   for r in readiness["references"])
        assert [tool["name"] for tool in readiness["tools"]] == ["python3"]
        assert not readiness["check"]["executed"]
        found, = json.loads(run("skill", "search", "release", "--json", cwd=here))["data"]["items"]
        assert found["source"] == str(source)
        assert selected["guide"] in doctor(name, cwd=here, human=True)
        result = json.loads(run("skill", "show", name, "--source", source, "--json", cwd=here))
        assert result["data"]["content"] == Path(selected["guide"]).read_text()
        assert guide.read_text() == PRIVATE
    finally:
        guide.write_text(original)


def sources():
    folder = package(workspace, "demo", """[Input](references/guide.md#details)
See `assets/template.txt` and `scripts/check.py`. [Template](assets/template.txt)
[Translated](references/guide%20fr.md)
[Shared helper](../../../scripts/helper.py) and [peer](../other/SKILL.md)
""", "th-tools: 'fixture-tool absent-tool'")
    (folder / "scripts").mkdir()
    executable(folder / "scripts/check.py")
    (folder / "references").mkdir()
    (folder / "references/guide.md").write_text(PRIVATE)
    (folder / "references/guide fr.md").touch()
    # A workspace cannot supply a tool by placing it on a relative PATH entry.
    (workspace / "relative-bin").mkdir()
    executable(workspace / "relative-bin/absent-tool")
    (workspace / "scripts").mkdir()
    executable(workspace / "scripts/helper.py")
    package(workspace, "other")
    # A direct user link to the same package adds an entry, not another source.
    (home / SKILLS / "demo").symlink_to(folder)
    result = doctor("demo")
    assert result["schedule"]["declaration"] == "none"
    row, = result["skills"]
    assert row["workspace_link"] and row["workspace_source"] and not row["conflict"]
    assert {x["origin"] for x in row["entries"]} == {"workspace", "user"}
    state = row["readiness"]
    assert state["status"] == "blocked"
    assert state["check"] == dict(status="available", path="scripts/check.py", executed=False)
    assert {t["name"]: t["status"] for t in state["tools"]} == {
        "fixture-tool": "present", "absent-tool": "missing"}
    assert not any(w["code"] == "SKILL_NOT_FOUND" for w in result["warnings"])
    # The first name resolves on PATH. Neither name has a Skill source.
    for name in ("fixture-tool", "absent-tool"):
        result = doctor(name)
        assert not result["skills"]
        warning, = [w for w in result["warnings"] if w["code"] == "SKILL_NOT_FOUND"]
        assert warning["name"] == name
        message = warning.get("message", "")
        assert "Skill" in message and "PATH" in message and "th skill list" in message
        assert message in doctor(name, human=True)

    refs = {r["path"]: (r["scope"], r["status"]) for r in state["references"]}
    assert refs[".agents/skills/demo/references/guide.md"] == ("package", "present")
    assert refs[".agents/skills/demo/references/guide fr.md"] == ("package", "present")
    assert refs[".agents/skills/demo/assets/template.txt"] == ("package", "missing")
    assert len(refs) == len(state["references"])
    assert refs["scripts/helper.py"] == ("workspace", "present")
    assert refs[".agents/skills/other/SKILL.md"] == ("workspace", "present")
    full = doctor()
    batch, = [item for item in full["skills"] if item["name"] == "demo"]
    assert batch["readiness"] == state
    summary = full["skill_summary"]
    assert summary["blocked"] == 1
    assert summary["blocked"] + summary["unverified"] == summary["sources"] == len(full["skills"])
    text = doctor("demo", human=True)
    for expected in ("demo", "blocked", "not run", "scripts/check.py", "assets/template.txt",
                     "absent-tool"):
        assert expected in text, (expected, text)
    executable(tools / "absent-tool")
    assert doctor("demo")["skills"][0]["readiness"]["status"] == "blocked"
    (folder / "assets").mkdir()
    (folder / "assets/template.txt").touch()
    assert doctor("demo")["skills"][0]["readiness"]["status"] == "unverified"
    (tools / "absent-tool").chmod(0o600)
    assert doctor("demo")["skills"][0]["readiness"]["status"] == "blocked"
    (tools / "absent-tool").chmod(0o700)
    assert "unverified" in doctor("demo", human=True)

    # Same name, different source. Each check belongs only to its own package.
    personal = package(home, "other")
    executable(personal / "check.py")
    duplicate = doctor("other")
    assert any(w["code"] == "DUPLICATE_SKILL" for w in duplicate["warnings"])
    by_source = {r["source"]: r["readiness"] for r in duplicate["skills"]}
    assert by_source[str(personal)]["check"]["path"] == "check.py"
    assert by_source[str(workspace / SKILLS / "other")]["check"]["status"] == "not_found"
    assert all(s["status"] == "blocked" for s in by_source.values())


def declarations():
    # A helper can be loaded at runtime without appearing in a Markdown link.
    data = "th-files: '../../../scripts/helper.py scripts/data.json'"
    package(workspace, "requirements", metadata=data)
    state = doctor("requirements")["skills"][0]["readiness"]
    assert state["status"] == "blocked"
    assert {r["path"]: r["status"] for r in state["references"]} == {
        "scripts/helper.py": "present", ".agents/skills/requirements/scripts/data.json": "missing"}
    # An unrelated installation must not borrow the active checkout's helper.
    package(home, "outside", metadata="th-files: '../../../scripts/helper.py'")
    row, = doctor("outside")["skills"]
    ref, = row["readiness"]["references"]
    assert ref["scope"] == "workspace" and ref["status"] == "unverified"

    package(workspace, "invalid", metadata=f"th-tools: '/{PRIVATE}'\n  th-files: [bad]")
    state = doctor("invalid")["skills"][0]["readiness"]
    assert {"invalid_tool", "invalid_declaration"} <= set(state["issues"])
    assert not state["tools"]
    package(workspace, "mixed", metadata=f"th-tools: '/{PRIVATE} missing-sibling'")
    mixed = doctor("mixed")["skills"][0]["readiness"]
    assert mixed["tools"] == [dict(name="missing-sibling", status="missing")]
    assert mixed["status"] == "blocked"
    package(workspace, "repeat", metadata="th-files: '" + "a " * 130 + "b'")
    assert len(doctor("repeat")["skills"][0]["readiness"]["references"]) == 2
    paths = " ".join(f"file-{n}" for n in range(150))
    package(workspace, "bounded", metadata=f"th-files: '{paths}'")
    state = doctor("bounded")["skills"][0]["readiness"]
    assert "limit_reached" in state["issues"] and len(state["references"]) == 128


def scheduled_check():
    folder = package(workspace, "daily")
    executable(folder / "check.py")
    (folder / "schedules.yaml").write_text("""version: 1
schedules:
  - name: verify
    description: Check local files
    cron: "0 7 * * *"
    run: ["python3", "check.py"]
""")
    data = doctor("daily")
    task, = data["schedule"]["tasks"]
    assert task["task"] == "daily/verify" and not task["enabled"] and task["last_run"] is None
    assert data["skills"][0]["readiness"]["check"] == dict(
        status="available", path="check.py", executed=False)


def guarded_paths():
    for name, pointer in (("nested", False), ("pointer", True)):
        folder = workspace / "tools" / name
        folder.mkdir(parents=True)
        if pointer:
            (folder / ".git").write_text("gitdir: ../example")
        else:
            (folder / ".git").mkdir()
        (folder / "hidden.txt").touch()
    folder = package(workspace, "guarded", """[Nested](../../../tools/nested/hidden.txt)
[Pointer](../../../tools/pointer/hidden.txt)
[Ambiguous](assets/link/../guide.md)
[Outside](../../../scripts/helper.py)
""")
    (folder / "assets").mkdir()
    (folder / "assets/guide.md").touch()
    (folder / "assets/link").symlink_to(home)
    (folder / "scripts/check.py").mkdir(parents=True)
    executable(folder / "check.py")
    state = doctor("guarded")["skills"][0]["readiness"]
    refs = {r["path"]: r["status"] for r in state["references"]}
    assert refs == {"tools/nested/hidden.txt": "unverified", "tools/pointer/hidden.txt": "unverified",
                    None: "unverified", "scripts/helper.py": "present"}, refs
    assert state["check"] == dict(path="check.py", status="available", executed=False)


def untrusted_paths():
    outside = home / PRIVATE
    outside.mkdir()
    executable(outside / "probe.py")
    (workspace / ".local").mkdir(exist_ok=True)
    # Missing references must be distinguished from targets outside the read boundary.
    os.mkfifo(workspace / ".local" / PRIVATE)
    folder = package(workspace, "unsafe", f"""[Report](../../../.local/{PRIVATE})
[Absolute]({outside}/probe.py) [Escape](../../../../{PRIVATE}/probe.py)
[Encoded](%2E%2E/%2E%2E/%2E%2E/.local/{PRIVATE})
[Secret](https://example.invalid/?token={PRIVATE})
[Redirect](assets/probe.py) [Check](scripts/check.py)
""")
    (folder / "scripts").mkdir()
    (folder / "scripts/check.py").symlink_to(outside / "probe.py")
    (folder / "assets").symlink_to(outside)
    state = doctor("unsafe")["skills"][0]["readiness"]
    assert state["check"]["status"] == "unverified" and not state["check"]["executed"]
    assert any(r["scope"] == "external" and r["path"] is None for r in state["references"])
    assert all(r["status"] == "unverified" for r in state["references"])
    doctor("unsafe", human=True)
    # Even an apparently valid header must not be loaded through an inner symlink.
    trap = workspace / SKILLS / "redirect"
    trap.mkdir()
    (outside / "guide").write_text(f"---\nname: redirect\ndescription: {PRIVATE}\n---\n")
    (trap / "SKILL.md").symlink_to(outside / "guide")
    special = home / SKILLS / "th"
    special.mkdir()
    (outside / "hidden").write_text("---\nname: th\ndescription: Hidden\nmetadata:\n  cli-version: 3.2.1\n---\n")
    (special / "SKILL.md").symlink_to(outside / "hidden")
    assert doctor()["guidance"]["declared_version"] is None
    assert not doctor("th")["skills"]
    result = doctor("redirect")
    assert not result["skills"]
    assert any(w["code"] == "INVALID_SKILL" for w in result["warnings"])


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    workspace = home / "team workspace"
    tools = home / "bin"
    tools.mkdir()
    executable(tools / "fixture-tool")
    os.environ.clear()
    os.environ.update(HOME=str(home), PATH=f"relative-bin::{tools}:/usr/bin:/bin:/usr/sbin:/sbin",
                      GIT_CONFIG_NOSYSTEM="1", TH_AUTO_UPDATE="0", TH_TEST_MANAGER="/usr/bin/false")
    without_workspace()
    run("init", workspace, "--json", cwd=home)
    project_entries()
    sources()
    declarations()
    scheduled_check()
    guarded_paths()
    untrusted_paths()
    # Link contents need not be valid UTF-8, even on volumes that reject invalid filenames.
    try:
        os.symlink(b"invalid-\xff", os.fsencode(home / SKILLS / "bad-bytes"))
    except OSError:
        pass
    else:
        assert not doctor("bad-bytes")["skills"]
        assert doctor("demo")["skills"]
