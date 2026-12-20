"""Exercise native Git through the th executable and a loopback service double."""
import fcntl
import json
import schema_check
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import subprocess
import sys
import time
import shutil
import tempfile
import threading

from git_fixture import GitFixture


def configured_home(root, owner, url):
    home = root / owner
    settings = home / ".config/th/config.json"
    settings.parent.mkdir(parents=True)
    connection = dict(server=url+"/th/", workspace_id="space-work", connection_id=owner,
                      space="fixture", binding_id="binding", application_id="app",
                      account_id=owner, role="editor", workspaces={})
    settings.write_text(json.dumps({"teams": {"team": connection}, "personal": {}}))
    return home


class Profile:
    def __init__(self, root, name, server, binary=None):
        self.binary = binary or sys.argv[1]
        url = f"http://127.0.0.1:{server.server_port}"
        self.home = configured_home(root, name, url)
        self.root = self.home / "team"
        self.env = dict(os.environ, HOME=str(self.home), CODEX_HOME=str(self.home / ".codex"),
                        GIT_CONFIG_GLOBAL=os.devnull,
                        TH_TEST_CELL_API=url, TH_AUTO_UPDATE="0",
                        TH_TEST_SESSION="binding."+name)
        self.th("init", str(self.root), "--team", "team")

    def th(self, *args, exit_code=0, cwd=None):
        r = subprocess.run([self.binary, *args, "--json"], env=self.env,
                           cwd=cwd or (self.root if self.root.exists() else self.home),
                           capture_output=True, timeout=180, stdin=subprocess.DEVNULL)
        assert r.returncode == exit_code, (args, r.returncode, r.stdout, r.stderr)
        assert b"binding." not in (r.stdout+r.stderr)
        data = json.loads(r.stdout)["data"]
        if not exit_code:
            schema_check.check(args, data)
        return data

    def git(self, *args):
        return subprocess.check_output(["git", "-c", "commit.gpgsign=false",
                                        "-c", "user.name=Tester", "-c", "user.email=test@localhost",
                                        *args], env=self.env, cwd=self.root).decode().strip()

    def preview(self, *paths):
        return self.th("publish", *paths, "--review")["review_id"]

    def confirm(self, preview, **flags):
        return self.th("publish", "--confirm", preview, **flags)


def interrupt_after_refs(profile, *command):
    # Pause Git only after the branch and team base have advanced. The client
    # owns the repository lock and prepared index at this point.
    hooks = profile.home / "test-bin"
    hooks.mkdir(exist_ok=True)
    shim = hooks / "git"
    shim.write_text("""#!/bin/sh
set -eu
case " $* " in
    *" update-ref --stdin "*)
        cat > "$HOME/txn"
        "$REAL_GIT" "$@" < "$HOME/txn"
        if grep -q 'update refs/team/base ' "$HOME/txn"; then
            touch "$HOME/paused"
            for i in 1 2 3 4 5; do
                test ! -f "$HOME/paused" && break
                sleep 1
            done
        fi
        ;;
    *) exec "$REAL_GIT" "$@" ;;
esac
""")
    shim.chmod(0o755)
    paused = profile.home / "paused"
    env = dict(profile.env, PATH=str(hooks)+os.pathsep+os.environ["PATH"],
               REAL_GIT=shutil.which("git"))
    with subprocess.Popen([sys.argv[1],*command,"--json"],cwd=profile.root,env=env,
                          stdout=subprocess.PIPE,stdin=subprocess.DEVNULL) as proc:
        try:
            deadline = time.monotonic()+30
            while not paused.exists() and proc.poll() is None and time.monotonic()<deadline:
                time.sleep(.01)
            assert paused.exists(), "adoption did not reach ref transaction"
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=5)
            paused.unlink(missing_ok=True)


