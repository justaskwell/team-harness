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
        # Discovery must still run. Only the already-open service connection
        # survives this outage, and mailbox credentials must stay off /info.
        if self.server.keep_find:
            self.server.discovery.append((self.connection is self.server.find_socket,
                                          self.headers.get("X-Cell-Session") is None,
                                          self.headers.get("X-Cell-Workspace") is None))
            if self.connection is not self.server.find_socket:
                self.close_connection = True
                return
        if self.server.drop_info:
            self.server.drop_info -= 1
            self.close_connection = True
            return
        self.send(200, dict(space="demo", workspace_id="team"))

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        state = self.server
        if self.path.endswith("/auth/applications"):
            state.application_reads += 1
            if state.drop_applications:
                state.drop_applications -= 1
                self.close_connection = True
                return
            if state.retry_after:
                return self.send(503, retry_after=5)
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
                                              for name in state.members],
                                       page_index=0, page_size=100, total_pages=1,
                                       total_items=len(state.members)))
        cmd = data["command"]
        action = cmd["action"]
        state.actions.append(action)
        if state.denied or action == "register" and state.reject_registration:
            return self.send(403)
        if action == "find":
            if state.drop_find:
                state.drop_find -= 1
                self.close_connection = True
                return
            if state.keep_find:
                state.find_socket = self.connection
                self.protocol_version = "HTTP/1.1"
                self.close_connection = False
            return self.send(200, dict(items=state.profiles, next_cursor=None))
        if action in ("register", "unregister"):
            if action == "register":
                state.profiles = [cmd["profile"]]
            return self.send(200, cmd["profile"])
        operation = cmd["change"]["action"] if action == "update" else action
        if state.hold == operation:
            state.checking.set()
            if not state.release.wait(6):
                state.check_timeout = True
                return self.send(503)
        if action == "check_pair":
            return self.send(200, cmd["recipient"])
        if action == "send":
            state.sent = dict(cmd["exchange"], version=1)
            return self.send(200, state.sent)
        if action == "read":
            if state.stall:
                state.reads.append("waiting")
                state.release.wait(10)
                if state.late_denial:
                    return self.send(403)
                if state.quiet:
                    return self.send(204)
                return
            state.reads.append(cmd["cursor"])
            if state.issue_on_read is not None:
                # Publish once at the first actual mailbox read. Later polls
                # must see the original deadline, even after a restart.
                item, lifetime = state.issue_on_read
                state.issue_on_read = None
                item["expires_at"] = int(time.time()) + lifetime
                state.items.append(item)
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
            if state.allow_cancel:
                assert cmd["key"]["request_id"] == state.sent["request_id"]
                return self.send(200, dict(state.sent, cancelled=True, version=2))
            return self.send(409, dict(name="mailbox_conflict"))
        entry = state.items[0]
        if state.expired:
            return self.send(410)
        if cmd["change"]["action"] == "check" and state.checked_change:
            # Only this read sees the new version. Import it before deciding
            # whether the saved answer still needs to leave this device.
            return self.send(200, dict(entry, version=entry["version"] + 1, **state.checked_change))
        if cmd["change"]["action"] == "ack":
            if state.drop_ack:
                self.close_connection = True
                return
            entry.update(received=True, version=2)
        elif cmd["change"]["action"] == "reply":
            assert cmd["key"]["request_id"] == entry["request_id"]
            entry.update(reply=cmd["change"]["reply"], version=3)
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


def invitation_collision(d, state):
    target = d.enroll()
    rid = identifier()
    # A local invitation owns its ID even when no question was dispatched.
    d.cli("agent", "invite", "claude", "--existing", "--request-id", rid)
    state.items = [notice(target, rid, "Independent team question")]
    d.cli("daemon", "start")
    until = time.monotonic() + 10
    while not (rows := d.cli("agent", "inbox")["items"]):
        assert time.monotonic() < until, "missing team question"
        time.sleep(.15)
    [row] = rows
    local = row["request_id"]
    assert local != rid and row["remote"]["request_id"] == rid
    assert d.cli("agent", "cancel", rid)["kind"] == "invite"
    question = d.wait(local, "independent delivery", lambda r: r.get("stage") == "completed_without_reply")
    assert question["authorized"] and not question["cancelled"]
    d.cli("agent", "reply", local, "Verified")
    d.wait(local, "answer saved", lambda r: r["remote"]["reply_saved"])
    assert state.items[0]["reply"] == dict(text="Verified", outcome="answered")
    d.cli("daemon", "restart")
    assert d.cli("agent", "status", rid)["cancelled"]
    assert [r["request_id"] for r in d.cli("agent", "inbox")["items"]] == [local]
    assert len(d.turns()) == 1


