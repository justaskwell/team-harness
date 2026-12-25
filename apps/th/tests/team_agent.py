"""Two isolated team clients. Called by the ignored cli_to_service_team_agents test."""
from contextlib import ExitStack, contextmanager
from copy import copy
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import uuid


HERE = Path(__file__).resolve().parent
CLI = Path(sys.argv[1]).resolve()
ORIGIN = sys.argv[2]
assert CLI.parent.name == "debug" and ORIGIN.startswith("http://127.0.0.1:")


class Device:
    def __init__(self, root, account, name):
        self.home = root.resolve()
        (self.home / ".gitconfig").write_text("[user]\nname = Test\nemail = test@example.invalid\n")
        self.host = self.home / "host"
        self.host.mkdir()
        self.conversation(name)
        state = self.home / ".th"
        state.mkdir(mode=0o700)
        programs = state / "bin"
        programs.mkdir()
        (programs / "codex").symlink_to(HERE / "fake_codex.py")
        (programs / "th").symlink_to(CLI)
        team = dict(connection_id="connection", workspace_id="team", application_id="app",
                    space="demo", account_id=account, server=ORIGIN + "/service/",
                    role="editor" if account == "alex" else "viewer", binding_id="binding")
        (state / "config.json").write_text(json.dumps({"teams": {"demo": team}}))
        self.env = dict(PATH=str(programs) + os.pathsep + os.environ["PATH"], HOME=str(self.home),
                        TH_TEST_MANAGER=str(HERE / "fake_manager.py"), TH_TEST_BACKEND="launchd",
                        TH_AUTO_UPDATE="0", TH_TEST_CELL_API=ORIGIN, TH_TEST_SESSION="binding." + account,
                        NO_PROXY="127.0.0.1", TH_TEST_CODEX_DIR=str(self.host), GIT_CONFIG_NOSYSTEM="1")
        # Verify that the debug executable honors the private manager before
        # issuing a lifecycle command. Never fall back to the real user session.
        marker = self.home / "manager-unavailable"
        marker.touch()
        status = self.cli("daemon", "status")
        assert "DAEMON_MANAGER_UNAVAILABLE" in status["blockers"]
        marker.unlink()

    def conversation(self, name):
        self.project = self.home / name
        self.project.mkdir(exist_ok=True)
        self.thread = str(uuid.uuid4())
        self.profile = self.host / (self.thread + ".json")
        self.profile.write_text(json.dumps({"cwd": str(self.project)}))

    def cli(self, *args, missing=False, denied=None):
        env = self.env.copy()
        if args[0] == "agent":
            env["CODEX_THREAD_ID"] = self.thread
        p = subprocess.run([CLI, "--json", *args], cwd=self.project, env=env, timeout=18,
                           stdin=subprocess.DEVNULL, capture_output=True, text=True)
        reply = json.loads(p.stdout)
        if denied:
            assert p.returncode != 0 and reply.get("code") == denied, (args[:2], reply.get("code"))
            return reply["data"]
        if missing and reply.get("code") == "UNKNOWN_REQUEST":
            return {}
        assert p.returncode == 0, (args[:2], reply.get("code"), reply.get("message"))
        return reply["data"]

    def enroll(self):
        name = self.project.name
        self.cli("agent", "register", name, "--charter", "Review " + name)
        return self.cli("agent", "register", name, "--team", "demo")["peer"]

    def wait(self, request_id, stage, condition):
        deadline = time.monotonic() + 24
        while time.monotonic() < deadline:
            record = self.cli("agent", "status", request_id, missing=True)
            if condition(record):
                return record
            time.sleep(0.25)
        raise AssertionError((stage, record.get("stage"), record.get("transfer_error"),
                              record.get("blocker"), self.cli("daemon", "status")["routes"]))

    def wait_routes(self, count):
        limit = time.monotonic() + 8
        while time.monotonic() < limit:
            rows = self.cli("daemon", "status")["routes"]
            if len(rows) == count:
                return
            time.sleep(0.2)
        raise AssertionError(("route count", count, len(rows)))

    def wait_for_throttle(self):
        limit = time.monotonic() + 10
        while time.monotonic() < limit:
            routes = self.cli("daemon", "status")["routes"]
            if routes and routes[0]["blocker"] == "MAILBOX_THROTTLED":
                assert routes[0]["reason"] == "backoff" and routes[0]["retry_at"]
                return
            time.sleep(0.15)
        raise AssertionError("missing Retry-After")

    def turns(self):
        return json.loads(self.profile.read_text()).get("turns", [])


@contextmanager
def device(account, name):
    with tempfile.TemporaryDirectory(prefix="th-agent-", dir="/tmp") as directory:
        d = Device(Path(directory), account, name)
        try:
            yield d
        finally:
            d.cli("daemon", "disable")
            assert not (d.home / ".th/daemon/control.sock").exists()


