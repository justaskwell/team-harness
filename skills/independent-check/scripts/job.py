"""One local approval, one attempt. The scheduler owns process lifetime."""
import argparse
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
import time
import uuid

sys.dont_write_bytecode = True
import runners

HERE = Path(__file__).resolve().parent
ID = re.compile("[a-f0-9]{64}")
LIMIT = 16384


def require(ok, code="INVALID"):
    if not ok:
        raise runners.RunnerError(code)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def fingerprint(obj):
    return digest(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode())


def read(path, limit):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as source:
        require(stat.S_ISREG(os.fstat(source.fileno()).st_mode))
        data = source.read(limit + 1)
        require(len(data) <= limit)
        return data


def git(root, *args):
    return subprocess.check_output(
        ["git", *args], cwd=root, timeout=5, stdin=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL, env={"PATH": os.defpath, "GIT_CONFIG_NOSYSTEM": "1",
                                       "GIT_CONFIG_GLOBAL": os.devnull, "GIT_OPTIONAL_LOCKS": "0"}
    ).decode().strip()


def selected(root, name):
    path = Path(name)
    require(not path.is_absolute() and path.parts and
            all(not p.startswith(".") for p in path.parts))
    require((root / path).resolve() == root / path)
    content = read(root / path, LIMIT)
    require(content.strip() and b"\0" not in content)
    return content.decode()


def artifacts(root, binary, prompt):
    checksum = hashlib.sha256()
    with binary.open("rb") as file:
        require(stat.S_ISREG(os.fstat(file.fileno()).st_mode))
        for block in iter(lambda: file.read(1024 * 1024), b""):
            checksum.update(block)
    return {"root": str(root), "revision": git(root, "rev-parse", "--verify", "HEAD"),
            "input_sha256": digest(prompt.encode()), "binary_sha256": checksum.hexdigest(),
            "scripts": {name: digest(read(HERE / name, 256 * 1024))
                        for name in ("job.py", "runners.py")}}


def identity(provider, binary, profile):
    evidence = runners.probe(provider, binary, profile)
    require(evidence["authenticated"], "LOGIN_REQUIRED")
    require(ID.fullmatch(evidence["principal"] or "") and evidence["version"] != "unknown",
            "IDENTITY_UNAVAILABLE")
    return {"principal": evidence["principal"], "version": evidence["version"]}


def prepare(root, args):
    require(args.binary.is_absolute() and args.profile.is_absolute() and 1 <= args.timeout <= 180)
    binary = args.binary.resolve(strict=True)
    profile = args.profile.resolve(strict=True)
    require(binary.is_file() and os.access(binary, os.X_OK) and profile.is_dir())
    prompt = selected(root, args.input)
    plan = dict(provider=args.provider, binary=str(binary), profile=str(profile),
                input=args.input, timeout=args.timeout, nonce=uuid.uuid4().hex,
                **artifacts(root, binary, prompt), **identity(args.provider, binary, profile))
    plan["created"] = int(time.time())
    return {"id": fingerprint(plan), "plan": plan, "status": "pending"}


def validate(root, plan, completed=False):
    if not completed:
        require(0 <= time.time() - plan["created"] < 3600, "EXPIRED")
    binary, profile = Path(plan["binary"]), Path(plan["profile"])
    require(binary.resolve() == binary and binary.is_file() and profile.resolve() == profile, "DRIFT")
    prompt = selected(root, plan["input"])
    # Check the executable before even running the account probe.
    values = artifacts(root, binary, prompt)
    require(all(plan[k] == v for k, v in values.items()), "DRIFT")
    account = identity(plan["provider"], binary, profile)
    require(all(plan[k] == v for k, v in account.items()), "DRIFT")
    # Login discovery can race a checkout, an edit or a CLI update.
    require(selected(root, plan["input"]) == prompt and binary.resolve() == binary
            and profile.resolve() == profile and artifacts(root, binary, prompt) == values, "DRIFT")
    if not completed:
        require(0 <= time.time() - plan["created"] < 3600, "EXPIRED")
    return prompt


def save(folder, record):
    # A crash before the result is durable must never re-open the grant.
    record["checksum"] = fingerprint({k: v for k, v in record.items() if k != "checksum"})
    with tempfile.NamedTemporaryFile(dir=folder, delete=False) as temp:
        temp.write(json.dumps(record).encode())
        temp.flush()
        os.fsync(temp.fileno())
    os.replace(temp.name, folder / (record["id"] + ".json"))
    fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def load(folder, token):
    require(ID.fullmatch(token))
    entry = folder / (token + ".json")
    require(entry.exists(), "NOT_FOUND")
    obj = json.loads(read(entry, 2 * 1024 * 1024))
    saved = obj.pop("checksum")
    require(fingerprint(obj) == saved and fingerprint(obj["plan"]) == token == obj["id"], "DRIFT")
    return obj


