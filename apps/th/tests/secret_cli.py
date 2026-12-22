"""Exercise private entry and real process handoff in a disposable loopback team."""
import errno
import json
import os
from pathlib import Path
import pty
import select
import signal
import subprocess
import sys
import termios
import time

import schema_check

CLI = sys.argv[1]
MARKER = b"synthetic-cli-value-319"
PROMPT = b"[y/N] "
HIDDEN = b"(hidden, Enter to finish): "


def invoke(*args, data=b"", code=0, env=None, cwd=None):
    result = subprocess.run(
        [CLI, *args], input=data, env=env, cwd=cwd, capture_output=True, timeout=12,
    )
    assert MARKER not in result.stdout + result.stderr
    assert result.returncode == code, (args[0], result.returncode)
    return result


def machine(*args, **options):
    result = invoke("--json", *args, **options)
    assert not result.stderr
    response = json.loads(result.stdout)
    if result.returncode == 0:
        schema_check.check(args, response["data"])
    return response


def terminal(*args, replies=(), code=0, redirect="", env=None):
    # Give the child its own controlling terminal, including /dev/tty.
    master, slave = pty.openpty()
    attach = """
import fcntl, subprocess, sys, termios
fcntl.ioctl(0, termios.TIOCSCTTY, 0)
before = termios.tcgetattr(0)
streams = {sys.argv[1]: subprocess.PIPE} if sys.argv[1] else {}
result = subprocess.run(sys.argv[2:], timeout=10, **streams)
assert not result.stdout
assert termios.tcgetattr(0) == before
sys.exit(result.returncode)
"""
    child = subprocess.Popen([sys.executable, "-c", attach, redirect, CLI, *args],
                             stdin=slave, stdout=slave, stderr=slave, start_new_session=True, env=env)
    pending = list(replies)
    text = bytearray()
    deadline = time.monotonic() + 12
    try:
        while time.monotonic() < deadline:
            if not select.select([master], [], [], 0.05)[0]:
                if child.poll() is not None:
                    break
                continue
            try:
                chunk = os.read(master, 8192)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                break
            if not chunk:
                break
            text.extend(chunk)
            if pending and text.endswith(pending[0][0]):
                cue, reply = pending.pop(0)
                if cue == HIDDEN:
                    assert not (termios.tcgetattr(slave)[3] & termios.ECHO)
                os.write(master, reply() if callable(reply) else reply)
        assert child.wait(timeout=1) == code and not pending, (args[0], child.returncode)
        return bytes(text)
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=2)
        os.close(slave)
        os.close(master)


def private_entry():
    key = "CLI_HIDDEN"
    before = machine("secret", "list")["data"]["revision"]
    assert b"No team variables" in terminal("secret", "list", "--show")
    for replies in [
        [(HIDDEN, MARKER + b"\x03")],
        [(HIDDEN, MARKER + b"\ry\r"), (PROMPT, b"n\r")],
    ]:
        cancelled = terminal("secret", "set", key, replies=replies, code=2)
        assert MARKER not in cancelled and b"CANCELLED" in cancelled
        assert machine("secret", "list")["data"]["revision"] == before
    saved = terminal("secret", "set", key, replies=[(HIDDEN, MARKER + b"\r"), (PROMPT, b"y\r")])
    assert MARKER not in saved and b"demo" in saved and b"Editors" in saved
    names = terminal("secret", "list")
    assert key.encode() in names and MARKER not in names and PROMPT not in names
    assert terminal("secret", "get", key).splitlines() == [MARKER]
    missing = terminal("secret", "get", "CLI_MISSING", code=2)
    assert b"SECRET_NOT_FOUND" in missing and PROMPT not in missing and MARKER not in missing
    for args in [("secret", "get", key), ("secret", "list", "--show")]:
        assert machine(*args, code=2)["code"] == "PRIVATE_TERMINAL_REQUIRED"
        assert b"PRIVATE_TERMINAL_REQUIRED" in invoke(*args, code=2).stderr
        for flag in ["--json", "--non-interactive"]:
            denied = terminal(*args, flag, code=2)
            assert b"PRIVATE_TERMINAL_REQUIRED" in denied and MARKER not in denied
        for stream in ["stdin", "stdout"]:
            denied = terminal(*args, redirect=stream, code=2)
            assert b"PRIVATE_TERMINAL_REQUIRED" in denied and MARKER not in denied
    assert b"PIPE_REQUIRED" in terminal("secret", "set", key, "--apply", "--stdin", code=2)
    assert b"CANCELLED" in terminal("secret", "delete", key, replies=[(PROMPT, b"n\r")], code=2)
    assert machine("secret", "list")["data"]["names"] == [key]


