"""Black-box local CLI and installer tests. No external network or real home."""
import fcntl
import json
import schema_check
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
    assert "private-gh-fixture" not in child.stdout + child.stderr
    assert child.returncode == code, (args, child.returncode, child.stderr, child.stdout[:400])
    return child.stdout


def th(*args, **kwargs):
    result = json.loads(run(CLI, *args, "--json", **kwargs))
    if result["status"] == "ok":
        schema_check.check(args, result["data"])
    return result["data"]


def project_errors(root, repo):
    catalog = (root / "repositories.yaml").read_bytes()
    head = run("git", "rev-parse", "HEAD", cwd=repo)
    for status, headers, gh_exit, code, exit_code in [
        (401, "", 1, "PROJECT_AUTH_REQUIRED", 3),
        (None, "", 4, "PROJECT_AUTH_REQUIRED", 3),
        (403, "X-RateLimit-Remaining: 5\n", 1, "PROJECT_ACCESS_REQUIRED", 3),
        (404, "", 1, "PROJECT_NOT_VISIBLE", 1),
        (403, "X-RateLimit-Remaining: 0\n", 1, "PROJECT_RATE_LIMITED", 1),
        (403, "rEtRy-AfTeR: 12\n", 1, "PROJECT_RATE_LIMITED", 1),
        (429, "", 1, "PROJECT_RATE_LIMITED", 1),
        (502, "", 1, "PROJECT_SERVICE_UNAVAILABLE", 1),
        (None, "", 1, "PROJECT_LOOKUP_FAILED", 1),
        (None, "", 126, "PROJECT_CLIENT_FAILED", 1),
        (None, "", 127, "PROJECT_CLIENT_FAILED", 1),
        (200, "", 0, "PROJECT_RESPONSE_INVALID", 1),
        (None, "", 0, "PROJECT_RESPONSE_INVALID", 1),
    ]:
        response = f"HTTP/1.0 {status} Test\n{headers}X-Test: private-gh-fixture\n\n" if status else ""
        response += '{"message":"private-gh-fixture","status":403}'
        command = ("repo", "ensure") if status == 403 else ("doctor", "--repo")
        result = json.loads(run(CLI, *command, "sample/login", "--json", cwd=root, code=exit_code,
                                GH_RESULT=response, GH_EXIT=str(gh_exit)))
        assert result["code"] == code and result["status"] == ("access_required" if exit_code == 3 else "error")
        data = result["data"]
        assert data["http_status"] == status and data["gh_exit"] == gh_exit
        assert data["repository"] == "sample/login"
        if gh_exit in (126, 127):
            assert data["reason"] == "IO_ERROR"
        assert data["blockers"] == [{"code": code, "requires_user": exit_code == 3}]
        if "12" in headers:
            assert data["retry_after"] == 12
    missing = json.loads(run(CLI, "doctor", "--repo", "sample/login", "--json", code=1, PATH=""))
    assert missing["code"] == "PROJECT_CLIENT_FAILED" and missing["data"]["reason"] == "IO_ERROR"
    assert (root / "repositories.yaml").read_bytes() == catalog
    assert run("git", "rev-parse", "HEAD", cwd=repo) == head and (repo / "draft").read_text() == "keep"


def git_errors():
    # Substitute only the local Git process in disposable personal roots.
    stub = tools / "git"
    stub.write_text('#!/bin/sh\necho "$DIAG" >&2\nexit 128\n')
    stub.chmod(0o700)
    try:
        for diagnostic, cause in [
            ("Author identity unknown", "MISSING_GIT_IDENTITY"),
            ("unknown option 'write-tree'", "UNSUPPORTED_GIT_VERSION"),
            ("Read-only file system", "READ_ONLY_FILESYSTEM"),
            ("Permission denied", "PERMISSION_DENIED"),
        ]:
            for mode in ("--json", "--non-interactive"):
                raw = diagnostic + "\nAuthorization: Bearer canary\nBasic canary\nX-Cell-Session: canary\nhttps://canary@private/\x1b[2J"
                child = subprocess.run([CLI, "init", home / (cause + mode), mode], cwd=home,
                                       env=dict(base, DIAG=raw), text=True, capture_output=True,
                                       stdin=subprocess.DEVNULL, timeout=10)
                assert child.returncode == 1
                output = child.stdout + child.stderr
                assert cause in output
                assert not any(v in output for v in ("canary", "Basic", "X-Cell", "Bearer", "[2J"))
    finally:
        stub.unlink()


