"""Local agent CLI, real daemon, disposable user manager and Codex stdio peer."""
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import tempfile
import time
import uuid

TESTS = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS))
import schema_check

CLI = Path(sys.argv[1]).resolve()


def th(*args, actor=None, cwd=None, stdin="", reject=False, binary=None):
    local = env.copy()
    if actor:
        local["CODEX_THREAD_ID"] = actor
    result = subprocess.run([binary or CLI, "--json", *args], cwd=cwd or projects.get(actor, home),
                            env=local, text=True, input=stdin, capture_output=True, timeout=20)
    data = json.loads(result.stdout)
    if reject:
        assert result.returncode and data["code"], (args[:2], data)
        return data["code"]
    assert result.returncode == 0, (args[:2], data, result.stderr)
    schema_check.check(args, data["data"])
    return data["data"]


def agent(actor, *args, **options):
    return th("agent", *args, actor=actor, **options)


def thread(project, mode="cold"):
    tid = str(uuid.uuid4())
    path = projects[tid] = home / project
    path.mkdir(exist_ok=True)
    subprocess.run(["git", "init", "-q"], cwd=path, env=env, check=True, timeout=5)
    save(tid, {"cwd": str(path), "mode": mode})
    return tid


def save(tid, profile):
    temp = home / (tid + ".tmp")
    temp.write_text(json.dumps(profile))
    temp.replace(home / (tid + ".json"))


def native(tid):
    return json.loads((home / (tid + ".json")).read_text())


def events(tid):
    return [json.loads(line) for line in (home / (tid + ".events.jsonl")).read_text().splitlines()]


def submissions(tid):
    return [event["params"] for event in events(tid) if event["method"] == "thread/queue/add"]


def wait(actor, rid, key, stage, field="stage"):
    until = time.monotonic() + 12
    while True:
        status = agent(actor, "status", rid)
        if (status[key] or {}).get(field) == stage:
            return status
        assert time.monotonic() < until, (key, stage, status)
        time.sleep(0.08)


def attended(*args, actor=None, **options):
    run_attended(*args, cwd=projects.get(actor, home),
                 environment=dict(env, CODEX_THREAD_ID=actor) if actor else env, **options)


def run_attended(*args, cwd, environment, answers, before_confirm=None, expected=0, displayed=()):
    master, slave = pty.openpty()
    launch = ("import fcntl,os,sys,termios;"
              "fcntl.ioctl(0,termios.TIOCSCTTY,0);os.execv(sys.argv[1],sys.argv[1:])")
    try:
        with subprocess.Popen([sys.executable, "-c", launch, CLI, "agent", *args],
                              env=environment, cwd=cwd, start_new_session=True,
                              stdin=slave, stdout=slave, stderr=slave) as proc:
            try:
                for prompt, answer in answers:
                    until = time.monotonic() + 7
                    result = b""
                    while prompt not in result:
                        assert time.monotonic() < until and proc.poll() is None, result
                        if select.select([master], [], [], .1)[0]:
                            result += os.read(master, 4096)
                    if prompt == b"[y/N]":
                        assert all(word in result for word in displayed), result
                    if before_confirm and prompt == b"[y/N]":
                        before_confirm()
                    os.write(master, answer + b"\n")
                # Drain the controlling terminal as the child exits on macOS.
                until = time.monotonic() + 7
                while proc.poll() is None and time.monotonic() < until:
                    if select.select([master], [], [], .08)[0]:
                        os.read(master, 4096)
                assert proc.poll() == expected
            finally:
                if proc.poll() is None:
                    proc.kill()
                    os.close(master)
                    master = None
                    proc.wait(timeout=3)
    finally:
        if master is not None:
            os.close(master)
        os.close(slave)


def settled_question(rid):
    path = home / ".th/agents/requests" / (rid + ".json")
    until = time.monotonic() + 10
    while True:
        record = json.loads(path.read_text())
        if record["question"]["owner"] is None:
            return path, record
        assert time.monotonic() < until, record["question"]
        time.sleep(.05)


def replace_receipt(path, record):
    with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False) as temp:
        json.dump(record, temp)
    os.replace(temp.name, path)


