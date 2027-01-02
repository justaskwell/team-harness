"""Model adapters for a single reviewed text check. No automatic retry or fallback.

Adapters supply native probes, command lines and event parsers. The lifecycle
and the one-use authority live in job.py. Never forward raw account evidence,
child diagnostics, session identifiers or conversation events.
"""
import hashlib
import json
import os
import pwd
import sys
import re
import selectors
import signal
import subprocess
import time
from functools import partial
from pathlib import Path
from typing import Callable, NamedTuple


class RunnerError(Exception):
    """The stable code is the complete public diagnostic."""

    def __init__(self, code, *, exit_code=None):
        self.code = code
        self.exit_code = exit_code
        self.usage = {}
        super().__init__(code)


def _require(valid, code="RUNNER_PROTOCOL"):
    if not valid:
        raise RunnerError(code)


def _json(data):
    def unique(pairs):
        row = dict(pairs)
        _require(len(row) == len(pairs))
        return row

    try:
        value = json.loads(data, object_pairs_hook=unique)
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


class Adapter(NamedTuple):
    probe: Callable
    arguments: Callable
    receive: Callable
    home_key: str = ""
    quota: bool = False
    blocker: str = ""


def adapter(provider):
    _require(provider in ADAPTERS, "RUNNER_INPUT")
    return ADAPTERS[provider]


def capabilities(provider):
    selected = adapter(provider)
    return {"provider": provider, "attempts": 1, "tools": False,
            "permissions": "synthetic_text", "quota_probe": selected.quota,
            "hard_spend_cap": False, "execution_blocker": selected.blocker or None}


def _environment(selected, binary, profile):
    _require(binary.is_absolute() and profile.is_absolute() and profile.is_dir(),
             "RUNNER_INPUT")
    # Avoid ambient API keys, peer-session variables, proxy credentials,
    # user configuration overrides and search paths from another desktop.
    env = {"PATH": os.defpath, "HOME": str(profile), "LANG": "en_US.UTF-8",
           "NO_COLOR": "1", "GIT_TERMINAL_PROMPT": "0"}
    if selected.home_key:
        env[selected.home_key] = str(profile)
    if selected.home_key == "CLAUDE_CONFIG_DIR" and sys.platform == "darwin":
        # Security.framework locates the user's default Keychain through
        # HOME. The approved CLI profile must remain separate from that home.
        owner = pwd.getpwuid(os.getuid())
        home = Path(owner.pw_dir)
        _require(home.is_absolute(), "SEPARATE_PROFILE_REQUIRED")
        # Case-insensitive volumes can expose the same directory at different
        # resolved spellings. Compare the filesystem identity for both roots.
        _require(not profile.samefile(home), "SEPARATE_PROFILE_REQUIRED")
        try:
            _require(not profile.samefile(home / ".claude"), "SEPARATE_PROFILE_REQUIRED")
        except FileNotFoundError:
            # A separate profile can be the first Claude login on this Mac.
            _require(profile.is_dir(), "SEPARATE_PROFILE_REQUIRED")
        env.update(HOME=str(home), USER=owner.pw_name, LOGNAME=owner.pw_name)
    return env


def _remaining(deadline):
    seconds = deadline - time.monotonic()
    _require(seconds > 0, "RUNNER_TIMEOUT")
    return seconds


def _call(binary, args, env, cwd, deadline, stdin=b"", event=None, conversation=False,
          cancelled=None):
    """Bound all writes, reads, total output and shutdown. Never forward child logs."""
    # The th scheduler guards the entire inherited process group. A detached
    # process would survive an uncatchable stop of the outer task.
    own_group = not os.getenv("TH_RUN_ID")

    def interval():
        if cancelled:
            _require(not cancelled(), "RUNNER_CANCELLED")
            return min(0.2, _remaining(deadline))
        return _remaining(deadline)

    interval()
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
    failure = None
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
                for key, _ in selector.select(interval()):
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
        while True:
            try:
                return child.wait(timeout=interval()), bytes(output)
            except subprocess.TimeoutExpired:
                continue
    except (RunnerError, OSError) as exc:
        failure = exc if isinstance(exc, RunnerError) else RunnerError("RUNNER_FAILED")
        raise failure from None
    finally:
        try:
            if child.returncode is None:
                try:
                    if own_group:
                        os.killpg(child.pid, signal.SIGKILL)
                    else:
                        child.kill()
                except (ProcessLookupError, PermissionError):
                    # macOS can report EPERM for an exiting group. Reap the
                    # original child even then. Never signal its group again.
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
            if failure is not None:
                failure.exit_code = child.returncode
            child.stdin.close()
            child.stdout.close()