def local():
    root = home / "personal"
    for command, a, b in [("sync", "--dry-run", "--to"), ("publish", "--all", "--confirm")]:
        conflict = run(CLI, command, a, b + "=private-value", "--json", code=2)
        assert "private-value" not in conflict
        error = json.loads(conflict)
        assert error["code"] == "ARGUMENT_CONFLICT"
        assert set(error["data"]["conflicts"]) == {a, b}
    assert th("status", "--for", "update")["blockers"][0]["code"] == "UNMANAGED_INSTALL"
    first = th("init", root)
    assert run("git", "log", "-1", "--format=%an <%ae>%n%B", cwd=root).strip() == (
        "Local Git Author <local@example.invalid>\nInitialize personal workspace"
    )
    readiness = th("status", "--for", "publish", cwd=root)
    assert readiness["blockers"][0]["code"] == "TEAM_REQUIRED"
    assert readiness["prerequisites_met"] is False and readiness["next_action"] == "workspace.list"
    template = ROOT / "examples/workspace"
    seed = home / "team-seed"
    th("operator", "seed", seed)
    def tree(directory):
        return {p.relative_to(directory): p.read_bytes() if p.is_file() else None
                for p in directory.rglob("*") if ".git" not in p.relative_to(directory).parts}
    assert tree(root) == tree(seed)
    assert (root / "repositories.yaml").read_bytes() == (template / "repositories.yaml").read_bytes()
    for workspace in (root, template):
        guidance = (workspace / "AGENTS.md").read_text()
        assert "docs/<project>/" in guidance and "repositories.yaml" in guidance
    assert first["mode"] == "personal" and first["created"] and not (root / "rules").exists()
    assert th("init", root)["local_id"] == first["local_id"]
    assert th("status", cwd=root)["total_items"] == 0
    (root / "AGENTS.md").write_text("stage this\n")
    run("git", "add", "AGENTS.md", cwd=root)
    (root / "AGENTS.md").write_text("later\n")
    readme = root / "README.md"
    original = readme.read_bytes()
    readme.unlink()
    (root / "docs").rmdir()
    plan = th("workspace", "fill", "--dry-run", cwd=root)
    assert set(plan["would_create"]) == {"README.md", "docs"} and not plan["created"]
    assert not readme.exists() and not (root / "docs").exists()
    (root / "docs").symlink_to(home)
    th("workspace", "fill", cwd=root, code=4)
    assert not readme.exists()
    (root / "docs").unlink()
    applied = th("--workspace", root, "workspace", "fill")
    assert applied["created"] == plan["would_create"] and "AGENTS.md" in applied["preserved"]
    assert readme.read_bytes() == original and (root / "docs").is_dir()
    assert not th("workspace", "fill", cwd=root)["created"]
    assert (root / ".agents/skills/check-release-notes/SKILL.md").is_file()
    change = th("diff", "AGENTS.md", cwd=root)["items"][0]
    assert "+stage this" in change["staged"] and "+later" in change["unstaged"]
    th("publish", "--all", "--review", cwd=root, code=3)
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
    th("skill", "search", "investigate", "--cursor", cursor, cwd=root, code=2)
    file = d / "SKILL.md"
    file.write_text(file.read_text().replace("description:", "tags: [故障排查, one]\nmetadata: {keywords: latency}\ndescription:"))
    th("skill", "search", "timeout", "--cursor", cursor, cwd=root, code=2)
    assert th("skill","search","THREE  排查 Latency timeout", cwd=root)["items"][0]["name"] == "three"
    assert [i["name"] for i in th("skill","search","one",cwd=root)["items"]] == ["one","three"]
    assert [i["name"] for i in th("skill","search","timeout",cwd=root)["items"]] == ["one","three","two"]
    shutil.copytree(d, personal / "three")
    th("skill", "show", "three", cwd=d, code=2)
    assert th("skill", "show", "three", "--source", d, cwd=d)["name"] == "three"
    assert th("doctor", cwd=root)["mode"] == "personal"
    (root / "repositories.yaml").write_text("version: 9\nrepositories: []\n")
    th("repo", "list", cwd=root, code=2)
    (root / "repositories.yaml").write_text("version: 1\nrepositories: []\n")
    gh = tools / "gh"
    gh.write_text(r"""#!/bin/sh
case " $* " in *" --include "*) ;; *) exit 90 ;; esac
if [ -n "$GH_EXIT" ]; then
    printf '%s' "$GH_RESULT"
    echo 'private-gh-fixture' >&2
    exit "$GH_EXIT"
fi
printf 'HTTP/2.0 200 OK\r\nX-Test: private-gh-fixture\r\n\r\n'
echo '{"id":23,"full_name":"sample/login","description":"login service","default_branch":"main","archived":false}'
""")
    gh.chmod(0o700)
    add = ("repo", "add", "sample/login", "--description")
    assert "DESCRIPTION_REQUIRED" in run(CLI, *add, " ", "--json", cwd=root, code=2)
    normal = gh.read_text()
    for desc in (normal, normal.replace('"login service"', 'null')):
        gh.write_text(desc)
        assert th(*add, "  账号管理  ", cwd=root)["published"] is False
        assert th("repo","search","Sample 管理",cwd=root)["items"][0]["description"] == "账号管理"
        th("repo","remove","sample/login",cwd=root)
    gh.write_text(normal)
    th("repo", "add", "sample/login", cwd=root)
    assert th("repo", "search", "service", cwd=root)["items"][0]["id"] == 23
    repo = root / "repositories/sample/login"
    run("git", "init", "-q", "-b", "main", repo)
    run("git", "-c", "user.name=Test", "-c", "user.email=test@example.org", "commit", "--allow-empty", "-qm", "initial", cwd=repo)
    run("git", "remote", "add", "origin", "https://github.com/sample/login.git", cwd=repo)
    assert th("repo", "ensure", "sample/login", cwd=root)["branch"] == "main"
    assert th("status", cwd=repo)["local_id"] == first["local_id"]
    # A read-only agent has an existing lock file and no writable scratch area.
    lock = root / ".git/th/operation.lock"
    lock.chmod(0o400)
    ro = {"cwd": repo, "TMPDIR": str(root / "repositories.yaml")}
    assert th("repo", "search", "login", **ro)["items"][0]["branch"] == "main"
    assert th("doctor", **ro)["git"]
    with lock.open() as f:
        fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        busy = json.loads(run(CLI, "repo", "list", "--json", code=4, **ro))
        assert busy["code"] == "BUSY"
        busy = json.loads(run(CLI, "workspace", "forget", root, "--json", code=4))
        assert busy["code"] == "BUSY"
    assert lock.stat().st_mode & 0o777 == 0o400
    lock.chmod(0o600)
    (repo / "draft").write_text("keep")
    project_errors(root, repo)
    th("repo", "sync", "sample/login", code=4, cwd=root)
    th("repo", "remove", "sample/login", cwd=root)
    assert (repo / "draft").read_text() == "keep"
    assert th("repo", "list", cwd=root)["total_items"] == 0