def exit_lock_conflict(sender):
    peer = thread("contended", "running")
    agent(peer, "register", "contended", "--charter", "Check delivery shutdown")
    rid = agent(sender, "tell", "contended", "Wait for the lock")["request_id"]
    wait(sender, rid, "question_attempt", "running")
    root = home / ".th/agents"
    with (root / "locks" / ("destination-codex-" + peer)).open("r+") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        state = native(peer)
        state["turns"][-1].update(status="completed", completedAt=1)
        save(peer, dict(state, mode="cold"))
        attempt = settled_question(rid)[1]["question"]
    assert attempt["stage"] == "completed" and attempt["error"] != "AGENT_SHUTDOWN_UNCERTAIN", attempt
    later = agent(sender, "tell", "contended", "After shutdown")["request_id"]
    wait(sender, later, "question_attempt", "completed")
    assert len(submissions(peer)) == 2

    # Old shutdown records lack a process group. Only attended verification
    # can release this barrier, without replaying the completed notice.
    path, record = settled_question(later)
    record["question"].pop("process_group", None)
    record["question"]["error"] = "AGENT_SHUTDOWN_UNCERTAIN"
    replace_receipt(path, record)
    assert agent(sender, "status", later)["stage"] == "shutdown_uncertain"
    agent(sender, "recover", later, reject=True)
    attended("recover", later, answers=[(b"[y/N]", b"y")])
    assert agent(sender, "status", later)["stage"] == "delivered"
    assert len(submissions(peer)) == 2
    fresh = agent(sender, "tell", "contended", "After checked recovery")["request_id"]
    wait(sender, fresh, "question_attempt", "completed")
    assert len(submissions(peer)) == 3

    # A recorded group is evidence of an unresolved handoff. Recovery must
    # neither signal the group nor release later work until the group exits.
    path, record = settled_question(fresh)
    with subprocess.Popen([sys.executable, "-c", "import time; time.sleep(15)"],
                          start_new_session=True) as survivor:
        try:
            record["question"].update(error="AGENT_SHUTDOWN_UNCERTAIN",
                                      process_group=survivor.pid)
            replace_receipt(path, record)
            pending = agent(sender, "tell", "contended", "After group exit")["request_id"]
            agent(sender, "recover", fresh, reject=True)
            time.sleep(.4)
            assert agent(sender, "status", pending)["stage"] == "accepted"
            assert survivor.poll() is None and len(submissions(peer)) == 3
        finally:
            survivor.kill()
            survivor.wait(timeout=3)
    wait(sender, pending, "question_attempt", "completed")
    assert agent(sender, "status", fresh)["stage"] == "delivered"
    assert len(submissions(peer)) == 4
    calls = events(peer)
    assert calls[0]["pid"] == calls[0]["group"]  # private read-only host
    for call in calls:
        if call["method"] == "thread/queue/add":
            assert call["group"] == call["parent"] != call["pid"]  # worker-owned group


def reused_group(sender):
    peer = thread("reused")
    agent(peer, "register", "reused", "--charter", "Check recovered ownership")
    rid = agent(sender, "tell", "reused", "Original notice")["request_id"]
    wait(sender, rid, "question_attempt", "completed")
    with subprocess.Popen(["sleep", "30"], start_new_session=True) as other:
        try:
            for error in (None, "AGENT_SHUTDOWN_UNCERTAIN"):
                path, record = settled_question(rid)
                th("daemon", "stop")
                record["question"].update(error=error, owner=None if error else other.pid,
                                          process_group=other.pid)
                replace_receipt(path, record)
                pending = agent(sender, "tell", "reused", "Still waiting")["request_id"]
                th("daemon", "start")
                row = agent(sender, "status", rid)
                assert row["stage"] == "shutdown_uncertain"
                assert row["blocker"] == "AGENT_SHUTDOWN_UNCERTAIN"
                assert agent(sender, "status", pending)["stage"] == "accepted"
                agent(sender, "recover", rid, reject=True)
                # A live worker lease takes precedence even in a terminal.
                lease = path.parent.parent / "locks" / ("attempt-" + record["question"]["id"])
                with lease.open("r+") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    if error:
                        assert agent(sender, "recover", rid, reject=True) == "BUSY"
                attended("recover", rid, answers=[(b"[y/N]", b"y")])
                wait(sender, pending, "question_attempt", "completed")
                assert agent(sender, "status", rid)["stage"] == "delivered"
                assert other.poll() is None
                rid = pending
            assert len(submissions(peer)) == 3
        finally:
            other.kill()
            other.wait(timeout=3)


