"""Loopback-only service double with a real Git repository and smart HTTP."""
import base64
import json
import os
from pathlib import Path
import subprocess


class GitFixture:
    def __init__(self, tmp_path):
        self.repository = Path(tmp_path) / "official"
        self.repository.mkdir(parents=True)
        self.receipts = {}
        self.sends = 0
        self.lose_response = False
        self.block_fetch = False
        self.fail_packs = 0
        self.fetch_count = 0
        self.denied_packs = set()
        self.git("init", "-q", "-b", "main")
        (self.repository / "AGENTS.md").write_text("Use the team skills.\n")
        (self.repository / "README.md").write_text("Team\n")
        (self.repository / "repositories.yaml").write_text("version: 1\nrepositories: []\n")
        self.commit("Initial team version")

    def git(self, *args, data=None):
        return subprocess.check_output(
            ["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@localhost",
             "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null", *args],
            input=data, cwd=self.repository,
            env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull}).decode().strip()

    def commit(self, message, author=None):
        self.git("add", "-A")
        if author is None:
            self.git("commit", "-qm", message)
        else:
            self.git("commit", "--author", f"{author['name']} <{author['email']}>", "-qm", message)
        return self.git("rev-parse", "HEAD")

    def _transport(self, handler, path, data):
        env = dict(os.environ, GIT_HTTP_EXPORT_ALL="1",
                   GIT_PROJECT_ROOT=str(self.repository.parent),
                   PATH_INFO="/official" + path, REQUEST_METHOD=handler.command,
                   QUERY_STRING=handler.path.partition("?")[2],
                   CONTENT_TYPE=handler.headers.get("Content-Type", ""),
                   CONTENT_LENGTH=str(len(data)),
                   HTTP_GIT_PROTOCOL=handler.headers.get("Git-Protocol", ""))
        fetch = b"command=fetch" in data
        if fetch:
            self.fetch_count += 1
        raw = subprocess.check_output(["git", "http-backend"], env=env, input=data)
        headers, _, body = raw.partition(b"\r\n\r\n")
        handler.send_response(200)
        for line in headers.decode().splitlines():
            name, value = line.split(":", 1)
            handler.send_header(name, value.strip())
        handler.send_header("Content-Length", str(len(body)))
        handler.end_headers()
        if fetch and (self.fail_packs or self.fetch_count in self.denied_packs):
            self.fail_packs = max(0,self.fail_packs - 1)
            body = body[:16]
            handler.close_connection = True
        handler.wfile.write(body)

    def handle(self, handler, member):
        path = handler.path.partition("?")[0]
        if not path.startswith("/th/v1/"):
            return False
        path = path[len("/th/v1/"):]
        data = handler.rfile.read(int(handler.headers.get("Content-Length", 0)))

        def reply(code, value):
            wire = json.dumps(value).encode()
            handler.send_response(code)
            handler.send_header("Content-Type", "application/json")
            handler.send_header("Content-Length", str(len(wire)))
            handler.end_headers()
            handler.wfile.write(wire)
            return True

        if path == "secrets":
            # Older deployments may not have a Secrets endpoint.
            return reply(404, {})
        if path.startswith("git/workspace/"):
            if self.block_fetch:
                return reply(403, {})
            self._transport(handler, path[len("git/workspace"):], data)
            return True
        head = self.git("rev-parse", "HEAD")
        tree = self.git("rev-parse", "HEAD^{tree}")
        if path == "head":
            return reply(200, dict(head=head, tree=tree, branch="main"))
        req = json.loads(data)
        if path == "checkpoints":
            commits = []
            for row in self.git("log", "--format=%H %T %P", req["head"]).splitlines():
                sha, tree, *parents = row.split()
                commits.append(dict(sha=sha, tree=tree, parent=parents[0] if parents else None))
            return reply(200, dict(head=head, commits=commits))
        if path not in ("publishes", "publishes/lookup"):
            return reply(404, {})
        rid = req["request_id"]
        author = req.get("author")
        name = req.get("team_account_name")
        key = (member, rid, req["base"], req["message"], req["expected_tree"],
               json.dumps(author, sort_keys=True), name)
        if path == "publishes":
            self.sends += 1
        if req.get("continuation") == "expired":
            return reply(400, {"name":"invalid_continuation"})
        if key in self.receipts:
            return reply(200, self.receipts[key])
        if head != req["base"]:
            return reply(409, {"name": "team_version_changed", "data": {"request_id": rid}})
        if path.endswith("lookup"):
            return reply(202, dict(head=head, request_id=rid, reason="base_current"))
        assert req["scope"] == [f["path"] for f in req["files"]]
        for file in req["files"]:
            dst = (self.repository / file["path"]).resolve()
            assert self.repository.resolve() in dst.parents and ".git" not in dst.parts
            if "sha" in file and file["sha"] is None:
                dst.unlink()
                continue
            dst.parent.mkdir(exist_ok=True, parents=True)
            if "content" in file:
                dst.write_bytes(file["content"].encode())
            if "base64" in file:
                dst.write_bytes(base64.b64decode(file["base64"]))
            dst.chmod(0o755 if file["mode"] == "100755" else 0o644)
        self.git("add", "-A")
        assert self.git("write-tree") == req["expected_tree"]
        message = req["message"]
        if name is not None:
            message += f"\n\nTeam-Harness-Request: {rid}\nTeam-Account: {name}\nTeam-Account-ID: {member}"
        elif author is not None:
            message += f"\n\nTeam-Harness-Request: {rid}\nTeam-Account: {member}"
        commit = self.commit(message, author)
        result = dict(commit=commit, tree=req["expected_tree"], request_id=rid)
        self.receipts[key] = result
        if self.lose_response:
            self.lose_response = False
            handler.close_connection = True
            return True
        return reply(201, result)
