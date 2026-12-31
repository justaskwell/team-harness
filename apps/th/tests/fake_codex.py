#!/usr/bin/env python3
"""Disposable Codex stdio host for the CLI tests. Never launches tools or a model."""
import fcntl
import json
import os
from pathlib import Path
import signal
import subprocess
import time
import sys
import tempfile
import uuid


ROOT = Path(os.environ["TH_TEST_CODEX_DIR"])
VERSION = os.environ.get("TH_TEST_CODEX_VERSION", "0.180.0-alpha.5")


def emit(value):
    print(json.dumps(value), flush=True)


def failure(message):
    return {"error": {"code": -32600, "message": message}}


def result(value):
    return {"result": value}


def read_profile(thread):
    p = ROOT / (thread + ".json")
    profile = json.loads(p.read_text()) if p.exists() else {}
    if profile and "TH_TEST_READER_OVERRIDES" in os.environ:
        profile.update(json.loads(os.environ["TH_TEST_READER_OVERRIDES"]))
    return profile


def save_profile(thread, profile):
    with tempfile.NamedTemporaryFile("w", dir=ROOT, delete=False) as f:
        json.dump(profile, f)
    os.replace(f.name, ROOT / (thread + ".json"))


def listing(rows, params, profile):
    start = int(params.get("cursor") or 0)
    stop = start + min(params.get("limit", 100), profile.get("page_size", 100))
    return result({"data": rows[start:stop], "nextCursor": str(stop) if stop < len(rows) else None})


def turn_for(item, status):
    return {"id": str(uuid.uuid4()), "status": status,
            "completedAt": 1 if status in ("interrupted", "completed") else None,
            "itemsView": "full", "items": [{"type": "userMessage",
                     "clientId": item["clientUserMessageId"], "content": item["input"]}]}