def queued_turn_observed_during_verification(sender):
    peer = thread("queued-turn", "writer")
    agent(peer, "register", "queued-turn", "--charter", "Verify answer identity")
    rid = agent(sender, "ask", "queued-turn", "Check this turn")["request_id"]
    wait(sender, rid, "question_attempt", "queued")
    path, record = settled_question(rid)
    assert not record["question"]["turn_id"]
    profile = native(peer)
    item = profile["queue"].pop()
    message = dict(type="userMessage", clientId=item["clientUserMessageId"], content=item["input"])
    turn = dict(id=str(uuid.uuid4()), status="inProgress", completedAt=None,
                itemsView="full", items=[message])
    profile["turns"] = [turn]
    # A native observer can fill in the missing turn ID after th starts
    # reading the original input. The observer alone cannot confer authority.
    for change in ("pin_other", "pin_stopped", "pin_replaced", "pin_turn"):
        replace_receipt(path, record)
        save(peer, dict(profile, during_read=[rid, change]))
        view = agent(peer, "status", rid)
        assert view["current_input"] == (change == "pin_turn"), change
        replace_receipt(path, record)
        save(peer, dict(profile, during_read=[rid, change]))
        if change != "pin_turn":
            assert agent(peer, "reply", rid, "Stale", reject=True) in ("AGENT_CHANGED", "AGENT_ACCESS_REQUIRED")
            assert not json.loads(path.read_text())["answer"]
        else:
            agent(peer, "reply", rid, "Checked")
    final = wait(sender, rid, "reply_attempt", "completed")
    assert final["question_attempt"]["turn_id"] == turn["id"]
    assert final["reply"]["text"] == "Checked" and len(submissions(peer)) == 1
    turn.update(status="completed", completedAt=1)
    save(peer, profile)


def live_receipt_changes(sender):
    peer = thread("heartbeat", "dequeue")
    agent(peer, "register", "heartbeat", "--charter", "Check an active question")
    rid = agent(sender, "ask", "heartbeat", "Verify status")["request_id"]
    wait(sender, rid, "question_attempt", "running")
    path, record = settled_question(rid)
    before = record["question"]
    assert agent(peer, "status", rid)["current_input"]
    save(peer, dict(native(peer), during_read=[rid, "unavailable"]))
    unavailable = agent(peer, "status", rid)
    assert not unavailable["current_input"] and unavailable["blocker"] == "AGENT_HOST_RPC_FAILED"
    assert agent(peer, "status", rid)["blocker"] is None
    for change in ("heartbeat", "different_turn", "withdraw"):
        replace_receipt(path, record)
        save(peer, dict(native(peer), during_read=[rid, change]))
        view = agent(peer, "status", rid)
        after = json.loads(path.read_text())["question"]
        assert after["updated"] == before["updated"] + 1
        assert view["current_input"] == (change == "heartbeat"), change
        if change == "heartbeat":
            assert view["question_attempt"]["updated_at"] == after["updated"]
        if change == "different_turn":
            assert not agent(peer, "status", rid)["current_input"]
        if change == "withdraw":
            assert view["cancelled"] and not view["authorized"]
    # The reply verification reads the same native history. Recheck
    # its turn under the write lock, tolerating only a heartbeat.
    replace_receipt(path, record)
    save(peer, dict(native(peer), during_read=[rid, "different_turn"]))
    assert agent(peer, "reply", rid, "Stale answer", reject=True) == "AGENT_CHANGED"
    assert not agent(sender, "status", rid)["reply"]
    replace_receipt(path, record)
    save(peer, dict(native(peer), during_read=[rid, "heartbeat"]))
    agent(peer, "reply", rid, "Still current")
    wait(sender, rid, "reply_attempt", "completed")
    assert len(submissions(peer)) == 1