def workspace_recovery():
    # Two identically named roots must stay independent.
    root = home / "second home/personal"
    local_id = th("init", root)["local_id"]
    sibling = th("init", home / "other/personal")
    forget = ("workspace", "forget", root)
    guard = (*forget, "--stale", local_id)
    registry = home / ".th/workspaces/index.json"
    original = json.loads(registry.read_bytes())
    assert original.pop(local_id)["path"] == str(root)
    (root / "AGENTS.md").write_text("staged")
    run("git", "add", "AGENTS.md", cwd=root)
    (root / "AGENTS.md").write_text("draft")
    (root / ".git/th/pending").write_text("keep")

    def contents():
        return {p: p.read_bytes() for p in root.rglob("*") if p.is_file()}

    before = contents()
    # A replaced parent must not redirect either operation to a sibling.
    saved = registry.read_bytes()
    prior = root.parent.rename(home / "relocated")
    root.parent.symlink_to(home / "other")
    th("--workspace", root, "status", code=4)
    th(*forget, code=4)
    th("init", root, code=4)
    assert registry.read_bytes() == saved
    root.parent.unlink()
    prior.rename(root.parent)
    th(*guard, code=4)
    result = th(*forget, cwd=root)
    assert result["forgotten"] and result["local_id"] == local_id
    assert not th(*forget)["forgotten"]
    assert contents() == before and json.loads(registry.read_bytes()) == original
    assert th("init", root)["local_id"] == local_id

    shutil.rmtree(root)
    saved = registry.read_bytes()
    stale = json.loads(run(CLI, "init", root, "--json", code=4))
    assert stale["code"] == "STALE_REGISTRATION"
    recovery = stale["data"]
    assert recovery["mode"] == "personal" and recovery["team"] is None
    assert recovery["forget_args"] == list(map(str, guard))
    assert recovery["retry_args"] == ["init", str(root)]
    th(*forget, "--stale", sibling["local_id"], code=4)
    assert not root.exists() and registry.read_bytes() == saved
    ambiguous = json.loads(saved)
    ambiguous[sibling["local_id"]]["path"] = str(root)
    registry.write_text(json.dumps(ambiguous))
    th(*forget, code=4)
    assert json.loads(registry.read_bytes()) == ambiguous
    registry.write_bytes(saved)
    # The target can change between discovery and a guarded retry.
    root.symlink_to(home / "other/personal")
    th("--workspace", root, "status", code=4)
    th(*guard, code=4)
    assert root.is_symlink()
    root.unlink()
    root.mkdir()
    (root / ".keep").touch()
    th(*guard, code=4)
    th(*forget, code=4)
    th("init", root, code=4)
    assert (root / ".keep").exists() and registry.read_bytes() == saved
    (root / ".keep").unlink()
    root.rmdir()
    assert th(*recovery["forget_args"])["forgotten"] and not root.exists()
    assert not th(*recovery["forget_args"])["forgotten"]
    assert th(*recovery["retry_args"])["local_id"] != local_id
    shutil.rmtree(root)
    th(*guard, code=4)
    assert th(*forget)["forgotten"] and json.loads(registry.read_bytes()) == original


