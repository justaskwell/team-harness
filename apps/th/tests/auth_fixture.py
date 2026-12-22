"""Run the actual CLI against isolated Cell-shaped identity and Git fixtures."""
import errno
import fcntl
import json
import schema_check
import os
import pty
import re
import select
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from uuid import UUID, uuid4

from git_fixture import GitFixture

WORKSPACE = "ws-harness"
AUTH = "/applications/harness/auth/"
ORIGIN = "http://127.0.0.1:13315"
USERS = ("alex", "blair")
TARGET_PROMPT = b"known team): "
TH = str(Path(sys.argv[1]).resolve())


def session(name):
    return f"binding.synthetic-{name}"


class State:
    def __init__(self):
        self.members = {"alex": "owner"}
        self.version = 1
        self.directory_only = False
        self.drop_account = False
        self.invites = {}
        self.writes = []
        self.revoked = set()
        self.binding = "binding"
        self.apps = ["app"]
        self.drop = None
        self.failures = []
        self.git = None


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, data=None):
        body = json.dumps(data or {}).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        try:
            self.route()
        except Exception as error:
            self.server.state.failures.append(error)
            self.reply(500)

    do_POST = do_GET

    def route(self):
        st = self.server.state
        token = self.headers.get("X-Cell-Session")
        user = next((x for x in USERS if session(x) == token), None)
        if self.path == "/th/v1/info":
            assert self.command == "GET" and token is None
            return self.reply(200, dict(space="harness", workspace_id=WORKSPACE))
        if self.path.startswith("/th/v1/"):
            if user not in st.members or token in st.revoked:
                return self.reply(403)
            assert self.headers["X-Cell-Workspace"] == WORKSPACE
            if self.path == "/th/v1/publishes" and st.members[user] == "viewer":
                return self.reply(403)
            assert st.git and st.git.handle(self, user)
            return
        assert self.path.startswith(AUTH) and self.command == "POST"
        assert self.headers["Origin"] == ORIGIN
        action = self.path[len(AUTH):]
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if action == "applications":
            assert body == {} and token is None
            apps = [dict(provider="google", entry="web", id=x, client_id="different")
                    for x in st.apps]
            return self.reply(200, dict(binding_id=st.binding, items=apps))
        if not user or token in st.revoked:
            return self.reply(401, dict(message="sensitive internal diagnostics"))
        if action == "account":
            if st.drop_account:
                st.drop_account -= 1
                self.close_connection = True
                return
            return self.reply(200, dict(account=dict(id=user, display_name="same"),
                                        session=dict(account_id=user, identity_id=user, application_id="app"),
                                        identities=[dict(id=user,provider="google",email=user+"@example.org",verified_at="today")]))
        if action == "revoke":
            st.revoked.add(token)
            return self.reply(200, dict(status="confirmed", revoked=True,
                                        operation_id=body["operation_id"]))
        if action == "workspace" and st.directory_only:
            if body["action"] == "get":
                return self.reply(400, dict(name="INVALID_WORKSPACE_COMMAND"))
            assert body["action"] == "list" and "workspace_id" not in body
            rows = [dict(workspace_id=f"other-{n}", role="owner") for n in range(100)]
            if user in st.members:
                rows.append(dict(workspace_id=WORKSPACE, role=st.members[user], version=st.version, status="active"))
            i = body["page_index"]
            return self.reply(200,dict(items=rows[100*i:100*(i+1)],page_index=i,page_size=100,
                                       total_items=len(rows),total_pages=(len(rows)+99)//100))
        assert action == "workspace" and body["workspace_id"] == WORKSPACE
        self.workspace(st, user, body)

    def workspace(self, st, user, body):
        role = st.members.get(user)
        action = body["action"]
        if action == "get" and role:
            return self.reply(200, dict(workspace_id=WORKSPACE, role=role,
                                        status="active", version=st.version))
        if action in ("preview", "accept"):
            record = st.invites.get(body["secret"])
            if not record or record["status"] != "pending":
                return self.reply(409)
            if action == "preview":
                return self.reply(200, dict(workspace_id=WORKSPACE, workspace_name="Example",
                                            invite_id=record["id"], role=record["role"],
                                            expires_at=record["expires_at"], status="active"))
            assert record["id"] == body["invite_id"] and not role
            st.members[user] = record["role"]
            record["status"] = "used"
            return self.write_receipt(st, body)
        if not role or (action != "members" and action != "leave" and role != "owner"):
            return self.reply(403)
        if action in ("members", "invite_history"):
            if action == "members":
                items = [dict(account_id=uid, display_name="same", role=r,
                              workspace_id=WORKSPACE, joined_at="2026-08-19T00:00:00Z")
                         for uid, r in sorted(st.members.items())]
            else:
                items = list(st.invites.values())
            start, size = body["page_index"], body["page_size"]
            assert 1 <= size <= 100
            return self.reply(200, dict(items=items[start*size:(start+1)*size], page_index=start,
                                        page_size=size, total_items=len(items),
                                        total_pages=(len(items)+size-1)//size))
        assert body["expected_version"] == st.version
        if action == "invite":
            secret = "i_" + uuid4().hex
            invitation = dict(id=str(uuid4()), role=body["role"], status="pending",
                              workspace_id=WORKSPACE, expires_at="2099-01-01T00:00:00Z")
            st.invites[secret] = invitation
            return self.write_receipt(st, body, invite=invitation, secret=secret)
        if action == "revoke":
            [item] = [v for v in st.invites.values() if v["id"] == body["invite_id"]]
            item["status"] = "revoked"
        elif action == "change":
            st.members[body["account_id"]] = body["role"]
        elif action in ("remove", "leave"):
            del st.members[user if action == "leave" else body["account_id"]]
        else:
            raise AssertionError(action)
        self.write_receipt(st, body)

    def write_receipt(self, st, body, **fields):
        operation = UUID(body["operation_id"])
        assert operation not in st.writes
        st.writes.append(operation)
        st.version += 1
        if body["action"] == st.drop:
            st.drop = None
            self.close_connection = True
            return
        self.reply(200, dict(workspace_id=WORKSPACE, version=st.version, **fields))


class Member:
    def __init__(self, name, base, home):
        self.home = home / name
        self.home.mkdir()
        (self.home / ".gitconfig").write_text(f"[user]\nname = {name}\nemail = {name}@example.org\n")
        self.team = base + "/th/"
        self.env = dict(PATH=os.environ["PATH"], HOME=str(self.home), TH_AUTO_UPDATE="0",
                        TH_TEST_SESSION=session(name), TH_TEST_CELL_API=base,
                        GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
                        GIT_AUTHOR_NAME=name, GIT_COMMITTER_NAME=name,
                        GIT_AUTHOR_EMAIL=name+"@example.org", GIT_COMMITTER_EMAIL=name+"@example.org",
                        NO_PROXY="127.0.0.1")

    def run(self, *args, code=0):
        result = subprocess.run([TH, *args, "--json"], cwd=self.home, env=self.env,
                                capture_output=True, stdin=subprocess.DEVNULL, timeout=20)
        assert b"synthetic-" not in result.stdout + result.stderr
        assert b"sensitive internal" not in result.stdout + result.stderr
        value = json.loads(result.stdout)
        assert result.returncode == code, (args[0], result.returncode, value.get("code"))
        if not code:
            schema_check.check(args, value["data"])
        return value["data"] if code == 0 else value

    def terminal(self, *args, replies=(), code=0):
        # Give the child a private controlling tty without changing our own.
        master, slave = pty.openpty()
        attach = ("import fcntl,os,sys,termios;"
                  "fcntl.ioctl(0,termios.TIOCSCTTY,0);os.execv(sys.argv[1],sys.argv[1:])")
        child = subprocess.Popen([sys.executable, "-c", attach, TH, *args],
                                 cwd=self.home, env=self.env, start_new_session=True,
                                 stdin=slave, stdout=slave, stderr=slave)
        os.close(slave)
        pending = list(replies)
        buf = bytearray()
        deadline = time.monotonic() + 20
        try:
            while time.monotonic() < deadline:
                if not select.select([master], [], [], 0.15)[0]:
                    if child.poll() is not None:
                        break
                    continue
                try:
                    chunk = os.read(master, 4096)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
                if not chunk:
                    break
                buf.extend(chunk)
                if pending and buf.endswith(pending[0][0]):
                    _, reply = pending.pop(0)
                    os.write(master, reply if isinstance(reply, bytes) else (reply+"\n").encode())
            assert child.wait(timeout=1) == code and not pending, (args[0], child.returncode)
            return buf.decode()
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            os.close(master)

    def login(self, link, accept=None, code=0, paste=None):
        steps = [(TARGET_PROMPT, paste if paste is not None else link), (b"[y/N] ", "y")]
        if accept is not None:
            steps.append((b"[y/N] ", accept))
        output = self.terminal("login", replies=steps, code=code)
        assert "hidden" not in output and "synthetic-" not in output
        if code == 0 and not (self.home / "work").exists():
            assert re.search(r"th init ~/(harness(?:-[a-f0-9]+)?) --team \1\s", output)
        if link:
            assert link in output.split("Sign in to ", 1)[0]
        if "join#" in link:
            assert output.count(link) == 1
        if accept is not None:
            assert "with blair@example.org?" in output

    def work(self, *args, code=0):
        return self.run("--workspace", "work", *args, code=code)

    def invite(self, role):
        out = self.terminal("member", "invite", "--role", role)
        [link] = [line for line in out.splitlines() if line.startswith(self.team+"join#")]
        return link

    def check_storage(self, secrets):
        config = (self.home/".th/config.json").read_text()
        assert "synthetic-" not in config and not any(secret in config for secret in secrets)


def recover_team(member):
    # Keep the active work checkout registered while recovering another path.
    root = (member.home / "retired work").resolve()
    args = ["init", str(root), "--team", "harness"]
    initial = member.run(*args)
    old = root.rename(member.home / "saved")
    registry = member.home / ".th/config.json"
    saved = registry.read_bytes()
    rejected = member.terminal(*args, replies=[(b"[y/N] ", "")], code=2)
    assert "CANCELLED" in rejected and not root.exists() and registry.read_bytes() == saved
    root.mkdir()
    # An omitted or different team must never silently repurpose a registration.
    assert member.run("init", root, code=4)["code"] == "WORKSPACE_CONFLICT"
    assert registry.read_bytes() == saved
    other = json.loads(saved)
    other["teams"]["other"] = dict(other["teams"]["harness"], connection_id=str(uuid4()),
                                    workspace_id="other")
    registry.write_text(json.dumps(other))
    mismatch = member.run("init", root, "--team", "other", code=4)
    assert mismatch["code"] == "WORKSPACE_CONFLICT" and "forget_args" not in mismatch["data"]
    assert json.loads(registry.read_bytes()) == other
    registry.write_bytes(saved)

    out = member.terminal(*args, "--non-interactive", code=4)
    assert "STALE_REGISTRATION" in out and "[y/N]" not in out
    result = json.loads(member.terminal(*args, "--json", code=4))
    assert result["status"] == "conflict" and result["code"] == "STALE_REGISTRATION"
    data = result["data"]
    assert data["next_action"] == "workspace.forget" and data["mode"] == "team"
    assert data["team"] == "harness" and data["local_id"] == initial["local_id"]
    assert data["path"] == str(root) and data["retry_args"] == args
    assert data["forget_args"] == ["workspace", "forget", str(root), "--stale", initial["local_id"]]
    assert registry.read_bytes() == saved and not any(root.iterdir())
    assert member.run(*data["forget_args"])["forgotten"]
    recovered = member.run(*data["retry_args"])
    assert recovered["created"] and recovered["local_id"] != initial["local_id"]
    assert (root / "AGENTS.md").read_bytes() == (old / "AGENTS.md").read_bytes()

    root.rename(member.home / "saved again")
    root.mkdir()
    saved = registry.read_bytes()
    with registry.with_name("registry.lock").open() as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        busy = member.terminal(*args, replies=[(b"[y/N] ", "y")], code=4)
        assert "BUSY" in busy and registry.read_bytes() == saved
        assert not list(root.iterdir()), "busy registration left an unusable checkout"
    member.terminal(*args, replies=[(b"[y/N] ", "y")])
    final = member.run("--workspace", root, "whoami")
    assert final["verified"] and final["team"] == "harness" and final["role"] == "owner"
    assert (root / "AGENTS.md").read_bytes() == (old / "AGENTS.md").read_bytes()
    assert member.work("whoami")["connection_id"] == final["connection_id"]


def two_accounts(base, root):
    profile = Member("both", base, root)
    first = None
    for user, role in zip(USERS, ("owner", "viewer")):
        profile.env["TH_TEST_SESSION"] = session(user)
        profile.login(profile.team)
        teams = json.loads((profile.home / ".th/config.json").read_text())["teams"]
        alias, = [k for k, v in teams.items() if v["account_id"] == user]
        profile.run("init", user, "--team", alias)
        who = profile.run("--workspace", user, "whoami")
        assert (who["account_id"], who["role"]) == (user, role)
        if first is None:
            first = who
    assert first["connection_id"] != who["connection_id"]
    assert profile.run("whoami", code=2)["code"] == "TEAM_REQUIRED"
    assert profile.run("--workspace", "alex", "whoami", "--team", alias, code=4)["code"] == "TEAM_MISMATCH"
    assert profile.run("--workspace", "alex", "whoami", code=1)["code"] == "INVALID_IDENTITY_DATA"
    offline = profile.home / "unmounted"
    (profile.home / "alex").rename(offline)
    assert any(item["storage"] == "unavailable" for item in profile.run("workspace", "list")["items"])
    assert profile.run("--workspace", "blair", "whoami") == who
    offline.rename(profile.home / "alex")
    profile.env["TH_TEST_SESSION"] = session("alex")
    assert profile.run("--workspace", "alex", "whoami") == first


def scenario(root, st, base):
    st.git = GitFixture(root)
    a, b = [Member(name, base, root) for name in USERS]
    assert a.run("login", a.team, code=3)["code"] == "LOGIN_REQUIRED"
    st.apps.append("second")
    assert a.run("login", a.team, code=2)["code"] == "APPLICATION_REQUIRED"
    assert a.run("login", a.team, "--application", "app", code=3)["code"] == "LOGIN_REQUIRED"
    st.apps.pop()
    # Echo while typing, support normal terminal editing and require fresh consent.
    assert a.run("login", code=2)["code"] == "TARGET_REQUIRED"
    assert "CANCELLED" in a.terminal("login", replies=[(TARGET_PROMPT, b"\x04")], code=2)
    edited = a.terminal("login", replies=[
        (TARGET_PROMPT, a.team.encode()+b"x"),
        ((a.team+"x").encode(), b"\x7f\r"),
        (b"[y/N] ", "n"),
    ], code=2)
    assert "Sign in to "+a.team+" " in edited and "CANCELLED" in edited
    assert "CANCELLED" in a.terminal("login", replies=[
        (TARGET_PROMPT, a.team+"\ny"), (b"[y/N] ", "n")
    ], code=2)
    a.login(a.team, paste="  "+a.team+"  ")
    a.login("")  # Enter reuses the only known team.
    assert a.run("whoami")["role"] == "owner"
    st.drop_account = 2
    unknown = a.run("status", "--for", "member.list")
    assert unknown["prerequisites_met"] is None
    assert unknown["blockers"][0]["code"] == "IDENTITY_UNAVAILABLE"
    st.drop_account = 1
    assert a.run("whoami")["verified"] and not st.drop_account
    st.directory_only = True
    assert a.run("whoami")["role"] == "owner"
    st.members.clear()
    assert a.run("whoami", code=3)["code"] == "ACCESS_DENIED"
    st.members["alex"] = "owner"
    st.directory_only = False
    st.binding = "changed"
    assert a.run("whoami", code=3)["code"] == "TEAM_BINDING_CHANGED"
    st.binding = "binding"
    assert a.run("member", "invite", code=2)["code"] == "PRIVATE_TERMINAL_REQUIRED"
    assert not st.invites
    st.drop = "invite"
    a.terminal("member", "invite", code=5)
    a.terminal("member", "invite", code=5)
    [lost] = a.run("member", "invitations")["items"]
    assert len(st.invites) == 1
    a.run("member", "revoke", lost["id"], "--confirm", "wrong", code=2)
    def review(member, action, *args):
        data = member.run("member", action, *args, "--team", "harness", "--review")
        assert data["mode"] == "review" and data["plan"]["operation"] == "member."+action
        assert data["confirm_command"][-2] == data["review_id"]
        return data["review_id"]
    revoke = review(a,"revoke",lost["id"])
    key = a.run("whoami")["connection_id"]
    scope = a.home/".th/reviews"/key
    path = scope/(revoke+".json")
    assert path.stat().st_mode & 0o777 == 0o600 and scope.stat().st_mode & 0o777 == 0o700
    assert not any(secret in path.read_text() for secret in st.invites)
    def confirm(member, action, token, code=0):
        return member.run("member", action, "--team", "harness", "--confirm", token, code=code)
    path.chmod(0o644)
    confirm(a,"revoke",revoke,4)
    path.chmod(0o600)
    registry=a.home/".th/config.json"
    original=registry.read_bytes()
    cfg=json.loads(original)
    cfg["teams"]["harness"]["connection_id"]=str(uuid4())
    registry.write_text(json.dumps(cfg))
    confirm(a,"revoke",revoke,4)
    registry.write_bytes(original)
    other=scope/(review(a,"revoke",lost["id"])+".json")
    def age(p,seconds):
        t=time.time()-seconds
        os.utime(p,(t,t))
    age(other,30*86400-60)
    assert not a.run("cleanup","--dry-run")["candidates"]
    age(other,30*86400)
    plan=a.run("cleanup","--dry-run")
    assert plan["mode"]=="dry_run" and "review_id" not in plan and other.exists()
    assert any(Path(row["path"]).name==other.name for row in plan["candidates"])
    lock=os.open(scope, os.O_RDONLY)
    try:
        fcntl.flock(lock,fcntl.LOCK_EX|fcntl.LOCK_NB)
        confirm(a,"revoke",revoke,4)
        a.run("cleanup")
        assert other.exists()
    finally:
        os.close(lock)
    a.run("cleanup")
    assert path.exists() and not other.exists()
    st.drop = "revoke"
    confirm(a,"revoke",revoke)
    confirm(a,"revoke",revoke,4)
    assert not path.exists()
    assert not a.run("member", "invitations")["items"]
    link = a.invite("viewer")
    assert b.run("login", link, code=3)["code"] == "LOGIN_REQUIRED"
    b.login(link, "n", 2)
    assert "blair" not in st.members
    st.drop = "accept"
    b.login(link, "y", paste="\x1b[200~"+link+"\x1b[201~")
    assert b.run("whoami")["role"] == "viewer"
    two_accounts(base, root)
    b.run("member", "role", "alex", "viewer", code=3)
    a.run("member", "role", "same", "editor", code=2)
    a.run("member", "role", "alex", "editor", code=3)
    a.run("member", "leave", "--confirm", "alex", code=3)
    for profile in (a, b):
        profile.run("init", "work", "--team", "harness")
    recover_team(a)
    assert not b.work("status", "--for", "publish")["prerequisites_met"]
    b.work("publish", "README.md", "--apply", code=3)
    draft = b.home / "work/AGENTS.md"
    draft.write_text("A private working draft.\n")
    script = b.home / "work/.agents/skills/diagnose/SKILL.md"
    script.parent.mkdir(parents=True)
    text = "---\nname: diagnose\ndescription: Diagnose timeouts.\n---\n\n# Inspect the failing request\n"
    script.write_text(text)
    preview = b.work("publish", ".agents/skills/diagnose", "--review", "-m", "Add diagnostics")
    identity = b.work("whoami")
    for key in ("team", "connection_id", "workspace_id", "account_id"):
        assert preview[key] == identity[key]
    assert not preview["has_personal_commits"]
    assert not any("recovery ref" in warning for warning in preview["warnings"])
    denial=b.work("publish", "--confirm", preview["review_id"], code=3)
    assert denial["data"]["status"] == "rejected"
    b.work("publish", "AGENTS.md", "--apply", code=3)
    assert st.git.sends == 0
    # Force a real second Cell page during role verification after the write.
    extras = {f"test-{i}": "viewer" for i in range(100)}
    st.members.update(extras)
    a.run("member", "role", "blair", "editor")
    assert a.run("member", "list", "--limit", "1")["total_items"] == 102
    for extra in extras:
        del st.members[extra]
    assert b.work("status", "--for", "publish")["prerequisites_met"]
    b.work("publish","--confirm",preview["review_id"],code=4)
    revised=b.work("publish",".agents/skills/diagnose","--review","-m","Add diagnostic Skill")
    receipt = b.work("publish", "--confirm", revised["review_id"])
    assert receipt["commit"] == st.git.git("rev-parse", "HEAD")
    assert st.git.sends == 1 and draft.read_text() == "A private working draft.\n"
    a.work("sync")
    assert (a.home / "work/.agents/skills/diagnose/SKILL.md").read_text() == text
    assert (a.home / "work/AGENTS.md").read_text() == "Use the team skills.\n"
    assert a.work("skill", "show", "diagnose")
    # The default message needs no response. Editing it is optional.
    message_prompt=b"New message (Enter keeps the current message): "
    publish_prompt=b"Publish these changes? [y/N, e to edit message] "
    args=("--workspace","work","publish","AGENTS.md")
    draft.write_text("Line one\nLine two\x1b[31m\n")
    before=st.git.git("rev-parse","HEAD")
    for replies in [
        [(publish_prompt,"n")],
        [(publish_prompt,b"\x04")],
        [(publish_prompt,"e"),(message_prompt,"Draft title\ny"),(publish_prompt,"n")],
        [(publish_prompt,"e"),(message_prompt,b"\x04")],
    ]:
        b.terminal(*args,replies=replies,code=2)
        assert st.git.git("rev-parse","HEAD")==before
    output=b.terminal(*args,replies=[(publish_prompt,"y")])
    assert "diff --git" in output and "\n+Line one\r\n+Line two" in output
    assert "\x1b" not in output and '"patch":' not in output
    assert "100644" in output and "Remaining local" in output
    assert "New message" not in output and "Published successfully" in output
    assert st.git.git("show","HEAD:AGENTS.md")==draft.read_text().strip()
    assert st.git.sends==2
    assert "Nothing to publish" in b.terminal(*args)
    assert "Nothing to publish" in b.terminal("--workspace","work","publish")
    # An eligible, unchanged path succeeds even if other edits remain.
    draft.write_text("Local only\n")
    catalog = b.home / "work/repositories.yaml"
    catalog.write_text("version: 1\nrepositories: []\n# team catalog\n")
    state = b.home / "work/.git/th"
    objects = b.home / "work/.git/objects"
    def snapshot():
        return sorted((str(p), p.read_bytes()) for d in (state, objects)
                      for p in d.rglob("*") if p.is_file())
    prior = snapshot()
    index = (b.home / "work/.git/index").read_bytes()
    inspected = b.work("publish", "repositories.yaml", "--dry-run")
    assert inspected["mode"] == "dry_run" and "review_id" not in inspected
    assert "confirm_command" not in inspected and "team catalog" in inspected["patch"]
    assert snapshot() == prior and (b.home / "work/.git/index").read_bytes() == index
    assert st.git.sends == 2
    b.work("publish", "repositories.yaml", code=2)
    b.work("publish", "--apply", code=2)
    b.work("publish", "repositories.yaml", "--apply", "--dry-run", code=2)
    b.work("publish", "repositories.yaml", ".agents/skills/typo", "--apply", code=2)
    assert st.git.sends == 2
    published = b.work("publish", "repositories.yaml", "--apply")
    assert published["commit"] == st.git.git("rev-parse","HEAD")
    prior = snapshot()
    assert b.work("publish", "repositories.yaml", "--apply")["changed"] is False
    assert b.work("publish", "repositories.yaml", "--dry-run")["changed"] is False
    assert b.work("publish", "repositories.yaml", "--review")["changed"] is False
    assert snapshot() == prior and st.git.sends == 3
    assert draft.read_text()=="Local only\n"
    assert b.work("publish", "repositories.yaml", code=2)["code"] == "PREVIEW_REQUIRED"
    b.work("publish", ".agents/skills/missing", "--apply", code=2)
    a.work("sync")
    assert (a.home/"work/repositories.yaml").read_text()==catalog.read_text()
    assert (a.home/"work/AGENTS.md").read_text().startswith("Line one")
    # A lost response on the direct path can be resolved with ordinary status.
    catalog.write_text(catalog.read_text()+"# another change\n")
    st.git.lose_response = True
    pending = b.work("publish","repositories.yaml","--apply",code=5)
    assert pending["code"] == "RECEIPT_PENDING"
    b.work("publish","repositories.yaml","--apply",code=5)
    current = b.terminal("--workspace","work","status")
    assert "Published successfully" in current and " sync" in current
    assert "request_id" not in current and st.git.sends == 4
    b.work("sync")
    assert st.git.sends == 4 and draft.read_text() == "Local only\n"
    # Picking a file and editing its title still sends only that whole file.
    readme = b.home / "work/README.md"
    readme.write_text("A note for everyone.\n")
    picker = b"Select numbers separated by spaces, 'all', or Enter to cancel: "
    b.terminal("--workspace", "work", "publish", replies=[(picker, "")], code=2)
    assert st.git.sends == 4
    output = b.terminal("--workspace", "work", "publish", replies=[
        (picker, "2"), (publish_prompt, "e"), (message_prompt, "Share a note"), (publish_prompt, "y")
    ])
    assert "Remaining local  1" in output and "AGENTS.md" in output
    assert st.git.sends == 5 and st.git.git("log", "-1", "--format=%s") == "Share a note"
    updated = a.terminal("--workspace", "work", "sync")
    assert "README.md" in updated and "AGENTS.md" not in updated
    assert (a.home / "work/README.md").read_text() == readme.read_text()
    assert (a.home / "work/AGENTS.md").read_text().startswith("Line one")
    spare = a.invite("viewer")
    b.login(spare, paste="\x1b[200~  "+spare+"  \n\x1b[201~")
    assert b.run("whoami")["role"] == "editor" and len(a.run("member", "invitations")["items"]) == 1
    first = a.run("member", "list", "--limit", "1")
    second = a.run("member", "list", "--limit", "1", "--cursor", first["next_cursor"])
    assert first["items"][0]["member_id"] != second["items"][0]["member_id"]
    stale=review(a,"remove","blair")
    a.run("member","role","blair","viewer")
    confirm(a,"remove",stale,4)
    assert st.members["blair"]=="viewer"
    confirm(a,"remove",review(a,"remove","blair"))
    assert b.run("whoami", code=3)["code"] == "ACCESS_DENIED"
    b.work("sync", code=3)
    assert draft.read_text() == "Local only\n" and script.read_text() == text
    b.login(spare, "y")
    confirm(b,"leave",review(b,"leave"))
    assert "blair" not in st.members
    assert a.run("logout")["remote_confirmed"]
    assert a.run("whoami", code=3)["code"] == "LOGIN_REQUIRED"
    for profile in (a, b):
        profile.check_storage(st.invites)


def main():
    with tempfile.TemporaryDirectory() as work, HTTPServer(("127.0.0.1", 0), Handler) as server:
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


if __name__ == "__main__":
    main()
