"""Compare a bounded, explicit set of project files and independent observations."""
import argparse
import hashlib
import json
import os
import re
import stat
import sys

MAX_FILES = 128
MAX_CASES = 128
MAX_BYTES = 64 * 1024 * 1024
MAX_RECORD = 256 * 1024
OPEN = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK


class Invalid(Exception):
    """A fixed diagnostic. Never echo a path, file content or malformed field."""


def require(ok, reason):
    if not ok:
        raise Invalid(reason)


def label(value):
    require(isinstance(value, str) and re.fullmatch(r"[\w.-]{1,64}", value), "invalid_label")
    return value


def distinct(pairs):
    out = {}
    for name, value in pairs:
        require(name not in out, "duplicate_key")
        out[name] = value
    return out


def cases(values):
    return distinct((label(key), label(value)) for key, _, value in
                    (item.partition("=") for item in values))


def read(fd, limit):
    with os.fdopen(fd, "rb") as file:
        before = os.fstat(fd)
        require(stat.S_ISREG(before.st_mode), "not_regular")
        require(before.st_size <= limit, "size_limit")
        data = file.read(limit + 1)
        after = os.fstat(fd)
        require(len(data) == before.st_size and before.st_ctime_ns == after.st_ctime_ns,
                "changed_while_reading")
        return data, bool(before.st_mode & 0o111)


def read_selected(root_fd, name, limit):
    # Start at the approved root. Refuse redirected directories and leaf files.
    parts = name.split("/")
    require(len(name.encode()) <= 1024 and name.isprintable() and
            all(part and part.casefold() not in {".", "..", ".git", ".local", ".env"}
                and not part.casefold().startswith(".env.") for part in parts), "unsafe_path")
    parent = os.dup(root_fd)
    try:
        for part in parts[:-1]:
            subdir = os.open(part, OPEN | os.O_DIRECTORY, dir_fd=parent)
            os.close(parent)
            parent = subdir
        return read(os.open(parts[-1], OPEN, dir_fd=parent), limit)
    finally:
        os.close(parent)


def snapshot(root, names):
    remaining = MAX_BYTES
    files = {}
    fd = os.open(root, OPEN | os.O_DIRECTORY)
    try:
        for name in sorted(names):
            data, executable = read_selected(fd, name, remaining)
            remaining -= len(data)
            files[name] = {"sha256": hashlib.sha256(data).hexdigest(), "executable": executable}
    finally:
        os.close(fd)
    return files


def encoded(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":")).encode()


def load_candidate(args):
    raw, _ = read(os.open(args.candidate, OPEN), MAX_RECORD)
    data = json.loads(raw.decode(), object_pairs_hook=distinct)
    require(isinstance(data, dict) and set(data) == {"by", "expect", "files", "id"},
            "invalid_candidate")
    require(data.pop("id") == args.id == hashlib.sha256(encoded(data)).hexdigest(), "id_mismatch")
    require(isinstance(data["files"], dict) and set(data["files"]) == set(args.files),
            "scope_mismatch")
    for value in data["files"].values():
        require(isinstance(value, dict) and set(value) == {"sha256", "executable"}
                and isinstance(value["sha256"], str)
                and re.fullmatch("[a-f0-9]{64}", value["sha256"])
                and isinstance(value["executable"], bool), "invalid_candidate")
    label(data["by"])
    require(isinstance(data["expect"], dict) and 0 < len(data["expect"]) <= MAX_CASES,
            "invalid_candidate")
    for key, value in data["expect"].items():
        label(key)
        label(value)
    return data


def compare(args):
    require(0 < len(args.files) <= MAX_FILES and len(set(args.files)) == len(args.files),
            "invalid_selection")
    if args.action == "propose":
        expect = cases(args.expect)
        require(len(expect) <= MAX_CASES, "case_limit")
        data = {"by": label(args.by), "expect": expect, "files": snapshot(args.root, args.files)}
        data["id"] = hashlib.sha256(encoded(data)).hexdigest()
        require(len(encoded(data)) + 1 <= MAX_RECORD, "size_limit")
        return data, 0

    candidate = load_candidate(args)
    # Only caller-selected paths reach the filesystem, never a path from the JSON.
    files = snapshot(args.root, args.files)
    result = {"id": args.id, "publication_authorized": False}
    changed = [name for name in files if files[name] != candidate["files"][name]]
    if changed:
        return dict(result, status="changed", changed=changed), 1
    if args.action == "check":
        return dict(result, status="current"), 0

    reviewer = label(args.by)
    require(reviewer.casefold() != candidate["by"].casefold(), "different_reviewer_required")
    expected, seen = candidate["expect"], cases(args.observe)
    require(seen.keys() <= expected.keys(), "unknown_case")
    missing = sorted(expected.keys() - seen.keys())
    matched = sorted(k for k in seen if seen[k] == expected[k])
    disputed = {k: {"expected": expected[k], "observed": v} for k, v in seen.items()
                if v != expected[k]}
    decisions = sorted({label(v) for v in args.decision})
    status = ("needs_decision" if decisions else "disputed" if disputed else
              "incomplete" if missing else "matched")
    return dict(result, status=status, by=reviewer, matched=matched, missing=missing,
                disputed=disputed, decisions=decisions), int(status != "matched")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    for verb in ("propose", "check", "review"):
        cmd = sub.add_parser(verb, allow_abbrev=False)
        cmd.add_argument("--root", required=True, help="Directory containing the approved files")
        if verb != "check":
            cmd.add_argument("--by", required=True, help="Local label, never proof of identity")
        if verb == "propose":
            cmd.add_argument("--expect", metavar="CASE=VALUE", action="append", required=True)
        else:
            cmd.add_argument("--candidate", required=True, help="Reviewed local JSON record")
            cmd.add_argument("--id", required=True, help="Digest from the original handoff")
        if verb == "review":
            cmd.add_argument("--observe", metavar="CASE=VALUE", action="append", default=[])
            cmd.add_argument("--decision", metavar="QUESTION", action="append", default=[])
        cmd.add_argument("files", nargs="+", help="Explicit project-relative regular files")
    args = parser.parse_args()
    try:
        report, code = compare(args)
    except (Invalid, OSError, ValueError, RecursionError) as exc:
        reason = str(exc) if isinstance(exc, Invalid) else "unreadable_or_invalid_input"
        report, code = {"status": "blocked", "reason": reason, "publication_authorized": False}, 2
    print(encoded(report).decode())
    return code


if __name__ == "__main__":
    sys.exit(main())
