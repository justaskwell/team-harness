"""Exercise operator setup with a real local Git checkout and synthetic hosting."""
import json
import os
import subprocess
import tempfile
import threading
from http.server import HTTPServer
from pathlib import Path
from uuid import uuid4
from auth_fixture import Handler, State, Member, TH, session, AUTH


class Setup(Handler):
    def route(self):
        if self.path != AUTH + "workspace":
            return super().route()
        st = self.server.state
        assert self.headers["X-Cell-Session"] == session("alex")
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        action = req["action"]
        if action == "list":
            page = req["page_index"]
            st.pages.append(page)
            items = [dict(name="Example", workspace_id=wid) for wid in st.ids]
            return self.reply(200, dict(page_index=page, page_size=100, total_pages=2,
                                        total_items=len(items), items=items[100*page:100*page+100]))
        wid = req["workspace_id"]
        if action == "create":
            assert json.loads(st.file.read_text())["request"] == req
            assert st.pages[-2:] == [0, 1] and wid not in st.ids
            st.writes.append(req)
            st.ids.append(wid)
            self.close_connection = True
            return
        assert wid in st.ids
        if action == "get":
            return self.reply(200, dict(workspace_id=wid, role="owner", version=1,
                                        name="Example", status="active", owner_account_id="alex"))
        assert action == "members"
        row = dict(workspace_id=wid, account_id=st.owner, role="owner", joined_at="today")
        return self.reply(200, dict(page_index=0, page_size=100, total_pages=1,
                                    total_items=1, items=[row]))


def scenario(root, st, base):
    member = Member("alex", base, root)
    gh = member.home / "gh"
    gh.write_text("""#!/bin/sh
case "$4" in
repos/org/team) echo '{"full_name":"org/team","private":'${PRIVATE:-true}'}';;
repos/org/team/git/ref/heads/main) echo '{"ref":"refs/heads/main","object":{"type":"commit","sha":"'$(git -C seed rev-parse HEAD)'"}}';;
*) exit 1;;
esac
""")
    gh.chmod(0o700)
    member.env["PATH"] = str(member.home) + os.pathsep + member.env["PATH"]
    seed = member.home / "seed"
    generated = member.run("operator", "seed", "seed")
    assert generated["template"] == "workspace" and not (seed / ".git").exists()
    source = Path(__file__).resolve().parents[3] / "examples/workspace"
    for item in source.rglob("*"):
        if item.is_file() and "__pycache__" not in item.parts:
            assert (seed / item.relative_to(source)).read_bytes() == item.read_bytes()
    assert member.run("operator", "seed", "seed", code=4)["code"] == "SEED_NOT_EMPTY"

    def git(*args):
        subprocess.run(["git", *args], env=member.env, cwd=seed, timeout=5,
                       check=True, capture_output=True)

    git("init", "-b", "main")
    git("commit", "--allow-empty", "-m", "empty")
    st.owner = "alex"
    st.ids = [str(uuid4()) for _ in range(101)]
    st.file = member.home / ".th/bootstrap-harness_demo.json"
    st.pages = []
    args = ["operator", "bootstrap", "--space", "harness", "--cell", "demo",
            "--realm", str(uuid4()), "--repository", "org/team", "--branch", "main",
            "--seed", "seed"]
    yes = (b"[y/N] ", "y")
    no = (b"[y/N] ", "n")
    create = ["--create", "Example"]

    def run(options, replies, code):
        st.revoked.clear()
        out = member.terminal(*args, *options, replies=replies, code=code)
        assert "synthetic-" not in out
        if replies and replies[0] == yes:
            assert session("alex") in st.revoked
        return out

    assert member.run(*args, code=2)["code"] == "PRIVATE_TERMINAL_REQUIRED"
    assert "seed" in run(create, [], 2)
    (seed / "README.md").write_text("Team\n")
    git("add", ".")
    git("commit", "-m", "Initialize")
    member.env["PRIVATE"] = "false"
    assert "private" in run(create, [], 2)
    del member.env["PRIVATE"]
    st.apps = ["app", "another"]
    assert "application" in run(create, [], 2)
    st.apps = ["app"]
    run(create, [no], 2)
    run(create, [yes, no], 2)
    assert not st.writes and not st.file.exists()
    out = run(create, [yes, yes], 0)
    assert st.ids[-1] in out and out.count("cell env set") == 4
    assert st.ids[-1] in run(create, [yes], 0)
    assert len(st.writes) == 1
    reuse = ["--reuse", st.ids[100]]
    assert "TH_WORKSPACE_ID " + st.ids[100] in run(reuse, [yes, yes], 0)
    st.owner = "blair"
    assert "Owner" in run(reuse, [yes, yes], 4)
    assert not (member.home / ".th/credentials").exists()
    assert not any(b"synthetic-" in f.read_bytes() for f in st.file.parent.iterdir())
    git("checkout", "-b", "feature")
    git("commit", "--allow-empty", "-m", "work")
    git("checkout", "main")
    git("merge", "--no-ff", "feature", "-m", "Merge")
    assert "linear" in run(create, [], 2)
    assert len(st.writes) == 1
    help_text = subprocess.check_output([TH, "--help"], env=member.env, text=True)
    assert help_text.index("Member commands") < help_text.index("Operator commands")
    assert "--realm" not in help_text
    print("Verified private seed, all pages, lost create, explicit reuse, sole owner and session disposal")


with tempfile.TemporaryDirectory() as work, HTTPServer(("127.0.0.1", 0), Setup) as server:
    server.state = State()
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        scenario(Path(work), server.state, f"http://127.0.0.1:{server.server_port}")
    finally:
        server.shutdown()
        thread.join(timeout=5)
        if server.state.failures:
            raise server.state.failures[0]