def install_path(releases):
    installer = SCRIPTS / "install.sh"

    def profile(name, shell):
        directory = home / name
        directory.mkdir()
        (directory / "releases").symlink_to(releases)
        return directory, {"HOME": str(directory), "SHELL": "/bin/" + shell}

    user, env = profile("user with spaces", "zsh")
    rc = user / ".zshrc"
    rc.write_text("# Preserve my edits")
    run("sh", installer, **env)
    assert (user / ".agents/skills/th").is_symlink()
    first = rc.read_text()
    assert first.startswith("# Preserve my edits\n")
    run("sh", installer, **env)
    assert rc.read_text() == first
    assert run("sh", "-c", '. "$HOME/.zshrc"; . "$HOME/.zshrc"; echo "$PATH"; th --version',
               **env).splitlines() == [base["PATH"] + ":" + str(user / ".th/bin"), "th 9.0.0"]

    user, env = profile("bash", "bash")
    (user / ".bash_login").write_text("# Login shell\n")
    run("sh", installer, **env)
    for filename in (".bashrc", ".bash_login"):
        assert run("sh", "-c", '. "$HOME/$1"; th --version', "test", filename,
                   **env).strip() == "th 9.0.0"
    assert not (user / ".bash_profile").exists() and not (user / ".profile").exists()

    user, env = profile("ci", "zsh")
    run("sh", installer, "--agents", "none", CI="true", **env)
    assert not (user / ".agents").exists()
    assert not (user / ".zshrc").exists()
    (user / ".zshrc").symlink_to(user / "unrelated")
    run("sh", installer, **env)
    assert not (user / "unrelated").exists()

    user, env = profile("existing-command", "zsh")
    local = user / ".local/bin"
    local.mkdir(parents=True)
    entry = local / "th"
    entry.write_text("#!/bin/sh\necho foreign\n")
    entry.chmod(0o755)
    env["PATH"] = str(local) + ":" + base["PATH"]
    run("sh", installer, **env)
    assert run("th", **env).strip() == "foreign"
    entry.unlink()
    entry.symlink_to("missing")
    run("sh", installer, **env)
    assert os.readlink(entry) == "missing" and not (user / ".zshrc").exists()
    entry.unlink()
    run("sh", installer, **env)
    assert entry.is_symlink() and run("th", "--version", **env).strip() == "th 9.0.0"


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
if [ -n "$OFFLINE" ]; then exit 22; fi
if [ -n "$BACKGROUND" ] && [ -d "$HOME/.th/.install-lock" ]; then exit 93; fi
while [ "$#" -gt 0 ]; do
    case "$1" in https:*) item=$1 ;; -o) cp "$HOME/releases/${item##*/}" "$2"; exit $? ;; esac
    shift
done
exit 1
""")
    curl.chmod(0o700)
    launcher = SCRIPTS / "th.sh"
    run("sh", launcher, "--version", code=1, CI="true")
    # An unrelated PATH executable must never receive the requested operation.
    other = tools / "th"
    other.write_text("""#!/bin/sh
if [ "$1" = --version ]; then echo unrelated; else touch "$HOME/invoked"; fi
""")
    other.chmod(0o700)
    run("sh", launcher, "status", code=1)
    assert not (home / "invoked").exists()
    other.write_text("""#!/bin/sh
