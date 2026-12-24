"""Count actual daemon HTTP calls against one scripted route with two agents."""
from copy import copy
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import subprocess
import sys
import threading
import time
import uuid


def identifier():
    return str(uuid.uuid4())


class Mailbox(BaseHTTPRequestHandler):
    reads = []
    profiles = []
    payloads = []
    busy = threading.Lock()
    errors = []
    notice = None

    def log_message(self, *args):
        pass

    def send(self, status, body=None):
        data = b"" if body is None else json.dumps(body).encode()
        if getattr(self, "reading", False):
            self.payloads.append((status, int(self.headers["Content-Length"]), len(data)))
        self.send_response(status)
        if status == 429:
            self.send_header("Retry-After", "4")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        try:
            assert self.path == "/service/v1/mailbox"
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            assert request["account_id"] == "alex" and request["workspace_id"] == "team"
            cmd = request["command"]
            action = cmd["action"]
            if action == "find":
                self.send(200, dict(items=self.profiles, next_cursor=None))
            elif action in ("register", "unregister"):
                if action == "register":
                    self.profiles.append(cmd["profile"])
                else:
                    self.profiles.remove(cmd["profile"])
                self.send(200, cmd["profile"])
            elif action == "read":
                assert self.busy.acquire(blocking=False), "overlapping reads"
                try:
                    self.reading = True
                    self.read_page(cmd)
                finally:
                    self.busy.release()
            elif action == "update" and cmd["change"]["action"] == "ack":
                # The sender withdraws while the receiver commits its receipt.
                self.send(200, dict(Mailbox.notice, received=True, version=2, cancelled=True))
            else:
                raise AssertionError(action)
        except Exception as e:
            self.errors.append(repr(e))
            self.send(500)

    def read_page(self, cmd):
        self.reads.append([time.monotonic(), None])
        n = len(self.reads)
        if n == 1:
            self.send(204)
        elif n == 2:
            self.send(200, dict(items=[], next_cursor="tail"))
        elif n == 3:
            assert cmd["cursor"] == "tail"
            peer = self.profiles[0]
            source = dict(peer, name="review", peer_id=identifier(),
                          device_id=identifier(), account_id="blair")
            Mailbox.notice = dict(request_id=identifier(), sender=source, recipient=peer,
                                  kind="tell", text="Changed", version=1,
                                  expires_at=int(time.time()) + 240, received=False,
                                  reply=None, reply_received=False, cancelled=False)
            self.send(200, dict(items=[self.notice], next_cursor=None))
        elif n == 4:
            assert cmd["known"][0][1] == 2
            time.sleep(2.4)
            self.send(204)
        elif n == 5:
            self.send(204)
        elif n == 6:
            self.send(429)
        elif n == 7:
            self.send(403)
        else:
            self.send(204)
        self.reads[-1][1] = time.monotonic()


def exercise(device):
    with device("alex", "api") as first:
        pid = first.cli("daemon", "start")["pid"]
        assert not first.cli("daemon", "status")["routes"] and not Mailbox.reads
        first.enroll()
        second = copy(first)
        second.conversation("review")
        second.enroll()
        second.wait_routes(1)
        # Keep a quiet window inside the first idle interval. Process CPU
        # accounting granularity differs by platform, so report it separately.
        def cpu():
            return subprocess.check_output(["ps", "-p", str(pid), "-o", "time="],
                                           text=True, timeout=2).strip()
        first_sample = cpu()
        time.sleep(5)
        print("Five idle seconds, daemon CPU before and after", first_sample, cpu(), flush=True)
        assert len(Mailbox.reads) == 1 and Mailbox.payloads[0][::2] == (204, 0)
        end = time.monotonic() + 52
        states = []
        while time.monotonic() < end:
            assert not Mailbox.errors, Mailbox.errors
            view = first.cli("daemon", "status")["routes"]
            assert len(view) == 1
            state = view[0]["reason"]
            if not states or state != states[-1]:
                states.append(state)
                if state == "backoff":
                    assert view[0]["retry_at"]
                    first.cli("daemon", "restart")
            if state == "access_required":
                break
            time.sleep(.25)
        assert not Mailbox.errors, Mailbox.errors
        states = [s for s in states if s != "continuation"]
        assert states == ["idle", "active", "cooldown", "idle", "backoff", "access_required"], states
        spans = [round(b[0] - a[1], 2) for a, b in zip(Mailbox.reads, Mailbox.reads[1:])]
        assert len(spans) == 6 and all(delay - 0.1 <= actual < delay + 1.8
                    for actual, delay in zip(spans, [10, 0, 2, 5, 10, 4])), spans
        assert not first.turns() and not second.turns()
        assert not view[0]["next_check"] and view[0]["blocker"] == "MAILBOX_ACCESS_DENIED"
        time.sleep(2.5)
        assert len(Mailbox.reads) == 7
        first.cli("agent", "register", "api", "--team", "demo")
        end = time.monotonic() + 4
        while len(Mailbox.reads) < 8 and time.monotonic() < end:
            time.sleep(.1)
        assert len(Mailbox.reads) == 8
        print("Route states", states, "completion-to-start seconds", spans, flush=True)
        print("Mailbox read status and request/response body bytes", Mailbox.payloads, flush=True)


with ThreadingHTTPServer(("127.0.0.1", 0), Mailbox) as server:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
    sys.argv[2:] = ["http://127.0.0.1:" + str(server.server_port)]
    from team_agent import device
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        exercise(device)
    finally:
        server.shutdown()
        thread.join(3)