def interrupted_snapshot(sender):
    peer = thread("stalled", "dequeue")
    agent(peer, "register", "stalled", "--charter", "Check a frozen host")
    rid = agent(sender, "ask", "stalled", "Check this snapshot")["request_id"]
    wait(sender, rid, "question_attempt", "running")
    path, record = settled_question(rid)
    assert agent(peer, "status", rid)["current_input"]
    # Age the persisted observation, not the message or the user clock.
    original = record["question"]["observation"][0]
    record["question"]["observation"][1] = int(time.time()) - 1900
    record["question"]["updated"] -= 60
    replace_receipt(path, record)
    wait(sender, rid, "question_attempt", "AGENT_OUTCOME_UNCERTAIN", "blocker")
    assert not agent(peer, "status", rid)["current_input"]
    agent(peer, "reply", rid, "Cannot infer a result", reject=True)
    # A new item on the same pinned turn renews the observation budget.
    state = native(peer)
    state["turns"][-1]["items"].append(dict(type="agentMessage", text="Progress"))
    save(peer, state)
    agent(sender, "recover", rid)
    until = time.monotonic() + 8
    while json.loads(path.read_text())["question"]["observation"][0] == original:
        assert time.monotonic() < until
        time.sleep(.08)
    assert agent(peer, "status", rid)["current_input"]
    state["turns"][-1].update(status="completed", completedAt=1)
    save(peer, state)
    settled_question(rid)
    agent(sender, "recover", rid)
    wait(sender, rid, "question_attempt", "completed")
    assert len(submissions(peer)) == 1


def host_descendants(sender):
    peer = thread("descendants", "lingering")
    agent(peer, "register", "descendants", "--charter", "Check host shutdown")
    rid = agent(sender, "tell", "descendants", "Reap helpers")["request_id"]
    wait(sender, rid, "question_attempt", "completed")
    settled_question(rid)
    assert (home / (peer + ".helper-started")).exists()
    time.sleep(2)
    assert not (home / (peer + ".helper-late")).exists()


def answer_before_observation(sender):
    peer = thread("deferred", "writer")
    agent(peer, "register", "deferred", "--charter", "Check hot delivery")
    rid = agent(sender, "ask", "deferred", "Did the turn finish?")["request_id"]
    wait(sender, rid, "question_attempt", "queued")
    settled_question(rid)
    agent(peer, "reply", rid, "Still queued", reject=True)
    # The existing host has already completed the turn. The daemon's next
    # observation has not happened yet, so the pinned receipt is still queued.
    profile = native(peer)
    item = profile["queue"].pop()
    message = dict(type="userMessage", clientId=item["clientUserMessageId"], content=item["input"])
    profile["turns"] = [dict(id="finished", status="completed", completedAt=1,
                             itemsView="full", items=[message])]
    save(peer, profile)
    def direct_reads():
        return [e for e in events(peer) if e["method"] == "thread/read"]

    before_status = len(direct_reads())
    status = agent(peer, "status", rid)
    assert not status["current_input"] and status["question_attempt"]["stage"] == "queued"
    assert len(direct_reads()) == before_status + 1, "status opened a second host"
    save(peer, dict(profile, account_unavailable=True))
    assert agent(peer, "reply", rid, "Finished", reject=True) == "AGENT_HOST_RPC_FAILED"
    assert agent(sender, "status", rid)["reply"] is None
    # A slow account check is not a denial. Test the same late reply
    # after a delay longer than the old four-second foreground deadline.
    save(peer, dict(profile, account_delay=4.2))
    before_reply = len(direct_reads())
    agent(peer, "reply", rid, "Finished")
    assert len(direct_reads()) == before_reply + 1, "reply opened a second host"
    save(peer, profile)
    received = wait(sender, rid, "reply_attempt", "completed")
    assert received["reply"]["text"] == "Finished" and len(submissions(peer)) == 1
    # Desktop can consume both entries before its observer sees completion.
    # A timeout must not strand that receipt or make another native write.
    path, record = settled_question(rid)
    until = time.monotonic() + 5
    while record["response"]["owner"] is not None:
        assert time.monotonic() < until
        time.sleep(.05)
        record = json.loads(path.read_text())
    original = record["response"]["turn_id"]
    record["response"].update(stage="queued", error="AGENT_HOST_TIMEOUT", turn_id=None)
    for key in ("question", "response"):
        record[key]["updated"] -= 60
    def writes(tid):
        return [e["method"] for e in events(tid)
                if e["method"] in ("thread/queue/add", "thread/resume", "thread/queue/start")]

    before = [writes(peer), writes(sender)]
    replace_receipt(path, record)
    done = wait(sender, rid, "reply_attempt", "completed")
    assert done["reply_attempt"]["turn_id"] == original
    done = wait(sender, rid, "question_attempt", "completed")
    assert done["question_attempt"]["turn_id"] == "finished"
    assert [writes(peer), writes(sender)] == before

    # A queue ID alone cannot establish a turn. Lack of a match leaves
    # the original entry alone, even when a new writer could take over.
    other = thread("no-confirmation", "writer")
    agent(other, "register", "no-confirmation", "--charter", "Check missing evidence")
    pending = agent(sender, "tell", "no-confirmation", "Never replay this")["request_id"]
    wait(sender, pending, "question_attempt", "queued")
    path, receipt = settled_question(pending)
    state = native(other)
    before = writes(other)
    save(other, dict(state, mode="cold"))
    receipt["question"]["error"] = "AGENT_HOST_TIMEOUT"
    receipt["question"]["updated"] -= 60
    replace_receipt(path, receipt)
    wait(sender, pending, "question_attempt", "AGENT_OUTCOME_UNCERTAIN", "blocker")
    assert native(other)["queue"] == state["queue"] and writes(other) == before
    agent(sender, "cancel", pending)