def upgrade(profile):
    # Recreate a v0.1.3 checkout using real interrupted operation records.
    # A read-only inspection must keep legacy state and every byte unchanged.
    state = profile.root / ".git/th"
    legacy = profile.root / ".local/team-harness"
    legacy.parent.mkdir(exist_ok=True)
    other = legacy.parent / "my notes"
    other.write_text("private draft")
    state.rename(legacy)
    files = {f.name: f.read_bytes() for f in legacy.iterdir() if f.is_file()}
    rows = profile.th("workspace", "list")["items"]
    assert any(r["path"] == str(profile.root) and r["storage"] == "migration_pending" for r in rows)
    profile.th("sync", "--dry-run")
    profile.th("status")
    assert not state.exists() and legacy.is_dir()
    # A catalog mutation takes the write lock independently of team sync.
    catalog = profile.root / "repositories.yaml"
    original = catalog.read_bytes()
    catalog.write_text("version: 1\nrepositories:\n- id: 10\n  name: test/remove\n"
                       "  description: temporary\n  url: https://github.com/test/remove.git\n")
    try:
        profile.th("repo", "remove", "test/remove")
    finally:
        catalog.write_bytes(original)
    assert not legacy.exists() and other.read_text() == "private draft"
    assert all((state / file).read_bytes() == data for file, data in files.items())
    other.unlink()
    legacy.parent.rmdir()


def cleanup(profile, protected, expired=None, recent=None):
    # Unresolved records and pending adoption data carry no expiry. Even an
    # otherwise removable preview must be retained while its checkout is busy.
    timestamp = time.time() - 45 * 86400
    for path in [*protected, *([expired] if expired else [])]:
        os.utime(path, (timestamp, timestamp))
    keep = {file: file.read_bytes() for file in protected}
    expected = set()
    if expired:
        expected.add(expired)
        keep[recent] = recent.read_bytes()
        with (profile.root / ".git/th/operation.lock").open() as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            report = profile.th("cleanup")
            assert not report["removed"] and expired.exists()
            assert any(x["reason"] == "BUSY" for x in report["protected"])
    preview = profile.th("cleanup", "--dry-run")
    assert not preview["removed"] and not preview["warnings"]
    assert {Path(x["path"]) for x in preview["candidates"]} == expected, preview
    assert all(file.exists() for file in expected)
    actual = profile.th("cleanup")
    assert actual["removed"] == preview["candidates"] and not actual["warnings"]
    assert all(not file.exists() for file in expected)
    assert all(file.read_bytes() == contents for file, contents in keep.items())
    assert not profile.th("cleanup")["removed"]


def interrupted_adoption(profile, fixture):
    (fixture.repository / "README.md").write_text("Resume this version\n")
    official = fixture.commit("Exercise a real process interruption")
    interrupt_after_refs(profile, "sync")
    assert profile.git("rev-parse","HEAD")==official
    assert (profile.root / ".git/index.lock").exists()
    assert (profile.root/"README.md").read_text()!="Resume this version\n"
    plan = profile.root / ".git/th/adoption.json"
    upgrade(profile)
    cleanup(profile, [plan, plan.parent / "index.next"])
    assert (profile.root / ".git/index.lock").samefile(plan.parent / "index.next")
    original = plan.read_bytes()
    plan.write_text(json.dumps({**json.loads(original), "format": 999}))
    profile.th("sync", exit_code=4)
    assert (profile.root / ".git/index.lock").exists()
    assert (profile.root/"README.md").read_text()!="Resume this version\n"
    plan.write_bytes(original)
    assert profile.th("sync")["adopted"]==official
    assert (profile.root/"README.md").read_text()=="Resume this version\n"
    assert not (profile.root/".git/index.lock").exists()
    assert not profile.git("status","--porcelain")