def new_session():
    # Keep the account and revision unchanged while invalidating its old grant.
    machine("logout", "--team", "demo", code=6)
    login = machine("login", os.environ["TH_TEST_CELL_API"] + "/service/")
    assert login["data"]["secrets"]["status"] == "ready"
    return b"y\r"


def pending_prompts():
    before = machine("secret", "list")["data"]["revision"]
    for op in ["set", "delete"]:
        replies = [(HIDDEN, MARKER + b"\r")] if op == "set" else []
        rejected = terminal("secret", op, "CLI_HIDDEN", replies=[*replies, (PROMPT, new_session)], code=4)
        assert b"TEAM_MISMATCH" in rejected and MARKER not in rejected
        assert machine("secret", "list")["data"]["revision"] == before


def existing_process():
    reader = """
import os, sys
print("ready", flush=True)
assert os.environb[b"CLI_HIDDEN"] == sys.stdin.buffer.read()
"""
    args = [CLI, "run", "--", sys.executable, "-c", reader]
    child = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE)
    try:
        assert select.select([child.stdout], [], [], 8)[0]
        assert child.stdout.readline() == b"ready\n"
        rotated = MARKER + b"-updated"
        machine("secret", "set", "CLI_HIDDEN", "--stdin", "--apply", data=rotated)
        invoke(*args[1:], data=rotated)
        assert child.communicate(MARKER, timeout=5) == (b"", b"")
        assert child.returncode == 0
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=2)