class Host:
    def __init__(self):
        self.thread = None
        self.owned = None
        self.dormant = 0
        self.pending = None
        self.notified = False

    def notify(self, profile):
        self.notified = True
        emit({"method": "account/updated", "params": {
            "authMode": profile.get("auth_mode", "chatgpt"),
            "reason": profile.get("reason", "workspaceRoutingReady")}})

    def process(self, method, params):
        if method == "initialize":
            self.experimental = params["capabilities"].get("experimentalApi")
            return result({"userAgent": "th/" + VERSION + " (fixture)", "platformFamily": "unix",
                           "platformOs": "macos", "codexHome": str(ROOT)})
        if method == "account/read":
            profile = read_profile(self.thread) if self.thread else {}
            if profile.get("account_delay"):
                time.sleep(profile["account_delay"])
            if profile.get("account_unavailable"):
                return failure("account unavailable")
            if profile.get("transient_reads", 0):
                profile["transient_reads"] -= 1
                save_profile(self.thread, profile)
                return {"error": {"code": -32603, "message": "private host detail"}}
            user = profile.get("account", "test-user")
            route = {"chatgptAccountId": "test", "backendOrigin": "https://example.org"}
            if profile.get("missing_routes", 0):
                profile["missing_routes"] -= 1
                save_profile(self.thread, profile)
                route = None
            elif self.notified:
                changed = profile.get("changed")
                if changed == "user":
                    user = "different"
                elif changed in route:
                    route[changed] = "different"
                elif changed == "error":
                    return failure("sensitive detail")
                elif changed == "repeat":
                    self.notify(profile)
            return result({"account": {"type": "chatgpt"} if user else None, "userId": user,
                           "requiresOpenaiAuth": True, "workspaceRouting": route})

        tid = (params.get("includedThreadIds") or [params.get("threadId")])[0]
        if not tid or Path(tid).name != tid or self.thread not in (None, tid):
            return failure("unexpected thread")
        self.thread = tid
        p = read_profile(tid)
        mode = p.get("mode", "cold")
        with (ROOT / (tid + ".events.jsonl")).open("a") as log:
            print(json.dumps({"method": method, "params": params, "pid": os.getpid(),
                              "parent": os.getppid(), "group": os.getpgrp()}), file=log)
        if not self.notified and p.get("notify") == method:
            self.notify(p)
        if method == "thread/list":
            assert params.get("includedThreadIds") == [tid] and params["currentAccountOnly"]
            visible = p and (params["archived"] == (mode == "archived") or mode == "conflict")
            return listing([{"id": tid}] if visible else [], params, p)
        if not p:
            return failure("thread not loaded")
        queue = p.setdefault("queue", [])
        turns = p.setdefault("turns", [])
        if mode == "stop" and not turns:
            turns.append({"id": "prior", "itemsView": "full", "items": [], "status": "interrupted", "completedAt": 1})
        if mode == "busy" and not turns:
            turns.append({"id": "prior", "itemsView": "full", "items": [], "status": "interrupted", "completedAt": None})
        if mode == "backlog" and not queue:
            queue.append(unrelated())
        if self.owned == tid and mode in ("lag", "slow") and method == "thread/read":
            self.dormant += 1
            if self.dormant == 3 and mode == "slow":
                turns[-1].update(status="completed", completedAt=1)
                save_profile(tid, p)
            if self.dormant >= 3 and self.pending is not None:
                turns.append(turn_for(self.pending, "completed"))
                self.pending = None
                save_profile(tid, p)
        status = {"type": "idle" if self.owned == tid else "notLoaded"}
        if turns and turns[-1]["status"] == "inProgress":
            status = {"type": "active", "activeFlags": ["waitingOnApproval"] if mode == "approval" else []}
        info = {"id": tid, "cwd": p["cwd"], "status": status, "historyMode": "legacy",
                "turns": turns if params.get("includeTurns") else []}
        if method == "thread/read":
            return result({"thread": info})
        if method == "thread/turns/list":
            # Simulate a worker writing its heartbeat or a withdrawal after
            # status reads the receipt but before it gets native evidence.
            if not self.owned and "during_read" in p:
                rid, change = p.pop("during_read")
                save_profile(tid, p)
                if change == "unavailable":
                    return failure("host not ready")
                path = ROOT / ".th/agents/requests" / (str(uuid.UUID(rid)) + ".json")
                receipt = json.loads(path.read_text())
                receipt["question"]["updated"] += 1
                if change == "withdraw":
                    receipt["withdrawn"] = True
                elif change == "different_turn":
                    receipt["question"]["turn_id"] = str(uuid.uuid4())
                elif change in ("pin_turn", "pin_other", "pin_stopped", "pin_replaced"):
                    question = receipt["question"]
                    question.update(stage="running", turn_id=turns[-1]["id"])
                    if change == "pin_other":
                        question["turn_id"] = str(uuid.uuid4())
                    elif change == "pin_stopped":
                        question["stage"] = "stopped"
                    elif change == "pin_replaced":
                        question["id"] = str(uuid.uuid4())
                with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False) as f:
                    json.dump(receipt, f)
                os.replace(f.name, path)
            return listing(list(reversed(turns)), params, p)
        if method.startswith("thread/queue/") and not self.experimental:
            return failure("experimentalApi required")
        if method == "thread/queue/list":
            if mode == "account-update" or mode == "account-update-queued" and queue:
                emit({"method": "account/updated", "params": {"authMode": None}})
            if mode == "dequeue" and queue:
                turn = turn_for(queue.pop(0), "interrupted")
                turn["completedAt"] = None
                turns.append(turn)
                save_profile(tid, p)
            return listing(queue, params, p)
        if method == "thread/queue/add":
            item = {"clientUserMessageId": params["clientUserMessageId"],
                    "id": str(uuid.uuid4()), "input": params["input"]}
            queue.append(item)
            if mode == "interleave":
                queue.append(unrelated())
            if mode == "crash":
                # Inject a lost worker only for the verified parent of this fixture.
                path = ROOT / ".th/agents/requests" / (p["request"] + ".json")
                claim = json.loads(path.read_text())["question"]
                pid = os.getppid()
                assert pid > 1 and claim["owner"] == pid and claim["id"] == item["clientUserMessageId"]
                p["mode"] = "writer"
                save_profile(tid, p)
                os.kill(pid, signal.SIGKILL)
                sys.exit(1)
            save_profile(tid, p)
            if mode == "lost":
                # A permission error after a queue write is never proof of a
                # failed startup. Keep the lost receipt uncertain.
                print("Error: Operation not permitted (os error 1)", file=sys.stderr)
                sys.exit(1)
            return result({"queuedSubmission": item})
        if method == "thread/resume":
            assert params == {"threadId": tid}, "must not override thread permissions"
            if "resume_reply" in p:
                return p["resume_reply"]
            if mode in ("writer", "unknown"):
                name = tid if mode == "writer" else "other"
                return failure("thread " + name + " already has an active writer")
            self.owned = tid
            if mode == "lingering":
                helper = ("import pathlib, sys, time; p = pathlib.Path(sys.argv[1]); "
                          "p.with_suffix('.helper-started').touch(); time.sleep(2); "
                          "p.with_suffix('.helper-late').touch()")
                subprocess.Popen([sys.executable, "-c", helper, str(ROOT / tid)],
                                 stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL)
            while queue:
                item = queue.pop(0)
                if mode == "lag":
                    self.pending = item
                    break
                running = mode in ("approval", "running", "slow")
                turn = turn_for(item, "inProgress" if running else "completed")
                if mode == "interrupted":
                    turn.update(status="interrupted", completedAt=1)
                if mode == "reuse":
                    turn["id"] = turns[-1]["id"]
                turns.append(turn)
                emit({"method": "turn/started", "params": {"threadId": tid, "turn": turn}})
                if running:
                    if mode == "approval":
                        emit({"method": "item/commandExecution/requestApproval", "id": "approve",
                              "params": {"threadId": tid, "turnId": turn["id"], "itemId": "i"}})
                    break
                emit({"method": "turn/completed", "params": {"threadId": tid, "turn": turn}})
            save_profile(tid, p)
            return result({"thread": dict(info, turns=turns), "cwd": p["cwd"],
                           "sandbox": {"type": "readOnly"}, "approvalPolicy": "on-request"})
        if method == "turn/interrupt":
            assert self.owned == tid and turns[-1]["id"] == params["turnId"]
            turns[-1].update(status="interrupted", completedAt=1)
            save_profile(tid, p)
            return result({})
        return failure("unexpected method")


