"""One daemon, one personal checkout, two team A checkouts and one for B."""
from copy import copy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sys
import threading
import time
import uuid


def identifier():
    return str(uuid.uuid4())


def question(peer):
    source = dict(peer, name="remote", peer_id=identifier(), revision=identifier(),
                  account_id="blair", device_id=identifier())
    return dict(request_id=identifier(), sender=source, recipient=peer, kind="ask",
                text="Which revision?", version=1, expires_at=int(time.time()) + 180,
                received=False, reply=None, reply_received=False, cancelled=False)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, status, body=None):
        raw = b"" if body is None else json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_GET(self):
        team = self.path.split("/")[1]
        assert self.path == f"/{team}/v1/info"
        self.send(200, dict(space=team, workspace_id=team))

    def do_POST(self):
        try:
            self.handle_request()
        except Exception as e:
            self.server.errors.append(repr(e))
            self.send(500)

    def handle_request(self):
        state = self.server
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path.endswith("/auth/applications"):
            return self.send(200, dict(binding_id="binding",
                                      items=[dict(id="app", provider="google", entry="web")]))
        if self.path.endswith("/auth/workspace"):
            team = data["workspace_id"]
            assert self.path == f"/applications/{team}/auth/workspace"
            if data["action"] == "get":
                return self.send(200, dict(workspace_id=team, version=1,
                                           status="active", role="editor"))
            members = [dict(workspace_id=team, account_id=name, role="editor", joined_at="time")
                       for name in ("alex-" + team, "blair")]
            return self.send(200, dict(items=members, page_index=0, page_size=100,
                                       total_items=2, total_pages=1))
        team = data["workspace_id"]
        assert self.headers["X-Cell-Workspace"] == team
        assert self.path == f"/{team}/v1/mailbox" and data["account_id"] == "alex-" + team
        cmd = data["command"]
        action = cmd["action"]
        profiles = state.peers[team]
        if action == "read":
            state.reads[team].append(cmd["cursor"])
            assert len(cmd["known"]) <= 25
            if team == "atlas":
                if len(state.reads[team]) == 1:
                    return self.send(200, dict(items=[], next_cursor="tail"))
                if len(state.reads[team]) == 2:
                    state.stalled_at = time.monotonic()
                    state.stalled.set()
                    assert state.release.wait(7), "stalled team read exceeded the test budget"
                    return self.send(401)
                # A response from a now-retired registration arrives late.
                state.last_read.set()
                assert state.retired.wait(6)
                return self.send(200, dict(items=[state.late], next_cursor=None))
            if len(state.reads[team]) == 1:
                return self.send(200, dict(items=[state.inbound], next_cursor=None))
            return self.send(204)
        if team == "atlas" and state.expired:
            return self.send(401)
        if action == "find":
            return self.send(200, dict(items=list(profiles.values()), next_cursor=None))
        if action in ("register", "unregister"):
            peer = cmd["profile"]
            assert peer["account_id"] == data["account_id"]
            if action == "register":
                profiles[peer["peer_id"]] = peer
            elif state.offline:
                self.close_connection = True
                return
            else:
                profiles.pop(peer["peer_id"], None)
            return self.send(200, peer)
        assert team == "boreal" and action == "update"
        entry = state.inbound
        assert cmd["key"]["request_id"] == entry["request_id"]
        change = cmd["change"]
        if change["action"] == "ack":
            entry.update(received=True, version=2)
        elif change["action"] == "reply":
            entry.update(reply=change["reply"], version=3)
        else:
            assert change["action"] == "check"
        self.send(200, entry)


