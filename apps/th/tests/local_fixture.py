"""Black-box local CLI and installer tests. No external network or real home."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
from package_cli import package

CLI = Path(sys.argv[1]).resolve()
SCRIPTS = ROOT / "skills/th/scripts"


def run(*args, code=0, cwd=None, **env):
    child = subprocess.run(args, cwd=cwd or home, env={**base, **env}, stdin=subprocess.DEVNULL,
                           text=True, capture_output=True, timeout=45)
    assert child.returncode == code, (args, child.returncode, child.stderr, child.stdout[:400])
    return child.stdout


def th(*args, **kwargs):
    return json.loads(run(CLI, *args, "--json", **kwargs))["data"]


def local():
    root = home / "personal"
    assert th("status", "--for", "update")["blockers"][0]["code"] == "UNMANAGED_INSTALL"
    first = th("init", root)
    assert first["mode"] == "personal" and first["created"] and not (root / "rules").exists()
    assert th("init", root)["local_id"] == first["local_id"]
    assert th("status", cwd=root)["total_items"] == 0
    (root / "AGENTS.md").write_text("stage this\n")
    run("git", "add", "AGENTS.md", cwd=root)
    (root / "AGENTS.md").write_text("later\n")
    change = th("diff", "AGENTS.md", cwd=root)["items"][0]
    assert "+stage this" in change["staged"] and "+later" in change["unstaged"]
    th("publish", "--all", "--dry-run", cwd=root, code=3)
    th("init", root, "--team", "nonexistent", code=3)
    assert (root / "AGENTS.md").read_text() == "later\n"
    (home / "alias").symlink_to(root)
    assert th("--workspace", home / "alias", "status")["local_id"] == first["local_id"]
    dirty = home / "existing"
    dirty.mkdir()
    (dirty / "keep").write_text("precious")
    th("init", dirty, code=4)
    assert list(dirty.iterdir()) == [dirty / "keep"]
    moved = root.rename(home / "moved")
    assert th("init", moved)["local_id"] == first["local_id"]
    shutil.copytree(moved, home / "duplicate")
    th("init", home / "duplicate", code=4)
    root = moved
    personal = home / ".agents/skills"
    personal.mkdir(parents=True)
    for name in ("one", "two", "three"):
        d = root / ".agents/skills" / name
        d.mkdir()
        (d / "SKILL.md").write_text(f"---\nname: {name}\ndescription: Investigate a timeout\n---\n\n# {name}\n")
    (personal / "alias").symlink_to(d)
    assert len(th("skill","show","three")["entries"]) == 1
    assert "Investigate a timeout" in th("diff",".agents/skills/three/SKILL.md",cwd=root)["items"][0]["untracked"]
    (personal / "broken").symlink_to(home / "missing")
    (personal / "cycle").symlink_to(personal / "cycle")
    assert len(th("skill", "show", "three", cwd=d)["entries"]) == 2
    found = th("skill", "search", "timeout", "--limit", "1", cwd=root)
    assert found["total_items"] == 3 and len(found["warnings"]) == 2
    cursor = found["next_cursor"]
    assert len(th("skill", "search", "timeout", "--cursor", cursor, cwd=root)["items"]) == 2
    th("skill", "search", "other", "--cursor", cursor, cwd=root, code=2)
    shutil.copytree(d, personal / "three")
    th("skill", "show", "three", cwd=d, code=2)
    assert th("skill", "show", "three", "--source", d, cwd=d)["name"] == "three"
    assert th("doctor", cwd=root)["mode"] == "personal"
    (root / "repositories.yaml").write_text("version: 9\nrepositories: []\n")
    th("repo", "list", cwd=root, code=2)
    (root / "repositories.yaml").write_text("version: 1\nrepositories: []\n")
    gh = tools / "gh"
    gh.write_text("""#!/bin/sh