def approved(folder):
    jobs = []
    for path in folder.glob("*.json"):
        obj = load(folder, path.stem)
        if obj["status"] == "approved":
            jobs.append(obj)
    require(len(jobs) < 2, "AMBIGUOUS")
    return jobs[0] if jobs else None


def execute(root, folder):
    run_id = os.getenv("TH_RUN_ID", "")
    require(str(Path(os.getenv("TH_WORKSPACE_ROOT", "/")).resolve()) == str(root)
            and re.fullmatch(r"[0-9a-f-]{36}", run_id) and str(uuid.UUID(run_id)) == run_id,
            "SCHEDULE_REQUIRED")
    obj = approved(folder)
    if not obj:
        return {"status": "idle", "findings": 0, "coverage": "complete"}
    plan = obj["plan"]
    try:
        prompt = validate(root, plan)
    except Exception as exc:
        obj.update(status="blocked", phase="preflight", run_id=run_id,
                   code=exc.code if isinstance(exc, runners.RunnerError) else "CHECK_FAILED")
        save(folder, obj)
        raise
    obj.update(status="uncertain", phase="execution", run_id=run_id)
    save(folder, obj)
    try:
        # A separate, empty repository keeps discovery away from the caller's
        # checkout. Never copy the project, a desktop login or prior context.
        with tempfile.TemporaryDirectory() as work:
            cwd = Path(work).resolve()
            require(root not in cwd.parents and Path(plan["profile"]) not in cwd.parents,
                    "UNSAFE_SCRATCH")
            git(cwd, "init", "--quiet", "--template=")
            result = runners.run(plan["provider"], Path(plan["binary"]), Path(plan["profile"]),
                                 cwd, prompt, plan["timeout"])
        obj.update(phase="verification", usage=result["usage"])
        save(folder, obj)
        validate(root, plan, completed=True)
        require(len(json.dumps(result)) <= 1024 * 1024, "RUNNER_OUTPUT_LIMIT")
    except Exception as exc:
        obj["code"] = exc.code if isinstance(exc, runners.RunnerError) else "CHECK_FAILED"
        save(folder, obj)
        raise
    obj.update(status="completed", phase="verified", result=result)
    save(folder, obj)
    return {"id": obj["id"], "status": "completed", "run_id": run_id,
            "findings": 1, "coverage": "complete", "verification_required": True}


def dispatch(root, folder, args):
    action = args.action
    if action == "run":
        return execute(root, folder)
    if action == "prepare":
        obj = prepare(root, args)
        save(folder, obj)
    else:
        obj = load(folder, args.id)
        if action == "approve":
            require(obj["status"] == "pending", "CLOSED")
            require(not approved(folder), "BUSY")
            validate(root, obj["plan"])
            obj["status"] = "approved"
            save(folder, obj)
        elif action == "decline":
            require(obj["status"] in ("pending", "approved"), "CLOSED")
            obj["status"] = "declined"
            save(folder, obj)
        elif obj["status"] == "completed":
            validate(root, obj["plan"], completed=True)
    return {k: v for k, v in obj.items() if k != "checksum"}


def process(args):
    require(args.root, "WORKSPACE_REQUIRED")
    root = Path(args.root).resolve(strict=True)
    require(Path(git(root, "rev-parse", "--show-toplevel")) == root)
    private = ".local/independent-check/"
    require(git(root, "check-ignore", "--", private)
            and not git(root, "ls-files", "--", private), "PRIVATE_STATE_REQUIRED")
    folder = root / ".local" / "independent-check"
    for path in (folder.parent, folder):
        path.mkdir(mode=0o700, exist_ok=True)
        require(path.is_dir() and not path.is_symlink() and path.stat().st_uid == os.getuid())
    require(not folder.stat().st_mode & 0o077)
    with os.fdopen(os.open(folder / ".lock", os.O_CREAT | os.O_NOFOLLOW | os.O_RDWR, 0o600), "r+") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise runners.RunnerError("BUSY") from None
        return dispatch(root, folder, args)


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=os.getenv("TH_WORKSPACE_ROOT"))
    actions = parser.add_subparsers(dest="action", required=True)
    create = actions.add_parser("prepare")
    create.add_argument("--binary", required=True, type=Path)
    create.add_argument("--profile", required=True, type=Path)
    create.add_argument("--provider", choices=("codex", "agy"), required=True)
    create.add_argument("--input", required=True)
    create.add_argument("--timeout", type=int, default=120)
    for name in ("approve", "decline", "inspect"):
        actions.add_parser(name).add_argument("--id", required=True)
    actions.add_parser("run")
    try:
        print(json.dumps(process(parser.parse_args(argv))))
        return 0
    except runners.RunnerError as exc:
        print(json.dumps({"error": exc.code}))
    except (OSError, ValueError, RuntimeError, TypeError, KeyError, AttributeError, subprocess.SubprocessError):
        print(json.dumps({"error": "CHECK_FAILED"}))
    return 1


if __name__ == "__main__":
    sys.exit(main())
