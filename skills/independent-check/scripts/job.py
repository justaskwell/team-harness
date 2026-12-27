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
HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import runners

ID = re.compile("[a-f0-9]{64}")
LIMIT = 16384
DESKTOPS = ("chatgpt", "gemini", "claude", "operator")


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


def verified(provider, evidence, quota):
    require(evidence["authenticated"], "LOGIN_REQUIRED")
    blocker = runners.adapter(provider).blocker
    require(not blocker, blocker)
    require(ID.fullmatch(evidence["principal"] or "") and evidence["version"] != "unknown",
            "IDENTITY_UNAVAILABLE")
    require(not quota or evidence.get("quota"), "QUOTA_UNAVAILABLE")
    return {"principal": evidence["principal"], "version": evidence["version"],
            "quota": evidence.get("quota")}


def identity(provider, binary, profile, quota=False, cancelled=None):
    evidence = runners.probe(provider, binary, profile, quota=quota, cancelled=cancelled)
    return verified(provider, evidence, quota)


def locations(args):
    require(args.max_usd is None, "HARD_SPEND_CAP_UNAVAILABLE")
    require(args.binary.is_absolute() and args.profile.is_absolute())
    binary = args.binary.resolve(strict=True)
    profile = args.profile.resolve(strict=True)
    require(binary.is_file() and os.access(binary, os.X_OK) and profile.is_dir())
    require(profile.stat().st_uid == os.getuid() and not profile.stat().st_mode & 0o077,
            "PRIVATE_PROFILE_REQUIRED")
    return binary, profile


def probe(args):
    binary, profile = locations(args)
    evidence = runners.probe(args.provider, binary, profile, quota=args.require_quota)
    report = {"authorized": False, "capabilities": runners.capabilities(args.provider),
              "authenticated": evidence["authenticated"], "version": evidence["version"],
              "quota_response": evidence.get("quota_response")}
    try:
        info = verified(args.provider, evidence, args.require_quota)
    except runners.RunnerError as exc:
        return dict(report, status="blocked", error=exc.code)
    return dict(report, status="identified", **info)


def prepare(root, args):
    require(1 <= args.timeout <= 180)
    binary, profile = locations(args)
    require(profile != root and profile not in root.parents and root not in profile.parents,
            "SEPARATE_PROFILE_REQUIRED")
    prompt = selected(root, args.input)
    plan = dict(provider=args.provider, binary=str(binary), profile=str(profile),
                input=args.input, timeout=args.timeout, nonce=uuid.uuid4().hex,
                requester=args.requester, require_quota=args.require_quota,
                capabilities=runners.capabilities(args.provider),
                **artifacts(root, binary, prompt),
                **identity(args.provider, binary, profile, args.require_quota))
    plan["created"] = int(time.time())
    return {"id": fingerprint(plan), "plan": plan, "status": "pending"}


def validate(root, plan, completed=False, offline=False, cancelled=None):
    if not completed and not offline:
        require(0 <= time.time() - plan["created"] < 3600, "EXPIRED")
    if offline:
        require(str(root) == plan["root"] and git(root, "rev-parse", "--verify", "HEAD") == plan["revision"]
                and digest(selected(root, plan["input"]).encode()) == plan["input_sha256"], "DRIFT")
        return
    binary, profile = Path(plan["binary"]), Path(plan["profile"])
    require(binary.resolve() == binary and binary.is_file() and profile.resolve() == profile
            and profile.is_dir() and profile.stat().st_uid == os.getuid()
            and not profile.stat().st_mode & 0o077, "DRIFT")
    prompt = selected(root, plan["input"])
    # Check the executable before even running the account probe.
    values = artifacts(root, binary, prompt)
    require(all(plan[k] == v for k, v in values.items()), "DRIFT")
    account = identity(plan["provider"], binary, profile, plan["require_quota"] and not completed,
                       cancelled)
    require(all(plan[k] == account[k] for k in ("principal", "version"))
            and plan["capabilities"] == runners.capabilities(plan["provider"]), "DRIFT")
    # Login discovery can race a checkout, an edit or a CLI update.
    require(selected(root, plan["input"]) == prompt and binary.resolve() == binary
            and profile.resolve() == profile and artifacts(root, binary, prompt) == values, "DRIFT")
    if not completed:
        require(0 <= time.time() - plan["created"] < 3600, "EXPIRED")
    return prompt, account["quota"]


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