def _version(raw):
    match = re.fullmatch(r"(?:(?:agy|codex-cli|codex) (?:version )?)?v?(\d+(?:\.\d+){1,4}(?:-[a-zA-Z]+\.[0-9.]+)?)",
                         raw.strip(), re.IGNORECASE)
    return match[1] if match else "unknown"


def _codex_probe(call, profile, quota):
    # Matches the ChatGPT route used by th. Never ask for tokens or threads.
    messages = [
        {"id": 1, "method": "initialize", "params": {
            "clientInfo": {"name": "th", "title": "Team Harness", "version": "1"},
            "capabilities": {"experimentalApi": True}}},
        {"method": "initialized"},
        {"id": 2, "method": "account/read", "params": {"refreshToken": False}},
    ]
    if quota:
        messages.append({"id": 3, "method": "account/rateLimits/read"})
    expected = {m["id"] for m in messages if "id" in m}
    replies = {}

    def receive(message):
        if "id" not in message:
            _require(isinstance(message.get("method"), str) and message["method"]
                     and "result" not in message and "error" not in message)
            return False
        # Independent account and quota RPCs may finish in either order.
        key = message["id"]
        _require(type(key) is int and key in expected and key not in replies and "method" not in message
                 and "error" not in message and isinstance(message.get("result"), dict))
        replies[key] = message["result"]
        return replies.keys() == expected

    stdin = b"".join(json.dumps(m).encode() + b"\n" for m in messages)
    status, _ = call(["app-server", "--stdio"], stdin=stdin, event=receive, conversation=True)
    _require(status == 0, "RUNNER_FAILED")
    _require(replies.keys() == expected)
    hello, result = replies[1], replies[2]
    agent = hello.get("userAgent")
    version = _version(agent.split(" ", 1)[0].removeprefix("th/")) if isinstance(agent, str) else "unknown"
    account = result.get("account")
    authenticated = isinstance(account, dict) and account.get("type") == "chatgpt"
    principal = None
    route = result.get("workspaceRouting")
    if authenticated and isinstance(route, dict):
        principal = _identity([result.get("userId"), route.get("chatgptAccountId"), route.get("backendOrigin")])
    evidence = {"authenticated": authenticated, "principal": principal, "version": version, "usage": {}}
    if quota and principal:
        evidence["quota"] = _codex_quota(replies[3], route["chatgptAccountId"])
    return evidence


def _codex_quota(reply, account_id):
    # Window snapshots are neither reservations nor monetary ceilings.
    if "accountId" in reply:
        _require(reply["accountId"] == account_id, "QUOTA_ACCOUNT_MISMATCH")
    if "ordinaryUsageAllowed" in reply:
        _require(type(reply["ordinaryUsageAllowed"]) is bool, "QUOTA_UNAVAILABLE")
        _require(reply["ordinaryUsageAllowed"], "QUOTA_EXHAUSTED")
    by_id = reply.get("rateLimitsByLimitId")
    if by_id is not None:
        _require(isinstance(by_id, dict) and "codex" in by_id, "QUOTA_UNAVAILABLE")
        bucket = by_id["codex"]
    else:
        bucket = reply.get("rateLimits")
    _require(isinstance(bucket, dict) and bucket.get("limitId") == "codex",
             "QUOTA_UNAVAILABLE")
    # Reject a limit in either view of this same bucket. We cannot evaluate
    # account-specific limits without knowing their units and scope.
    for view in (bucket, reply.get("rateLimits")):
        if not isinstance(view, dict) or view.get("limitId") != "codex":
            continue
        _require(view.get("rateLimitReachedType") is None, "QUOTA_EXHAUSTED")
        if view.get("spendControlReached") is not None:
            _require(type(view["spendControlReached"]) is bool, "QUOTA_UNAVAILABLE")
            _require(not view["spendControlReached"], "QUOTA_EXHAUSTED")
        _require(view.get("individualLimit") is None, "QUOTA_UNAVAILABLE")
    windows = []
    for name in ("primary", "secondary"):
        window = bucket.get(name)
        if name == "secondary" and window is None:
            continue
        _require(isinstance(window, dict), "QUOTA_UNAVAILABLE")
        used, reset = window.get("usedPercent"), window.get("resetsAt")
        _require(type(used) in (float, int) and 0 <= used <= 100
                 and type(reset) is int and reset > time.time(), "QUOTA_UNAVAILABLE")
        _require(used < 100, "QUOTA_EXHAUSTED")
        windows.append({"window": name, "used_percent": used, "reset_at": reset})
    return windows


def _usage(data):
    if not isinstance(data, dict):
        return {}
    return {key: value for key, value in data.items()
            if key in {"input_tokens", "cached_input_tokens", "output_tokens", "total_tokens",
                       "reasoning_output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens",
                       "thinking_tokens", "cache_read_tokens"}
            and type(value) is int and 0 <= value < 2**63}