def access(d, state):
    d.profile.write_text(json.dumps(dict(json.loads(d.profile.read_text()), mode="running")))
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Check the current access")]
    d.cli("daemon", "start")
    d.wait(rid, "live", lambda r: r.get("current_input") and r["authorized"])
    # A fresh reader can get routing discovery just after account/read.
    # The original native turn and team authorization must still match.
    # Only new CLI readers see the injected event. Changing the shared
    # profile can terminate the live worker with an earlier reader's error.
    def update(**fields):
        if fields:
            d.env["TH_TEST_READER_OVERRIDES"] = json.dumps(fields)
        else:
            d.env.pop("TH_TEST_READER_OVERRIDES", None)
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
    assert changed["question_attempt"]["blocker"] is None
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


def interrupted_peer_lookup(d, state):
    peer = notice(d.enroll(), identifier(), "Peer")["sender"]
    peer["name"] = "remote-delta"
    state.profiles.append(peer)
    query = ("agent", "find", peer["name"], "--team", "demo")
    assert [p["peer_id"] for p in d.cli(*query)["items"]] == [peer["peer_id"]]
    # The mailbox returned a peer, but all identity discovery reads lost
    # their connection. Never fall back to the previously verified result.
    state.drop_info = 3
    state.actions.clear()
    error = d.cli(*query, denied="IDENTITY_UNAVAILABLE")
    assert error["stage"] == "Team service discovery" and error["verified"] is False
    assert state.drop_info == 0 and state.actions == ["find"]
    assert not d.cli("agent", "inbox")["items"] and not d.turns()
    state.members.remove("blair")
    assert not d.cli(*query)["items"]
    state.members.append("blair")
    state.drop_info = 2
    assert [p["peer_id"] for p in d.cli(*query)["items"]] == [peer["peer_id"]]
    assert state.drop_info == 0 and state.actions == ["find"] * 3
    state.keep_find = True
    state.discovery = []
    assert [p["peer_id"] for p in d.cli(*query)["items"]] == [peer["peer_id"]]
    state.members.remove("blair")
    assert not d.cli(*query)["items"]
    assert state.discovery == [(True, True, True)] * 2
    assert state.actions == ["find"] * 5
    assert not d.turns()


def interrupted_application_lookup(d, state):
    peer = notice(d.enroll(), identifier(), "Peer")["sender"]
    state.profiles.append(peer)
    query = ("agent", "find", "--team", "demo")
    state.actions.clear()
    state.application_reads = 0
    state.drop_applications = 2
    assert peer["peer_id"] in [p["peer_id"] for p in d.cli(*query)["items"]]
    assert state.application_reads == 3 and state.actions == ["find"]
    state.drop_applications = 3
    error = d.cli(*query, denied="IDENTITY_UNAVAILABLE")
    assert error["stage"] == "Cell application discovery"
    assert error["attempts"] == 3 and error["verified"] is False
    assert state.application_reads == 6
    state.retry_after = True
    error = d.cli(*query, denied="IDENTITY_UNAVAILABLE")
    assert error["retry_after"] == 5 and error["attempts"] == 1
    d.cli(*query, denied="MAILBOX_THROTTLED")
    assert state.application_reads == 7 and state.actions == ["find"] * 3
    assert not d.turns()