def completed(record, slot):
    return (record.get(slot) or {}).get("stage") == "completed"


def check_waiting(sender, stored_at):
    # The second device is still offline. An empty read must not end the
    # wait for an outstanding answer, nor start a host turn.
    contact = None
    intervals = []
    while len(intervals) < 2:
        route = sender.cli("daemon", "status")["routes"][0]
        elapsed = time.monotonic() - stored_at
        assert elapsed < 8, route
        if route["reason"] == "waiting":
            assert route["interval_seconds"] == 5 and not route["blocker"]
            if contact is not None and route["last_contact"] != contact:
                intervals.append(round(elapsed, 2))
                stored_at = time.monotonic()
            contact = route["last_contact"]
        time.sleep(.15)
    assert all(4.0 <= delay < 7 for delay in intervals) and not sender.turns(), intervals
    print("Waiting with an offline peer, observed seconds", intervals, flush=True)


def exchange(other_account):
    with ExitStack() as stack:
        sender = stack.enter_context(device("alex", "api"))
        recipient = stack.enter_context(device(other_account, "identity"))
        # Joining and syncing, even with a listener, do not offer local peers.
        for d in (sender, recipient):
            d.cli("agent", "register", d.project.name, "--charter", "Review " + d.project.name)
            d.cli("daemon", "start")
            shared = d.home / "shared"
            d.cli("init", shared, "--team", "demo")
            d.cli("--workspace", shared, "sync")
            assert not d.cli("daemon", "status")["routes"]
            d.cli("daemon", "restart")
            assert not d.cli("daemon", "status")["routes"] and not d.turns()
            d.cli("agent", "find", "--team", "demo", denied="TEAM_AGENT_REQUIRED")
            d.cli("agent", "ask", "--team", "demo", "identity", "Private",
                  denied="TEAM_AGENT_REQUIRED")
            d.cli("daemon", "stop")
        sender.enroll()
        assert sender.cli("agent", "find", "--team", "demo", "identity")["total_items"] == 0
        sender.cli("agent", "ask", "--team", "demo", "identity", "Private",
                   denied="AGENT_TARGET_REQUIRED")
        target = recipient.enroll()["peer_id"]
        found = sender.cli("agent", "find", "--team", "demo", "identity")["items"]
        assert [item["peer_id"] for item in found] == [target]
        sibling = copy(sender)
        sibling.conversation("batch")
        sibling.enroll()
        assert sender.cli("daemon", "start")["listener_ready"]
        sender.wait_routes(1)
        if other_account != "alex":
            sender.wait_for_throttle()
            # A synchronous lookup must not bypass a daemon's Retry-After.
            sibling.cli("agent", "find", "--team", "demo", "batch", denied="MAILBOX_THROTTLED")
            until = time.monotonic() + 8
            while time.monotonic() < until:
                route = sender.cli("daemon", "status")["routes"][0]
                if route["last_contact"] and not route["blocker"]:
                    break
                time.sleep(.15)
            else:
                raise AssertionError("no successful read after throttling")
        assert sibling.cli("agent", "find", "--team", "demo", "batch")["total_items"] == 1
        sibling.cli("agent", "unregister", "batch", "--team", "demo")
        sender.wait_routes(1)
        assert not sibling.turns()
        if other_account == "alex":
            # This name was held by another registration in the first run.
            sender.cli("agent", "ask", "--team", "demo", "identity", "Reused",
                       denied="AGENT_ID_REQUIRED")
        else:
            notice = sender.cli("agent", "tell", "--team", "demo", "identity", "Withdraw this notice")
            uid = notice["request_id"]
            sender.wait(uid, "notice stored", lambda r: (r.get("remote") or {}).get("stored"))
            sender.cli("agent", "cancel", uid)
            sender.wait(uid, "notice cancelled", lambda r: (r.get("remote") or {}).get("withdrawn"))
        request = sender.cli("agent", "ask", "--team", "demo", target, "Check the test revision")
        request_id = request["request_id"]
        sender.wait(request_id, "stored", lambda r: (r.get("remote") or {}).get("version", 0) >= 1)
        if other_account == "alex":
            check_waiting(sender, time.monotonic())
        sibling.cli("agent", "status", request_id, denied="AGENT_ACCESS_REQUIRED")
        sibling.cli("agent", "reply", request_id, "No access", denied="AGENT_ACCESS_REQUIRED")
        assert not sibling.cli("agent", "inbox")["items"]
        sender.cli("agent", "ask", "--team", "demo", target, "Different",
                   "--request-id", request_id, denied="REQUEST_ID_CONFLICT")
        sender.cli("daemon", "stop")
        assert not recipient.turns()
        assert recipient.cli("daemon", "start")["listener_ready"]
        recipient.wait(request_id, "first leg", lambda r: completed(r, "question_attempt"))
        assert len(recipient.turns()) == 1
        if other_account != "alex":
            row = recipient.wait(uid, "notice suppressed", lambda r: r.get("cancelled"))
            assert not row["question_attempt"]
        recipient.cli("agent", "reply", request_id, "Verified the revision")
        recipient.wait(request_id, "answer stored",
                       lambda r: (r.get("remote") or {}).get("version", 0) >= 3)
        recipient.cli("daemon", "stop")
        assert not sender.turns()
        sender.cli("daemon", "start")
        answer = sender.wait(request_id, "return leg", lambda r: completed(r, "reply_attempt"))
        assert answer["reply"]["text"] == "Verified the revision"
        assert answer["remote"]["reply_received"]
        assert len(sender.turns()) == 1 and len(recipient.turns()) == 1
        recipient.cli("agent", "unregister", "identity", "--team", "demo")
        assert sender.cli("agent", "find", "--team", "demo", "identity")["total_items"] == 0
        sender.cli("agent", "unregister", "api")
        sender.wait_routes(0)
        sender.cli("agent", "cancel", request_id)
        cancelled = sender.wait(request_id, "withdrawn after deregistration",
                                lambda r: (r.get("remote") or {}).get("withdrawn"))
        assert not cancelled["remote"]["withdrawal_pending"]
        sender.wait_routes(0)
        assert len(sender.turns()) == 1 and not sibling.turns()
        print("Verified delayed mailbox exchange, one turn per leg and withdrawal with",
              "one account" if other_account == "alex" else "two accounts", flush=True)


