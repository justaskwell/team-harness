"""Interrupt the worker's last read-only status check, before its only queue write."""
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import socket
import sys
import threading
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agent_fixture as f
from agent_orders import register, until


def receive(sock):
    with sock.makefile('rb') as stream:
        return stream.read()


def check(fault):
    sender, _ = register("sender")
    owner, _ = register("owner")
    parent = f.th("daemon", "start")["pid"]
    rid = str(uuid.uuid4())
    path = f.home / ".th/agents/requests" / (rid + ".json")
    endpoint = f.home / ".th/daemon/control.sock"
    upstream = endpoint.with_name("original.sock")
    done = threading.Event()
    checks = []

    def attempt():
        return (json.loads(path.read_text())["question"] or {}) if path.exists() else {}

    def settled():
        current = attempt()
        return (current.get("submitted") or current.get("error")) and not current.get("owner")

    def relay(listener):
        while not done.is_set():
            try:
                conn, _ = listener.accept()
            except socket.timeout:
                continue
            with conn, socket.socket(socket.AF_UNIX) as server:
                conn.settimeout(2)
                server.settimeout(2)
                request = receive(conn)
                current = attempt()
                checking = request == b"status" and current.get("stage") == "submitting"
                if checking:
                    assert current["owner"] and not f.submissions(owner)
                    checks.append(current["id"])
                server.connect(str(upstream))
                server.sendall(request)
                if checking and (fault == "twice" or (fault == "empty" and len(checks) == 1)):
                    # Delaying EOF beyond the daemon's read limit closes the
                    # connection with no response. The queue write is still pending.
                    assert receive(server) == b""
                    continue
                server.shutdown(socket.SHUT_WR)
                response = receive(server)
                if checking:
                    assert json.loads(response)["pid"] == parent
                    if len(checks) == 1 and fault == "wrong":
                        response = b'{"protocol":1,"pid":0}'
                    if len(checks) == 1 and fault == "malformed":
                        response = b"{"
                conn.sendall(response)

    # Only replace the endpoint in this fixture's private manager home.
    endpoint.rename(upstream)
    try:
        with socket.socket(socket.AF_UNIX) as listener, ThreadPoolExecutor(1) as pool:
            listener.bind(str(endpoint))
            endpoint.chmod(0o600)
            listener.listen()
            listener.settimeout(.1)
            pending = pool.submit(relay, listener)
            try:
                f.agent(sender, "tell", "owner", "Check once", "--request-id", rid)
                until(lambda: pending.done() or settled(), 12)
            finally:
                done.set()
                pending.result(timeout=5)
    finally:
        upstream.replace(endpoint)

    current = attempt()
    adds = f.submissions(owner)
    expected = 2 if fault in ("empty", "twice") else 1
    assert checks == [current["id"]] * expected, (fault, checks, current["error"])
    if fault == "empty":
        assert current["stage"] == "completed" and current["native_id"] and current["turn_id"]
        assert len(adds) == 1 and adds[0]["clientUserMessageId"] == current["id"]
    else:
        assert not adds and current["stage"] == "submitting" and not current["native_id"]
        assert current["error"] == ("INVALID_RECORD" if fault == "malformed" else "DAEMON_REQUIRED")
    print("Worker admission", fault, "checks", len(checks), "submissions", len(adds))


if __name__ == "__main__":
    for fault in ("empty", "twice", "wrong", "malformed"):
        with f.session():
            check(fault)