def interrupted_lookup_before_save(d, state):
    peer = notice(d.enroll(), identifier(), "Peer")["sender"]
    state.profiles.append(peer)
    rid = identifier()
    ask = ("agent", "ask", peer["peer_id"], "Which rollout?", "--team", "demo",
           "--request-id", rid)
    state.actions.clear()
    state.drop_find = 2
    error = d.cli(*ask, denied="MAILBOX_UNAVAILABLE")
    assert error["connection_failed"] and state.actions == ["find", "find"]
    assert not d.cli("agent", "status", rid, missing=True)
    # A fresh command loses its first connection. Only repeat the lookup.
    state.actions.clear()
    state.drop_find = 1
    saved = d.cli(*ask)
    assert saved["request_id"] == rid and not saved["listener_ready"]
    assert d.cli(*ask)["request_id"] == rid
    assert state.actions == ["find", "find"] and not d.turns()
    assert len(list((d.home / ".th/agents/requests").glob("*.json"))) == 1


def removed_member(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "The sender left before pickup")]
    state.members.remove("blair")
    d.cli("daemon", "start")
    row = d.wait(rid, "membership checked", lambda r: r.get("blocker") == "MAILBOX_RETIRED")
    assert row["remote"]["received"] and not row["question_attempt"]["submission_possible"]
    assert not d.turns() and not json.loads(d.profile.read_text()).get("queue")
    assert not row["authorized"]
    d.cli("agent", "reply", rid, "Sender no longer a member", denied="AGENT_ACCESS_REQUIRED")
    d.cli("agent", "recover", rid, denied="AGENT_ACCESS_REQUIRED")


def removed_recipient(d, state):
    other = notice(d.enroll(), identifier(), "Peer")["sender"]
    state.profiles.append(other)
    sent = d.cli("agent", "ask", other["peer_id"], "Before removal", "--team", "demo")
    assert not sent["listener_ready"] and sent["authorized"]
    state.members.remove("blair")
    d.cli("daemon", "start")
    rid = sent["request_id"]
    row = d.wait(rid, "left before send", lambda r: r.get("blocker") == "MAILBOX_RETIRED")
    assert not row["authorized"] and not row["remote"]["stored"]
    d.cli("agent", "recover", rid, denied="AGENT_ACCESS_REQUIRED")
    assert "send" not in state.actions and not d.turns()


def withdraw_during_pair_check(d, state):
    other = notice(d.enroll(), identifier(), "Peer")["sender"]
    state.profiles.append(other)
    state.hold = "check_pair"
    state.allow_cancel = True
    d.cli("daemon", "start")
    ask = ("agent", "ask", other["peer_id"])
    rid = d.cli(*ask, "Withdraw before posting", "--team", "demo")["request_id"]
    try:
        assert state.checking.wait(6)
        cancelled = d.cli("agent", "cancel", rid)
        assert cancelled["cancelled"] and not cancelled["remote"]["withdrawal_pending"]
    finally:
        state.release.set()
    # Completion of the next write on this route proves the first one has finished.
    control = d.cli(*ask, "Still authorized", "--team", "demo")["request_id"]
    d.wait(control, "next write", lambda r: r["remote"]["stored"])
    assert not state.check_timeout and state.actions.count("send") == 1
    assert state.sent["request_id"] == control
    row = d.cli("agent", "status", rid)
    assert row["cancelled"] and not row["remote"]["stored"] and not row["remote"]["withdrawal_pending"]


def withdraw_after_body_sent(d, state):
    other = notice(d.enroll(), identifier(), "Peer")["sender"]
    state.profiles.append(other)
    state.hold = "send"
    state.allow_cancel = True
    d.cli("daemon", "start")
    rid = d.cli("agent", "ask", other["peer_id"], "Already in flight", "--team", "demo")["request_id"]
    try:
        assert state.checking.wait(6)
        cancelled = d.cli("agent", "cancel", rid)
        assert cancelled["cancelled"] and cancelled["remote"]["withdrawal_pending"]
    finally:
        state.release.set()
    row = d.wait(rid, "late receipt reconciled", lambda r: r["remote"]["withdrawn"])
    assert not state.check_timeout and state.actions.count("send") == 1
    assert not row["remote"]["withdrawal_pending"] and not row["authorized"]


