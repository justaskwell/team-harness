"""Isolated desktop admission with no live application, display or model."""
from concurrent.futures import ThreadPoolExecutor
import fcntl
import json
import os
from pathlib import Path
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agent_fixture as f
from agent_orders import register, until


def record(rid):
    return f.home / ".th/agents/requests" / (rid + ".json")


def attempts(ids):
    return [(json.loads(record(rid).read_text())["question"] or {}) for rid in ids]


def codex_discovery():
    sender, _ = register("author")
    peer, _ = register("reviewer")
    rid = str(uuid.uuid4())
    ask = ("ask", "reviewer", "Verify the count", "--request-id", rid)

    # A desktop tool can omit the user's bin even when the daemon has it.
    # Keep a private PATH so this test never picks up a system Codex installation.
    tools = f.home / "tool bin"
    tools.mkdir()
    (tools / "python3").symlink_to(sys.executable)
    f.env["PATH"] = str(tools)
    launcher = f.home / ".local/bin/codex"
    assert launcher.is_symlink()
    original = f.native(peer)
    f.save(peer, dict(original, account="another-user"))
    code = f.agent(sender, *ask, reject=True)
    assert code == "AGENT_ACCESS_REQUIRED", code
    assert not record(rid).exists()
    f.save(peer, original)

    # Respect a selected host, including its refusal. A failed launch or
    # unsupported version must never trigger a second host or save the ask.
    selected = tools / "codex"
    selected.write_text(f"#!{f.home}/missing-interpreter\n")
    selected.chmod(0o700)
    # Some emulated Linux environments report exec failure through a child
    # that exits 127. Check which boundary the actual host reports.
    try:
        pid = os.posix_spawn(str(selected), [str(selected)], {})
    except FileNotFoundError:
        expected = "AGENT_HOST_UNAVAILABLE"
    else:
        assert os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]) == 127
        expected = "AGENT_HOST_DISCONNECTED"
    code = f.agent(sender, *ask, reject=True)
    assert code == expected, code
    assert not record(rid).exists()

    selected.write_text("#!/bin/sh\nexit 127\n")
    assert f.agent(sender, *ask, reject=True) == "AGENT_HOST_DISCONNECTED"
    assert not record(rid).exists()
    selected.write_text('#!/bin/sh\nTH_TEST_CODEX_VERSION=unsupported exec "$HOME/.local/bin/codex" "$@"\n')
    assert f.agent(sender, *ask, reject=True) == "AGENT_HOST_UNSUPPORTED"
    selected.unlink()
    assert not record(rid).exists()

    # Empty and relative entries must not discover a program in the checkout
    # or the host working directory. A missing installation stays unavailable.
    f.env["PATH"] = ":.:" + str(tools)
    for root in (f.home, f.projects[sender]):
        trap = root / "codex"
        trap.write_text('#!/bin/sh\n: >"$HOME/unexpected"\nexit 1\n')
        trap.chmod(0o700)
    launcher.unlink()
    assert f.agent(sender, *ask, reject=True) == "AGENT_HOST_UNAVAILABLE"
    assert not record(rid).exists() and not (f.home / "unexpected").exists()

    # Resolve the launcher without exporting its directory to child tools.
    shim = f.home / "test launcher"
    shim.write_text('#!/bin/sh\n[ "$PATH" = "$EXPECTED_PATH" ] || exit 1\nexec "$TEST_HOST" "$@"\n')
    launcher.symlink_to(shim)
    shim.chmod(0o600)
    assert f.agent(sender, *ask, reject=True) == "AGENT_HOST_UNAVAILABLE"
    assert not record(rid).exists()
    shim.chmod(0o700)
    f.env.update(EXPECTED_PATH=f.env["PATH"], TEST_HOST=str(f.TESTS / "fake_codex.py"))
    f.th("daemon", "start")
    assert f.agent(sender, *ask)["request_id"] == rid
    f.wait(sender, rid, "question_attempt", "completed")
    f.agent(peer, "reply", rid, "42")
    status = f.wait(sender, rid, "reply_attempt", "completed")
    assert status["reply"]["text"] == "42" and status["authorized"]
    assert len(f.submissions(peer)) == len(f.submissions(sender)) == 1
    assert not (f.home / "unexpected").exists()


