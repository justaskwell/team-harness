"""Model adapters for a single reviewed text check. No automatic retry or fallback.

Only synthetic inputs belong here. The caller must verify the principal and
grant before run(). Only the Codex adapter currently identifies a principal.
The agy stream parser has fixture coverage only. Tool events invalidate a result.
Event checks cannot prove a tool was blocked before the CLI reported it.
"""
import hashlib
import json
import os
import re
import selectors
import signal
import subprocess
import time
from pathlib import Path


class RunnerError(Exception):
    """The stable code is the complete public diagnostic."""

    def __init__(self, code):
        self.code = code
        super().__init__(code)


def _require(valid, code="RUNNER_PROTOCOL"):
    if not valid:
        raise RunnerError(code)


def _json(data):
    try:
        value = json.loads(data)
    except (ValueError, RecursionError):
        raise RunnerError("RUNNER_PROTOCOL") from None
    _require(isinstance(value, dict))
    return value


def _identity(parts):
    if not all(isinstance(v, str) and v.strip() for v in parts):
        return None
    try:
        data = json.dumps(parts, ensure_ascii=False, separators=(",", ":")).encode()
    except UnicodeEncodeError:
        return None
    return hashlib.sha256(data).hexdigest()


def _environment(provider, binary, profile):
    _require(provider in ("agy", "codex") and binary.is_absolute()
             and profile.is_absolute() and profile.is_dir(), "RUNNER_INPUT")
    # Avoid ambient API keys, peer-session variables, proxy credentials,
    # user configuration overrides and search paths from another desktop.
    env = {"PATH": os.defpath, "HOME": str(profile), "LANG": "en_US.UTF-8",
           "NO_COLOR": "1", "GIT_TERMINAL_PROMPT": "0"}
    if provider == "codex":
        env["CODEX_HOME"] = str(profile)
    return env


def _remaining(deadline):
    seconds = deadline - time.monotonic()
    _require(seconds > 0, "RUNNER_TIMEOUT")
    return seconds


def _call(binary, args, env, cwd, deadline, stdin=b"", event=None, conversation=False):
    """Bound all writes, reads, total output and shutdown. Never forward child logs."""
    # The th scheduler guards the entire inherited process group. A detached
    # process would survive an uncatchable stop of the outer task.
    own_group = not os.getenv("TH_RUN_ID")
    _remaining(deadline)
    try:
        child = subprocess.Popen(
            [str(binary), *args], cwd=cwd, env=env, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            start_new_session=own_group, bufsize=0,
        )
    except OSError:
        raise RunnerError("RUNNER_UNAVAILABLE") from None
    output = bytearray()
    size = 0
    try:
        with selectors.DefaultSelector() as selector:
            os.set_blocking(child.stdin.fileno(), False)
            os.set_blocking(child.stdout.fileno(), False)
            selector.register(child.stdout, selectors.EVENT_READ)
            if stdin:
                selector.register(child.stdin, selectors.EVENT_WRITE)
            else:
                child.stdin.close()
            while selector.get_map():
                for key, _ in selector.select(_remaining(deadline)):
                    if key.fileobj is child.stdin:
                        sent = os.write(key.fd, stdin[:4096])
                        stdin = stdin[sent:]
                        if not stdin:
                            selector.unregister(child.stdin)
                            if not conversation:
                                child.stdin.close()
                        continue
                    block = os.read(key.fd, 16384)
                    if not block:
                        selector.unregister(child.stdout)
                        if event and output.strip():
                            event(_json(output))
                        continue
                    size += len(block)
                    _require(size <= 1024 * 1024, "RUNNER_OUTPUT_LIMIT")
                    output.extend(block)
                    if event:
                        while b"\n" in output:
                            line, _, output = output.partition(b"\n")
                            if line.strip():
                                finished = event(_json(line))
                                if conversation and finished:
                                    child.stdin.close()
        return child.wait(timeout=_remaining(deadline)), bytes(output)
    except subprocess.TimeoutExpired:
        raise RunnerError("RUNNER_TIMEOUT") from None
    except OSError:
        raise RunnerError("RUNNER_FAILED") from None
    finally:
        try:
            if child.returncode is None:
                try:
                    if own_group:
                        os.killpg(child.pid, signal.SIGKILL)
                    else:
                        child.kill()
                except (ProcessLookupError, PermissionError):
                    # On macOS an exiting process group can return EPERM.
                    # Reap the original child without signalling the group again.
                    if own_group and child.poll() is None:
                        try:
                            child.kill()
                        except (ProcessLookupError, PermissionError):
                            pass
                try:
                    child.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    raise RunnerError("RUNNER_FAILED") from None
        finally:
            child.stdin.close()
            child.stdout.close()