def revoke_during_reply_check(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Valid at pickup")]
    d.cli("daemon", "start")
    d.wait(rid, "delivered", lambda r: r.get("stage") == "completed_without_reply")
    state.hold = "check"
    d.cli("agent", "reply", rid, "Saved before revocation")
    try:
        assert state.checking.wait(6)
        d.cli("agent", "unregister", "api", "--team", "demo")
    finally:
        state.release.set()
    d.wait_routes(0)
    row = d.cli("agent", "status", rid)
    assert row["reply"] and not row["authorized"] and not row["remote"]["reply_saved"]
    assert not state.check_timeout and not state.items[0]["reply"]


def remote_withdrawal_at_reply_check(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Withdraw just before the return")]
    d.cli("daemon", "start")
    d.wait(rid, "delivered", lambda r: r.get("stage") == "completed_without_reply")
    state.checked_change = dict(cancelled=True)
    d.cli("agent", "reply", rid, "Local evidence only")
    row = d.wait(rid, "withdrawal observed", lambda r: r.get("cancelled"))
    assert row["reply"] and not row["authorized"] and not row["remote"]["reply_saved"]
    assert not state.items[0]["reply"]


def prior_answer_at_reply_check(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Recover the missing receipt")]
    d.cli("daemon", "start")
    d.wait(rid, "delivered", lambda r: r.get("stage") == "completed_without_reply")
    state.checked_change = dict(reply=dict(text="Already saved", outcome="answered"))
    d.cli("agent", "reply", rid, "Already saved")
    row = d.wait(rid, "receipt reconciled", lambda r: r["remote"]["reply_saved"])
    assert row["reply"] == state.checked_change["reply"]
    assert not state.items[0]["reply"]  # A second write would change the fixture.


def removed_after_pickup(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Valid when delivered")]
    d.cli("daemon", "start")
    d.wait(rid, "delivered", lambda r: r.get("stage") == "completed_without_reply")
    state.members.remove("blair")
    # A local save precedes the next authorization check at the service.
    d.cli("agent", "reply", rid, "Saved offline")
    row = d.wait(rid, "return leg blocked", lambda r: r.get("blocker") == "MAILBOX_RETIRED")
    assert not row["authorized"] and row["reply"] and not row["remote"]["reply_saved"]
    assert not state.items[0]["reply"]
    # A late response may prove that the same reply was committed earlier.
    # Its receipt cannot give the retired party permission to resume work.
    state.items[0].update(version=3, reply=row["reply"])
    d.cli("daemon", "restart")
    late = d.wait(rid, "late evidence", lambda r: r["remote"]["reply_saved"])
    assert not late["authorized"] and late["blocker"] == "MAILBOX_RETIRED"
    d.cli("agent", "reply", rid, "Saved offline", denied="AGENT_ACCESS_REQUIRED")
    d.cli("agent", "recover", rid, denied="AGENT_ACCESS_REQUIRED")
    assert len(d.turns()) == 1


def stopped_team_result(d, state):
    from agent_fixture import run_attended
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Return only the committed result")]
    d.profile.write_text(json.dumps(dict(cwd=str(d.project), mode="interrupted")))
    d.cli("daemon", "start")
    row = d.wait(rid, "stopped", lambda r: r.get("blocker") == "AGENT_HOST_STOPPED")
    d.cli("daemon", "stop")
    attempt = row["question_attempt"]
    args = ("reply", rid, "Already recorded", "--committed-attempt", attempt["id"])
    options = dict(cwd=d.project, environment=dict(d.env, CODEX_THREAD_ID=d.thread),
                   answers=[(b"blank to cancel.", b"private-proof"), (b"[y/N]", b"y")])
    # No poller can see the departure during this prompt. The confirmation
    # itself must recheck membership before saving an offline result.
    run_attended(*args, **options, expected=4, before_confirm=lambda: state.members.remove("blair"))
    assert not d.cli("agent", "status", rid)["reply"]
    state.members.append("blair")
    # An unchanged local registration cannot overrule a service withdrawal.
    original = state.items[0].copy()
    run_attended(*args, **options, expected=4,
                 before_confirm=lambda: state.items[0].update(cancelled=True, version=3))
    assert not d.cli("agent", "status", rid)["reply"]
    state.items = [original]
    run_attended(*args, **options)
    d.cli("daemon", "start")
    saved = d.wait(rid, "stored reply", lambda r: r.get("remote", {}).get("reply_saved"))
    assert saved["question_attempt"]["stage"] == "stopped" and len(d.turns()) == 1
    assert state.items[0]["reply"] == dict(text="Already recorded", outcome="answered")
    assert "private-proof" not in json.dumps([saved, state.items])


def service_expiry(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Service clock ahead")]
    state.expired = True
    d.cli("daemon", "start")
    row = d.wait(rid, "service expiry", lambda r: r.get("blocker") == "MAILBOX_EXPIRED")
    assert row["stage"] == "expired" and not row["authorized"]
    assert not row["question_attempt"] and not d.turns()
    d.cli("agent", "reply", rid, "Expired", denied="AGENT_ACCESS_REQUIRED")


def interrupted_receipt(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Withdraw after import")]
    state.drop_ack = True
    d.cli("daemon", "start")
    row = d.wait(rid, "local only", lambda r: r.get("blocker") == "MAILBOX_UNAVAILABLE")
    assert not row["remote"]["received"] and not row["question_attempt"]
    d.cli("daemon", "disable")
    # The sender cancels during the outage. A restart races the fresh page
    # with a receipt retry. Neither ordering should deliver the old intent.
    state.drop_ack = False
    state.items[0].update(cancelled=True, version=2)
    assert not d.cli("agent", "status", rid)["listener_ready"]
    assert d.cli("daemon", "status")["service_state"] == "stopped"
    d.cli("daemon", "start")
    final = d.wait(rid, "withdrawal on reconnect", lambda r: r.get("cancelled"))
    assert not final["question_attempt"] and not d.turns()
    d.cli("agent", "reply", rid, "Too late", denied="AGENT_ACCESS_REQUIRED")


def expired_while_offline(d, state):
    # Stop after import but before an acknowledgement. Use an actual short
    # retention period on the incoming exchange, with no clock override.
    rid = identifier()
    item = notice(d.enroll(), rid, "Expires before handoff")
    # Startup and the first staggered poll can outlast the entire lifetime.
    # The exchange must only start aging when the server first offers it.
    state.issue_on_read = (item, 4)
    state.drop_ack = True
    d.cli("daemon", "start")
    before = d.wait(rid, "ack interrupted", lambda r: r.get("blocker") == "MAILBOX_UNAVAILABLE")
    assert state.issue_on_read is None and state.actions.count("update") >= 1
    assert not before["remote"]["received"] and not before["question_attempt"]
    assert before["remote"]["expires_at"] == item["expires_at"]
    d.cli("daemon", "stop")
    time.sleep(max(0, item["expires_at"] + .1 - time.time()))
    state.drop_ack = False
    calls = state.actions.count("update")
    d.cli("daemon", "restart")
    row = d.wait(rid, "expired", lambda r: r.get("stage") == "expired")
    assert not row["authorized"] and not row["question_attempt"]
    d.cli("agent", "reply", rid, "Expired", denied="AGENT_ACCESS_REQUIRED")
    d.cli("agent", "recover", rid, denied="AGENT_ACCESS_REQUIRED")
    assert row["remote"]["expires_at"] == before["remote"]["expires_at"]
    assert state.actions.count("update") == calls and not d.turns()


def restart_after_enqueue(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Already in the native queue")]
    d.profile.write_text(json.dumps(dict(cwd=str(d.project), mode="writer")))
    d.cli("daemon", "start")
    before = d.wait(rid, "native receipt", lambda r: r.get("stage") == "queued")
    d.cli("daemon", "disable")
    profile = json.loads(d.profile.read_text())
    [queued] = profile["queue"]
    assert not d.turns() and before["question_attempt"]["native_id"] == queued["id"]
    d.profile.write_text(json.dumps(dict(profile, mode="cold")))
    d.cli("daemon", "start")
    after = d.wait(rid, "native recovery", lambda r: r.get("stage") == "completed_without_reply")
    assert after["question_attempt"]["id"] == queued["clientUserMessageId"]
    assert after["question_attempt"]["native_id"] == queued["id"]
    assert len(d.turns()) == 1
    events = (d.host / (d.thread + ".events.jsonl")).read_text().splitlines()
    assert sum(json.loads(e)["method"] == "thread/queue/add" for e in events) == 1


def reply_during_read(d, state):
    rid = identifier()
    state.items = [notice(d.enroll(), rid, "Reply while a read is outstanding")]
    d.cli("daemon", "start")
    d.wait(rid, "delivered", lambda r: r.get("stage") == "completed_without_reply")
    state.stall = state.quiet = True
    until = time.monotonic() + 5
    while "waiting" not in state.reads:
        assert time.monotonic() < until
        time.sleep(.05)
    try:
        d.cli("agent", "reply", rid, "Return immediately")
        d.wait(rid, "reply stored", lambda r: r["remote"]["reply_saved"])
        assert d.cli("daemon", "status")["routes"][0]["in_flight"]
        # Let the listener collect the write before releasing the older read.
        time.sleep(.35)
    finally:
        state.stall = False
        state.release.set()
    until = time.monotonic() + 3
    while True:
        route = d.cli("daemon", "status")["routes"][0]
        if not route["in_flight"]:
            break
        assert time.monotonic() < until
        time.sleep(.05)
    assert route["reason"] == "active" and route["interval_seconds"] == 2, route
    assert len(d.turns()) == 1 and state.reads == [None, "waiting"]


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


def last_question_withdrawn(d, state):
    other = notice(d.enroll(), identifier(), "Remote")["sender"]
    state.profiles.append(other)
    state.allow_cancel = True
    d.cli("daemon", "start")
    rid = d.cli("agent", "ask", other["peer_id"], "One question", "--team", "demo")["request_id"]
    d.wait(rid, "accepted", lambda r: r["remote"]["stored"])
    until = time.monotonic() + 2
    while d.cli("daemon", "status")["routes"][0]["reason"] != "waiting":
        assert time.monotonic() < until
        time.sleep(.05)
    d.cli("agent", "cancel", rid)
    d.wait(rid, "withdrawn", lambda r: r["remote"]["withdrawn"])
    until = time.monotonic() + 2
    while True:
        route = d.cli("daemon", "status")["routes"][0]
        if route["reason"] != "waiting":
            break
        assert time.monotonic() < until, route
        time.sleep(.1)
    assert route["reason"] == "cooldown" and state.reads == [None] and not d.turns()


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
        for check in (withdraw_during_pair_check, withdraw_after_body_sent, revoke_during_reply_check,
                      remote_withdrawal_at_reply_check, prior_answer_at_reply_check,
                      interrupted_application_lookup, interrupted_peer_lookup, interrupted_lookup_before_save,
                      removed_member, removed_recipient,
                      removed_after_pickup, stopped_team_result, service_expiry,
                      interrupted_receipt, expired_while_offline, restart_after_enqueue, reply_during_read,
                      revalidate_at_capacity, late_denial, last_question_withdrawn, terminal_withdrawal, cleanup,
                      rejected, stall, collision, invitation_collision, access, throttle, pause, unsupported):
            server.reads, server.actions, server.items, server.profiles = [], [], [], []
            server.issue_on_read = None
            server.drop_info = server.drop_find = 0
            server.drop_applications = server.application_reads = 0
            server.retry_after = False
            server.keep_find = False
            server.denied = server.throttle = server.reject_registration = server.stall = False
            server.members = ["alex", "blair"]
            server.late_denial = server.drop_ack = server.expired = server.quiet = False
            server.allow_cancel = False
            server.release = threading.Event()
            server.checking = threading.Event()
            server.hold = server.checked_change = None
            server.check_timeout = False
            with device("alex", "api") as client:
                check(client, server)
            print(check.__name__, "ok", flush=True)
    finally:
        server.shutdown()
        thread.join(3)
