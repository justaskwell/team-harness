"""Local agent CLI, real daemon, disposable user manager and Codex stdio peer."""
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


def th(*args, actor=None, cwd=None, stdin="", reject=False):
    local = env.copy()
    if actor:
        local["CODEX_THREAD_ID"] = actor
    result = subprocess.run([CLI, "--json", *args], cwd=cwd or projects.get(actor, home),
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


def submissions(tid):
    return [entry["params"] for entry in map(
        json.loads, (home / (tid + ".events.jsonl")).read_text().splitlines())
            if entry["method"] == "thread/queue/add"]


def wait(actor, rid, key, stage, field="stage"):
    until = time.monotonic() + 12
    while True:
        status = agent(actor, "status", rid)
        if (status[key] or {}).get(field) == stage:
            return status
        assert time.monotonic() < until, (key, stage, status)
        time.sleep(0.08)


def attended(*args, answers):
    master, slave = pty.openpty()
    launch = ("import fcntl,os,sys,termios;"
              "fcntl.ioctl(0,termios.TIOCSCTTY,0);os.execv(sys.argv[1],sys.argv[1:])")
    try:
        with subprocess.Popen([sys.executable, "-c", launch, CLI, "agent", *args],
                              env=env, cwd=home, start_new_session=True,
                              stdin=slave, stdout=slave, stderr=slave) as proc:
            try:
                for prompt, answer in answers:
                    until = time.monotonic() + 7
                    result = b""
                    while prompt not in result:
                        assert time.monotonic() < until and proc.poll() is None, result
                        if select.select([master], [], [], .1)[0]:
                            result += os.read(master, 4096)
                    os.write(master, answer + b"\n")
                # Drain the controlling terminal as the child exits on macOS.
                until = time.monotonic() + 7
                while proc.poll() is None and time.monotonic() < until:
                    if select.select([master], [], [], .08)[0]:
                        os.read(master, 4096)
                assert proc.poll() == 0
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


def exercise():
    api, identity = thread("api"), thread("auth", "running")
    # No implicit workspace lookup, including from a broken checkout.
    broken = projects[api] / ".git/th"
    broken.mkdir()
    (broken / "workspace.json").write_text("invalid")
    th("status", "--for", "agent.find", actor=api)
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
    assert th("status", "--for", "agent.ask", actor=api)["prerequisites_met"]
    (sub / ".git").mkdir()
    agent(api, "find", cwd=sub, reject=True)

    # Stopped service. An independent cancellation cannot erase the first question.
    rid = str(uuid.uuid4())
    question = "Which revision?\nInclude a check."
    saved = agent(api, "ask", "identity", "-", "--request-id", rid.upper(), stdin=question)
    assert not saved["listener_ready"] and saved["request_id"] == rid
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

    # Startup recovers the saved work after the sender process has exited.
    assert th("daemon", "start")["listener_ready"]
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
    save(identity, original)
    result = "Revision 42, test the callback."
    agent(identity, "reply", rid, result)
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
    rejoined = agent(replacement, "register", "identity", "--charter", "Check callbacks")["peer"]
    assert rejoined["peer_id"] != fresh["peer_id"]
    for old in ["identity", fresh["peer_id"]]:
        agent(api, "tell", old, "Wrong binding", reject=True)


    # A host can persist the item and disconnect before returning its receipt.
    recovery = thread("recovery", "lost")
    agent(recovery, "register", "recovery", "--charter", "Check delivery")
    lost = agent(api, "tell", "recovery", "Preserve this input")["request_id"]
    wait(api, lost, "question_attempt", "AGENT_HOST_DISCONNECTED", "blocker")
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
    agent(stopped, "register", "counter", "--charter", "Check the fixture counter")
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
    attended("recover", ticket, "--retry-stopped", attempt["id"],
             answers=[(b"blank to cancel.", b"counter-unchanged-01"), (b"[y/N]", b"y")])
    recovered = wait(api, ticket, "question_attempt", "completed")
    assert recovered["question_attempt"]["id"] != attempt["id"]
    assert recovered["prior_attempts"][0]["attempt"] == attempt
    assert len(submissions(stopped)) == 2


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
        exercise()
    finally:
        th("daemon", "disable")
