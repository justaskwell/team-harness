"""Run from the source root to exercise the native mailbox on isolated Cell KV."""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "scripts"))
from secrets_cell import Sandbox, check


def identifier():
    return str(uuid.uuid4())


def profile(user, name):
    return dict(account_id=user, name=name, device_id=identifier(), peer_id=identifier(),
                revision=identifier(), charter="Investigate a disposable project", project=name)


def exercise(local):
    statuses, durations = [], []
    alice, bob = profile(local.user, "api"), profile(local.peer, "identity")

    def request(actor, action, expected=200, target=None, **fields):
        args = ["/v1/mailbox", "--timeout-ms", "8000", "--body-json", "@/dev/stdin"]
        if target != "anonymous":
            args += ["--user", actor["account_id"], "--workspace", target or local.team]
        payload = dict(account_id=actor["account_id"], workspace_id=local.team,
                       command=dict(action=action, **fields))
        result = local.call("invoke", *args, body=payload)
        status = result.get("business_status")
        statuses.append(status)
        durations.append(result["duration_ms"])
        check(status in (expected if isinstance(expected, tuple) else (expected,)),
              f"mailbox {action} expected {expected} got {status}")
        return result.get("body")

    def read(actor, known, expected=200, cursor=None):
        return request(actor, "read", expected, known=known, device_id=actor["device_id"], cursor=cursor)

    def key(sent):
        return dict(request_id=sent["request_id"], sender_id=sent["sender"]["peer_id"],
                    destination=sent["recipient"]["device_id"],
                    recipient_account=sent["recipient"]["account_id"])

    def update(actor, sent, name, expected=200, **fields):
        return request(actor, "update", expected, key=key(sent), device_id=actor["device_id"],
                       change=dict(action=name, **fields))

    with local.role("editor"):
        request(alice, "find", 401, target="anonymous")
        request(alice, "find", 403, target=local.other)
        request(alice, "register", 403, profile=bob)
        for actor in (alice, bob):
            check(request(actor, "register", profile=actor) == actor, "registration")
        check(len(request(alice, "find")["items"]) == 2, "directory")
        read(bob, [], 204)
        check(request(alice, "verify_name", profile=bob) == bob, "name ownership")
        check(request(alice, "check_pair", sender=alice, recipient=bob) == bob, "pair preflight")
        print("Verified Cell Workspace, scoped profiles and empty 204.")
        sent = dict(request_id=identifier(), sender=alice, recipient=bob, kind="ask",
                    text="x" * 8192, expires_at=int(time.time()) + 120,
                    version=0, received=False, reply=None, reply_received=False, cancelled=False)
        saved = request(alice, "send", exchange=sent)
        check(request(alice, "send", exchange=sent) == saved, "lost response")
        request(alice, "send", 409, exchange=dict(sent, text="different"))
        check(read(bob, [])["items"] == [saved], "incoming contents")
        read(bob, [[key(saved), 1]], 204)
        update(bob, saved, "ack", is_reply=False)
        check(read(alice, [[key(saved), 1]])["items"][0]["received"], "receipt")
        answer = dict(outcome="answered", text="y" * 8192)
        replied = update(bob, saved, "reply", reply=answer)
        check(update(bob, saved, "reply", reply=answer) == replied, "idempotent reply")
        check(read(alice, [[key(saved), 2]])["items"] == [replied], "response contents")
        update(alice, saved, "ack", is_reply=True)
        print("Verified 8 KiB question and answer, receipts and replay protection.")
        probe = request(alice, "send", exchange=dict(sent, request_id=identifier(), text="race"))

        def submit(i):
            return update(bob, probe, "reply", (200, 409), reply=dict(outcome="answered", text=str(i)))

        with ThreadPoolExecutor(max_workers=4) as workers:
            results = list(workers.map(submit, range(4)))
        check(sum("reply" in x for x in results) == 1, "CAS single winner")
        update(alice, probe, "cancel")
        check(update(bob, probe, "check")["cancelled"], "withdrawal")
        for _ in range(3):
            request(alice, "send", exchange=dict(sent, request_id=identifier(), text="more"))
        first = read(bob, [])
        second = read(bob, [], cursor=first["next_cursor"])
        check(len(first["items"] + second["items"]) == 5 and not second["next_cursor"], "pagination")
        request(alice, "unregister", profile=alice)
        update(bob, probe, "check", 409)
        request(alice, "register", 409, profile=alice)
        print("Verified concurrent writes, cancellation, pagination and revocation.")
        replacement = profile(local.user, "api")
        request(replacement, "register", profile=replacement)
        request(bob, "verify_name", 409, profile=replacement)
        request(bob, "check_pair", sender=bob, recipient=replacement)
        expiry = int(time.time()) + 4
        temporary = request(bob, "send", exchange=dict(sent, sender=bob, recipient=replacement,
                            request_id=identifier(), text="expires", expires_at=expiry))
        update(replacement, temporary, "ack", is_reply=False)
        update(replacement, temporary, "reply", reply=answer)
        check(read(replacement, [])["items"][0]["expires_at"] == expiry, "absolute expiration")
        # Verify both directions of a full page at the maximum message size.
        known = []
        for a, b in [(bob, replacement), (replacement, bob)]:
            for _ in range(3):
                msg = request(a, "send", exchange=dict(sent, sender=a, recipient=b,
                              request_id=identifier()))
                update(b, msg, "reply", reply=answer)
                if a == replacement:
                    known.append([key(msg), 1])
        while time.time() <= expiry + 1:
            time.sleep(0.1)
        page = read(replacement, known)
        check(len(page["items"]) == 6 and not page["next_cursor"], "full duplex page and expiry")
        check(all(row["reply"] == answer for row in page["items"]), "full page reply bytes")
        check(all(row["request_id"] != temporary["request_id"] for row in page["items"]),
              "expired message unavailable")
        for _ in range(253):
            known.append([dict(key(saved), request_id=identifier()), 1])
        check(read(replacement, known)["next_cursor"], "maximum known set")
        read(replacement, known + [[key(saved), 1]], 413)
        print("Verified expiry after updates, name reuse, six full exchanges and 256 known keys.")
        # A cancellation can claim the destination even when the initial send
        # disappeared. A late retry cannot deliver the cancelled message.
        pending = dict(sent, sender=replacement, recipient=bob, request_id=identifier())
        attempt = dict(key=key(pending), device_id=replacement["device_id"],
                       expires_at=pending["expires_at"],
                       digest=hashlib.sha256(json.dumps(pending, separators=(",", ":")).encode()).hexdigest())
        marker = request(replacement, "withdraw_pending", attempt=attempt)
        check(marker == {"withdrawn": attempt}, "pending withdrawal without message")
        request(replacement, "send", 409, exchange=pending)
        check(request(replacement, "withdraw_pending", attempt=attempt) == marker, "marker replay")
        print("Verified cancellation before a late submission.")
        durations.sort()
        print("Local Cell duration_ms p50/p95/max", durations[len(durations) // 2],
              durations[int(len(durations) * 0.95)], durations[-1])
        print("Local Cell mailbox calls", len(statuses), dict(sorted(Counter(statuses).items())))


if __name__ == "__main__":
    cell = os.environ.get("CELL") or shutil.which(".local/bin/cell") or shutil.which("cell")
    check(cell and shutil.which(cell), "Cell CLI discovery")
    with tempfile.TemporaryDirectory(prefix="th-mailbox-") as home:
        exercise(Sandbox(Path(home), str(Path(shutil.which(cell)).resolve())))