def claude_caller(api, identity, rid):
    # Both inherited thread IDs are valid and this request is still pending.
    # A Claude hint must block privileged lookups, including readiness.
    root = home / ".th/agents"

    def snapshot():
        return {p: p.read_bytes() for p in root.rglob("*.json")}

    before = snapshot()
    traps = home / "traps"
    traps.mkdir()
    for name in ("codex", "swift", "agy", "claude"):
        trap = traps / name
        trap.write_text('#!/bin/sh\necho called >> "$HOME/unexpected"\nexit 1\n')
        trap.chmod(0o700)

    def check(actor, *args, **markers):
        run_env = dict(env, PATH=f"{traps}:{env['PATH']}", **markers)
        if actor:
            run_env["CODEX_THREAD_ID"] = actor
        result = subprocess.run([CLI, "--json", *args], cwd=projects.get(actor, home),
                                env=run_env, input="", text=True, capture_output=True, timeout=5)
        assert not (home / "unexpected").exists(), args[:2]
        for private in ("private-session", "private-gemini", api, identity, rid):
            assert private not in result.stdout + result.stderr, args[:2]
        data = json.loads(result.stdout)
        if args[0] == "status":
            assert result.returncode == 0 and not data["data"]["prerequisites_met"]
            assert data["data"]["blockers"][0]["code"] == "AGENT_HOST_UNSUPPORTED"
            assert "agent capabilities" in data["data"]["next_action"]
        else:
            assert result.returncode == 4 and data["code"] == "AGENT_HOST_UNSUPPORTED"
            assert "agent capabilities" in data["message"]

    for args in (("register", "api", "--doing", "Changed"), ("unregister", "api"),
                 ("find", "--bound"), ("ask", "identity", "-"), ("tell", "identity", "No"),
                 ("inbox",), ("status", rid), ("cancel", rid), ("recover", rid), ("reply", rid, "No")):
        actor = identity if args[0] == "reply" else api
        check(actor, "agent", *args, CLAUDECODE="1")
    check(None, "agent", "find", "--bound", CLAUDE_CODE_SESSION_ID="private-session")
    check(api, "status", "--for", "agent.ask", CLAUDE_CODE_SESSION_ID="private-session")
    check(api, "agent", "status", rid, CLAUDE_CODE_ENTRYPOINT="cli")
    mixed = dict(CLAUDECODE="1", ANTIGRAVITY_CONVERSATION_ID="private-gemini")
    check(identity, "agent", "reply", rid, "No", **mixed)
    check(api, "agent", "find", "--team", "demo", **mixed)
    check(api, "status", "--for", "agent.register", **mixed)
    # An unverified caller in a TTY cannot fall through to the owner's prompt.
    for args in (("status", rid), ("unregister", "api")):
        run_attended(*args, cwd=home, environment=dict(env, CLAUDECODE="1"), answers=[], expected=4)
    assert snapshot() == before
    # A shared configuration location is not a caller hint.
    with_config = dict(env, CODEX_THREAD_ID=api, CLAUDE_CONFIG_DIR=str(home / ".claude"), CLAUDECODE="0")
    result = subprocess.run([CLI, "--json", "agent", "status", rid], cwd=projects[api],
                            env=with_config, capture_output=True, check=True, timeout=10)
    assert json.loads(result.stdout)["data"]["request_id"] == rid