def nested_sources(profile):
    # A Git file marks the task boundary even when it lives within another
    # checkout. The main checkout's copy must not leak into this inventory.
    repo = profile.root / "repositories/example/login"
    task = repo / ".worktrees/fix"
    task.mkdir(parents=True)
    profile.git("init", "-q", "-b", "main", repo)
    profile.git("init", "-q", "-b", "fix", "--separate-git-dir", profile.home / "gitdir", task)
    for path in (repo, task, profile.home):
        skill = path / ".agents/skills/demo"
        skill.mkdir(parents=True)
        (skill / "SKILL.md").write_text(f"---\nname: demo\ndescription: {path.name} copy\n---\n")
        if path != profile.home:
            (path / "AGENTS.md").write_text(f"Instructions for {path.name}\n")
    doctor = profile.th("doctor", cwd=task)
    assert doctor["workspace"] == str(profile.root.resolve())
    assert doctor["instructions"] == [str(d.resolve() / "AGENTS.md") for d in (task, profile.root)]
    duplicate = {"code": "DUPLICATE_SKILL", "name": "demo"}
    assert doctor["warnings"].count(duplicate) == 1
    sources = profile.th("skill", "show", "demo", cwd=task, exit_code=2)["candidates"]
    assert len(sources) == 3
    for path, scope in ((task, "project"), (profile.root, "workspace"), (profile.home, "user")):
        skill = path.resolve() / ".agents/skills/demo"
        selected = profile.th("skill", "show", "demo", "--source", skill, cwd=task)
        assert selected["entries"] == [{"path": str(skill), "origin": scope}], selected["entries"]
        assert selected["content"] == (skill / "SKILL.md").read_text()
    assert profile.th("status", cwd=task)["workspace"] == doctor["workspace"]
    profile.th("--workspace", task, "status", exit_code=2)
    profile.th("--workspace", task / "missing", "status", exit_code=2)
    binding = profile.root / ".git/th/workspace.json"
    original = binding.read_bytes()
    binding.write_text(json.dumps({**json.loads(original), "format": 999}))
    profile.th("sync", "--dry-run", cwd=task, exit_code=4)
    profile.th("init", profile.root, exit_code=4)
    binding.write_bytes(original)


def interrupted_publication(profile, fixture):
    # A second copy shares a connection, but its preview remains local.
    daily = profile.root
    original = profile.git("rev-parse", "HEAD")
    experiment = profile.home / "experiment"
    profile.th("init", experiment, "--team", "team")
    profile.root = experiment
    readme = experiment / "README.md"
    readme.write_text("Publish this version\n")
    preview = profile.preview("README.md")
    profile.th("--workspace", daily, "publish", "--confirm", preview, exit_code=2)
    count = fixture.sends
    fixture.block_fetch = True
    partial = profile.confirm(preview, exit_code=6)
    fixture.block_fetch = False
    assert partial["alignment_pending"] and fixture.sends == count + 1
    # A confirmed receipt supersedes the old comparison even before download.
    for op in ("diff", "status"):
        report = profile.th(op)
        assert report["alignment_pending"] == partial["commit"] and report["total_items"] == 0
    readme.write_text("Keep this later edit\n")
    profile.git("gc", "--prune=now", "--quiet")
    assert profile.th("diff")["items"][0]["base"]["text"] == "Publish this version\n"
    profile.th("sync")
    assert readme.read_text() == "Keep this later edit\n"

    preview = profile.preview("README.md")
    interrupt_after_refs(profile, "publish", "--confirm", preview)
    row = profile.th("status")
    assert row["adoption_pending"]
    plan = profile.th("sync", "--dry-run")
    assert plan["adoption_pending"] and plan["would_adopt"]
    request = next(r for r in row["requests"] if r["preview_id"] == preview)
    assert row["alignment_pending"] == request["commit"] and row["total_items"] == 0
    lookup = ("status", "--request", request["request_id"])
    assert profile.th(*lookup)["alignment_pending"]
    assert profile.confirm(preview, exit_code=4)["commit"] == request["commit"]
    (fixture.repository / "AGENTS.md").write_text("Newer team instructions\n")
    latest = fixture.commit("Publish while the previous checkout is incomplete")
    resumed = profile.th("sync")
    assert resumed["adopted"] == resumed["downloaded"] == resumed["target"] == request["commit"]
    assert resumed["latest"] == latest and not profile.th(*lookup)["alignment_pending"]
    assert profile.confirm(preview, exit_code=4)["commit"] == request["commit"]
    assert fixture.sends == count + 2 and not profile.git("status", "--porcelain")
    assert profile.th("sync")["adopted"] == latest
    profile.root = daily
    assert profile.git("rev-parse", "HEAD") == original
    assert profile.th("sync")["adopted"] == latest