echo '{"id":23,"full_name":"sample/login","description":"login service","default_branch":"main","archived":false}'
""")
    gh.chmod(0o700)
    th("repo", "add", "sample/login", cwd=root)
    assert th("repo", "search", "service", cwd=root)["items"][0]["id"] == 23
    repo = root / "repositories/sample/login"
    run("git", "init", "-q", "-b", "main", repo)
    run("git", "-c", "user.name=Test", "-c", "user.email=test@example.org", "commit", "--allow-empty", "-qm", "initial", cwd=repo)
    run("git", "remote", "add", "origin", "https://github.com/sample/login.git", cwd=repo)
    assert th("repo", "ensure", "sample/login", cwd=root)["branch"] == "main"
    assert th("status", cwd=repo)["local_id"] == first["local_id"]
    (repo / "draft").write_text("keep")
    th("repo", "sync", "sample/login", code=4, cwd=root)
    th("repo", "remove", "sample/login", cwd=root)
    assert (repo / "draft").read_text() == "keep"
    assert th("repo", "list", cwd=root)["total_items"] == 0


def distribution():
    # A source build may have signed in before the first managed install.
    credentials = home / ".th/credentials"
    credentials.mkdir(mode=0o700, parents=True)
    session = credentials / "example.json"
    saved = b'{"session_token":"example.local"}'
    session.write_bytes(saved)
    session.chmod(0o600)
    original_session = session.stat()

    def check_session():
        assert session.stat().st_ino == original_session.st_ino
        assert session.stat().st_mode == original_session.st_mode
        assert session.read_bytes() == saved

    releases = home / "releases"
    archive = package(CLI, releases)
    curl = tools / "curl"
    curl.write_text("""#!/bin/sh
while [ "$#" -gt 0 ]; do
    case "$1" in https:*) item=$1 ;; -o) cp "$HOME/releases/${item##*/}" "$2"; exit $? ;; esac
    shift
done
exit 1
""")
    curl.chmod(0o700)
    launcher = SCRIPTS / "th.sh"
    run("sh", launcher, "--version", code=1, CI="true")
    original = archive.read_bytes()
    initial_sums = (releases / "SHA256SUMS").read_bytes()
    archive.write_bytes(b"bad")
    run("sh", launcher, "--version", code=1)
    assert not (home / ".th/current").exists()
    check_session()
    archive.write_bytes(original)
    version = run("sh", launcher, "--version").strip()
    assert version == run(CLI, "--version").strip()
    assert not (home / ".agents/skills/th").exists()
    run("sh", SCRIPTS / "install.sh", "--agents", "codex")
    skill = home / ".agents/skills/th"
    assert skill.is_symlink() and (skill / "SKILL.md").read_bytes() == (ROOT / "skills/th/SKILL.md").read_bytes()
    installed = home / ".th/bin/th"
    assert json.loads(run(installed, "doctor", "--json"))["data"]["managed"]
    check_session()
    current = (home / ".th/current").resolve()
    client = home / "candidate"
    client.write_text('#!/bin/sh\nif [ "$1" = --version ]; then echo "th 9.0.0"; else echo "activated $1"; fi\n')
    client.chmod(0o700)
    package(client, home / "new")
    shutil.copytree(home / "new", releases, dirs_exist_ok=True)
    run("sh", SCRIPTS / "install.sh", "--prepare")
    assert run(installed, "--version", TH_AUTO_UPDATE="0").strip() == version
    assert (home / ".th/current").resolve() == current
    assert run(installed, "doctor").strip() == "activated doctor"
    assert "9.0.0" in str(skill.resolve())
    check_session()
    skill.unlink()
    skill.mkdir()
    (skill / "keep").touch()
    (releases / "SHA256SUMS").write_bytes(initial_sums)
    run("sh", SCRIPTS / "install.sh", "--version", version.split()[1], "--agents", "codex")
    assert (skill / "keep").exists() and (home / ".th/current").resolve() == current
    check_session()
    print("Verified standalone first use, corruption rejection, managed activation, opt-out, rollback and session preservation")


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    tools = home / "bin"
    tools.mkdir()
    base = {"PATH": f"{tools}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home),
            "GIT_CONFIG_NOSYSTEM": "1", "LANG": "C"}
    local()
    distribution()