def pause_once(tid, step):
    """A fault barrier after a durable host change, outside the profile lock."""
    gate = ROOT / (tid + "." + step.replace("/", "-"))
    waiting = gate.with_name(gate.name + ".waiting")
    try:
        gate.rename(waiting)
    except FileNotFoundError:
        return
    end = time.monotonic() + 12
    while waiting.exists():
        assert time.monotonic() < end, step
        time.sleep(.02)


def unrelated():
    return {"id": "unrelated", "clientUserMessageId": "other",
            "input": [{"type": "text", "text": "draft", "text_elements": []}]}


if sys.argv[1:] == ["--version"]:
    print("codex-cli " + VERSION)
    sys.exit(0)
assert sys.argv[1:] == ["app-server", "--stdio"]
if os.environ.get("TH_TEST_DESKTOP_LOOKUP") == "1":
    # A cross-desktop account check preserves the explicit Codex profile
    # without exporting the source desktop's private tool environment.
    assert Path(os.environ["CODEX_HOME"]) == ROOT / "codex-profile"
    assert not {"CLAUDECODE", "CLAUDE_CONFIG_DIR", "ANTHROPIC_BASE_URL",
                "ANTIGRAVITY_PROJECT_ID", "AGY_TEST_MARKER"}.intersection(os.environ)
if (ROOT / "host-blocked").exists():
    print("Error: Operation not permitted (os error 1)", file=sys.stderr)
    sys.exit(1)
host = Host()
queue_reads = 0
for line in sys.stdin:
    request = json.loads(line)
    if request.get("method") == "initialized":
        continue
    with (ROOT / ".fixture.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        response = host.process(request["method"], request.get("params") or {})
    if host.thread:
        pause_once(host.thread, request["method"])
        if request["method"] == "thread/queue/list":
            queue_reads += 1
            if queue_reads == 2:
                pause_once(host.thread, "before-resume")
    emit(dict(response, id=request["id"]))
if host.owned:
    pause_once(host.owned, "close")
if host.owned and read_profile(host.owned).get("mode") == "lingering":
    time.sleep(5)