def oversized_publication(profile, fixture):
    # Control bytes expand to six-byte JSON escapes in the transmitted body.
    raw = b"\x01" * 699_051
    path = profile.root / "README.md"
    path.write_bytes(raw)
    before = fixture.sends
    preview = profile.th("publish", "README.md", "--review")
    assert preview["raw_bytes"] == len(raw) < 4 * 1024**2 < preview["encoded_bytes"]
    assert preview["exceeds_size_limit"] and any("4 MiB" in w for w in preview["warnings"])
    frozen = preview["review_id"]
    blocked = profile.confirm(frozen, exit_code=2)
    assert blocked["preview_id"] == frozen and blocked["encoded_bytes"] == preview["encoded_bytes"]
    assert fixture.sends == before and path.read_bytes() == raw
    assert (profile.root / ".git/th" / (frozen + ".json")).is_file()


def large_history(base, server, fixture):
    start = time.monotonic()
    path = fixture.repository / ".agents/skills/demo"
    path.mkdir(parents=True, exist_ok=True)
    (path / "SKILL.md").write_text("---\nname: demo\ndescription: Exercise the demo\n---\n")
    for n in range(1,65):
        (path / "data").write_bytes(os.urandom(4*1024*1024))
        latest = fixture.commit("History increment")
        if n==25:
            one=Profile(base,"large-one",server)
            assert one.git("rev-parse","HEAD") == latest
            print(f"100 MiB fresh fetch OK, elapsed {time.monotonic()-start:.1f}s including setup",flush=True)
    assert one.th("sync")["adopted"]==latest
    two=Profile(base,"large-two",server)
    for user in [one,two]:
        assert user.git("rev-parse","HEAD")==latest
        assert user.git("rev-parse","HEAD^{tree}")==fixture.git("rev-parse","HEAD^{tree}")
        user.git("fsck","--strict","--no-dangling")
    print(f"256 MiB incremental and fresh fetch + fsck OK, elapsed {time.monotonic()-start:.1f}s including setup", flush=True)


def upgrade_legacy_peer(peer):
    # Run only when an independently built v0.1.3 debug binary was supplied.
    # Exercise the actual legacy writer, retaining a pending preview and an
    # offline checkout attached to the same team.
    trial = peer.home / "trial"
    personal = peer.home / "personal"
    peer.th("init", str(trial), "--team", "team")
    peer.th("init", str(personal))
    draft = peer.root / "README.md"
    draft.write_text("Legacy unsent edit\n")
    preview = peer.th("publish", "README.md", "--dry-run")
    ids = {r["path"]: r["local_id"] for r in peer.th("workspace", "list")["items"]}
    offline = trial.rename(peer.home / "unmounted")
    peer.binary = sys.argv[1]
    a = peer.th("workspace", "list")
    assert a["user_migration_pending"] and len(a["items"]) == 3
    assert peer.th("status", "--preview", preview["preview_id"])["review_id"] == preview["preview_id"]
    assert (peer.home / ".config/th/config.json").exists()
    assert peer.th("init", str(personal))["local_id"] == ids[str(personal)]
    assert not (peer.home / ".config/th/config.json").exists()
    assert (peer.root / ".local/team-harness/workspace.json").is_file()
    peer.th("sync", "--fetch-only")
    shutil.rmtree(peer.root / ".local")
    assert peer.th("status", "--preview", preview["preview_id"])["review_id"] == preview["preview_id"]
    assert draft.read_text() == "Legacy unsent edit\n"
    offline.rename(trial)
    peer.th("sync", cwd=trial)
    rows = peer.th("workspace", "list")["items"]
    assert {r["path"]: r["local_id"] for r in rows} == ids
    assert all(r["storage"] == "current" for r in rows)
    assert not (peer.home / ".th/schedules").exists()