def _version(raw):
    match = re.fullmatch(r"(?:(?:agy|codex-cli|codex) (?:version )?)?v?(\d+(?:\.\d+){1,4}(?:-[a-zA-Z]+\.[0-9.]+)?)",
                         raw.strip(), re.IGNORECASE)
    return match[1] if match else "unknown"


def _codex_probe(binary, env, profile, deadline):
    # Matches the ChatGPT route used by th. Never ask for tokens or threads.
    messages = [
        {"id": 1, "method": "initialize", "params": {
            "clientInfo": {"name": "th", "title": "Team Harness", "version": "1"},
            "capabilities": {"experimentalApi": True}}},
        {"method": "initialized"},
        {"id": 2, "method": "account/read", "params": {"refreshToken": False}},
    ]
    replies = []

    def receive(message):
        if "id" not in message:
            _require(isinstance(message.get("method"), str))
            return False
        _require(message.get("id") == len(replies) + 1 and "method" not in message
                 and "error" not in message and isinstance(message.get("result"), dict))
        replies.append(message["result"])
        return len(replies) == 2

    stdin = b"".join(json.dumps(m).encode() + b"\n" for m in messages)
    status, _ = _call(binary, ["app-server", "--stdio"], env, profile, deadline,
                      stdin, receive, conversation=True)
    _require(status == 0 and len(replies) == 2, "RUNNER_FAILED")
    hello, result = replies
    agent = hello.get("userAgent")
    version = _version(agent.split(" ", 1)[0].removeprefix("th/")) if isinstance(agent, str) else "unknown"
    account = result.get("account")
    authenticated = isinstance(account, dict) and account.get("type") == "chatgpt"
    principal = None
    route = result.get("workspaceRouting")
    if authenticated and isinstance(route, dict):
        principal = _identity([result.get("userId"), route.get("chatgptAccountId"), route.get("backendOrigin")])
    return {"authenticated": authenticated, "principal": principal, "version": version, "usage": {}}


def _usage(data):
    if not isinstance(data, dict):
        return {}
    return {key: value for key, value in data.items()
            if key in {"input_tokens", "cached_input_tokens", "output_tokens", "total_tokens",
                       "reasoning_output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"}
            and type(value) is int and 0 <= value < 2**63}


def _codex_event(row, result):
    kind = row.get("type")
    if kind == "thread.started":
        _require(not result["started"])
        return
    if kind == "turn.started":
        _require(not result["started"])
        result["started"] = True
        return
    if kind in ("error", "turn.failed"):
        raise RunnerError("RUNNER_FAILED")
    if kind in ("item.started", "item.updated", "item.completed"):
        item = row.get("item")
        # Some CLI builds encode a startup warning as a completed error
        # item before the turn. It contributes neither output nor authority.
        if (not result["started"] and kind == "item.completed" and isinstance(item, dict)
                and item.get("type") == "error" and item.get("severity") == "warning"):
            return
        _require(result["started"] and isinstance(item, dict))
        _require(item.get("type") in ("reasoning", "agent_message"), "RUNNER_TOOL_CALL")
        if (kind == "item.completed" and item["type"] == "agent_message"
                and item.get("phase") in (None, "final_answer")):
            result["text"] = item.get("text")
        return
    _require(kind == "turn.completed" and result["started"])
    result["usage"] = _usage(row.get("usage"))
    result["done"] = True


