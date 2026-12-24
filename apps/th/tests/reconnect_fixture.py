"""Real daemon, dropped connections, slow server and a persistent retry deadline."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import sys
import threading
import time


class Endpoint(BaseHTTPRequestHandler):
    reads = []
    other = []
    lock = threading.Lock()
    overlap = False
    received = threading.Event()

    def log_message(self, *args):
        pass

    def reply(self, status, body=None, delay=None):
        raw = b"" if body is None else json.dumps(body).encode()
        self.send_response(status)
        if delay is not None:
            self.send_header("Retry-After", str(delay))
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self):
        cmd = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["command"]
        if cmd["action"] != "read":
            self.other.append(cmd["action"])
            if cmd["action"] == "find":
                return self.reply(200, dict(items=[], next_cursor=None))
            return self.reply(200, cmd["profile"])
        if not self.lock.acquire(blocking=False):
            Endpoint.overlap = True
            return self.reply(500)
        try:
            self.reads.append(time.monotonic())
            step = len(self.reads)
            if step < 4:
                # No HTTP response, as when a proxy closes a tunnel.
                self.close_connection = True
                return
            if step == 4:
                self.reply(429, delay=6)
                self.received.set()
            elif step == 5:
                self.reply(503, delay=5)
            else:
                self.reply(204)
        finally:
            self.lock.release()


def exercise(device):
    with device("alex", "api") as d:
        d.enroll()
        initial = list(Endpoint.other)
        d.cli("daemon", "start")
        assert Endpoint.received.wait(20), Endpoint.reads
        times = Endpoint.reads
        gaps = [b - a for a, b in zip(times, times[1:])]
        print("Disconnect intervals", [round(v, 2) for v in gaps], flush=True)
        assert len(gaps) == 3 and all(1.9 <= x < 6.2 for x in gaps), gaps
        d.wait_for_throttle()
        d.cli("agent", "find", "--team", "demo", denied="MAILBOX_THROTTLED")
        d.cli("daemon", "restart")
        d.cli("agent", "find", "--team", "demo", denied="MAILBOX_THROTTLED")
        assert Endpoint.other == initial
        until = time.monotonic() + 16
        while time.monotonic() < until:
            state = d.cli("daemon", "status")["routes"]
            if (len(times) == 6 and state and state[0]["reason"] == "idle"
                    and state[0]["last_contact"] and not state[0]["blocker"]):
                break
            time.sleep(.15)
        else:
            raise AssertionError((times, state))
        assert 6 <= times[4] - times[3] < 8, times
        assert 5 <= times[5] - times[4] < 7.5, times
        assert not d.turns() and not Endpoint.overlap
        print("Server retry intervals", [round(times[k] - times[k-1], 2) for k in (4, 5)],
              flush=True)


with ThreadingHTTPServer(("127.0.0.1", 0), Endpoint) as server:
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
