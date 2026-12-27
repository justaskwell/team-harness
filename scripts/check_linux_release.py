"""Check a trusted Linux release in an offline, disposable x86-64 environment."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import re
import secrets
import stat
import subprocess
import sys
import tarfile
import tempfile

LOGIN = "LOGIN_REQUIRED"
STORAGE = "CREDENTIAL_STORE_UNAVAILABLE"
TARGET = "linux-x86_64"
MAX_BYTES = 64 * 1024 * 1024


class Inconclusive(Exception):
    """A failed check never authorizes login, credential changes or a release."""


def require(condition, reason):
    if not condition:
        raise Inconclusive(reason)


def hex_id(value, size):
    return type(value) is str and re.fullmatch(r"[0-9a-f]{%d}" % size, value) is not None


def require_target():
    require(platform.system() == "Linux" and platform.machine() == "x86_64", "wrong platform")
    require(os.geteuid() != 0, "use an unprivileged user")
    require({p.name for p in Path("/sys/class/net").iterdir()} == {"lo"}, "use an offline target")


def unpack(data, digest, version):
    """Read only the three regular release entries from the verified bytes."""
    require(hashlib.sha256(data).hexdigest() == digest, "wrong archive")
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version), "invalid version")
    expected = {"th": 0o755, "VERSION": 0o644, "skills/th/SKILL.md": 0o644}
    files = {}
    try:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
            for item in tar:
                require(item.isfile() and item.name not in files and expected.get(item.name) == item.mode
                        and 0 < item.size <= MAX_BYTES, "unexpected release entry")
                files[item.name] = tar.extractfile(item).read()
    except (tarfile.TarError, EOFError, OSError):
        raise Inconclusive("unreadable release archive") from None
    require(files.keys() == expected.keys(), "incomplete release")
    require(files["VERSION"].strip() == version.encode(), "version mismatch")
    guide = files["skills/th/SKILL.md"]
    declarations = re.findall(rb"^  cli-version: (.+)$", guide, re.M)
    require(declarations == [json.dumps(version).encode()], "Skill version mismatch")
    return files["th"]


def invoke(binary, home, *args):
    env = {"HOME": str(home), "TMPDIR": str(home), "TH_AUTO_UPDATE": "0",
           "LC_ALL": "C", "PATH": "/usr/bin:/bin"}
    child = subprocess.run([binary, *args], env=env, cwd=home, timeout=8,
                           stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    return child.returncode, child.stdout


def unique_fields(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "ambiguous reply")
    return result


def response(exit_code, raw):
    require(len(raw) <= 65536, "oversize check result")
    try:
        doc = json.loads(raw, object_pairs_hook=unique_fields)
    except (ValueError, RecursionError):
        raise Inconclusive("invalid reply") from None
    if exit_code == 4 and type(doc) is dict and doc.get("code") == "BAD_CONFIG":
        raise Inconclusive("fixture configuration rejected before credential inspection")
    require(exit_code == 3 and type(doc) is dict and doc.get("status") == "access_required"
            and doc.get("code") in (LOGIN, STORAGE), "unexpected response")
    return doc["code"]


def profiles(root, binary, run=invoke):
    team = dict(connection_id="release", server="https://test.invalid/th/", workspace_id="qa",
                account_id="sample", binding_id="binding", application_id="app", space="demo", role="viewer")
    outcomes = {}
    modes = [0o700, 0o755]
    if secrets.randbelow(2):
        modes.reverse()
    for mode in modes:
        name = "p-" + secrets.token_hex(4)
        require(name not in outcomes, "duplicate profile")
        home = root / name
        # A process launched separately from the release shell can inherit
        # a different umask. Vary only the directory under test.
        home.mkdir(mode=0o700)
        state = home / ".th"
        state.mkdir(mode=0o700)
        config = state / "config.json"
        with os.fdopen(os.open(config, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w") as f:
            json.dump({"teams": {"qa": team}}, f)
        directory = state / "credentials"
        directory.mkdir(mode=0o700)
        directory.chmod(mode)
        before = directory.lstat()
        require(before.st_uid == os.geteuid() and stat.S_IMODE(before.st_mode) == mode
                and not any(directory.iterdir()), "invalid fixture")
        result = response(*run(binary, home, "--json", "whoami", "--team", "qa"))
        after = directory.lstat()
        require(os.path.samestat(before, after) and before.st_mode == after.st_mode and
                after.st_uid == before.st_uid and not any(directory.iterdir()), "store changed")
        require(result == (LOGIN if mode == 0o700 else STORAGE), "unexpected permission decision")
        outcomes[name] = result
    return outcomes


def decide(receipt, request, version, digest, executable):
    """Return the label that reached the login prerequisite for this exact request."""
    require(type(receipt) is dict and set(receipt) == {
        "version", "request", "archive", "executable", "target", "run", "profiles"
    }, "invalid receipt")
    require(hex_id(request, 32) and receipt["request"] == request and hex_id(receipt["run"], 32)
            and receipt["version"] == version and receipt["target"] == TARGET
            and hex_id(digest, 64) and receipt["archive"] == digest
            and hex_id(executable, 64) and receipt["executable"] == executable,
            "different request or release")
    rows = receipt["profiles"]
    require(type(rows) is dict and len(rows) == 2
            and all(type(k) is str and re.fullmatch(r"p-[0-9a-f]{8}", k) for k in rows)
            and all(type(code) is str for code in rows.values())
            and set(rows.values()) == {LOGIN, STORAGE}, "ambiguous profiles")
    return next(name for name, value in rows.items() if value == LOGIN)


def bounded(path, limit):
    require(stat.S_ISREG(path.lstat().st_mode), "require a regular file")
    with path.open("rb") as f:
        data = f.read(limit + 1)
    require(len(data) <= limit, "input too large")
    return data


def verified_binary(args):
    require(hex_id(args.request, 32), "invalid request")
    return unpack(bounded(args.archive, MAX_BYTES), args.sha256, args.version)


def review(args):
    """Compare a receipt received through a trusted channel to a local release copy."""
    executable = hashlib.sha256(verified_binary(args)).hexdigest()
    try:
        receipt = json.loads(bounded(args.receipt, 4096), object_pairs_hook=unique_fields)
    except (ValueError, RecursionError):
        raise Inconclusive("invalid receipt") from None
    login = decide(receipt, args.request, args.version, args.sha256, executable)
    return dict(request=args.request, version=args.version, run=receipt["run"],
                login_required=login, storage_unavailable=next(k for k in receipt["profiles"] if k != login))


def collect(args):
    require_target()
    blob = verified_binary(args)
    with tempfile.TemporaryDirectory(prefix="th-release-") as tmp:
        root = Path(tmp).resolve()
        binary = root / "th"
        binary.write_bytes(blob)
        binary.chmod(0o700)
        require(invoke(binary, root, "--version") == (0, f"th {args.version}\n".encode()), "runtime mismatch")
        return dict(version=args.version, request=args.request, archive=args.sha256,
                    executable=hashlib.sha256(blob).hexdigest(), target=TARGET, run=secrets.token_hex(16),
                    profiles=profiles(root, binary))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument("--sha256", required=True, help="Digest from the independently verified release")
    parser.add_argument("--version", required=True)
    parser.add_argument("--request", required=True, help="Fresh 32-digit lowercase hexadecimal reference")
    parser.add_argument("--receipt", type=Path, help="Review a trusted receipt without running the program")
    args = parser.parse_args()
    try:
        receipt = review(args) if args.receipt else collect(args)
    except Inconclusive as error:
        print("Inconclusive:", error, file=sys.stderr)
        return 1
    except (OSError, subprocess.SubprocessError):
        print("Inconclusive: target or binary unavailable", file=sys.stderr)
        return 1
    print(json.dumps(receipt, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
