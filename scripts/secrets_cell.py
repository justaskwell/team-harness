#!/usr/bin/env python3
"""Exercise team Secrets in an isolated, offline Cell development session."""
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import subprocess
import tempfile
import uuid


def check(condition, stage):
    if not condition:
        raise SystemExit(f"Failed during {stage}. Sensitive response omitted.")


class Sandbox:
    def __init__(self, root, cell, *, source=None):
        self.root = root
        self.cell = cell
        if source is None:
            self.realm, self.team, self.user = (str(uuid.uuid4()) for _ in range(3))
        else:
            self.realm, self.team, self.user = source.realm, source.team, source.user
        self.other, self.peer = (str(uuid.uuid4()) for _ in range(2))
        self.env = {
            "PATH": os.environ["PATH"],
            "HOME": str(root),
            "CARGO_HOME": os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
            "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
            "CARGO_NET_OFFLINE": "true",
        }
        # Copy build inputs only. Exclude local Cell sessions, config and artifacts.
        for name in ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml",
                     "apps/th-server/cell.json", "apps/th-server/.cargo/config.toml"]:
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(name, root / name)
        for parent in ["apps", "crates", "modules"]:
            for manifest in Path(parent).glob("*/Cargo.toml"):
                target = root / manifest.parent
                target.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(manifest, target / "Cargo.toml")
                shutil.copytree(manifest.parent / "src", target / "src")
        self.app = root / "apps/th-server"
        shutil.copytree("apps/th-server/_cell", self.app / "_cell")
        self.config = root / "test.env"
        with self.config.open("x", encoding="utf-8") as stream:
            self.config.chmod(0o600)
            stream.write(f"TH_REALM_ID={self.realm}\nTH_WORKSPACE_ID={self.team}\n")
            stream.write("TH_SECRETS_KEK=" + base64.b64encode(os.urandom(32)).decode() + "\n")

    @contextmanager
    def role(self, role, *, config=None):
        args = [self.cell, "dev", "--no-watch", "--realm", self.realm,
                "--user", self.user, "--user", self.peer, "--workspace", self.team,
                "--workspace", self.other, "--workspace-role", role, "--env-file", config or self.config]
        dev = subprocess.Popen(args, cwd=self.app, env=self.env, start_new_session=True,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            self.call("invoke", "/health", "--wait-ready-ms", "120000", timeout=130)
            check(dev.poll() is None, "local Cell startup")
            yield
        finally:
            if dev.poll() is None:
                os.killpg(dev.pid, signal.SIGINT)
                try:
                    dev.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    os.killpg(dev.pid, signal.SIGKILL)
                    dev.wait(timeout=4)

    def call(self, *args, body=None, timeout=12):
        response = subprocess.run(
            [self.cell, *args, "--json"], cwd=self.app, env=self.env,
            input=json.dumps(body).encode() if body is not None else None,
            capture_output=True, timeout=timeout, check=False,
        )
        check(response.returncode == 0, f"local Cell {args[0]} with cached build inputs")
        return json.loads(response.stdout)

    def request(self, payload=None, *, peer=False, target=None, status=200):
        args = ["/v1/secrets", "--timeout-ms", "8000"]
        if target != "anonymous":
            args.extend(["--user", self.peer if peer else self.user,
                         "--workspace", target or self.team])
        if payload is not None:
            args.extend(["--body-json", "@/dev/stdin"])
        reply = self.call("invoke", *args, body=payload)
        actual = reply.get("business_status")
        check(actual in (status if isinstance(status, tuple) else (status,)), "HTTP status")
        return reply["body"]

    def record(self, action, **options):
        return self.call("resource", "kv", action, "--realm", self.realm,
                         "--workspace", self.team, "--input", "-",
                         body={"key": "team-harness/secrets/v1", "data_scope": "workspace", **options})


def write(revision, value, name="UNLISTED"):
    return {"expected_revision": revision, "operation_id": uuid.uuid4().hex,
            "name": name, "value": value, "action": "set"}


def verify_restore(source, backup, expected):
    # Start with empty local storage and an independent wrapping key.
    with tempfile.TemporaryDirectory(prefix="th-restore-") as home:
        restored = Sandbox(Path(home), source.cell, source=source)
        with restored.role("editor"):
            restored.record("set", value=backup, if_absent=True)
            for change in (None, write(expected["revision"], "rejected")):
                error = restored.request(change, status=503)
                check(error.get("name") == "secrets_unavailable"
                      and "snapshot" not in error and "key" not in error, "mismatched key")
            check(restored.record("get")["value"] == backup, "preserved backup")

        with restored.role("editor", config=source.config):
            check(restored.request() == expected, "restored team revision and data key")
            updated = restored.request(write(expected["revision"], secrets.token_urlsafe()))
            check(int(updated["revision"]) == int(expected["revision"]) + 1
                  and updated["key"] != expected["key"] and restored.request() == updated,
                  "conditional update after restore")
        print("Isolated backup restore, mismatched key rejection and next update passed.")


def exercise(local):
    with local.role("owner"):
        local.request(target="anonymous", status=401)
        local.request(target=local.other, status=403)
        initial = local.request()
        check(initial["role"] == "owner" and initial["revision"] == "0", "new owner")
        change = write("0", "x" * 32768)
        change["declarations"] = ["A" * 125 + f"{i:03}" for i in range(128)]
        full = local.request(change)
        check(full["key"] != initial["key"], "key rotation")
        local.request(write("1", "x" * 32769), status=400)
        local.request(write("1", "x" * 5000, "OVERFLOW"), status=413)
        check(local.request() == full, "oversized update rollback")
        print("Owner access, isolation and size limits passed.")

    with local.role("editor"):
        check(local.request()["role"] == "editor", "editor sign-in")
        candidates = [write("1", secrets.token_urlsafe()) for _ in range(8)]
        for change in candidates:
            change["declarations"] = ["MISSING"]
        with ThreadPoolExecutor(max_workers=8) as workers:
            replies = list(workers.map(lambda c: local.request(c, status=(200, 409)), candidates))
        check(sum(r.get("name") == "secrets_conflict" for r in replies) == 7, "racing writers")
        latest = local.request()
        check(latest in replies and latest["revision"] == "2", "conditional write")
        copy = local.request(peer=True)
        check(copy["key"] == latest["key"] and copy["last_request_id"] is None, "peer sync")
        stored = local.record("get")["value"]
        serialized = json.dumps(stored)
        check(stored["snapshot"] == latest["snapshot"]
              and all(c["value"] not in serialized for c in candidates)
              and "UNLISTED" not in serialized and latest["key"] not in serialized,
              "encrypted Workspace KV")
        print("Editor sync, concurrent updates and encrypted storage passed.")

    with local.role("viewer"):
        viewer = local.request()
        check(set(viewer) == {"account_id", "workspace_id", "role", "revision",
                              "declarations", "missing"}
              and viewer["role"] == "viewer" and viewer["revision"] == "2"
              and viewer["missing"] == viewer["declarations"] == ["MISSING"], "viewer report")
        local.request(write("2", "forbidden"), status=403)
        check(local.request() == viewer, "viewer write denial")
        print("Viewer report and write denial passed.")

    verify_restore(local, stored, latest)


if __name__ == "__main__":
    cell = os.environ.get("CELL") or shutil.which(".local/bin/cell") or shutil.which("cell")
    check(cell and shutil.which(cell), "Cell CLI discovery")
    with tempfile.TemporaryDirectory(prefix="th-secrets-") as home:
        exercise(Sandbox(Path(home), str(Path(shutil.which(cell)).resolve())))
