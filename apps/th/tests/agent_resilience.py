"""Exercise recovery with the real daemon and isolated, scripted HTTP/stdio peers."""
from copy import copy
import fcntl
import json
import os
import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))


def identifier():
    return str(uuid.uuid4())


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, status, body=None, retry_after=None):
        data = json.dumps(body).encode() if body is not None else b""
        self.send_response(status)
        if retry_after is not None:
            self.send_header("Retry-After", str(retry_after))
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        assert self.path == "/service/v1/info"
        self.send(200, dict(space="demo", workspace_id="team"))

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        state = self.server
        if self.path.endswith("/auth/applications"):
            return self.send(200, dict(binding_id="binding",
                                      items=[dict(id="app", provider="google", entry="web")]))
        if self.path.endswith("/auth/workspace"):
            if state.throttle:
                state.throttle = False
                state.throttled_at = time.monotonic()
                return self.send(429, retry_after=4)
            if data["action"] == "get":
                return self.send(200, dict(workspace_id="team", version=1,
                                           status="active", role="editor"))
            return self.send(200, dict(items=[dict(workspace_id="team", account_id=name,
                                                   role="editor", joined_at="time")
                                              for name in ["alex", "blair"]],
                                       page_index=0, page_size=100, total_pages=1, total_items=2))
        cmd = data["command"]
        action = cmd["action"]
        state.actions.append(action)
        if state.denied or action == "register" and state.reject_registration:
            return self.send(403)
        if action == "find":
            return self.send(200, dict(items=state.profiles, next_cursor=None))
        if action in ("register", "unregister"):
            if action == "register":
                state.profiles = [cmd["profile"]]
            return self.send(200, cmd["profile"])
        if action == "check_pair":
            return self.send(200, cmd["recipient"])
        if action == "send":
            return self.send(200, dict(cmd["exchange"], version=1))
        if action == "read":
            if state.stall:
                state.reads.append("waiting")
                state.release.wait(10)
                if state.late_denial:
                    return self.send(403)
                return
            state.reads.append(cmd["cursor"])
            known = {item[0]: item[1] for item in cmd["known"]}
            start = 3 if cmd["cursor"] else 0
            items = [e for e in state.items[start:start+3]
                     if known.get(e["request_id"]) != e["version"]]
            cursor = "next" if not start and len(state.items) > 3 else None
            if items or cursor:
                return self.send(200, dict(items=items, next_cursor=cursor))
            return self.send(204)
        assert action == "update"
        if cmd["change"]["action"] == "cancel":
            return self.send(409, dict(name="mailbox_conflict"))
        entry = state.items[0]
        if cmd["change"]["action"] == "ack":
            entry.update(received=True, version=2)
        self.send(200, entry)


def notice(peer, rid, text, withdrawn=False):
    peer = {k: v for k, v in peer.items() if k != "host_status"}
    source = dict(peer, name="review", peer_id=identifier(), device_id=identifier(),
                  account_id="blair", revision=identifier())
    return dict(request_id=rid, sender=source, recipient=peer, kind="ask", text=text,
                version=1, expires_at=int(time.time()) + 240, received=False, reply=None,
                reply_received=False, cancelled=withdrawn)


def collision(d, state):
    target = d.enroll()
    rid = identifier()
    state.items = [notice(target, key, str(i), True)
                   for i, key in enumerate([rid, rid, identifier(), identifier()])]
    d.cli("daemon", "start")
    d.wait(state.items[-1]["request_id"], "continued after conflict", lambda r: r.get("cancelled"))
    assert state.reads[:2] == [None, "next"]
    inbox = d.cli("agent", "inbox")["items"]
    assert len(inbox) == 4 and len({r["request_id"] for r in inbox}) == 4
    first = d.cli("agent", "status", rid)
    assert first["text"] == "0"
    assert first["team"] == "demo" and first["remote"]["connection_id"] == "connection"
    assert all(row["team"] == "demo" for row in inbox)
    d.cli("daemon", "restart")
    time.sleep(1)
    assert len(d.cli("agent", "inbox")["items"]) == 4 and not d.turns()