def reverse_answers():
    with device("alex", "caller") as caller, device("blair", "reviewer") as reviewer:
        caller.enroll()
        peer = reviewer.enroll()["peer_id"]
        caller.cli("daemon", "start")
        requests = {}
        for outcome in ("blocked", "declined", "notice"):
            operation = "tell" if outcome == "notice" else "ask"
            row = caller.cli("agent", operation, "--team", "demo", peer, "Case " + outcome)
            requests[outcome] = row["request_id"]
            caller.wait(row["request_id"], "stored", lambda r: r["remote"]["stored"])
        caller.cli("daemon", "stop")
        reviewer.cli("daemon", "start")
        for rid in requests.values():
            reviewer.wait(rid, "delivery", lambda r: completed(r, "question_attempt"))
        reviewer.cli("agent", "reply", requests["notice"], "Unrequested",
                     denied="AGENT_ACCESS_REQUIRED")
        for outcome in ("declined", "blocked"):
            rid = requests[outcome]
            reviewer.cli("agent", "reply", rid, outcome, "--outcome", outcome)
            reviewer.wait(rid, "committed reply", lambda r: r["remote"]["reply_saved"])
        reviewer.cli("daemon", "stop")
        caller.profile.write_text(json.dumps(dict(cwd=str(caller.project), mode="busy")))
        caller.cli("daemon", "start")
        queued = {}
        for outcome in ("declined", "blocked"):
            row = caller.wait(requests[outcome], "busy caller", lambda r: r.get("stage") == "queued")
            assert row["reply"] == dict(outcome=outcome, text=outcome)
            queued[outcome] = row["reply_attempt"]["id"]
        caller.cli("daemon", "stop")
        profile = json.loads(caller.profile.read_text())
        assert len(profile["turns"]) == 1 and profile["turns"][0]["id"] == "prior"
        assert len(profile["queue"]) == len(set(queued.values())) == 2
        profile["turns"][0].update(status="completed", completedAt=1)
        profile["mode"] = "cold"
        caller.profile.write_text(json.dumps(profile))
        caller.cli("daemon", "start")
        for outcome, attempt in queued.items():
            row = caller.wait(requests[outcome], "resumed caller", lambda r: completed(r, "reply_attempt"))
            assert row["reply_attempt"]["id"] == attempt
            [turn] = [t for t in caller.turns() if t["id"] == row["reply_attempt"]["turn_id"]]
            assert turn["items"][0]["clientId"] == attempt
        notice = caller.cli("agent", "status", requests["notice"])
        assert not notice["reply"] and not notice["reply_attempt"]
        assert len(caller.turns()) == 3 and len(reviewer.turns()) == 3
        caller.cli("agent", "unregister", "caller")
        reviewer.cli("agent", "unregister", "reviewer")
        print("Verified reverse replies, busy caller, decline, blocker and one-way notice.", flush=True)