def _agy_probe(binary, env, profile, deadline):
    exit_code, raw = _call(binary, ["--version"], env, profile, deadline)
    version = _version(raw.decode("ascii", "replace")) if exit_code == 0 else "unknown"
    status, _ = _call(binary, ["login", "--status"], env, profile, deadline)
    _require(status in (0, 1), "RUNNER_FAILED")
    # Signed-in status alone supplies neither the account nor billing evidence.
    return {"authenticated": status == 0, "principal": None, "version": version, "usage": {}}


def _agy_args(timeout):
    return ["--no-server", "--mode", "plan", "--sandbox", "--disable-slash-commands",
            "--input-format", "text", "--output-format", "stream-json", "--print-timeout",
            str(timeout) + "s", "--log-file", os.devnull, "--print"]


def _agy_event(row, result):
    kind = row.get("type")
    if kind == "system" and row.get("subtype") == "init":
        _require(not result["started"])
        result["started"] = True
        return
    if kind == "assistant":
        message = row.get("message")
        _require(isinstance(message, dict) and isinstance(message.get("content"), list))
        for item in message["content"]:
            _require(isinstance(item, dict) and item.get("type") in ("text", "thinking"),
                     "RUNNER_TOOL_CALL")
        return
    _require(kind == "result", "RUNNER_TOOL_CALL")
    _require(result["started"])
    _require(row.get("subtype") == "success" and not row.get("is_error"), "RUNNER_FAILED")
    result.update(text=row.get("result"), usage=_usage(row.get("usage")), done=True)



def probe(provider: str, binary: Path, profile: Path) -> dict:
    """Return only positive identity evidence and allowlisted usage numbers."""
    env = _environment(provider, binary, profile)
    deadline = time.monotonic() + 20
    if provider == "codex":
        return _codex_probe(binary, env, profile, deadline)
    return _agy_probe(binary, env, profile, deadline)


def run(provider: str, binary: Path, profile: Path, work: Path, prompt: str, timeout: int) -> dict:
    """After an external grant check, run one fresh turn in the caller's isolated directory."""
    _require(type(timeout) is int and timeout > 0 and work.is_absolute() and work.is_dir()
             and isinstance(prompt, str) and prompt.strip() and "\x00" not in prompt, "RUNNER_INPUT")
    env = _environment(provider, binary, profile)
    deadline = time.monotonic() + timeout
    if provider == "codex":
        args = ["--no-daemon", "--ask-for-approval", "never", "exec", "--json",
                "--sandbox", "read-only", "--web-search", "disabled", "--ephemeral",
                "--ignore-user-config", "--skip-git-repo-check", "--no-read-memories",
                "--no-subagents", "-c", "project_doc_max_bytes=0"]
        for feature in ("multi_agent_v2", "hooks", "plugins", "shell_tool", "unified_exec",
                        "shell_snapshot", "apps", "browser_use", "computer_use", "image_generation",
                        "view_image", "skill_mcp_dependency_install", "unbounded_connection_retries"):
            args.extend(["--disable", feature])
        args.append("-")
        parser = _codex_event
    else:
        args = _agy_args(timeout)
        parser = _agy_event

    result = {"text": None, "usage": {}, "done": False, "started": False}

    def receive(message):
        _require(not result["done"])
        parser(message, result)

    data = ("Answer using only this synthetic case. Do not use tools, inspect files, access the "
            "network, invoke other agents or execute commands.\n\n" + prompt + "\n").encode()
    status, _ = _call(binary, args, env, work, deadline, data, receive)
    _require(status == 0, "RUNNER_FAILED")
    _require(result["done"] and isinstance(result["text"], str) and result["text"].strip())
    return {"text": result["text"], "usage": result["usage"]}