def cancel_path(folder, obj):
    return folder / (obj["id"] + ".cancel")


def cancel(folder, args):
    # Do not wait for the execution lock and never send a signal to a saved PID.
    obj = load(folder, args.id)
    require(obj["status"] == "uncertain" and obj["phase"] in ("preflight", "execution")
            and obj["run_id"] == args.run_id, "NOT_RUNNING")
    try:
        fd = os.open(cancel_path(folder, obj), os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    except FileExistsError:
        pass
    else:
        os.close(fd)
    return {"status": "cancel_requested", "id": args.id, "run_id": args.run_id}


def accounting(usage):
    if not usage:
        return "unmeasured"
    return "measured" if {"input_tokens", "output_tokens"} <= usage.keys() else "partial"


def execute(root, folder):
    run_id = os.getenv("TH_RUN_ID", "")
    require(str(Path(os.getenv("TH_WORKSPACE_ROOT", "/")).resolve()) == str(root)
            and re.fullmatch(r"[0-9a-f-]{36}", run_id) and str(uuid.UUID(run_id)) == run_id,
            "SCHEDULE_REQUIRED")
    obj = approved(folder)
    if not obj:
        return {"status": "idle", "findings": 0, "coverage": "complete"}
    plan = obj["plan"]
    # Claim before external checks. An interrupted preflight must not leave
    # an approved job for a second tick. Cancellation uses this exact run ID.
    obj.update(status="uncertain", phase="preflight", run_id=run_id, claimed=int(time.time()))
    save(folder, obj)

    def cancelled():
        return os.path.lexists(cancel_path(folder, obj))

    try:
        require(not cancelled(), "RUNNER_CANCELLED")
        prompt, quota = validate(root, plan, cancelled=cancelled)
        require(not cancelled(), "RUNNER_CANCELLED")
    except Exception as exc:
        obj.update(status="blocked", ended=int(time.time()), cancellation_requested=cancelled(),
                   code=exc.code if isinstance(exc, runners.RunnerError) else "CHECK_FAILED")
        save(folder, obj)
        raise
    obj.update(phase="execution", started=int(time.time()),
               quota_at_start=quota, usage={}, accounting="unmeasured", exit_code=None)
    save(folder, obj)
    try:
        # A separate, empty repository keeps discovery away from the caller's
        # checkout. Never copy the project, a desktop login or prior context.
        with tempfile.TemporaryDirectory() as work:
            cwd = Path(work).resolve()
            require(root not in cwd.parents and Path(plan["profile"]) not in cwd.parents,
                    "UNSAFE_SCRATCH")
            git(cwd, "init", "--quiet", "--template=")
            require(not cancelled(), "RUNNER_CANCELLED")
            result = runners.run(plan["provider"], Path(plan["binary"]), Path(plan["profile"]),
                                 cwd, prompt, plan["timeout"], cancelled=cancelled)
        obj.update(phase="verification", usage=result["usage"], exit_code=0,
                   accounting=accounting(result["usage"]))
        save(folder, obj)
        require(not cancelled(), "RUNNER_CANCELLED")
        validate(root, plan, completed=True)
        require(len(json.dumps(result)) <= 1024 * 1024, "RUNNER_OUTPUT_LIMIT")
    except Exception as exc:
        obj["code"] = exc.code if isinstance(exc, runners.RunnerError) else "CHECK_FAILED"
        if isinstance(exc, runners.RunnerError) and obj["phase"] == "execution":
            obj.update(exit_code=exc.exit_code, usage=exc.usage, accounting=accounting(exc.usage))
        obj.update(phase="terminated" if obj["phase"] == "execution" else "verification",
                   ended=int(time.time()), cancellation_requested=cancelled())
        save(folder, obj)
        raise
    obj.update(status="completed", phase="verified", result=result,
               result_sha256=fingerprint(result), ended=int(time.time()))
    save(folder, obj)
    return {"id": obj["id"], "status": "completed", "run_id": run_id,
            "findings": 1, "coverage": "complete", "verification_required": True}


def review(root, folder, args):
    obj = load(folder, args.id)
    require(obj["plan"]["root"] == str(root), "DRIFT")
    if obj["status"] == "completed":
        validate(root, obj["plan"], offline=True)
        require(obj["result_sha256"] == fingerprint(obj["result"]) and obj["exit_code"] == 0,
                "DRIFT")
    if args.action == "inspect":
        return obj
    require(obj["status"] == "completed" and obj["run_id"] == args.run_id, "UNVERIFIED_RUN")
    plan = obj["plan"]
    result = {"id": args.id, "run_id": obj["run_id"], "revision": plan["revision"],
              "requester": plan["requester"], "provider": plan["provider"],
              "input_sha256": plan["input_sha256"], "result_sha256": obj["result_sha256"],
              "accounting": obj["accounting"], "usage": obj["usage"],
              "authorized": False, "verification_required": True}
    if args.action == "verify":
        require(args.revision == plan["revision"] and args.result_sha256 == obj["result_sha256"],
                "DRIFT")
        result.update(reviewer=args.reviewer, result=obj["result"], receipt_verified=True)
    return result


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
    return {k: v for k, v in obj.items() if k != "checksum"}


def process(args):
    if args.action == "probe":
        return probe(args)
    require(args.root, "WORKSPACE_REQUIRED")
    root = Path(args.root).resolve(strict=True)
    require(Path(git(root, "rev-parse", "--show-toplevel")) == root)
    private = ".local/independent-check/"
    require(git(root, "check-ignore", "--", private)
            and not git(root, "ls-files", "--", private), "PRIVATE_STATE_REQUIRED")
    folder = root / ".local" / "independent-check"
    for path in (folder.parent, folder):
        if args.action in ("prepare", "run"):
            path.mkdir(mode=0o700, exist_ok=True)
        else:
            require(path.exists(), "NOT_FOUND")
        require(path.is_dir() and not path.is_symlink() and path.stat().st_uid == os.getuid())
    require(not folder.stat().st_mode & 0o077)
    if args.action in ("inspect", "handoff", "verify"):
        return review(root, folder, args)
    if args.action == "cancel":
        return cancel(folder, args)
    with os.fdopen(os.open(folder / ".lock", os.O_CREAT | os.O_NOFOLLOW | os.O_RDWR, 0o600), "r+") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise runners.RunnerError("BUSY") from None
        return dispatch(root, folder, args)


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.exit(2, "Invalid arguments. See --help.\n")


def main(argv=None):
    parser = Parser(allow_abbrev=False)
    parser.add_argument("--root", default=os.getenv("TH_WORKSPACE_ROOT"))
    actions = parser.add_subparsers(dest="action", required=True)
    options = argparse.ArgumentParser(add_help=False)
    options.add_argument("--binary", required=True, type=Path)
    options.add_argument("--profile", required=True, type=Path)
    options.add_argument("--provider", choices=tuple(runners.ADAPTERS), required=True)
    options.add_argument("--require-quota", action="store_true",
                         help="Require verified available quota before execution")
    options.add_argument("--max-usd", help="Hard spend caps are unsupported and block the job")
    actions.add_parser("probe", parents=[options])
    create = actions.add_parser("prepare", parents=[options])
    create.add_argument("--requester", choices=DESKTOPS, default="operator")
    create.add_argument("--input", required=True)
    create.add_argument("--timeout", type=int, default=120)
    for name in ("approve", "decline", "inspect", "cancel", "handoff", "verify"):
        action = actions.add_parser(name)
        action.add_argument("--id", required=True)
        if name in ("cancel", "handoff", "verify"):
            action.add_argument("--run-id", required=True)
        if name == "verify":
            action.add_argument("--revision", required=True)
            action.add_argument("--result-sha256", required=True)
            action.add_argument("--reviewer", choices=DESKTOPS, required=True)
    actions.add_parser("run")
    try:
        report = process(parser.parse_args(argv))
        print(json.dumps(report))
        return int("error" in report)
    except runners.RunnerError as exc:
        print(json.dumps({"error": exc.code}))
    except (OSError, ValueError, RuntimeError, TypeError, KeyError, AttributeError, subprocess.SubprocessError):
        print(json.dumps({"error": "CHECK_FAILED"}))
    return 1


if __name__ == "__main__":
    sys.exit(main())
