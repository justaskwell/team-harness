"""Keep a private record of one manually relayed, read-only review. Never send or execute."""
import argparse
import hashlib
import json
import os
import re
import secrets
import stat
import sys
import time

PEERS = ("chatgpt", "gemini", "claude")
OUTCOMES = ("reviewed", "declined", "blocked")
LIMIT = 8192
MAX_RECORD = 64 * 1024
BOUNDARY = dict(transport="manual", verified_identity=False, authorized=False)


class Invalid(Exception):
    """Diagnostics contain no caller-supplied text."""


def check(ok, reason):
    if not ok:
        raise Invalid(reason)


def distinct(pairs):
    obj = {}
    for key, value in pairs:
        check(key not in obj, "duplicate_key")
        obj[key] = value
    return obj


def text(value):
    check(isinstance(value, str) and value.strip() and len(value.encode()) <= LIMIT,
          "invalid_text")
    check(all(c.isprintable() or c in "\t\r\n" for c in value), "invalid_character")
    return value.strip()


def read(directory, name):
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=directory)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as f:
        info = os.fstat(fd)
        check(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
              and info.st_mode & 0o077 == 0 and info.st_size <= MAX_RECORD, "unsafe_record")
        data = f.read(MAX_RECORD + 1)
        check(len(data) == info.st_size, "invalid_record")
        obj = json.loads(data.decode(), object_pairs_hook=distinct)
        check(type(obj) is dict, "invalid_record")
        return obj


def publish(directory, name, obj, deadline=None):
    # Link a complete record exactly once. Cancellation and reply use the same
    # destination. A crash cannot leave a partially written answer at that name.
    tmp = ".review-" + secrets.token_hex(16)
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory)
    try:
        with os.fdopen(fd, "wb") as f:
            data = json.dumps(obj, ensure_ascii=False, sort_keys=True).encode()
            check(len(data) <= MAX_RECORD, "size_limit")
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        if deadline is not None and int(time.time()) >= deadline:
            return False
        try:
            os.link(tmp, name, src_dir_fd=directory, dst_dir_fd=directory)
        except FileExistsError:
            return False
        os.fsync(directory)
        return True
    finally:
        os.unlink(tmp, dir_fd=directory)


def validate_reply(reply, req, fingerprint):
    check(type(reply) is dict and set(reply) == {"id", "request", "by", "outcome", "text"},
          "invalid_reply")
    check(reply["id"] == req["id"] and reply["by"] == req["recipient"], "wrong_route")
    check(reply["request"] == fingerprint, "wrong_request")
    check(reply["outcome"] in OUTCOMES, "invalid_outcome")
    reply["text"] = text(reply["text"])
    return reply


def exchange(directory, args):
    key = secrets.token_hex(8) if args.id is None else args.id
    check(re.fullmatch("[0-9a-f]{16}", key), "invalid_id")
    name, final = key + ".json", key + ".result.json"
    action = args.action
    if action in ("ask", "record"):
        check(re.fullmatch("[0-9a-f]{40}([0-9a-f]{24})?", args.base), "invalid_base")
    if action == "ask":
        check(args.sender in PEERS and args.to in PEERS and args.sender != args.to, "invalid_route")
        content = text(sys.stdin.buffer.read(LIMIT + 1).decode())
        request = dict(id=key, sender=args.sender, recipient=args.to, base=args.base,
                       question=content)
        if read(directory, name) is None:
            # Do not attach an orphaned result to a new question after partial restore.
            check(read(directory, final) is None, "orphaned_result")
            publish(directory, name, dict(request, expires_at=int(time.time()) + 86400))

    req = read(directory, name)
    check(req is not None, "unknown_request")
    check(set(req) == {"id", "sender", "recipient", "base", "question", "expires_at"}
          and req["id"] == key and req["sender"] in PEERS and req["recipient"] in PEERS
          and req["sender"] != req["recipient"] and type(req["expires_at"]) is int
          and re.fullmatch("[0-9a-f]{40}([0-9a-f]{24})?", req["base"])
          and text(req["question"]) == req["question"], "invalid_request")
    if action == "ask":
        check(all(req[k] == v for k, v in request.items()), "id_conflict")

    # A content fingerprint binds the result to this copy, not to a host identity.
    fingerprint = hashlib.sha256(json.dumps(req, sort_keys=True).encode()).hexdigest()
    if action in ("record", "cancel"):
        proposed = None
        if action == "record":
            check(args.base == req["base"], "base_changed")
            raw = sys.stdin.buffer.read(MAX_RECORD + 1)
            check(len(raw) <= MAX_RECORD, "size_limit")
            proposed = validate_reply(json.loads(raw.decode(), object_pairs_hook=distinct), req, fingerprint)
        result = {"id": key, "request": fingerprint, "reply": proposed}
        if int(time.time()) < req["expires_at"]:
            publish(directory, final, result, deadline=req["expires_at"])
        check(read(directory, final) == result, "closed_or_expired")

    saved = read(directory, final)
    if saved is None:
        status = "pending" if int(time.time()) < req["expires_at"] else "expired"
        return dict(req, **BOUNDARY, request=fingerprint, status=status, reply=None)
    check(set(saved) == {"id", "request", "reply"} and saved["id"] == key
          and saved["request"] == fingerprint, "invalid_result")
    reply = saved["reply"]
    status = "cancelled" if reply is None else validate_reply(reply, req, fingerprint)["outcome"]
    return dict(req, **BOUNDARY, request=fingerprint, status=status, reply=reply)


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise Invalid("invalid_arguments")


def main():
    parser = Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--store", required=True, help="Existing private directory (0700)")
    verbs = parser.add_subparsers(dest="action", required=True)
    for verb in ("ask", "inspect", "record", "cancel"):
        cmd = verbs.add_parser(verb, allow_abbrev=False)
        cmd.add_argument("--id", required=verb != "ask", help="16 lowercase hex digits")
        if verb in ("ask", "record"):
            cmd.add_argument("--base", required=True, help="Independently checked revision or digest")
        if verb == "ask":
            cmd.add_argument("--from", dest="sender", required=True, choices=PEERS)
            cmd.add_argument("--to", required=True, choices=PEERS)
    try:
        args = parser.parse_args()
        check(args.store and ".." not in args.store.split("/"), "unsafe_store")
        directory = os.open(os.path.normpath(args.store), os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            info = os.fstat(directory)
            check(info.st_uid == os.geteuid() and info.st_mode & 0o777 == 0o700, "unsafe_store")
            data = exchange(directory, args)
        finally:
            os.close(directory)
    except (Invalid, OSError, TypeError, ValueError, RecursionError) as exc:
        reason = str(exc) if isinstance(exc, Invalid) else "invalid_or_unavailable"
        print(json.dumps(dict(BOUNDARY, status="blocked", reason=reason)))
        return 2
    print(json.dumps(data, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
