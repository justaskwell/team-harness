#!/usr/bin/env python3
"""User manager double. Own just one worker in a disposable home."""
import json
import os
from pathlib import Path
import plistlib
import shlex
import signal
import subprocess
import sys
import time

home = Path.home()
state = home / ".manager.json"
args = sys.argv[1:]
mac = args[0] != "--user"
if not mac:
    args = args[1:]
op = args[0]
if (home / "manager-unavailable").exists():
    sys.exit(1)
data = json.loads(state.read_text()) if state.is_file() else {}
pid = data.get("pid")
unit = home / ".config/systemd/user/io.teamharness.daemon.service"
if op == "print-disabled":
    sys.exit(0)
if op == "print":
    if args[1].count("/") == 1:
        sys.exit(0)
    if not pid:
        sys.exit(113)
    print("path =", data["path"])
    print("__daemon")
    print("pid =", pid)
elif op == "show":
    if not unit.exists():
        print("LoadState=not-found")
    else:
        print("LoadState=loaded")
        print("UnitFileState=" + ("enabled" if data.get("enabled") else "disabled"))
        print("ActiveState=" + ("active" if pid else "inactive"))
        print("MainPID=" + str(pid or 0))
        print("FragmentPath=" + str(unit))
        print("ExecStart=" + unit.read_text().split("ExecStart=")[1].splitlines()[0])
elif op in ("bootstrap", "start", "kickstart"):
    assert not pid
    if (home / "fail-start").exists():
        sys.exit(1)
    if mac:
        data["path"] = args[-1]
        cmd = plistlib.loads(Path(data["path"]).read_bytes())["ProgramArguments"]
    else:
        cmd = shlex.split(unit.read_text().split("ExecStart=")[1].splitlines()[0])
    assert cmd[1:] == ["__daemon"]
    child = subprocess.Popen(cmd, cwd=home, start_new_session=True, stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    data["pid"] = child.pid
elif op in ("bootout", "stop"):
    if pid:
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
    data.pop("pid", None)
elif op in ("enable", "disable"):
    data["enabled"] = op == "enable"
elif op not in ("daemon-reload", "reset-failed"):
    raise AssertionError(args)
if op not in ("print", "show"):
    new = state.with_name(".manager.tmp")
    new.write_text(json.dumps(data))
    new.replace(state)