def permission_guidance(actor, rid):
    # Use an attempt the daemon has already inspected. Permission denial
    # must not cause automatic resubmission or a change of authority.
    path = record(rid)
    original = path.read_text()
    row = json.loads(original)
    denied = "AGENT_HOST_PERMISSION_REQUIRED"

    def status():
        f.replace_receipt(path, row)
        data = f.agent(actor, "status", rid)
        assert data["blocker"] == denied and not data["current_input"]
        assert json.loads(path.read_text()) == row
        return data["next_action"]

    row["question"].update(error=denied)
    hint = status()
    assert "Accessibility" in hint and "th daemon status" in hint
    assert "th daemon restart" in hint and "idle" in hint and "authorized" in hint
    assert "th agent recover" in hint and "Swift" not in hint

    # The same error code can describe Codex. Follow the delivery direction
    # rather than inferring the target from either participant's presence.
    row["answer"] = dict(text="Reviewed", outcome="answered")
    row["response"] = row["question"]
    row["question"] = dict(row["question"], id=str(uuid.uuid4()), submitted=True,
                           stage="completed", error=None)
    assert "Accessibility" not in status()
    for obj in (row, row["exchange"]):
        obj["sender"], obj["recipient"] = obj["recipient"], obj["sender"]
    assert status() == hint
    row["response"].update(submitted=True, stage="submitting")
    submitted = status()
    assert "Accessibility" in submitted and "Do not resend" in submitted
    assert "th agent recover" not in submitted
    row["withdrawn"] = True
    assert "Accessibility" not in status()
    f.replace_receipt(path, json.loads(original))