def direct_launch():
    value = MARKER + "  '雪' = $HOME \"😀\"\nsecond\tline\n".encode()
    machine("secret", "set", "CLI_TEXT", "--stdin", "--apply", data=value)
    machine("secret", "set", "CLI_EMPTY", "--stdin", "--apply")
    revision = machine("secret", "list")["data"]["revision"]
    env = dict(os.environ, CLI_TEXT="parent", CLI_EMPTY="parent", UNRELATED="ordinary",
               TH_SECRETS_KEK="synthetic-unrelated-configuration")
    shown = terminal("secret", "list", "--show", env=env)
    assert b"demo" in shown and PROMPT not in shown and b"Viewer access" not in shown
    assert shown.splitlines()[1:] == [
        b"CLI_EMPTY=", b"CLI_HIDDEN=" + MARKER + b"-updated",
        b"CLI_TEXT=" + value.replace(b"\n", b"\\n").replace(b"\t", b"\\t"),
    ]
    assert terminal("secret", "get", "CLI_TEXT", env=env).replace(b"\r\n", b"\n") == value + b"\n"
    assert machine("secret", "list")["data"]["revision"] == revision
    for invalid in [b"\0", b"\xff", b"x" * 32769]:
        reply = machine("secret", "set", "CLI_TEXT", "--stdin", "--apply", data=invalid, code=2)
        assert reply["code"] == "INVALID_SECRET_VALUE"
    for name in ["PATH", "TH_OTHER", "LD_PRELOAD", "NO-HYPHEN", "CLI_TEXT=" + MARKER.decode()]:
        reply = machine("secret", "set", name, "--stdin", "--apply", data=value, code=2)
        assert reply["code"] == "INVALID_SECRET_NAME"
    preview = machine("run", "--dry-run", "--", "touch", "launched", env=env)["data"]
    assert preview["started"] is False and not Path("launched").exists()
    assert preview["team"] == "demo" and preview["revision"] == revision
    assert preview["names"] == ["CLI_EMPTY", "CLI_HIDDEN", "CLI_TEXT"]
    assert preview["collisions"] == ["CLI_EMPTY", "CLI_TEXT"]
    assert "restored" not in preview
    for override in ["parent", ""]:
        inherited = dict(env, CLI_TEXT=override)
        probe = 'test "$CLI_EMPTY" = parent && test "${CLI_TEXT+exists}" = exists && test "$CLI_TEXT" = "$1" && test -n "$CLI_HIDDEN"'
        invoke("run", "--", "/bin/sh", "-c", probe, "probe", override, env=inherited)
        machine("run", "--", "/bin/sh", "-c", probe, "probe", override, env=inherited)
    assert machine("status", "--for", "run")["data"]["prerequisites_met"]
    child = r"""
import os, subprocess, sys
assert os.getcwd().endswith("/child-dir")
assert sys.argv[1:5] == ["a b", "--json", "$CLI_TEXT", "--dry-run"]
assert os.fsencode(sys.argv[5]) == b"\xff"
assert os.environ["CLI_EMPTY"] == ""
assert os.environ["UNRELATED"] == "ordinary"
assert not {"TH_TEST_SESSION", "TH_TEST_SECRETS_KEY", "TH_SECRETS_KEK"} & os.environ.keys()
assert os.environb[b"CLI_TEXT"] == sys.stdin.buffer.read()
assert subprocess.check_output(["/bin/sh", "-c", 'printf %s "$CLI_TEXT"']) == os.environb[b"CLI_TEXT"]
print("ok")
print("stderr", file=sys.stderr)
sys.exit(17)
"""
    Path("child-dir").mkdir()
    result = invoke("--workspace", str(Path.cwd()), "run", "--", sys.executable, "-c", child,
                    "a b", "--json", "$CLI_TEXT", "--dry-run", b"\xff", data=value,
                    code=17, env={k: v for k,v in env.items() if k not in ("CLI_EMPTY", "CLI_TEXT")},
                    cwd="child-dir")
    assert result.stdout == b"ok\n" and result.stderr == b"stderr\n"
    assert env["CLI_TEXT"] == "parent" and "CLI_HIDDEN" not in os.environ
    assert b"CONFIRMATION_REQUIRED" in invoke("secret", "delete", "CLI_TEXT", code=2).stderr
    assert b"attached" in terminal("run", "--", "/bin/sh", "-c",
                                   "test -t 0 && test -t 1 && echo attached")
    invoke("run", "--", "/bin/sh", "-c", "kill -TERM $$", code=-signal.SIGTERM)
    emit = 'printf %s "$CLI_TEXT"; printf %s "$CLI_HIDDEN" >&2'
    ok = machine("run", "--", "/bin/sh", "-c", emit)
    assert ok["data"]["exit_code"] == 0 and ok["data"]["started"]
    failed = machine("run", "--", "/bin/sh", "-c", emit + "; exit 3", code=3)
    assert failed["code"] == "PROGRAM_FAILED" and failed["status"] == "error"
    assert failed["data"]["exit_code"] == 3 and failed["data"]["started"]
    missing = machine("run", "--", "./no-such-file", code=127)
    assert missing["code"] == "PROGRAM_NOT_FOUND" and missing["data"]["started"] is False, (
        missing.get("code"), missing["data"].get("started"))
    exited = machine("run", "--", "/bin/sh", "-c", "exit 127", code=127)
    assert exited["code"] == "PROGRAM_FAILED" and exited["data"]["started"]
    assert exited["data"]["exit_code"] == 127
    nested = machine("run", "--", "touch", "launched", code=4,
                     env=dict(env, TH_SECRETS_CONTEXT="other-team"))
    assert nested["code"] == "SECRETS_CONTEXT_MISMATCH" and "fresh terminal" in nested["message"]
    assert not Path("launched").exists()
    deletion = machine("secret", "delete", "CLI_TEXT", "--apply", env=env)["data"]
    assert deletion["shell_collision"]
    preview = machine("run", "--dry-run", "--", "true", env=env)["data"]
    assert preview["collisions"] == ["CLI_EMPTY"] and "restored" not in preview
    invoke("run", "--", "/bin/sh", "-c", 'test "$CLI_TEXT" = parent', env=env)


