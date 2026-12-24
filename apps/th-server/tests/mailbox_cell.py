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

    def fingerprint(msg):
        def ordered_peer(peer):
            names = "account_id device_id peer_id revision name charter project"
            return {name: peer[name] for name in names.split()}
        original = dict(request_id=msg["request_id"], sender=ordered_peer(msg["sender"]),
                        recipient=ordered_peer(msg["recipient"]), kind=msg["kind"], text=msg["text"],
                        expires_at=msg["expires_at"], version=0, received=False,
                        reply=None, reply_received=False, cancelled=False)
        wire = json.dumps(original, ensure_ascii=False, separators=(",", ":")).encode()
        return hashlib.sha256(wire).hexdigest()

    def known(actor, msg, version, retired=False):
        destination = msg["recipient"]
        route = None
        if actor["device_id"] != destination["device_id"]:
            token = destination["account_id"] + "\0" + destination["device_id"]
            route = hashlib.sha256(token.encode()).hexdigest()
        return [msg["request_id"], version, route, retired, fingerprint(msg)]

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
        request(bob, "send", 403, exchange=sent)
        request(alice, "send", 410, exchange=dict(sent, expires_at=int(time.time()) - 1))
        saved = request(alice, "send", exchange=sent)
        request(bob, "read", 204, device_id=identifier(), known=[known(bob, saved, 0)])
        request(bob, "update", 403, key=key(saved), device_id=identifier(),
                change=dict(action="check"))
        update(bob, saved, "cancel", 403)
        update(alice, saved, "reply", 403, reply=dict(outcome="answered", text="Wrong endpoint"))
        check(request(alice, "send", exchange=sent) == saved, "lost response")
        request(alice, "send", 409, exchange=dict(sent, text="different"))
        request(bob, "send", 409, exchange=dict(sent, sender=bob, recipient=alice))
        check(read(bob, [])["items"] == [saved], "incoming contents")
        read(bob, [known(bob, saved, 1)], 204)
        update(bob, saved, "ack", is_reply=False)
        check(read(alice, [known(alice, saved, 1)])["items"][0]["received"], "receipt")
        answer = dict(outcome="answered", text="y" * 8192)
        replied = update(bob, saved, "reply", reply=answer)
        check(update(bob, saved, "reply", reply=answer) == replied, "idempotent reply")
        check(read(alice, [known(alice, saved, 2)])["items"] == [replied], "response contents")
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
            extra = request(alice, "send", exchange=dict(sent, request_id=identifier(), text="more"))
        update(alice, extra, "cancel")
        update(bob, extra, "reply", 409, reply=answer)
        check(not update(bob, extra, "check")["reply"], "late reply after withdrawal")
        first = read(bob, [])
        second = read(bob, [], cursor=first["next_cursor"])
        check(len(first["items"] + second["items"]) == 5 and not second["next_cursor"], "pagination")
        request(alice, "unregister", profile=alice)
        update(bob, probe, "check", 409)
        read(bob, [], 204)
        terminal = read(bob, [known(bob, saved, 4)])["retired"][0]
        check("text" not in terminal and "reply" not in terminal, "retired sender privacy")
        update(alice, saved, "cancel")
        check(read(bob, [known(bob, saved, 4, True)])["retired"][0]["cancelled"],
              "cancellation after retirement")
        read(bob, [known(bob, saved, 5, True)], 204)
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
        # Full-size saved histories in both directions. Three changes per
        # response must not force four idle reads when everything is known.
        history, outgoing = [], []
        for a, b in [(bob, replacement), (replacement, bob)]:
            for _ in range(6):
                msg = request(a, "send", exchange=dict(sent, sender=a, recipient=b,
                              request_id=identifier()))
                update(b, msg, "reply", reply=answer)
                if a == replacement:
                    outgoing.append(known(replacement, msg, 1))
                history.append(known(replacement, msg, 2))
        while time.time() <= expiry + 1:
            time.sleep(0.1)
        cursor, changes = None, []
        for _ in range(4):
            page = read(replacement, outgoing, cursor=cursor)
            check(len(page["items"]) == 3, "three changes per page")
            changes.extend(page["items"])
            cursor = page["next_cursor"]
            if not cursor:
                break
        check(not cursor and len({row["request_id"] for row in changes}) == 12,
              "full duplex pages without duplicates")
        check(all(row["reply"] == answer for row in changes), "full reply bytes")
        check(all(row["request_id"] != temporary["request_id"] for row in changes),
              "expired message unavailable")
        read(replacement, history, 204)
        print("Verified one 204 for 12 unchanged 8-KiB questions and 8-KiB answers.")
        large = history + [[identifier(), *history[0][1:]] for _ in range(244)]
        check(read(replacement, large)["next_cursor"], "maximum known set")
        read(replacement, large + [[identifier(), *history[0][1:]]], 413)
        print("Verified expiry, name reuse, 4 pages of 3 changes and 256 known keys.")
        # A cancellation can claim the destination even when the initial send
        # disappeared. A late retry cannot deliver the cancelled message.
        pending = dict(sent, sender=replacement, recipient=bob, request_id=identifier())
        attempt = dict(key=key(pending), device_id=replacement["device_id"],
                       expires_at=pending["expires_at"],
                       digest=fingerprint(pending))
        marker = request(replacement, "withdraw_pending", attempt=attempt)
        check(marker == {"withdrawn": attempt}, "pending withdrawal without message")
        request(replacement, "send", 409, exchange=pending)
        check(request(replacement, "withdraw_pending", attempt=attempt) == marker, "marker replay")
        print("Verified cancellation before a late submission.")
        request(bob, "unregister", profile=bob)
        result = read(replacement, history)
        check(not result["items"] and len(result["retired"]) == 3, "no new work after exit")
        for row in result["retired"]:
            sent_here = any(row["request_id"] == item[0] for item in outgoing)
            check((row.get("reply") == answer) == sent_here and "text" not in row,
                  "saved answer only to its active original sender")
        print("Verified terminal-only retirement evidence in the original direction.")
        # Read a retained history beyond the maximum per-call known set.
        writer = profile(local.peer, "long-writer")
        reader = profile(local.user, "long-reader")
        for user in (writer, reader):
            request(user, "register", profile=user)
        history = []
        for rid in sorted(identifier() for _ in range(261)):
            msg = request(writer, "send", exchange=dict(sent, sender=writer, recipient=reader,
                          request_id=rid, text="retained", expires_at=int(time.time()) + 600))
            history.append(known(reader, msg, 1))
            if len(history) > 256:
                update(reader, msg, "ack", is_reply=False)
        cursor, changed = None, []
        for _ in range(14):
            after = cursor.rsplit("/", 1)[1] if cursor else ""
            hints = [item for item in history if item[0] > after][:25]
            page = read(reader, hints, cursor=cursor)
            check(len(page["items"]) <= 3, "bounded changes")
            changed.extend(msg["request_id"] for msg in page["items"])
            cursor = page["next_cursor"]
            if not cursor:
                break
            check(cursor.rsplit("/", 1)[1] > after, "forward progress")
        check(not cursor and changed == [item[0] for item in history[256:]],
              "late receipts beyond initial known limit")
        print("Verified 261 retained exchanges with fresh receipts only beyond record 256.")
        for user in (writer, reader):
            request(user, "unregister", profile=user)
        for i in range(17):
            old = profile(local.user, f"temp-{i}")
            request(old, "register", profile=old)
            request(old, "unregister", profile=old)
        remaining = request(replacement, "find")
        check(remaining["items"] == [replacement] and not remaining["next_cursor"],
              "withdrawn endpoints do not consume directory pages")
        request(old, "register", 409, profile=old)
        print("Verified active directory stays compact and an old registration cannot return.")
        durations.sort()
        print("Local Cell duration_ms p50/p95/max", durations[len(durations) // 2],
              durations[int(len(durations) * 0.95)], durations[-1])
        print("Local Cell mailbox calls", len(statuses), dict(sorted(Counter(statuses).items())))


if __name__ == "__main__":
    cell = os.environ.get("CELL") or shutil.which(".local/bin/cell") or shutil.which("cell")
    check(cell and shutil.which(cell), "Cell CLI discovery")
    with tempfile.TemporaryDirectory(prefix="th-mailbox-") as home:
        sandbox = Sandbox(Path(home), str(Path(shutil.which(cell)).resolve()))
        sandbox.env.update(CARGO_INCREMENTAL="0", CARGO_PROFILE_TEST_DEBUG="0",
                           CARGO_PROFILE_DEV_DEBUG="0")
        exercise(sandbox)