def access(d, state):
    d.profile.write_text(json.dumps(dict(json.loads(d.profile.read_text()), mode="running")))
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Check the current access")]
    d.cli("daemon", "start")
    d.wait(rid, "live", lambda r: r.get("current_input") and r["authorized"])
    # A fresh reader can get routing discovery just after account/read.
    # The original native turn and team authorization must still match.
    profile = json.loads(d.profile.read_text())
    def update(**fields):
        tmp = d.profile.with_suffix(".next")
        tmp.write_text(json.dumps(dict(profile, **fields)))
        tmp.replace(d.profile)
    for phase in ("thread/list", "thread/read", "thread/turns/list"):
        update(notify=phase)
        same = d.cli("agent", "status", rid)
        assert same["current_input"] and same["authorized"], phase
    for changed in ("user", "chatgptAccountId", "backendOrigin", "repeat"):
        update(notify="thread/read", changed=changed)
        d.cli("agent", "status", rid, denied="AGENT_HOST_MISMATCH")
        d.cli("agent", "reply", rid, "Do not reply", denied="AGENT_HOST_MISMATCH")
    update(notify="thread/read", changed="error")
    d.cli("agent", "status", rid, denied="AGENT_HOST_RPC_FAILED")
    for fields in (dict(reason="unknown"), dict(auth_mode=None), dict(reason=None)):
        update(notify="thread/read", **fields)
        d.cli("agent", "status", rid, denied="AGENT_HOST_MISMATCH")
    update(notify="thread/turns/list", changed="user")
    changed = d.cli("agent", "status", rid)
    assert not changed["current_input"] and changed["blocker"] == "AGENT_HOST_MISMATCH"
    for fields, code in ((dict(mode="archived"), "AGENT_HOST_ARCHIVED"),
                         (dict(account=None), "AGENT_HOST_LOGIN_REQUIRED"),
                         (dict(account="another"), "AGENT_ACCESS_REQUIRED")):
        update(**fields)
        d.cli("agent", "status", rid, denied=code)
    update()
    assert len(d.turns()) == 1 and not state.items[0]["reply"]
    # Loopback sessions are injected per process. Model the same local
    # credential lookup as after logout without touching the native store.
    signed_out = copy(d)
    signed_out.env = d.env.copy()
    del signed_out.env["TH_TEST_SESSION"]
    offline = signed_out.cli("agent", "status", rid)
    assert not offline["authorized"] and not offline["current_input"]
    assert offline["blocker"] == "LOGIN_REQUIRED"
    signed_out.cli("agent", "reply", rid, "Missing session", denied="AGENT_ACCESS_REQUIRED")
    state.denied = True
    until = time.monotonic() + 10
    while d.cli("daemon", "status")["routes"][0]["reason"] != "access_required":
        assert time.monotonic() < until
        time.sleep(.15)
    count = len(state.actions)
    for restart in [False, True]:
        if restart:
            d.cli("daemon", "restart")
        record = d.cli("agent", "status", rid)
        assert not record["authorized"] and not record["current_input"]
        assert record["blocker"] == "MAILBOX_ACCESS_DENIED"
        d.cli("agent", "reply", rid, "Must not send", denied="AGENT_ACCESS_REQUIRED")
        assert len(state.actions) == count
    state.denied = False
    d.cli("agent", "register", "api", "--team", "demo")
    d.wait(rid, "revalidated", lambda r: r.get("authorized"))
    assert len(d.turns()) == 1 and not state.items[0]["reply"]