def withdrawal_and_rebind():
    with device("alex", "client") as a, device("blair", "owner") as b:
        a.enroll()
        old = b.enroll()
        b.profile.write_text(json.dumps(dict(cwd=str(b.project), mode="running")))
        a.cli("daemon", "start")
        rid = a.cli("agent", "ask", "--team", "demo", old["peer_id"], "Withdraw live")["request_id"]
        a.wait(rid, "stored", lambda r: r["remote"]["stored"])
        b.cli("daemon", "start")
        b.wait(rid, "live", lambda r: r.get("current_input") and r["authorized"])
        a.cli("agent", "cancel", rid)
        a.wait(rid, "cancelled", lambda r: r["remote"]["withdrawn"])
        withdrawn = b.wait(rid, "withdrawn", lambda r: r.get("cancelled"))
        assert not withdrawn["current_input"] and not withdrawn["authorized"]
        b.cli("agent", "reply", rid, "Too late", denied="AGENT_ACCESS_REQUIRED")
        b.cli("daemon", "stop")
        successor = copy(b)
        successor.conversation("owner")
        local = b.cli("agent", "find", "owner")["items"][0]
        successor.cli("agent", "register", "owner", "--charter", "Review owner",
                      "--replace", local["revision"])
        successor.cli("agent", "find", "--team", "demo", denied="TEAM_AGENT_REQUIRED")
        successor.cli("agent", "status", rid, denied="AGENT_ACCESS_REQUIRED")
        a.cli("agent", "tell", "--team", "demo", old["peer_id"], "Old route",
              denied="AGENT_TARGET_REQUIRED")
        fresh = successor.cli("agent", "register", "owner", "--team", "demo")["peer"]
        assert fresh["peer_id"] != old["peer_id"]
        successor.cli("daemon", "start")
        next_id = a.cli("agent", "tell", "--team", "demo", fresh["peer_id"], "New route")["request_id"]
        successor.wait(next_id, "new route", lambda r: completed(r, "question_attempt"))
        assert len(b.turns()) == len(successor.turns()) == 1 and not a.turns()
        assert not a.cli("agent", "status", rid)["reply"]
        successor.cli("agent", "unregister", "owner")
        a.cli("agent", "unregister", "client")
        print("Verified withdrawal in progress and explicit replacement enrollment.", flush=True)


def retirement():
    with device("alex", "gateway") as a, device("blair", "schema") as b:
        a.enroll()
        first = b.enroll()["peer_id"]
        a.cli("daemon", "start")
        request = a.cli("agent", "ask", "--team", "demo", first, "First question")["request_id"]
        a.wait(request, "accepted", lambda r: r["remote"]["stored"])
        a.cli("daemon", "stop")
        b.cli("daemon", "start")
        b.wait(request, "received", lambda r: completed(r, "question_attempt"))
        b.cli("agent", "reply", request, "Evidence before retirement")
        b.wait(request, "saved reply", lambda r: r["remote"]["reply_saved"])
        b.cli("agent", "unregister", "schema", "--team", "demo")
        b.wait_routes(0)
        b.cli("daemon", "stop")

        # The active sender can inspect an answer already committed before
        # retirement. A replacement binding cannot trigger a new turn.
        second = b.enroll()["peer_id"]
        assert first != second
        a.cli("daemon", "start")
        status = a.wait(request, "recipient retired", lambda r: r["remote"]["retired"])
        assert status["reply"]["text"] == "Evidence before retirement"
        assert not status["reply_attempt"] and not a.turns()

        other = a.cli("agent", "ask", "--team", "demo", second, "Second question")["request_id"]
        a.wait(other, "second stored", lambda r: r["remote"]["stored"])
        b.cli("daemon", "start")
        b.wait(other, "second received", lambda r: completed(r, "question_attempt"))
        assert len(b.turns()) == 2
        b.cli("daemon", "stop")
        a.cli("agent", "unregister", "gateway", "--team", "demo")
        a.wait_routes(0)
        b.cli("daemon", "start")
        retired = b.wait(other, "sender retired", lambda r: r["remote"]["retired"])
        assert not retired["cancelled"]
        b.cli("daemon", "stop")
        a.cli("agent", "cancel", other)
        a.wait(other, "cancel accepted after retirement", lambda r: r["remote"]["withdrawn"])
        b.cli("daemon", "start")
        b.wait(other, "sender withdrawal", lambda r: r["remote"]["withdrawn"])
        assert not a.turns() and len(b.turns()) == 2
        b.cli("agent", "unregister", "schema", "--team", "demo")
        b.wait_routes(0)
        print("Verified both retirement orders, preserved answer, later cancellation and no extra turns.",
              flush=True)


if __name__ == "__main__":
    exchange("blair")
    exchange("alex")
    retirement()
    reverse_answers()
    withdrawal_and_rebind()
