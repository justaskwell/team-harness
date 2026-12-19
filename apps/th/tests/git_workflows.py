"""Exercise native Git through the th executable and a loopback service double."""
import json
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
    def __init__(self, root, name, server):
        url = f"http://127.0.0.1:{server.server_port}"
        self.home = configured_home(root, name, url)
        self.root = self.home / "team"
        self.env = dict(os.environ, HOME=str(self.home), GIT_CONFIG_GLOBAL=os.devnull,
                        TH_TEST_CELL_API=url, TH_AUTO_UPDATE="0",
                        TH_TEST_SESSION="binding."+name)
        self.th("init", str(self.root), "--team", "team")

    def th(self, *args, exit_code=0):
        r = subprocess.run([sys.argv[1], *args, "--json"], env=self.env,
                           cwd=self.root if self.root.exists() else self.home,
                           capture_output=True, timeout=180, stdin=subprocess.DEVNULL)
        assert r.returncode == exit_code, (args, r.returncode, r.stdout, r.stderr)
        assert b"binding." not in (r.stdout+r.stderr)
        return json.loads(r.stdout)["data"]

    def git(self, *args):
        return subprocess.check_output(["git", "-c", "commit.gpgsign=false",
                                        "-c", "user.name=Tester", "-c", "user.email=test@localhost",
                                        *args], env=self.env, cwd=self.root).decode().strip()

    def preview(self, *paths):
        return self.th("publish", *paths, "--dry-run")["preview_id"]

    def confirm(self, preview, **flags):
        return self.th("publish", "--confirm", preview, **flags)


def interrupted_adoption(profile, fixture):
    # Pause Git only after the branch and team base have advanced. The client
    # owns the repository lock and prepared index at this point.
    (fixture.repository / "README.md").write_text("Resume this version\n")
    official = fixture.commit("Exercise a real process interruption")
    hooks = profile.home / "test-bin"
    hooks.mkdir()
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
    with subprocess.Popen([sys.argv[1],"sync","--json"],cwd=profile.root,env=env,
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
    assert profile.git("rev-parse","HEAD")==official
    assert (profile.root / ".git/index.lock").exists()
    assert (profile.root/"README.md").read_text()!="Resume this version\n"
    plan = profile.root / ".local/team-harness/adoption.json"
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
    del a.env["TMPDIR"]
    a.th("publish",exit_code=2)
    a.th("publish","README.md",".local","--dry-run",exit_code=2)
    details = a.th("publish", "README.md", "--dry-run")
    assert details["team"] == "team" and details["workspace_id"] == "space-work"
    assert details["connection_id"] == details["account_id"] == "alex"
    assert details["head"] == old_head and details["has_personal_commits"]
    assert any("recovery ref" in warning for warning in details["warnings"])
    preview = details["preview_id"]
    b.confirm(preview,exit_code=2)
    state = a.root / ".local/team-harness"
    snapshot = state / (preview + ".json")
    original = snapshot.read_bytes()
    snapshot.write_text(json.dumps({**json.loads(original), "format": 999}))
    a.confirm(preview,exit_code=4)
    assert fixture.sends == 0
    snapshot.write_bytes(original)
    assert a.th("status","--preview",preview) == details
    assert details["paths"] == ["README.md"] and details["remaining"] == ["AGENTS.md"]
    # An alias is a display choice. The connection and reviewed snapshot are stable.
    registry = a.home / ".config/th/config.json"
    config = json.loads(registry.read_text())
    config["teams"]["renamed"] = config["teams"].pop("team")
    registry.write_text(json.dumps(config))
    assert a.th("status", "--preview", preview) == {**details, "team": "renamed"}
    readme.write_text("Later edit\n")
    receipt = a.confirm(preview)
    assert a.confirm(preview)["commit"] == receipt["commit"]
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
    readme.write_text("Staged edit\n")
    a.git("add","README.md")
    readme.write_text("Unstaged edit\n")
    a.th("publish","README.md","--dry-run",exit_code=2)
    staged = a.preview("--staged","README.md")
    fixture.lose_response = True
    pending = a.confirm(staged,exit_code=5)
    readiness = a.th("status","--for","publish")
    assert not readiness["prerequisites_met"]
    assert readiness["blockers"][0]["request_id"] == pending["request_id"]
    assert fixture.sends == 2
    request = state / ("req-" + staged + ".json")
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
    assert a.th("status","--for","publish")["blockers"][0]["code"] == "ALIGNMENT_REQUIRED"
    a.th("sync")
    assert a.git("show",":README.md") == "Staged edit"
    assert readme.read_text() == "Unstaged edit\n"
    assert a.git("diff","--cached","--name-only") == ""
    assert a.confirm(staged)["commit"] == recovered["commit"]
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
    all_files = a.th("publish","--all","--dry-run")["paths"]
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
    assert not (b.root / ".local/team-harness/adoption.json").exists()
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
    fixture.denied_packs.clear()
    assert b.th("sync")["adopted"]==newest
    assert b.th("status")["verified"] is None
    interrupted_adoption(b,fixture)
    for user in [a,b]:
        user.git("fsck","--strict","--no-dangling")
        assert not user.git("remote")
        assert "binding." not in (user.root/".git/config").read_text()
    print("Git workflows passed: partial publication, later edits, lost receipt, binary, exact adoption, conflict, segmented fetch")


def main():
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        fixture = GitFixture(root)
        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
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
                if os.environ.get("TH_TEST_LARGE_HISTORY")=="1":
                    large_history(root,server,fixture)
                else:
                    flows(root,server,fixture)
            finally:
                server.shutdown()


if __name__=="__main__":
    main()