def setup(first, state):
    # Like schedule_fixture.coexistence, seed just the offline team bindings.
    # The checkouts, local approvals, registrations and turns use the CLI.
    clients = [first]
    for name in ("A1", "A2", "B1"):
        peer = copy(first)
        peer.conversation(name)
        clients.append(peer)
    ids = [d.cli("init", d.project)["local_id"] for d in clients]
    directory = first.home / ".th"
    registry = directory / "workspaces/index.json"
    index = json.loads(registry.read_bytes())
    teams = {}
    for team in state.peers:
        teams[team] = dict(connection_id=team, space=team, workspace_id=team,
                           server=f"{ORIGIN}/{team}/", account_id="alex-" + team,
                           binding_id="binding", application_id="app", role="editor")
    for key, d, team in zip(ids[1:], clients[1:], ["atlas", "atlas", "boreal"]):
        patch = dict(mode="team", connection_id=team)
        path = d.project / ".git/th/workspace.json"
        path.write_text(json.dumps({**json.loads(path.read_bytes()), **patch}))
        index[key].update(patch)
    registry.write_text(json.dumps(index))
    (directory / "config.json").write_text(json.dumps({"teams": teams}))
    for d, name in zip(clients, ["personal", "identity", "review", "api"]):
        d.cli("agent", "register", name, "--charter", "Review " + name)
    (first.project / "record.sh").write_text('echo "$TH_RUN_ID" >> effects\n')
    first.cli("schedule", "add", "pulse", "--cron", "* * * * *", "--", "sh", "record.sh")
    first.cli("schedule", "enable", "pulse", "--apply")
    return clients


def offline_removals(p, identity, api, state, old):
    # Lose both removal requests. The local directory must take effect at
    # once, even while a stale entry still exists in each remote directory.
    p.cli("daemon", "disable")
    identity.cli("agent", "register", "identity", "--team", "atlas")
    state.offline = True
    result = identity.cli("agent", "unregister", "identity")
    assert result["pending_removals"] == 2 and not result["listener_ready"]
    assert not p.cli("agent", "find", "identity")["items"]
    p.cli("agent", "tell", "identity", "Retired", denied="AGENT_TARGET_REQUIRED")
    api.cli("agent", "tell", "--team", "boreal", old, "Stale target",
            denied="AGENT_ACCESS_REQUIRED")
    identity.cli("agent", "find", "--team", "boreal", denied="AGENT_ACCESS_REQUIRED")
    identity.cli("agent", "register", "identity", "--charter", "New work")
    fresh = identity.cli("agent", "register", "identity", "--team", "boreal")["peer"]["peer_id"]
    assert old != fresh and old in state.peers["boreal"]
    assert p.cli("daemon", "status")["service_state"] == "stopped"
    state.offline = False
    p.cli("daemon", "start")
    until = time.monotonic() + 6
    while state.peers["atlas"] or old in state.peers["boreal"]:
        assert time.monotonic() < until
        time.sleep(.05)
    p.wait_routes(1)
    found = api.cli("agent", "find", "--team", "boreal", "identity")["items"]
    assert [peer["peer_id"] for peer in found] == [fresh]
    assert len(state.reads["atlas"]) == 3 and not state.errors
    assert len(identity.turns()) == 1
    print("Reconciled two pending removals without deleting the new B grant.", flush=True)