def shared_schedule(a, b, base, server):
    # Suggestions travel with the Skill. Neither a link nor execution approval
    # is part of the Git tree. A second checkout uses the very same connection.
    legacy = os.environ.get("TH_TEST_LEGACY_CLI")
    peer = Profile(base / "peer", "blair", server, legacy) if legacy else None
    trial = b.home / "trial"
    b.th("init", str(trial), "--team", "team")
    package = ".agents/skills/manage-repositories"
    task = "manage-repositories/discover"
    recipe = a.root / package
    (recipe / "scripts").mkdir(parents=True)
    (recipe / "SKILL.md").write_text("---\nname: manage-repositories\ndescription: Discover accessible repositories.\n---\n")
    (recipe / "schedules.yaml").write_text("""version: 1
schedules:
  - name: discover
    description: Report accessible repositories missing from the catalog.
    cron: "0 9 * * 1-5"
    timeout: 120
    run: ["python3", "scripts/discover.py", "--check"]
""")
    (recipe / "scripts/discover.py").write_text("""from pathlib import Path
import os, sys
assert sys.argv[1:] == ['--check']
assert not os.environ.get('TH_TEST_SESSION')
workspace = Path(os.environ['TH_WORKSPACE_ROOT'])
assert (workspace / 'repositories.yaml').is_file()
(workspace / '.git' / 'discovered').write_text('checked')
""")
    preview = a.th("publish", package, "--review")
    expected = {package + "/" + path for path in ("SKILL.md", "schedules.yaml", "scripts/discover.py")}
    assert set(preview["paths"]) == expected
    commit = a.confirm(preview["review_id"])["commit"]
    checkouts = [(a, a.root), (b, b.root), (b, trial)]
    for directory in [b.root, trial]:
        assert b.th("sync", cwd=directory)["adopted"] == commit
    ids = set()
    for profile, directory in checkouts:
        data = profile.th("schedule", "list", "--source", "skill", cwd=directory)
        row, = [r for r in data["items"] if r["task"] == task]
        assert row["source"] == "skill" and row["approval"] == "none"
        assert not row["enabled"] and row["timer_state"] == "inactive" and not row["blockers"], row
        assert not (profile.home / ".agents/skills/manage-repositories").is_symlink()
        assert not (directory / ".git/discovered").exists()
        assert not (profile.home / ".th/schedules").exists()
        ids.add(row["local_id"])
    assert len(ids) == 3
    if peer:
        assert peer.th("sync")["adopted"] == commit
        for name in expected:
            assert (peer.root / name).read_bytes() == (a.root / name).read_bytes()
        assert not (peer.root / ".git/discovered").exists()
        assert not (peer.home / ".th/schedules").exists()
        upgrade_legacy_peer(peer)
    preview = b.th("schedule", "run", task, "--review")
    b.th("schedule", "run", "--confirm", preview["review_id"], cwd=trial, exit_code=4)
    result = b.th("schedule", "run", "--confirm", preview["review_id"])
    assert result["outcome"] == "success", result
    for profile, directory in checkouts:
        assert (directory / ".git/discovered").exists() == (directory == b.root)
        data = profile.th("schedule", "show", task, cwd=directory)
        assert not data["enabled"] and data["approval"] == "none"
        assert bool(data["last_run"]) == (directory == b.root)
    print("Shared schedule: one publication, two checkouts, isolated approval and execution" +
          (", legacy peer" if peer else ""), flush=True)


def existing_snapshot(base, server, fixture, binary):
    # Optional real v0.2.0 writer in an isolated checkout with a loopback team.
    member = Profile(base, "prior", server)
    path = member.root / "README.md"
    path.write_text("Original selection\n")
    raw = subprocess.check_output(
        [binary, "publish", "README.md", "--dry-run", "--json"],
        cwd=member.root, env=member.env, timeout=30)
    key = json.loads(raw)["data"]["preview_id"]
    path.write_text("Later work\n")
    review = member.th("status", "--preview", key)
    assert review["review_id"] == key and review["message"] == "Update shared resources"
    member.confirm(key)
    assert fixture.sends == 1 and fixture.git("show", "HEAD:README.md") == "Original selection"
    assert path.read_text() == "Later work\n"
    member.confirm(key, exit_code=4)
    assert fixture.sends == 1