def late_denial(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Check the new authorization")]
    state.stall = state.late_denial = True
    d.cli("daemon", "start")
    end = time.monotonic() + 5
    while not state.reads:
        assert time.monotonic() < end
        time.sleep(.05)
    # This successful verification supersedes a delayed denial from an
    # earlier read, even if the credential itself did not change.
    d.cli("agent", "register", "api", "--team", "demo")
    state.stall = False
    state.release.set()
    end = time.monotonic() + 6
    while len(state.reads) == 1:
        route = d.cli("daemon", "status")["routes"][0]
        assert route["reason"] != "access_required" and time.monotonic() < end, route
        time.sleep(.1)
    d.wait(rid, "after verification", lambda r: r.get("stage") == "completed_without_reply")
    d.cli("daemon", "stop")
    state.denied = True
    d.cli("agent", "find", "--team", "demo", denied="MAILBOX_ACCESS_DENIED")
    record = d.cli("agent", "status", rid)
    assert not record["authorized"] and record["blocker"] == "MAILBOX_ACCESS_DENIED"
    d.cli("agent", "reply", rid, "Already denied", denied="AGENT_ACCESS_REQUIRED")


def revalidate_at_capacity(d, state):
    d.enroll()
    config = d.home / ".th/config.json"
    teams = json.loads(config.read_text())["teams"]
    others = ["extra-" + str(i) for i in range(8)]
    for name in others:
        teams[name] = dict(teams["demo"], connection_id=name)
    config.write_text(json.dumps({"teams": teams}))
    for name in others:
        d.cli("agent", "register", "api", "--team", name)
    state.denied = True
    d.cli("agent", "find", "--team", "demo", denied="MAILBOX_ACCESS_DENIED")
    state.denied = False
    state.stall = True
    try:
        d.cli("daemon", "start")
        end = time.monotonic() + 5
        while len(state.reads) < len(others):
            assert time.monotonic() < end
            time.sleep(.05)
        routes = {r["connection_id"]: r for r in d.cli("daemon", "status")["routes"]}
        assert routes["connection"]["reason"] == "access_required"
        # Revalidation must clear the warning even while all eight slots
        # remain occupied. No ninth read may start to establish this.
        d.cli("agent", "register", "api", "--team", "demo")
        end = time.monotonic() + 3
        while True:
            routes = d.cli("daemon", "status")["routes"]
            target = next(r for r in routes if r["connection_id"] == "connection")
            if target["reason"] == "idle":
                break
            assert time.monotonic() < end, target
            time.sleep(.05)
        assert not target["blocker"] and not target["next_action"] and not target["in_flight"]
        assert sum(r["in_flight"] for r in routes) == len(state.reads) == len(others)
    finally:
        state.release.set()


def throttle(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Retry preflight only")]
    state.throttle = True
    d.cli("daemon", "start")
    d.wait(rid, "limited", lambda r: r.get("blocker") == "IDENTITY_RATE_LIMITED")
    d.cli("agent", "find", "--team", "demo", denied="MAILBOX_THROTTLED")
    d.wait(rid, "resumed", lambda r: r.get("stage") == "completed_without_reply")
    assert time.monotonic() - state.throttled_at >= 4
    assert len(d.turns()) == 1


def pause(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Pause before submission")]
    with (d.host / ".fixture.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        d.cli("daemon", "start")
        path = d.home / ".th/agents/requests" / (rid + ".json")
        end = time.monotonic() + 7
        while time.monotonic() < end:
            if path.exists() and (json.loads(path.read_text())["question"] or {}).get("owner"):
                break
            time.sleep(.08)
        time.sleep(.4)
        d.cli("daemon", "stop")
        assert not d.turns()
    assert d.cli("agent", "status", rid)["blocker"] == "AGENT_HOST_PAUSED"
    d.cli("daemon", "start")
    d.wait(rid, "resumed", lambda r: r.get("stage") == "completed_without_reply")
    assert len(d.turns()) == 1


def unsupported(d, state):
    d.cli("agent", "register", "api", "--charter", "Check")
    state.denied = True
    d.cli("agent", "register", "api", "--team", "demo", denied="MAILBOX_ACCESS_DENIED")
    assert d.cli("agent", "unregister", "api")["pending_removals"] == 0
    d.cli("daemon", "start")
    assert not d.cli("daemon", "status")["routes"] and state.actions == ["find"]


def rejected(d, state):
    d.cli("agent", "register", "api", "--charter", "Check")
    state.reject_registration = True
    d.cli("agent", "register", "api", "--team", "demo", denied="MAILBOX_ACCESS_DENIED")
    assert d.cli("agent", "unregister", "api")["pending_removals"] == 0
    d.cli("daemon", "start")
    assert not d.cli("daemon", "status")["routes"] and state.actions == ["find", "register"]


def stall(d, state):
    d.enroll()
    state.stall = True
    d.cli("daemon", "start")
    end = time.monotonic() + 4
    while not state.reads:
        assert time.monotonic() < end
        time.sleep(.05)
    try:
        start = time.monotonic()
        stopped = d.cli("daemon", "stop")
        assert stopped["unfinished_workers"] == 0 and time.monotonic() - start < 4
    finally:
        state.release.set()


def terminal_withdrawal(d, state):
    peer = d.enroll()
    other = notice(peer, identifier(), "remote")["sender"]
    state.profiles.append(other)
    d.cli("daemon", "start")
    rid = d.cli("agent", "ask", other["peer_id"], "One question", "--team", "demo")["request_id"]
    d.wait(rid, "stored", lambda r: r.get("stage") == "stored")
    d.cli("agent", "unregister", "api", "--team", "demo")
    d.wait_routes(0)
    d.cli("agent", "cancel", rid)
    row = d.wait(rid, "terminal failure", lambda r: r.get("blocker") == "MAILBOX_CONFLICT")
    assert not row["remote"]["withdrawn"] and not row["remote"]["withdrawal_pending"]
    d.wait_routes(0)
    d.cli("daemon", "restart")
    time.sleep(.5)
    assert not d.cli("daemon", "status")["routes"]


def cleanup(d, state):
    d.enroll()
    sibling = copy(d)
    sibling.conversation("receiver")
    sibling.cli("agent", "register", "receiver", "--charter", "Receive")
    done, open_id = identifier(), identifier()
    for rid in [done, open_id]:
        d.cli("agent", "tell", "receiver", "Keep this private", "--request-id", rid)
    d.cli("agent", "cancel", done)
    folder = d.home / ".th/agents/requests"
    bad = folder / (identifier() + ".json")
    bad.write_text("invalid")
    bad.chmod(0o600)
    assert len(d.cli("agent", "inbox")["items"]) == 2
    old = time.time() - 40 * 86400
    for path in folder.glob("*.json"):
        os.utime(path, (old, old))
    preview = d.cli("cleanup", "--dry-run")
    assert [row["reason"] for row in preview["candidates"]] == ["resolved_message"]
    assert len(list(folder.glob("*.json"))) == 3
    applied = d.cli("cleanup")
    assert len(applied["removed"]) == 1
    assert not (folder / (done + ".json")).exists() and bad.exists()
    assert (folder / (open_id + ".json")).is_file()
    d.cli("agent", "tell", "receiver", "Keep this private", "--request-id", done,
          denied="REQUEST_ID_RETIRED")


with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
    sys.argv[2:] = ["http://127.0.0.1:" + str(server.server_port)]
    from team_agent import device
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        for check in (revalidate_at_capacity, late_denial, terminal_withdrawal, cleanup,
                      rejected, stall, collision, access, throttle, pause, unsupported):
            server.reads, server.actions, server.items, server.profiles = [], [], [], []
            server.denied = server.throttle = server.reject_registration = server.stall = False
            server.late_denial = False
            server.release = threading.Event()
            with device("alex", "api") as client:
                check(client, server)
            print(check.__name__, "ok", flush=True)
    finally:
        server.shutdown()
        thread.join(3)