def exercise(state):
    with device("alex", "P") as personal:
        p, identity, review, api = setup(personal, state)
        a = identity.cli("agent", "register", "identity", "--team", "atlas")["peer"]
        review.cli("agent", "register", "review", "--team", "atlas")
        b = identity.cli("agent", "register", "identity", "--team", "boreal")["peer"]
        dest = api.cli("agent", "register", "api", "--team", "boreal")["peer"]
        assert a["peer_id"] != b["peer_id"] and a["device_id"] == b["device_id"]
        api.cli("agent", "ask", "--team", "boreal", a["peer_id"], "Wrong route",
                denied="AGENT_TARGET_REQUIRED")
        api.cli("agent", "find", "--team", "atlas", denied="TEAM_AGENT_REQUIRED")
        state.inbound = question(state.peers["boreal"][dest["peer_id"]])
        state.late = question(next(x for x in state.peers["atlas"].values() if x["name"] == "review"))
        rid = state.inbound["request_id"]
        # Begin just before the minute. The read timeout is eight seconds.
        time.sleep((56 - time.time()) % 60)
        pid = p.cli("daemon", "start")["pid"]
        assert state.stalled.wait(3), state.errors
        state.expired = True
        try:
            identity.cli("agent", "find", "--team", "atlas", denied="MAILBOX_ACCESS_DENIED")
            removed = identity.cli("agent", "unregister", "identity", "--team", "atlas")
            assert removed["pending_removals"] == 1
            identity.cli("agent", "find", "--team", "atlas", denied="TEAM_AGENT_REQUIRED")
            assert identity.cli("agent", "find", "--team", "boreal", "api")["total_items"] == 1
            local = p.cli("agent", "tell", "identity", "Only on this device")["request_id"]
            inbound = api.wait(rid, "B received", lambda r: completed(r, "question_attempt"))
            assert inbound["recipient"] == dest and inbound["team"] == "boreal"
            api.cli("agent", "reply", rid, "Verified on B")
            api.wait(rid, "B replied", lambda r: r["remote"]["reply_saved"])
            row = identity.wait(local, "local notice", lambda r: completed(r, "question_attempt"))
            assert row["team"] is None and row["recipient"]["account_id"] == "local"
            until = time.monotonic() + 6
            while not (p.project / "effects").exists():
                assert time.monotonic() < until and not state.errors, state.errors
                time.sleep(.05)
            status = p.cli("daemon", "status")
            routes = {r["connection_id"]: r for r in status["routes"]}
            assert status["pid"] == pid and routes["atlas"]["in_flight"]
            assert not routes["boreal"]["blocker"] and routes["boreal"]["last_contact"]
            assert state.reads["atlas"] == [None, "tail"] and not state.errors, state.errors
        finally:
            elapsed = time.monotonic() - state.stalled_at
            state.release.set()
        until = time.monotonic() + 4
        while True:
            route = next(r for r in p.cli("daemon", "status")["routes"] if r["connection_id"] == "atlas")
            if route["reason"] == "access_required" and not route["in_flight"]:
                break
            assert time.monotonic() < until, route
            time.sleep(.1)
        assert route["next_check"] is None and route["blocker"] == "MAILBOX_ACCESS_DENIED"
        state.expired = False
        try:
            review.cli("agent", "register", "review", "--team", "atlas")
            assert state.last_read.wait(3), state.errors
            review.cli("agent", "unregister", "review", "--team", "atlas")
        finally:
            state.retired.set()
        p.wait_routes(1)
        assert not state.peers["atlas"]
        assert list(state.peers["boreal"]) == [b["peer_id"], dest["peer_id"]]
        assert p.cli("daemon", "status")["routes"][0]["connection_id"] == "boreal"
        time.sleep(10.5)
        assert len(state.reads["atlas"]) == 3 and not state.errors, (state.reads, state.errors)
        assert not review.cli("agent", "inbox")["items"] and not review.turns()
        assert not p.turns() and len(api.turns()) == len(identity.turns()) == 1
        assert state.inbound["reply"]["outcome"] == "answered"
        logs = p.cli("schedule", "logs", "pulse")["items"]
        assert len(logs) == 1 and logs[0]["outcome"] == "success" and logs[0]["trigger"] == "scheduled"
        assert (p.project / "effects").read_text().splitlines() == [logs[0]["run_id"]]
        print("One A route, two pages, 401 and one post-revalidation read. "
              "No reads or turns after withdrawal. B replied and P delivered locally "
              f"with one scheduled effect during the {elapsed:.2f}s stall.", state.reads, flush=True)
        offline_removals(p, identity, api, state, b["peer_id"])


with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    sys.argv[2:] = ["http://127.0.0.1:" + str(server.server_port)]
    from team_agent import ORIGIN, completed, device
    server.errors = []
    server.peers = {"atlas": {}, "boreal": {}}
    server.reads = {team: [] for team in server.peers}
    server.expired = server.offline = False
    server.stalled, server.release = threading.Event(), threading.Event()
    server.last_read, server.retired = threading.Event(), threading.Event()
    worker = threading.Thread(target=server.serve_forever, daemon=True)
    worker.start()
    try:
        exercise(server)
    finally:
        server.shutdown()
        worker.join(3)