def flows(base, server, fixture):
    a, b = Profile(base,"alex",server), Profile(base,"blair",server)
    assert not a.git("status", "--porcelain")
    assert a.git("rev-parse","HEAD") == fixture.git("rev-parse","HEAD")
    # One local commit contains two files. Publish one and retain the rest.
    (a.root / "AGENTS.md").write_text("Private proposal\n")
    readme = a.root / "README.md"
    readme.write_text("Shared edit\n")
    a.git("commit","-qam","Two files")
    old_head = a.git("rev-parse", "HEAD")
    a.env["TMPDIR"] = str(readme)
    assert a.th("diff")["scope"] == "shared_paths"
    assert a.th("status")["scope"] == "shared_paths"
    # Freezing the preview and adopting its receipt use only workspace scratch files.
    a.th("publish",exit_code=2)
    a.th("publish","README.md",".local","--review",exit_code=2)
    details = a.th("publish", "README.md", "--review")
    assert not details["exceeds_size_limit"]
    assert details["team"] == "team" and details["workspace_id"] == "space-work"
    assert details["connection_id"] == details["account_id"] == "alex"
    assert details["head"] == old_head and details["has_personal_commits"]
    assert any("recovery ref" in warning for warning in details["warnings"])
    preview = details["review_id"]
    b.confirm(preview,exit_code=2)
    state = a.root / ".git/th"
    snapshot = state / (preview + ".json")
    original = snapshot.read_bytes()
    snapshot.write_text(json.dumps({**json.loads(original), "format": 999}))
    a.confirm(preview,exit_code=4)
    assert fixture.sends == 0
    snapshot.write_bytes(original)
    upgrade(a)
    assert a.th("status","--preview",preview) == details
    assert details["paths"] == ["README.md"] and details["remaining"] == ["AGENTS.md"]
    # An alias is a display choice. The connection and reviewed snapshot are stable.
    registry = a.home / ".th/config.json"
    config = json.loads(registry.read_text())
    config["teams"]["renamed"] = config["teams"].pop("team")
    registry.write_text(json.dumps(config))
    assert a.th("status", "--preview", preview) == {**details, "team": "renamed"}
    readme.write_text("Later edit\n")
    receipt = a.confirm(preview)
    del a.env["TMPDIR"]
    assert a.confirm(preview,exit_code=4)["commit"] == receipt["commit"]
    assert fixture.sends == 1
    assert readme.read_text() == "Later edit\n"
    assert a.git("rev-parse",receipt["alignment"]["recovery_ref"]) == old_head
    assert a.git("diff","--name-only","refs/team/base","HEAD") == "AGENTS.md"
    assert a.git("rev-list","--count","refs/team/base..HEAD") == "1"
    # An unavailable remote or an unfetched change is not an up-to-date result.
    session = b.env.pop("TH_TEST_SESSION")
    unknown = b.th("sync", "--dry-run")
    assert unknown["remote_error"] == "LOGIN_REQUIRED" and unknown["would_adopt"] is None
    b.env["TH_TEST_SESSION"] = session
    incoming = b.th("sync", "--dry-run")
    assert incoming["target"] == receipt["commit"] and incoming["would_adopt"] is None
    assert not incoming["differences_known"] and "remote_error" not in incoming
    b.th("sync")
    assert b.th("sync", "--dry-run")["would_adopt"] is False
    assert (b.root / "README.md").read_text() == "Shared edit\n"
    assert (b.root / "AGENTS.md").read_text() == "Use the team skills.\n"
    # Partial staging and a lost response survive transfer to another process.
    obsolete = state / (a.preview("README.md", "-m", "Old draft") + ".json")
    recent = state / (a.preview("README.md", "-m", "New draft") + ".json")
    readme.write_text("Staged edit\n")
    a.git("add","README.md")
    readme.write_text("Unstaged edit\n")
    a.th("publish","README.md","--review",exit_code=2)
    staged = a.preview("--staged","README.md")
    fixture.lose_response = True
    pending = a.confirm(staged,exit_code=5)
    readiness = a.th("status","--for","publish")
    assert not readiness["prerequisites_met"]
    assert readiness["prerequisites_met"] is False
    assert readiness["next_action"] == "status"
    assert any(b.get("request_id") == pending["request_id"] for b in readiness["blockers"])
    assert fixture.sends == 2
    request = state / ("req-" + staged + ".json")
    upgrade(a)
    cleanup(a, [request, state / (staged + ".json")], obsolete, recent)
    assert fixture.sends == 2
    request_data = json.loads(request.read_bytes())
    request.write_text(json.dumps({**request_data, "format": 999}))
    a.confirm(staged,exit_code=4)
    assert fixture.sends == 2
    request.write_text(json.dumps({**request_data, "continuation": "expired"}))
    b.th("sync")
    assert (b.root / "README.md").read_text() == "Staged edit\n"
    (b.root / ".gitignore").write_text("/temp/\n")
    b.confirm(b.preview(".gitignore"))
    recovered = a.th("status","--request",pending["request_id"])
    assert recovered["status"] == "confirmed"
    combined = a.th("status", "--for", "publish")
    assert combined["prerequisites_met"] is False
    assert combined["next_action"] == "sync"
    assert [b["code"] for b in combined["blockers"]] == ["IDENTITY_UNAVAILABLE", "ALIGNMENT_REQUIRED"]
    token = a.env.pop("TH_TEST_SESSION")
    blocked = a.th("status", "--for", "publish")
    assert [b["code"] for b in blocked["blockers"]] == ["LOGIN_REQUIRED", "ALIGNMENT_REQUIRED"]
    assert blocked["prerequisites_met"] is False and blocked["next_action"] == "login"
    a.env["TH_TEST_SESSION"] = token
    a.th("sync")
    assert a.git("show",":README.md") == "Staged edit"
    assert readme.read_text() == "Unstaged edit\n"
    assert a.git("diff","--cached","--name-only") == ""
    assert a.confirm(staged,exit_code=4)["commit"] == recovered["commit"]
    assert fixture.sends == 3
    # Out-of-scope content, binary mode and exact reviewed version.
    private = a.root / "rules/legacy.md"
    private.parent.mkdir()
    private.write_text("Private\n")
    a.git("add","rules/legacy.md")
    skill = a.root / ".agents/skills/demo"
    skill.mkdir(parents=True)
    (skill/"SKILL.md").write_text("---\nname: demo\ndescription: Exercise the demo\n---\n")
    (skill/"binary").write_bytes(b"\0\xff")
    (skill/"binary").chmod(0o755)
    all_files = a.th("publish","--all","--review")["paths"]
    assert "rules/legacy.md" not in all_files
    a.confirm(a.preview(".agents/skills/demo/"))
    assert a.git("diff","--cached","--name-only") == "rules/legacy.md"
    # A local file in the way of an incoming directory must stop before the
    # journal or ref transition. Preserve both Git state and the local file.
    blocker = b.root / ".agents"
    blocker.write_text("Private file\n")
    original_base = b.git("rev-parse","refs/team/base")
    b.th("sync",exit_code=4)
    assert b.git("rev-parse","refs/team/base") == original_base
    assert b.git("rev-parse","HEAD") == original_base
    assert blocker.read_text() == "Private file\n"
    assert not (b.root / ".git/th/adoption.json").exists()
    blocker.unlink()
    target = b.th("sync","--fetch-only")["target"]
    assert b.th("diff","--incoming")["total_items"] == 2
    (fixture.repository/"README.md").write_text("Incoming\n")
    newest = fixture.commit("Another version")
    result = b.th("sync","--to",target)
    assert result["latest"] == newest and result["adopted"] == target
    assert (b.root/".agents/skills/demo/binary").read_bytes() == b"\0\xff"
    # Avoid overwrite. Subsequent edits and committed conflicts stay visible.
    before = a.git("rev-parse","HEAD")
    plan = a.th("sync", "--dry-run")
    assert plan["head"] == before and plan["has_personal_commits"]
    assert any("recovery ref" in warning for warning in plan["warnings"])
    a.th("sync",exit_code=4)
    assert a.git("rev-parse","HEAD") == before and readme.read_text()=="Unstaged edit\n"
    readme.write_text("Staged edit\n")
    a.th("sync")
    assert readme.read_text()=="Incoming\n"
    (fixture.repository/"AGENTS.md").write_text("Colleague proposal\n")
    fixture.commit("Competing edit")
    clash = a.th("sync",exit_code=4)
    assert "AGENTS.md" in clash["paths"]
    assert (a.root / "AGENTS.md").read_text()=="Private proposal\n"
    # Explicitly resolve that exact team version with native Git. A retry
    # preserves the reviewed content and collapses only the private history.
    a.git("restore","--staged","rules/legacy.md")
    merge = subprocess.run(["git","-c","user.name=Tester","-c","user.email=test@localhost",
                            "merge","--no-commit",clash["target"]],
                           cwd=a.root, env=a.env, capture_output=True)
    assert merge.returncode == 1
    (a.root/"AGENTS.md").write_text("Reviewed resolution\n")
    a.git("add","AGENTS.md")
    a.git("commit","-qm","Reviewed merge")
    a.th("sync")
    assert a.git("rev-list","--count","refs/team/base..HEAD") == "1"
    assert a.git("rev-parse","HEAD^") == clash["target"]
    assert (a.root/"AGENTS.md").read_text() == "Reviewed resolution\n"
    assert private.read_text() == "Private\n"
    shared_schedule(a, b, base, server)
    # Trigger automatic segmentation by truncating a response.
    for index in range(3):
        (fixture.repository/"README.md").write_text(f"Version {index}\n")
        latest = fixture.commit("Checkpoint")
    fixture.fail_packs = 1
    assert b.th("sync")["adopted"] == latest
    assert fixture.fail_packs == 0
    # A second transfer stops after a verified segment. Retain the old base.
    for index in range(4):
        (fixture.repository/"README.md").write_text(f"Segment {index}\n")
        newest = fixture.commit("Segment")
    count = fixture.fetch_count
    fixture.denied_packs = {count+1,count+3,count+4}
    b.th("sync", exit_code=1)
    assert b.git("rev-parse","refs/team/base")==latest
    saved = b.th("status")
    assert saved["verified"] and saved["verified"] not in (newest,latest)
    upgrade(b)
    fixture.denied_packs.clear()
    assert b.th("sync")["adopted"]==newest
    assert b.th("status")["verified"] is None
    interrupted_adoption(b,fixture)
    nested_sources(b)
    interrupted_publication(b, fixture)
    oversized_publication(b, fixture)
    for user in [a,b]:
        user.git("fsck","--strict","--no-dangling")
        assert not user.git("remote")
        assert "binding." not in (user.root/".git/config").read_text()
    print("Git workflows passed: partial publication, later edits, lost receipt, binary, exact adoption, conflict, segmented fetch")


def main():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        fixture = GitFixture(root)
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/th/v1/info":
                    # The Git-only fixture has no reachable identity provider.
                    self.send_error(503)
                    return
                assert self.headers.get("X-Cell-Workspace") == "space-work"
                token = self.headers.get("X-Cell-Session")
                assert token and token.startswith("binding.")
                assert fixture.handle(self,token)
            do_POST = do_GET
            def log_message(self, *args):
                pass

        with ThreadingHTTPServer(("127.0.0.1",0), Handler) as server:
            threading.Thread(target=server.serve_forever,daemon=True).start()
            try:
                if prior := os.environ.get("TH_TEST_V020"):
                    existing_snapshot(root, server, fixture, prior)
                elif os.environ.get("TH_TEST_LARGE_HISTORY")=="1":
                    large_history(root,server,fixture)
                else:
                    flows(root,server,fixture)
            finally:
                server.shutdown()


if __name__=="__main__":
    main()