def shared_window():
    sender, _ = register("author")
    reviewer, _ = register("reviewer")
    local, _ = register("available")
    names = ["one", "two"]
    peers = [register(name)[0] for name in names]
    root = f.home / ".th/agents"
    # Invalid project and process IDs fail the adapter's preflight before it
    # can even build a Swift command. The private lock is the only contention.
    path = root / "registry.json"
    registry = json.loads(path.read_text())
    for peer in registry["peers"]:
        if peer["profile"]["name"] in names:
            peer["binding"]["host"] = {"gemini": dict(project="invalid", pid=0, helper=0, trajectory=[0] * 32)}
    f.replace_receipt(path, registry)
    assert f.agent(sender, "ask", names[0], "Invalid host", reject=True) == "AGENT_ACCESS_REQUIRED"
    # An intact but no longer running destination is different from a malformed
    # address. The sending application must not try to launch Swift or probe it.
    for peer in registry["peers"]:
        if peer["profile"]["name"] in names:
            peer["binding"]["host"]["gemini"].update(project=str(uuid.uuid4()),
                                                    pid=2147483647, helper=2147483646)
    f.replace_receipt(path, registry)
    lock = root / "locks/gemini-window"
    with os.fdopen(os.open(lock, os.O_CREAT | os.O_RDWR, 0o600), "r+") as owner:
        fcntl.flock(owner, fcntl.LOCK_EX | fcntl.LOCK_NB)
        # Persist both requests while the application is busy, even with the
        # service stopped. Different Gemini threads still share one window.
        with ThreadPoolExecutor(2) as pool:
            requests = [pool.submit(f.agent, actor, "ask", name, "Review locally")
                        for actor, name in zip((sender, reviewer), names)]
            ids = [request.result()["request_id"] for request in requests]
        assert attempts(ids) == [{}, {}]
        f.th("daemon", "start")
        other = f.agent(sender, "tell", "available", "Independent host")["request_id"]

        def blocked():
            rows = attempts(ids)
            # Reading two files can straddle a worker handoff. Confirm any
            # apparent overlap against the first record before failing.
            if all(row.get("owner") for row in rows):
                assert attempts(ids)[0].get("owner") != rows[0]["owner"], rows
            return all(row.get("error") == "BUSY" and not row["owner"] for row in rows)

        until(blocked, 14)
        held = attempts(ids)
        assert all(not row["submitted"] and row["stage"] == "blocked" for row in held)
        # Exercise the other preflight deferral (locked, focused or a draft).
        # The most recent blocked record has no active worker and is still
        # waiting on the five-second delay. Preserve its attempt and timestamp.
        index = max(range(len(ids)), key=lambda i: held[i]["updated"])
        target = record(ids[index])
        paused = json.loads(target.read_text())
        assert paused["question"] == held[index]
        paused["question"]["error"] = "AGENT_HOST_PAUSED"
        f.replace_receipt(target, paused)

    f.wait(sender, other, "question_attempt", "completed")
    assert len(f.submissions(local)) == 1
    # Deferral must retry on its own using the same attempt, never fall back
    # to the fake Codex host. An identity failure then ends automatic retry.
    until(lambda: all(row.get("error") == "AGENT_ACCESS_REQUIRED" for row in attempts(ids)), 22)
    refused = attempts(ids)
    for old, new in zip(held, refused):
        assert old["id"] == new["id"] and new["updated"] >= old["updated"] + 5
        assert not new["submitted"] and not new["native_id"] and not new["turn_id"]
    assert all(not f.submissions(peer) for peer in peers)
    permission_guidance(sender, ids[0])
    f.th("daemon", "restart")
    marker = f.agent(sender, "tell", "available", "After restart")["request_id"]
    f.wait(sender, marker, "question_attempt", "completed")
    assert attempts(ids) == refused and len(f.submissions(local)) == 2
    f.th("daemon", "stop")

    # Restoring terminal receipts at startup cannot prompt the UI. Even the
    # original lead's ordinary recover command must leave both records intact.
    terminal = []
    for rid, stage, code in zip(ids, ("pending_approval", "stopped"),
                                ("AGENT_HOST_APPROVAL", "AGENT_HOST_STOPPED")):
        row = json.loads(record(rid).read_text())
        row["question"].update(submitted=True, stage=stage, error=code)
        terminal.append(row["question"])
        f.replace_receipt(record(rid), row)
    f.th("daemon", "start")
    for actor, rid, expected in zip((sender, reviewer), ids, terminal):
        assert f.agent(actor, "recover", rid)["stage"] == expected["stage"]
    marker = f.agent(sender, "tell", "available", "After recovery")["request_id"]
    f.wait(sender, marker, "question_attempt", "completed")
    assert attempts(ids) == terminal and len(f.submissions(local)) == 3
    assert all(not f.submissions(peer) for peer in peers)


def expired_reply():
    sender, _ = register("lead")
    peer, _ = register("assessor")
    f.th("daemon", "start")
    rid = f.agent(sender, "ask", "assessor", "Check the result")["request_id"]
    f.wait(sender, rid, "question_attempt", "completed")
    path, original = f.settled_question(rid)
    f.th("daemon", "stop")
    f.agent(peer, "reply", rid, "Verified")
    saved = json.loads(path.read_text())
    assert saved["answer"] and saved["response"] is None
    saved["exchange"]["expires_at"] = int(time.time()) - 1
    f.replace_receipt(path, saved)
    assert f.agent(sender, "status", rid)["stage"] == "expired"
    assert f.agent(peer, "recover", rid, reject=True) == "AGENT_ACCESS_REQUIRED"
    assert f.agent(peer, "reply", rid, "Verified", reject=True) == "AGENT_ACCESS_REQUIRED"
    f.th("daemon", "start")
    marker = f.agent(peer, "tell", "lead", "Still available")["request_id"]
    sent = f.wait(peer, marker, "question_attempt", "completed")
    assert json.loads(path.read_text()) == saved
    assert [x["clientUserMessageId"] for x in f.submissions(sender)] == [sent["question_attempt"]["id"]]
    assert [x["clientUserMessageId"] for x in f.submissions(peer)] == [original["question"]["id"]]


if __name__ == "__main__":
    for case in (codex_discovery, expired_reply, shared_window):
        with f.session():
            case()
