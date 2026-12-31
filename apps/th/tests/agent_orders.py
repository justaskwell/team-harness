"""Exercise local CLI interleavings using the real daemon and isolated stdio peers."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import fcntl
import json
import os
import shutil
from pathlib import Path
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agent_fixture as f
from agent_fixture import (agent, events, native, save, settled_question,
                           submissions, th, thread, wait)


def register(name, mode="cold", **options):
    actor = thread(name, mode)
    if options:
        save(actor, dict(native(actor), **options))
    receipt = agent(actor, "register", name, "--charter", "Check " + name)
    assert receipt["scope"] == "local" and "OS user" in receipt["wake_up"]
    return actor, receipt["peer"]


def until(check, seconds=7):
    end = time.monotonic() + seconds
    while not check():
        assert time.monotonic() < end, check
        time.sleep(.02)


@contextmanager
def held_response(actor, method):
    # fake_codex moves the marker once. Other commands can proceed while
    # the selected RPC has taken effect but its result is still in flight.
    gate = f.home / (actor + "." + method.replace("/", "-"))
    waiting = gate.with_name(gate.name + ".waiting")
    gate.touch()
    try:
        yield lambda: until(waiting.exists)
    finally:
        gate.unlink(missing_ok=True)
        waiting.unlink(missing_ok=True)


def handoff():
    # Active registration and a pending request have different lifetimes.
    a, origin = register("caller")
    b, dest = register("owner", "writer")
    c, d = thread("caller"), thread("owner")
    th("daemon", "start")
    for actor in (c, d):
        assert agent(actor, "find")["total_items"] == 2
        assert agent(actor, "find", "--bound", reject=True) == "AGENT_ACCESS_REQUIRED"
        agent(actor, "ask", "owner", "Unauthorized", reject=True)
    rid = agent(a, "ask", dest["peer_id"].upper(), "Check the decision")["request_id"]
    repeated = agent(a, "ask", dest["peer_id"], "Check the decision", "--request-id", rid.upper())
    assert repeated["request_id"] == rid
    wait(a, rid, "question_attempt", "queued")
    settled_question(rid)
    (f.projects[b] / "decision").write_text("fixture revision")
    next_a = agent(c, "register", "caller", "--charter", "Next",
                   "--replace", origin["revision"].upper())["peer"]
    with ThreadPoolExecutor(1) as pool:
        with held_response(b, "thread/read") as held:
            retire = pool.submit(agent, b, "unregister", "owner", reject=True)
            held()
            next_b = agent(d, "register", "owner", "--charter", "Next",
                           "--replace", dest["revision"])["peer"]
        assert retire.result() == "AGENT_CHANGED"
    for old, current in ((origin, next_a), (dest, next_b)):
        assert old["peer_id"] == current["peer_id"] and old["revision"] != current["revision"]
    for actor in (c, d):
        assert agent(actor, "inbox")["total_items"] == 0
        for cmd in (("status", rid), ("reply", rid, "Wrong session"), ("recover", rid)):
            agent(actor, *cmd, reject=True)
    # A replacement uses project evidence for new work. The original queue
    # and the delayed answer continue to use the original two conversations.
    new = agent(c, "ask", dest["peer_id"], "Read the decision")["request_id"]
    wait(d, new, "question_attempt", "completed")
    agent(d, "reply", new, (f.projects[d] / "decision").read_text())
    assert wait(c, new, "reply_attempt", "completed")["reply"]["text"] == "fixture revision"
    save(b, dict(native(b), mode="cold"))
    agent(a, "recover", rid)
    wait(a, rid, "question_attempt", "completed")
    agent(b, "reply", rid, "Original finding")
    received = wait(a, rid, "reply_attempt", "completed")
    assert received["sender"] == origin and received["recipient"] == dest
    assert all(len(submissions(i)) == 1 for i in (a, b, c, d))
    for actor, request in ((a, rid), (b, rid), (c, new), (d, new)):
        assert [r["request_id"] for r in agent(actor, "inbox")["items"]] == [request]

    agent(b, "register", "owner", "--charter", "Stale", "--replace", dest["revision"], reject=True)
    back = agent(b, "register", "owner", "--charter", "Back", "--replace", next_b["revision"])["peer"]
    assert back["revision"] not in (dest["revision"], next_b["revision"])
    late = agent(c, "ask", "owner", "Arriving late")["request_id"]
    wait(b, late, "question_attempt", "completed")
    assert not agent(b, "unregister", "owner")["registered"]
    agent(b, "reply", late, "Too late", reject=True)
    agent(c, "recover", late, reject=True)
    assert not agent(c, "status", late)["authorized"]
    assert not agent(c, "find", "owner")["items"]
    fresh = agent(b, "register", "owner", "--charter", "Fresh")["peer"]
    for target in (dest["peer_id"], "owner"):
        agent(c, "tell", target, "Obsolete", reject=True)
    notice = agent(c, "tell", fresh["peer_id"], "Fresh route")["request_id"]
    wait(b, notice, "question_attempt", "completed")
    assert len(submissions(b)) == 3
    agent(b, "unregister", "owner", "--revision", fresh["revision"].upper())
    print("Pinned routes", rid, new, late, notice)


def busy_caller():
    a, _ = register("api", "busy", page_size=1)
    b, _ = register("auth")
    c, _ = register("review")
    th("daemon", "start")
    first = agent(a, "ask", "auth", "-", stdin="First\nquestion")["request_id"]
    second = agent(a, "ask", "review", "Second")["request_id"]
    for rid in (first, second):
        assert wait(a, rid, "question_attempt", "completed")["stage"] == "completed_without_reply"
    with ThreadPoolExecutor(2) as pool:
        results = [pool.submit(agent, c, "reply", second, "No", "--outcome", "declined") for _ in range(2)]
        assert all(r.result()["reply"]["outcome"] == "declined" for r in results)
    wait(a, second, "reply_attempt", "queued")
    assert agent(a, "status", first)["reply"] is None
    assert agent(c, "reply", second, "Changed", reject=True) == "ANSWER_CONFLICT"
    agent(b, "reply", first, "-", "--outcome", "blocked", stdin="Missing\npermission")
    wait(a, first, "reply_attempt", "queued")
    before = native(a)
    assert len(before["queue"]) == 2 and before["turns"][0]["id"] == "prior"
    assert not any(e["method"] in ("thread/resume", "turn/interrupt") for e in events(a))
    expected = [second, first]
    assert [msg["input"][0]["text"].split()[3] for msg in before["queue"]] == expected
    answers = {r["request_id"]: r["reply"] for r in agent(a, "inbox")["items"]}
    assert answers == {second: dict(text="No", outcome="declined"),
                       first: dict(text="Missing\npermission", outcome="blocked")}
    assert native(a) == before
    before["turns"][0].update(status="completed", completedAt=1)
    save(a, dict(before, mode="cold"))
    for rid in expected:
        agent(a, "recover", rid)
        wait(a, rid, "reply_attempt", "completed")
    assert not native(a)["queue"]
    assert [t["items"][0]["content"][0]["text"].split()[3] for t in native(a)["turns"][1:]] == expected
    assert [len(submissions(t)) for t in (a, b, c)] == [2, 1, 1]
    print("Reverse replies", expected)


def late_worker():
    a, _ = register("sender")
    b, _ = register("receiver")
    th("daemon", "start")
    with held_response(b, "thread/queue/add") as held:
        rid = agent(a, "ask", "receiver", "Cancel during add")["request_id"]
        held()
        assert agent(a, "cancel", rid)["cancelled"]
    path, saved = settled_question(rid)
    assert saved["withdrawn"] and saved["question"]["native_id"] == native(b)["queue"][0]["id"]
    assert not native(b)["turns"] and len(submissions(b)) == 1
    assert not agent(b, "status", rid)["current_input"]
    agent(b, "reply", rid, "Withdrawn", reject=True)
    agent(a, "recover", rid, reject=True)
    # A known withdrawn item in another step must block this queue.
    blocked = agent(a, "tell", "receiver", "Later notice")["request_id"]
    wait(a, blocked, "question_attempt", "AGENT_HOST_BACKLOG", "blocker")
    assert len(submissions(b)) == 1 and not native(b)["turns"]
    # The owner removes their withdrawn entry. th resumes only the new work.
    save(b, dict(native(b), queue=[]))
    agent(a, "recover", blocked)
    wait(a, blocked, "question_attempt", "completed")
    with held_response(b, "thread/resume") as held:
        answered = agent(a, "ask", "receiver", "Answer during resume")["request_id"]
        held()
        agent(b, "reply", answered, "Saved before RPC completion")
    row = wait(a, answered, "reply_attempt", "completed")
    assert row["reply"]["text"] == "Saved before RPC completion"
    assert len(submissions(b)) == 3 and len(submissions(a)) == 1
    resolved, _ = settled_question(blocked)
    for p in (resolved, path):
        stale = time.time() - 31 * 86400
        os.utime(p, (stale, stale))
    th("cleanup", "--dry-run")
    assert resolved.exists() and path.exists()
    th("cleanup")
    assert not resolved.exists() and path.exists()
    assert agent(a, "tell", "receiver", "Later notice", "--request-id", blocked,
                 reject=True) == "REQUEST_ID_RETIRED"
    print("Late workers", rid, blocked, answered)


def withdraw_after_early_answer():
    answer_overtakes_question_check(withdraw=True)


def answer_before_claim():
    answer_overtakes_question_check(before_claim=True)


def answer_before_resume():
    answer_overtakes_question_check(before_resume=True)


def answer_overtakes_question_check(*, withdraw=False, before_claim=False, before_resume=False):
    # Reproduce the interval between a submitted question worker verifying
    # the target account and its final check before reading the native queue.
    a, _ = register("lead")
    b, _ = register("worker", "writer")
    th("daemon", "start")
    rid = agent(a, "ask", "worker", "Inspect this item")["request_id"]
    wait(a, rid, "question_attempt", "queued")
    path, saved = settled_question(rid)
    original = saved["question"]
    host = native(b)
    item, = host["queue"]
    assert item["clientUserMessageId"] == original["id"]
    turn = dict(id=str(uuid.uuid4()), status="completed", completedAt=1, itemsView="full",
                items=[dict(type="userMessage", clientId=original["id"], content=item["input"])])
    consumed = dict(host, queue=[], turns=[turn])
    if before_resume:
        # The queue snapshot already includes the question. By the time
        # it reaches th, another writer has consumed it and the whole reply
        # has completed. The stale snapshot must never authorize resume.
        with held_response(b, "before-resume") as observed:
            agent(a, "recover", rid)
            observed()
            save(b, consumed)
            agent(b, "reply", rid, "A verified result")
            wait(a, rid, "reply_attempt", "completed")
        settled_question(rid)
        assert sum(e["method"] == "thread/resume" for e in events(b)) == 1
    else:
        save(b, consumed)
        # Keep the return leg active until the question worker releases
        # its claim, both before and after the child takes ownership.
        with held_response(a, "thread/queue/add") as returning:
            if before_claim:
                lease = path.parent.parent / "locks" / ("attempt-" + original["id"])
                with lease.open("r+") as lock:
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    agent(a, "recover", rid)
                    until(lambda: json.loads(path.read_text())["question"]["owner"])
                    assert not json.loads(path.read_text())["question"].get("process_group")
                    agent(b, "reply", rid, "A verified result")
                returning()
            else:
                with held_response(b, "thread/list") as checking:
                    agent(a, "recover", rid)
                    checking()
                    agent(b, "reply", rid, "A verified result")
                    returning()
                    if withdraw:
                        assert agent(a, "cancel", rid)["cancelled"]
            _, after = settled_question(rid)
            assert after["question"]["id"] == original["id"] and not after["prior_attempts"]
            if withdraw:
                assert after["question"]["error"] == "AGENT_ACCESS_REQUIRED"
                assert not after["question"]["retry"] and after["withdrawn"]
                assert not agent(b, "status", rid)["authorized"]
            else:
                assert after["question"]["error"] is None, after["question"]["error"]
                assert after["question"]["retry"]
        if withdraw:
            until(lambda: not json.loads(path.read_text())["response"]["owner"])
            assert len(submissions(a)) == len(submissions(b)) == 1
            assert not native(a).get("turns") and not any(e["method"] == "thread/resume" for e in events(a))
            return
        wait(a, rid, "reply_attempt", "completed")
    final = wait(a, rid, "question_attempt", "completed")
    assert final["question_attempt"]["turn_id"] == turn["id"]
    assert final["question_attempt"]["id"] == original["id"]
    assert final["question_attempt"]["blocker"] is None
    assert final["reply"]["text"] == "A verified result"
    assert len(submissions(a)) == len(submissions(b)) == 1
    assert not json.loads(path.read_text())["prior_attempts"]
    assert sum(e["method"] == "thread/resume" for e in events(b)) == 1


def commit_order():
    a, _ = register("policy")
    b, _ = register("tool", "dequeue")
    th("daemon", "start")

    for wins in ("cancel", "commit"):
        save(b, dict(native(b), turns=[]))
        rid = agent(a, "ask", "tool", "One protected effect")["request_id"]
        wait(b, rid, "question_attempt", "running")
        path, _ = settled_question(rid)
        assert agent(b, "status", rid)["current_input"]
        with ThreadPoolExecutor(1) as pool:
            if wins == "cancel":
                assert agent(a, "cancel", rid)["cancelled"]
            # A cooperating tool rechecks withdrawal under the same
            # request lock as cancel, immediately before its short commit.
            with (path.parent.parent / "locks" / rid).open("r+") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                if wins == "commit":
                    with held_response(a, "thread/read") as held:
                        pending = pool.submit(agent, a, "cancel", rid)
                        held()
                record = json.loads(path.read_text())
                if not record["withdrawn"]:
                    with (f.home / rid).open("x") as effect:
                        effect.write(record["question"]["id"])
            if wins == "commit":
                assert pending.result()["cancelled"]
        assert not agent(b, "status", rid)["current_input"]
        agent(a, "recover", rid, reject=True)
        agent(b, "reply", rid, "No reply", reject=True)
        assert (f.home / rid).exists() == (wins == "commit")
        assert len([s for s in submissions(b) if rid in s["input"][0]["text"]]) == 1
        print("Commit ordering", wins, rid)


def committed_result():
    sender, _ = register("sender")
    receiver, _ = register("receiver", "dequeue")
    th("daemon", "start")
    assert th("schema", "agent.reply")["operations"][0]["terminal_only"] == ["committed-attempt"]
    rid = agent(sender, "ask", "receiver", "Increment once")["request_id"]
    wait(receiver, rid, "question_attempt", "running")
    path, before = settled_question(rid)
    assert agent(receiver, "status", rid)["current_input"]
    # Commit, then stop the original turn before it can save an answer.
    effect = f.home / "committed-effect"
    with effect.open("x") as file:
        file.write("result 57")
    turn = native(receiver)
    turn["turns"][-1].update(status="interrupted", completedAt=1)
    save(receiver, dict(turn, mode="cold"))
    th("daemon", "restart")
    agent(sender, "recover", rid)
    wait(sender, rid, "question_attempt", "AGENT_HOST_STOPPED", "blocker")
    path, state = settled_question(rid)
    attempt = state["question"]
    assert attempt["id"] == before["question"]["id"]
    assert len(submissions(receiver)) == 1 and not submissions(sender)
    result = effect.read_text()
    args = ("reply", rid, result, "--committed-attempt", attempt["id"])
    answers = [(b"blank to cancel.", b"receipt-57"), (b"[y/N]", b"y")]
    assert agent(receiver, "reply", rid, result, reject=True) == "AGENT_ACCESS_REQUIRED"
    assert agent(receiver, *args, reject=True) == "AGENT_ACCESS_REQUIRED"
    f.attended(*args, "--non-interactive", actor=receiver, answers=[], expected=3)
    f.attended(*args, "--outcome", "answered", actor=receiver, answers=[], expected=2)
    f.attended("reply", rid, "-", *args[-2:], actor=receiver, answers=[], expected=2)
    f.attended(*args, actor=sender, answers=[], expected=3)
    f.attended(*args, answers=[], expected=3)
    f.attended(*args[:-1], str(f.uuid.uuid4()), actor=receiver, answers=[], expected=4)
    f.attended(*args, actor=receiver, answers=[(answers[0][0], b"")], expected=2)
    f.attended(*args, actor=receiver, answers=[answers[0], (b"[y/N]", b"n")], expected=2)
    # Changing the turn or losing membership invalidates a pending confirmation.
    def change_turn():
        changed = json.loads(path.read_text())
        changed["question"]["turn_id"] = str(f.uuid.uuid4())
        f.replace_receipt(path, changed)
    f.attended(*args, actor=receiver, answers=answers, before_confirm=change_turn, expected=4)
    assert json.loads(path.read_text())["answer"] is None
    f.replace_receipt(path, state)
    original = native(receiver)
    f.attended(*args, actor=receiver, answers=answers, expected=3,
               before_confirm=lambda: save(receiver, dict(original, account="different")))
    save(receiver, original)
    assert json.loads(path.read_text()) == state and not submissions(sender)
    f.attended(*args, actor=receiver, answers=answers,
               displayed=[rid.encode(), attempt["id"].encode(), b"result 57", b"receipt-57"])
    final = wait(sender, rid, "reply_attempt", "completed")
    assert final["reply"]["text"] == result and final["question_attempt"]["stage"] == "stopped"
    saved = json.loads(path.read_text())
    assert saved["committed_receipt"] == "receipt-57" and saved["question"] == attempt
    assert "receipt-57" not in json.dumps(final) + json.dumps(submissions(sender))
    f.attended(*args, actor=receiver, answers=[], expected=3)
    agent(receiver, "recover", rid)
    assert len(submissions(sender)) == len(submissions(receiver)) == 1

    # Cancellation during the receipt prompt wins. No new reply may be saved.
    save(receiver, dict(original, mode="interrupted", turns=[]))
    later = agent(sender, "ask", "receiver", "Another request")["request_id"]
    wait(sender, later, "question_attempt", "AGENT_HOST_STOPPED", "blocker")
    later_path, record = settled_question(later)
    f.attended("reply", later, result, "--committed-attempt", record["question"]["id"],
               actor=receiver, answers=answers, expected=4,
               before_confirm=lambda: agent(sender, "cancel", later))
    assert json.loads(later_path.read_text())["answer"] is None
    assert len(submissions(sender)) == 1 and len(submissions(receiver)) == 2


def failed_spawn():
    a, _ = register("sender")
    b, _ = register("receiver")
    # Run the service from a private copy and deny only its worker exec.
    # The client continues to use the unmodified build.
    binary = f.home / "service"
    shutil.copy2(f.CLI, binary)
    th("daemon", "start", binary=binary)
    try:
        binary.chmod(0o600)
        rid = agent(a, "tell", "receiver", "Retry after a failed spawn")["request_id"]
        row = wait(a, rid, "question_attempt", "AGENT_WORKER_FAILED", "blocker")
        attempt = row["question_attempt"]
        assert row["stage"] == attempt["stage"] == "blocked"
        assert not attempt["submission_possible"] and not submissions(b)
        binary.chmod(0o700)
        agent(a, "recover", rid)
        done = wait(a, rid, "question_attempt", "completed")
        assert done["question_attempt"]["id"] == attempt["id"] and len(submissions(b)) == 1
    finally:
        binary.chmod(0o700)
        th("daemon", "disable", binary=binary)


if __name__ == "__main__":
    for case in (handoff, busy_caller, late_worker, answer_overtakes_question_check,
                 withdraw_after_early_answer, answer_before_claim, answer_before_resume,
                 commit_order, committed_result, failed_spawn):
        with f.session():
            case()