def _codex_event(row, result):
    kind = row.get("type")
    if kind == "thread.started":
        _require(not result["started"] and not result.get("thread"))
        result["thread"] = True
        return
    if kind == "turn.started":
        _require(not result["started"])
        result["started"] = True
        return
    if kind in ("error", "turn.failed"):
        result["usage"] = _usage(row.get("usage"))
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
            _require(result["text"] is None)
            result["text"] = item.get("text")
        return
    _require(kind == "turn.completed" and result["started"])
    result["usage"] = _usage(row.get("usage"))
    result["done"] = True


def _codex_args(timeout):
    args = ["--no-daemon", "--ask-for-approval", "never", "exec", "--json",
            "--sandbox", "read-only", "--web-search", "disabled", "--ephemeral",
            "--ignore-user-config", "--skip-git-repo-check", "--no-read-memories",
            "--no-subagents", "-c", "project_doc_max_bytes=0"]
    for feature in ("multi_agent_v2", "hooks", "plugins", "shell_tool", "unified_exec",
                    "shell_snapshot", "apps", "browser_use", "computer_use", "image_generation",
                    "view_image", "skill_mcp_dependency_install", "unbounded_connection_retries"):
        args.extend(["--disable", feature])
    return [*args, "-"]


def _cli_version(call):
    status, raw = call(["--version"])
    _require(status == 0, "RUNNER_FAILED")
    return _version(raw.decode("ascii", "replace").strip().removesuffix(" (Claude Code)"))


def _claude_probe(call, profile, quota):
    version = _cli_version(call)
    _require(re.fullmatch(r"2\.1\.\d+", version) and int(version.split(".")[-1]) >= 268,
             "RUNNER_VERSION")
    status, raw = call(["auth", "status", "--json"])
    _require(status in (0, 1), "RUNNER_FAILED")
    account = _json(raw)
    _require(account.get("loggedIn") is (status == 0))
    _require(account.get("configDirectory") == str(profile), "PROFILE_MISMATCH")
    principal = None
    if status == 0:
        # Never use ambient API keys, helpers or a third-party provider.
        _require(account.get("authMethod") == "claude.ai"
                 and account.get("apiProvider") == "firstParty", "AUTH_UNSUPPORTED")
        principal = _identity(["claude.ai", account.get("orgId"), account.get("email")])
    return {"authenticated": status == 0, "principal": principal, "version": version, "usage": {}}


def _claude_args(timeout):
    # --bare drops the stored login. Restricted mode and an empty tool set
    # keep it without inheriting project tools or opening permission prompts.
    return ["--restricted", "--safe-mode", "--print", "--max-turns", "1",
            "--input-format", "text", "--output-format", "stream-json", "--verbose",
            "--no-session-persistence", "--disable-slash-commands", "--tools", "",
            "--strict-mcp-config", "--disallowedTools", "mcp__*", "--permission-mode", "dontAsk"]


def _claude_event(row, result):
    kind = row.get("type")
    session = row.get("session_id")
    if kind == "system" and row.get("subtype") == "ui_invalidate":
        # Claude Code 2.1.358 can announce a render before init. Bind its
        # session without treating UI metadata as permission or a model turn.
        _require(not result["started"] and "render_session" not in result
                 and row.get("event") == "ui.render" and session
                 and row.keys() <= {"type", "subtype", "event", "session_id", "uuid", "written_at"}
                 and all(isinstance(value, str) for value in row.values()))
        result["render_session"] = session
        return
    if kind == "system" and row.get("subtype") == "init":
        _require(not result["started"] and isinstance(session, str) and session
                 and result.get("render_session", session) == session)
        _require(row.get("tools") == [] and row.get("mcp_servers") == []
                 and row.get("permissionMode") == "dontAsk", "RUNNER_PERMISSIONS")
        result.update(started=True, session=session)
        return
    _require(result["started"] and session == result["session"])
    if kind == "rate_limit_event":
        info = row.get("rate_limit_info")
        _require(isinstance(info, dict) and info.get("status") in ("allowed", "allowed_warning"),
                 "QUOTA_UNAVAILABLE")
        return
    if kind == "assistant":
        _require(not row.get("error") and row.get("parent_tool_use_id") is None, "RUNNER_FAILED")
        message = row.get("message")
        _require(isinstance(message, dict) and isinstance(message.get("content"), list))
        for item in message["content"]:
            _require(isinstance(item, dict) and item.get("type") in ("text", "thinking", "redacted_thinking"),
                     "RUNNER_TOOL_CALL")
        return
    _require(kind == "result", "RUNNER_TOOL_CALL")
    result["usage"] = _usage(row.get("usage"))
    _require(row.get("subtype") == "success" and row.get("is_error") is False
             and row.get("stop_reason") == "end_turn", "RUNNER_FAILED")
    _require(type(row.get("num_turns")) is int and row["num_turns"] == 1
             and not row.get("permission_denials") and not row.get("earlier_results"),
             "RUNNER_PERMISSIONS")
    result.update(text=row.get("result"), done=True)