def executable_formats():
    tool = Path("cli-plain-probe")
    tool.write_text("touch plain-started\n")
    tool.chmod(0o700)
    env = dict(os.environ, PATH=f".:{os.environ['PATH']}")
    for path in ["./cli-plain-probe", "cli-plain-probe"]:
        result = invoke("run", "--", path, env=env, code=126)
        assert b"PROGRAM_NOT_EXECUTABLE" in result.stderr
        denied = machine("run", "--", path, env=env, code=126)
        assert denied["code"] == "PROGRAM_NOT_EXECUTABLE" and not denied["data"]["started"]
        assert not Path("plain-started").exists()
    tool.write_text('#!/bin/sh\ntest -n "$CLI_HIDDEN" && echo recognized\n')
    assert invoke("run", "--", tool.name, env=env).stdout == b"recognized\n"
    assert machine("run", "--", tool.name, env=env)["data"]["exit_code"] == 0


def interrupted_group():
    # The group leader observes TERM. Its child deliberately ignores it.
    script = """
import os, signal, subprocess, sys, time
from pathlib import Path
def record(*args):
    Path("forwarded").touch()
signal.signal(signal.SIGTERM, record)
subprocess.Popen([sys.executable, "-c", '''
import os, signal, time
from pathlib import Path
signal.signal(signal.SIGTERM, signal.SIG_IGN)
Path("group").write_text(str(os.getpgrp()))
time.sleep(6)
Path("survived").touch()
'''])
time.sleep(6)
"""
    child = subprocess.Popen([CLI, "--json", "run", "--", sys.executable, "-c", script],
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        deadline = time.monotonic() + 5
        group = Path("group")
        while time.monotonic() < deadline and not (group.exists() and group.stat().st_size):
            time.sleep(0.01)
        assert int(group.read_text()) != os.getpgrp()
        child.terminate()
        out, err = child.communicate(timeout=4)
        assert MARKER not in out + err and not err
        result = json.loads(out)
        assert result["code"] == "PROGRAM_INTERRUPTED" and child.returncode == 143
        assert result["data"]["started"] and result["data"]["signal"] == signal.SIGTERM
        assert not result["data"]["cleanup_incomplete"]
        assert Path("forwarded").exists() and not Path("survived").exists()
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=2)


def launch_limit():
    # Keep the caller just under ARG_MAX, then give the child an extra
    # entry large enough to exceed the OS limit. No shell-only fallback.
    budget = os.sysconf("SC_ARG_MAX")
    if not 256 * 1024 <= budget <= 8 * 1024 * 1024:
        return
    machine("secret", "set", "CLI_PADDING", "--stdin", "--apply", data=b"x" * 32768)
    env = dict(os.environ)
    for i, left in enumerate(range(budget - 16384, 0, -32768)):
        env[f"FILLER_{i}"] = "z" * min(left, 32768)
    failed = machine("run", "--", "touch", "launched", env=env, code=126)
    assert failed["code"] == "LAUNCH_TOO_LARGE" and failed["data"]["started"] is False
    assert not Path("launched").exists()


if __name__ == "__main__":
    assert os.environ["TH_TEST_CELL_API"].startswith("http://127.0.0.1:")
    private_entry()
    pending_prompts()
    existing_process()
    direct_launch()
    executable_formats()
    interrupted_group()
    launch_limit()