if [ "$1" = --version ]; then echo "th 0.1.0"; exit 0; fi
read -r value
echo "$1|$2|$value"
echo warning >&2
exit 4
""")
    probe = subprocess.run(["sh", launcher, "diff", "a b"], cwd=home, env={**base, "CI":"true"},
                           capture_output=True, text=True, input="from stdin\n", timeout=10)
    assert (probe.returncode, probe.stdout, probe.stderr) == (4, "diff|a b|from stdin\n", "warning\n")
    other.unlink()
    run("sh", launcher, "--version", code=1, OFFLINE="1")
    assert not (home / ".th/current").exists()
    original = archive.read_bytes()
    initial_sums = (releases / "SHA256SUMS").read_bytes()
    archive.write_bytes(b"bad")
    run("sh", launcher, "--version", code=1)
    assert not (home / ".th/current").exists()
    check_session()
    archive.write_bytes(original)
    path = str(home / ".local/bin") + ":" + base["PATH"]
    version = run("sh", launcher, "--version", PATH=path).strip()
    assert (home / ".local/bin/th").is_symlink()
    assert run("th", "--version", PATH=path).strip() == version
    assert version == run(CLI, "--version").strip()
    assert not (home / ".agents/skills/th").exists()
    run("sh", SCRIPTS / "install.sh", PATH=path)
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
    pending = home / ".th/pending"
    pending.write_text("keep")
    run("sh", SCRIPTS / "install.sh", "--prepare", code=1)
    assert pending.read_text() == "keep"
    pending.unlink()
    run("sh", SCRIPTS / "install.sh", "--prepare", BACKGROUND="1", SHELL="/bin/zsh")
    assert not (home / ".zshrc").exists()
    assert run(installed, "--version", TH_AUTO_UPDATE="0").strip() == version
    assert run(installed, "--version", CI="true").strip() == version
    lock = home / ".th/.install-lock"
    lock.mkdir()
    assert run(installed, "--version").strip() == version
    lock.rmdir()
    candidate = pending.resolve() / "th"
    candidate.chmod(0o600)
    assert run(installed, "--version").strip() == version
    candidate.chmod(0o700)
    assert json.loads(run(installed, "doctor", "--skill", "th", "--json"))["data"]["name"] == "th"
    assert json.loads(run(installed, "schedule", "logs", "--failed", "--json", code=2))["code"] == "WORKSPACE_REQUIRED"
    assert (home / ".th/current").resolve() == current
    assert run(installed, "doctor").strip() == "activated doctor"
    assert "9.0.0" in str(skill.resolve())
    assert run("th", "--version", PATH=path).strip() == "th 9.0.0"
    install_path(home / "new")
    check_session()
    skill.unlink()
    skill.mkdir()
    (skill / "keep").touch()
    (releases / "SHA256SUMS").write_bytes(initial_sums)
    run("sh", SCRIPTS / "install.sh", "--version", version.split()[1])
    assert (skill / "keep").exists() and (home / ".th/current").resolve() == current
    check_session()
    print("Verified standalone first use, corruption rejection, managed activation, opt-out, rollback and session preservation")


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    tools = home / "bin"
    tools.mkdir()
    base = {"PATH": f"{tools}:/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(home),
            "GIT_CONFIG_NOSYSTEM": "1", "LANG": "C"}
    custom = home / "custom"
    custom.mkdir()
    (custom / "config.toml").write_text("private-gh-fixture")
    (home / ".cursor/skills").mkdir(parents=True)
    entry = home / ".agents/skills/th"
    entry.parent.mkdir(parents=True)
    entry.symlink_to(custom)
    for declared, status in [("", "unknown"), ("9.0.0", "drift"), (run(CLI,"--version").split()[1], "match")]:
        (custom / "SKILL.md").write_text(f"---\nname: th\ndescription: Custom\nmetadata:\n  cli-version: '{declared}'\n---\n")
        info=th("doctor",CODEX_HOME=str(custom))
        paths={row["path"] for row in info["agent_entries"]}
        assert {str(custom / "config.toml"),str(home / ".cursor/skills")} <= paths
        assert info["guidance"]["status"] == status
        assert ("SKILL_VERSION_DRIFT" in str(info["warnings"])) == (status == "drift")
    entry.unlink()
    entry.parent.rmdir()
    git_errors()
    staged = home / "without-identity"
    assert th("init", staged)["mode"] == "personal"
    status = th("status", cwd=staged)
    assert status["head"] is None
    assert any(row["path"] == "AGENTS.md" and row["index"] == "A" for row in status["items"])
    assert "new file" in th("diff", "AGENTS.md", cwd=staged)["items"][0]["staged"]
    run("git", "config", "--global", "user.name", "Local Git Author")
    run("git", "config", "--global", "user.email", "local@example.invalid")
    local()
    workspace_recovery()
    distribution()