def exercise():
    api, identity = thread("api"), thread("auth", "running")
    # No implicit workspace lookup, including from a broken checkout.
    broken = projects[api] / ".git/th"
    broken.mkdir()
    (broken / "workspace.json").write_text("invalid")
    for operation in ("agent.find", "agent.list"):
        assert th("status", "--for", operation, actor=api)["prerequisites_met"]
    assert th("--workspace", str(home), "agent", "find", reject=True) == "INVALID_TARGET"
    assert not (home / ".th/agents").exists()
    agent(api, "register", "api", "--charter", "Diagnose requests")
    peer = agent(identity, "register", "identity", "--charter", "Check callbacks")["peer"]
    assert agent(identity, "register", "other", "--charter", "Other", reject=True) == "AGENT_THREAD_REGISTERED"
    agent(identity, "register", "identity", "--doing", "Testing")
    sub = projects[api] / "src"
    sub.mkdir()
    found = agent(api, "find", "callbacks testing", cwd=sub)["items"]
    assert len(found) == 1 and found[0]["peer_id"] == peer["peer_id"]
    assert agent(api, "list", "--bound")["items"] == []
    assert th("status", "--for", "agent.ask", actor=api)["prerequisites_met"]
    denied_host = home / "host-blocked"
    denied_host.touch()
    before = (home / ".th/agents/registry.json").read_bytes()
    try:
        for args in (("register", "api", "--doing", "Should not change"),
                     ("find", "--bound"), ("ask", "identity", "Do not submit"),
                     ("status", str(uuid.uuid4())), ("reply", str(uuid.uuid4()), "No"),
                     ("unregister", "identity")):
            assert agent(api, *args, reject=True) == "AGENT_HOST_PERMISSION_REQUIRED", args[0]
        assert agent(api, "find", "callbacks")["items"] == found
        assert agent(None, "list")["total_items"] == 2
        assert before == (home / ".th/agents/registry.json").read_bytes()
        assert not list((home / ".th/agents/requests").glob("*.json"))
    finally:
        denied_host.unlink()
    assert agent(api, "find", "callbacks")["total_items"] == 1
    (sub / ".git").mkdir()
    assert agent(api, "find", cwd=sub)["total_items"] == 2
    agent(api, "find", "--bound", cwd=sub, reject=True)

    # Stopped service. An independent cancellation cannot erase the first question.
    rid = str(uuid.uuid4())
    question = "Which revision?\nInclude a check."
    saved = agent(api, "ask", "identity", "-", "--request-id", rid.upper(), stdin=question)
    assert not saved["listener_ready"] and saved["request_id"] == rid
    claude_caller(api, identity, rid)
    assert agent(api, "ask", "identity", question, "--request-id", rid)["request_id"] == rid
    agent(api, "ask", "identity", "Changed", "--request-id", rid, reject=True)
    agent(api, "tell", "identity", "-", stdin="abc" * 2800, reject=True)
    cancelled = agent(api, "tell", "identity", "Do not deliver")["request_id"]
    assert agent(api, "cancel", cancelled)["cancelled"]
    assert not submissions(identity)
    assert agent(identity, "inbox")["total_items"] == 2
    agent(None, "status", rid, reject=True)
    agent(identity, "cancel", rid, reject=True)
    attended("status", rid, answers=[(b"[y/N]", b"y")])
    agent(None, "status", rid, reject=True)
    original = native(identity)
    save(identity, dict(original, mode="archived"))
    agent(api, "tell", "identity", "Do not dispatch", reject=True)
    save(identity, original)

    # A previous worker timed out during account verification. Only a
    # proven pre-submit timeout can proceed to a new queue write.
    slow = thread("preflight")
    agent(slow, "register", "preflight", "--charter", "Check delayed verification")
    late = agent(api, "tell", "preflight", "Check once")["request_id"]
    path = home / ".th/agents/requests" / (late + ".json")
    saved = json.loads(path.read_text())
    attempt = str(uuid.uuid4())
    saved["question"] = dict(id=attempt, stage="blocked", owner=None, updated=int(time.time()) - 5,
                             error="AGENT_HOST_TIMEOUT", submitted=False, native_id=None,
                             turn_id=None, retry=False)
    replace_receipt(path, saved)

    # Startup recovers the saved work after the sender process has exited.
    assert th("daemon", "start")["listener_ready"]
    wait(api, late, "question_attempt", "completed")
    assert [s["clientUserMessageId"] for s in submissions(slow)] == [attempt]
    status = wait(identity, rid, "question_attempt", "running")
    assert status["current_input"] and status["authorized"]
    assert len(submissions(identity)) == 1
    assert submissions(identity)[0]["input"][0]["text"].endswith(question)
    # Pasting the same notification in another input conveys no authority.
    original = native(identity)
    copied = native(identity)
    copied["turns"][-1]["items"][0]["clientId"] = str(uuid.uuid4())
    save(identity, copied)
    assert not agent(identity, "status", rid)["current_input"]
    agent(identity, "reply", rid, "From a copy", reject=True)
    # User steering adds another native input to this very same turn.
    original["turns"][-1]["items"].append(dict(type="userMessage", clientId=None,
        content=[dict(type="text", text="Also mention the test.", text_elements=[])]))
    save(identity, original)
    assert agent(identity, "status", rid)["current_input"]
    result = "Revision 42, test the callback."
    # Route discovery while verifying native input must not duplicate a reply.
    save(identity, dict(original, notify="thread/turns/list"))
    agent(identity, "reply", rid, result)
    assert len(submissions(identity)) == 1
    owner = native(identity)
    owner["turns"][-1].update(status="completed", completedAt=1)
    save(identity, owner)
    received = wait(api, rid, "reply_attempt", "completed")
    assert received["reply"]["text"] == result and not received["current_input"]
    assert len(submissions(api)) == 1 and result in submissions(api)[0]["input"][0]["text"]
    agent(identity, "reply", rid, "replacement", reject=True)
    assert agent(api, "status", cancelled)["cancelled"]
    assert not th("daemon", "status")["routes"]

    # A different conversation in the same checkout cannot inherit old messages.
    replacement = thread("auth")
    agent(replacement, "register", "identity", "--charter", "New", reject=True)
    fresh = agent(replacement, "register", "identity", "--charter", "New", "--replace", peer["revision"])["peer"]
    assert fresh["revision"] != peer["revision"] and fresh["peer_id"] == peer["peer_id"]
    agent(replacement, "status", rid, reject=True)
    assert agent(identity, "status", rid)["reply"]["text"] == result
    notice = agent(api, "tell", peer["peer_id"], "Thanks")
    nid = notice["request_id"]
    wait(replacement, nid, "question_attempt", "completed")
    agent(replacement, "reply", nid, "Unexpected", reject=True)
    assert len(submissions(replacement)) == 1 and len(submissions(identity)) == 1
    assert len(submissions(api)) == 1
    agent(replacement, "unregister", "identity", "--revision", peer["revision"], reject=True)
    agent(replacement, "unregister", "identity", "--revision", fresh["revision"])
    assert agent(None, "find", "identity")["items"] == []
    rejoined = agent(replacement, "register", "identity", "--charter", "Check callbacks")["peer"]
    assert rejoined["peer_id"] != fresh["peer_id"]
    for old in ["identity", fresh["peer_id"]]:
        agent(api, "tell", old, "Wrong binding", reject=True)

    answer_before_observation(api)
    exit_lock_conflict(api)
    reused_group(api)
    live_receipt_changes(api)
    queued_turn_observed_during_verification(api)
    interrupted_snapshot(api)
    host_descendants(api)

    # A host can persist the item and disconnect before returning its receipt.
    recovery = thread("recovery", "lost")
    agent(recovery, "register", "recovery", "--charter", "Check delivery")
    lost = agent(api, "tell", "recovery", "Preserve this input")["request_id"]
    receipt = wait(api, lost, "question_attempt", "AGENT_HOST_DISCONNECTED", "blocker")
    assert receipt["stage"] == "outcome_uncertain"
    queued = native(recovery)["queue"][0]
    save(recovery, dict(native(recovery), mode="cold"))
    agent(api, "recover", lost)
    repaired = wait(api, lost, "question_attempt", "completed")["question_attempt"]
    assert repaired["id"] == queued["clientUserMessageId"] and repaired["native_id"] == queued["id"]
    assert len(submissions(recovery)) == 1

    # Crash between native enqueue and recording the receipt. Leave a writer
    # present until the manager restarts so only startup can finish the turn.
    interrupted = str(uuid.uuid4())
    save(recovery, dict(native(recovery), mode="crash", request=interrupted))
    agent(api, "tell", "recovery", "Restart safely", "--request-id", interrupted)
    until = time.monotonic() + 12
    while native(recovery)["mode"] != "writer":
        assert time.monotonic() < until
        time.sleep(0.05)
    th("daemon", "stop")
    before = native(recovery)
    assert len(before["queue"]) == 1
    save(recovery, dict(before, mode="cold"))
    th("daemon", "start")
    resumed = wait(api, interrupted, "question_attempt", "completed")["question_attempt"]
    assert resumed["native_id"] == before["queue"][0]["id"]
    assert len(submissions(recovery)) == len(native(recovery)["turns"]) == 2

    # Restart and explicit recovery cannot approve or replay a paused turn.
    save(recovery, dict(native(recovery), mode="approval"))
    blocked = agent(api, "ask", "recovery", "Needs approval")["request_id"]
    paused = wait(api, blocked, "question_attempt", "AGENT_HOST_APPROVAL", "blocker")
    assert paused["question_attempt"]["stage"] == "pending_approval"
    assert native(recovery)["turns"][-1]["status"] == "interrupted"
    th("daemon", "stop")
    th("daemon", "start")
    agent(api, "recover", blocked)
    assert agent(api, "status", blocked)["question_attempt"] == paused["question_attempt"]
    assert len(submissions(recovery)) == 3

    # Plain recovery never clears a verified stop. Only the attended retry can
    # create another attempt after an independent no-effect check.
    stopped = thread("counter", "interrupted")
    previous = agent(stopped, "register", "counter", "--charter", "Check the fixture counter")["peer"]
    ticket = agent(api, "tell", "counter", "Perform one check")["request_id"]
    attempt = wait(api, ticket, "question_attempt", "AGENT_HOST_STOPPED", "blocker")["question_attempt"]
    assert attempt["stage"] == "stopped" and attempt["turn_id"]
    agent(api, "recover", ticket)
    agent(api, "recover", ticket, "--retry-stopped", attempt["id"], reject=True)
    assert len(submissions(stopped)) == 1
    prior = native(stopped)
    # The person separately resumes the thread in its host.
    prior["turns"].append(dict(id="manual", status="completed", completedAt=1, itemsView="full", items=[]))
    save(stopped, dict(prior, mode="cold"))
    answers = [(b"blank to cancel.", b"counter-unchanged-01"), (b"[y/N]", b"y")]
    # A new binding revision while the terminal is open invalidates
    # the decision. The replacement cannot inherit the original request.
    replacement = thread("counter")
    attended("recover", ticket, "--retry-stopped", attempt["id"], answers=answers,
             before_confirm=lambda: agent(replacement, "register", "counter", "--charter", "New",
                                          "--replace", previous["revision"]),
             expected=4)
    agent(replacement, "status", ticket, reject=True)
    assert agent(api, "status", ticket)["question_attempt"] == attempt
    attended("recover", ticket, "--retry-stopped", attempt["id"], answers=answers)
    recovered = wait(api, ticket, "question_attempt", "completed")
    assert recovered["question_attempt"]["id"] != attempt["id"]
    assert recovered["prior_attempts"][0]["attempt"] == attempt
    assert len(submissions(stopped)) == 2


@contextmanager
def session():
    global home, projects, env
    with tempfile.TemporaryDirectory(prefix="th-a-", dir="/tmp") as directory:
        home = Path(directory).resolve()
        projects = {}
        bin_dir = home / ".local/bin"
        bin_dir.mkdir(parents=True)
        (bin_dir / "codex").symlink_to(TESTS / "fake_codex.py")
        env = dict(HOME=str(home), PATH=f"{bin_dir}:/usr/bin:/bin", TH_AUTO_UPDATE="0",
                   TH_TEST_BACKEND="launchd", TH_TEST_MANAGER=str(TESTS / "fake_manager.py"),
                   TH_TEST_CODEX_DIR=str(home), GIT_CONFIG_NOSYSTEM="1", LANG="en_US.UTF-8")
        marker = home / "manager-unavailable"
        marker.touch()
        assert "DAEMON_MANAGER_UNAVAILABLE" in th("daemon","status")["blockers"]
        marker.unlink()
        try:
            yield home
        finally:
            th("daemon", "disable")


if __name__ == "__main__":
    with session():
        exercise()