def _agy_probe(call, profile, quota):
    version = _cli_version(call)
    status, _ = call(["login", "--status"])
    _require(status in (0, 1), "RUNNER_FAILED")
    # Login exit status and quota rows cannot pin a signed-in principal.
    evidence = {"authenticated": status == 0, "principal": None, "version": version, "usage": {}}
    if quota and status == 0:
        code, raw = call(["usage", "--json"])
        evidence["quota_response"] = "unavailable"
        if code == 0:
            try:
                value = json.loads(raw)
                if isinstance(value, (list, dict)) and value:
                    evidence["quota_response"] = "unverified"
            except (ValueError, RecursionError):
                pass
    return evidence


def _agy_args(timeout):
    return ["--no-server", "--mode", "plan", "--sandbox", "--disable-slash-commands",
            "--input-format", "text", "--output-format", "stream-json", "--print-timeout",
            str(timeout) + "s", "--log-file", os.devnull, "--print"]


def _agy_event(row, result):
    # Offline protocol checks only. The plan sandbox alone cannot disable all tools.
    kind = row.get("event")
    if kind == "init":
        init = row.get("init")
        _require(not result["started"] and isinstance(init, dict)
                 and isinstance(row.get("conversation_id"), str) and row["conversation_id"])
        _require(init.get("tools") == [] and init.get("permission_mode") == "request-review",
                 "RUNNER_PERMISSIONS")
        result.update(started=True, session=row["conversation_id"])
        return
    _require(kind in ("step_update", "result") and result["started"])
    item = row.get(kind)
    _require(isinstance(item, dict) and item.get("conversation_id") == result["session"])
    if kind == "step_update":
        _require(item.get("step_type") in ("user_input", "agent_response", "thinking", "checkpoint")
                 and not any(k in item for k in ("tool_info", "tool_name", "subagent_info")),
                 "RUNNER_TOOL_CALL")
        return
    result["usage"] = _usage(item.get("usage"))
    _require(item.get("status") == "SUCCESS" and not item.get("error")
             and type(item.get("num_turns")) is int and item["num_turns"] == 1, "RUNNER_FAILED")
    result.update(text=item.get("response"), done=True)


ADAPTERS = {
    "codex": Adapter(_codex_probe, _codex_args, _codex_event, "CODEX_HOME", quota=True),
    "claude": Adapter(_claude_probe, _claude_args, _claude_event, "CLAUDE_CONFIG_DIR"),
    "agy": Adapter(_agy_probe, _agy_args, _agy_event, blocker="IDENTITY_UNAVAILABLE"),
}


def probe(provider: str, binary: Path, profile: Path, quota=False, *, cancelled=None) -> dict:
    """Non-model identity checks. Quota reads require separate opt-in."""
    selected = adapter(provider)
    env = _environment(selected, binary, profile)
    call = partial(_call, binary, env=env, cwd=profile,
                   deadline=time.monotonic() + 20, cancelled=cancelled)
    return selected.probe(call, profile, quota)


def run(provider: str, binary: Path, profile: Path, work: Path, prompt: str, timeout: int,
        *, cancelled=None) -> dict:
    """After an external grant check, run one fresh turn in the caller's isolated directory."""
    selected = adapter(provider)
    _require(not selected.blocker, selected.blocker)
    _require(type(timeout) is int and 1 <= timeout <= 180 and work.is_absolute() and work.is_dir()
             and isinstance(prompt, str) and prompt.strip() and "\x00" not in prompt, "RUNNER_INPUT")
    env = _environment(selected, binary, profile)
    result = {"text": None, "usage": {}, "done": False, "started": False}

    def receive(message):
        _require(not result["done"])
        selected.receive(message, result)

    data = ("Answer using only this synthetic case. Do not use tools, inspect files, access the "
            "network, invoke other agents or execute commands.\n\n" + prompt + "\n").encode()
    status = None
    try:
        status, _ = _call(binary, selected.arguments(timeout), env, work, time.monotonic() + timeout,
                          data, receive, cancelled=cancelled)
        _require(status == 0, "RUNNER_FAILED")
        _require(result["done"] and isinstance(result["text"], str) and result["text"].strip())
    except RunnerError as exc:
        if status is not None:
            exc.exit_code = status
        exc.usage = result["usage"]
        raise
    return {"text": result["text"], "usage": result["usage"]}
