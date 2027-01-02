"""Offline checks. Each executable is a disposable Python fixture."""
import hashlib
import json
import os
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import runners


class Runners(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.binary = self.root / "client"
        self.work = self.root / "work"
        self.profile = self.root / "profile"
        self.work.mkdir()
        self.profile.mkdir()
        self.env = patch.dict(os.environ, {
            "CODEX_THREAD_ID": "ambient-thread", "ANTIGRAVITY_PROJECT_ID": "ambient-project",
            "OPENAI_API_KEY": "not-a-key", "GOOGLE_API_KEY": "not-a-key",
        }, clear=True)
        self.env.start()
        self.addCleanup(self.env.stop)

    def fixture(self, source):
        self.binary.write_text(
            "#!" + sys.executable + " -I\n"
            "import json, os, sys, time\n"
            "from pathlib import Path\n"
            "args = sys.argv[1:]\n"
            "for key in ('CODEX_THREAD_ID', 'ANTIGRAVITY_PROJECT_ID', 'OPENAI_API_KEY', 'GOOGLE_API_KEY'):\n"
            "    assert key not in os.environ\n"
            "assert 'private-prompt' not in ' '.join(args)\n"
            "assert Path(os.environ.get('CLAUDE_CONFIG_DIR', os.environ['HOME'])).name == 'profile'\n"
            "def emit(row): print(json.dumps(row), flush=True)\n"
            + textwrap.dedent(source)
        )
        self.binary.chmod(0o700)

    def run_case(self, provider="codex", timeout=5):
        return runners.run(provider, self.binary, self.profile, self.work, "private-prompt", timeout)

    def reject(self, code, provider="codex", timeout=5):
        with self.assertRaises(runners.RunnerError) as caught:
            self.run_case(provider, timeout)
        self.assertEqual(caught.exception.code, code)
        self.assertEqual(str(caught.exception), code)

    def test_codex_account_requires_complete_route_and_never_exposes_raw_identity(self):
        self.fixture("""
            assert args == ['app-server', '--stdio']
            assert os.environ['HOME'] == os.environ['CODEX_HOME']
            assert json.loads(input())['method'] == 'initialize'
            emit({'id': 1, 'result': {'userAgent': 'th/0.180.0-alpha.5.1 (fixture)'}})
            assert json.loads(input())['method'] == 'initialized'
            assert json.loads(input()) == {'id': 2, 'method': 'account/read', 'params': {'refreshToken': False}}
            emit({'id': 2, 'result': json.loads(Path('account').read_text())})
            assert not sys.stdin.read()
        """)
        route = {"chatgptAccountId": "protected-account", "backendOrigin": "https://example.org"}
        account = {"userId": "protected-user", "account": {"type": "chatgpt"}, "workspaceRouting": route}

        def probe():
            (self.profile / "account").write_text(json.dumps(account))
            return runners.probe("codex", self.binary, self.profile)

        digest = hashlib.sha256(b'["protected-user","protected-account","https://example.org"]').hexdigest()
        self.assertEqual(probe(), {"authenticated": True, "principal": digest,
                                   "version": "0.180.0-alpha.5.1", "usage": {}})
        route.pop("chatgptAccountId")
        self.assertIsNone(probe()["principal"])
        account["account"] = None
        self.assertFalse(probe()["authenticated"])

    def test_codex_answer_and_allowlisted_counts(self):
        self.fixture("""
            assert args[-1] == '-' and 'private-prompt' in sys.stdin.read()
            assert "project_doc_max_bytes=0" in args and "skip_host_skill_discovery" not in args
            assert args[args.index('--sandbox')+1] == 'read-only'
            assert args[args.index('--web-search')+1] == 'disabled'
            assert {'--ephemeral','--no-subagents','--ignore-user-config','--no-read-memories'} <= set(args)
            assert {'multi_agent_v2', 'plugins', 'hooks'} <= set(args)
            emit({'type':'thread.started','thread_id':'private'})
            emit({'type':'item.completed','item':{'type':'error','severity':'warning','message':'private'}})
            emit({'type':'turn.started'})
            emit({'type':'item.completed','item':{'type':'reasoning','text':'private'}})
            emit({'type':'item.completed','item':{'type':'agent_message','text':'ok'}})
            emit({'type':'turn.completed','usage':{'input_tokens':88,'output_tokens':3,
                'identity':'private','total_tokens':True,'reasoning_output_tokens':-1}})
        """)
        self.assertEqual(self.run_case(), {"text": "ok", "usage": {"input_tokens": 88, "output_tokens": 3}})

    def test_startup_error_is_not_a_warning(self):
        self.fixture("""
            sys.stdin.read()
            emit({'type':'thread.started','thread_id':'private'})
            emit({'type':'item.completed','item':{'type':'error','severity':'error','message':'private'}})
        """)
        self.reject("RUNNER_PROTOCOL")

    def test_codex_rejects_tools_even_before_completion(self):
        for tool in ["command_execution", "mcp_tool_call", "web_search", "file_change", "collab_tool_call"]:
            with self.subTest(tool=tool):
                self.fixture(f"""
                    sys.stdin.read()
                    emit({{'type':'turn.started'}})
                    emit({{'type':'item.started','item':{{'type':{tool!r}}}}})
                    time.sleep(30)
                """)
                self.reject("RUNNER_TOOL_CALL")

    def test_only_one_complete_turn(self):
        self.fixture("""
            sys.stdin.read()
            emit({'type':'turn.started'})
            emit({'type':'turn.started'})
        """)
        self.reject("RUNNER_PROTOCOL")
        self.fixture("""
            sys.stdin.read()
            emit({'type':'turn.started'})
            emit({'type':'item.completed','item':{'type':'agent_message','text':'partial'}})
        """)
        self.reject("RUNNER_PROTOCOL")

    def test_output_limit_and_nonpublic_failures(self):
        self.fixture("sys.stdin.read(); print('x' * 1048577)")
        self.reject("RUNNER_OUTPUT_LIMIT")
        self.fixture("sys.stdin.read(); print('private'); print('private', file=sys.stderr)")
        self.reject("RUNNER_PROTOCOL")
        self.fixture("sys.stdin.read(); sys.exit('private')")
        self.reject("RUNNER_FAILED")

    def test_timeout_retains_scheduler_group_and_removes_child(self):
        self.fixture("""
            assert 'TH_RUN_ID' not in os.environ
            Path('pid').write_text(str(os.getpid()))
            Path('group').write_text(str(os.getpgrp()))
            time.sleep(30)
        """)
        for scheduled in (False, True):
            if scheduled:
                os.environ["TH_RUN_ID"] = "isolated"
            self.reject("RUNNER_TIMEOUT", timeout=1)
            pid = int((self.work / "pid").read_text())
            self.assertEqual(int((self.work / "group").read_text()), os.getpgrp() if scheduled else pid)
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)

    def test_invalid_provider_and_missing_program(self):
        self.reject("RUNNER_INPUT", "other")
        self.reject("RUNNER_INPUT", timeout=0)
        self.reject("RUNNER_UNAVAILABLE")

    def test_unauthenticated_profile_does_not_start_login(self):
        self.fixture("""
            assert 'CODEX_HOME' not in os.environ
            if args == ['--version']:
                print('1.6.1')
            else:
                assert args == ['login', '--status']
                print('never return raw login output')
                sys.exit(1)
        """)
        self.assertEqual(runners.probe("agy", self.binary, self.profile), {
            "authenticated": False, "version": "1.6.1", "principal": None, "usage": {}})

    def test_status_alone_never_proves_agy_identity_or_quota(self):
        self.fixture("""
            if args == ['--version']:
                print('1.6.1')
            else:
                assert args == ['login', '--status']
                print('protected account text')
        """)
        self.assertEqual(runners.probe("agy", self.binary, self.profile), {
            "authenticated": True, "version": "1.6.1", "principal": None, "usage": {}})

    def test_bounded_stdin_and_output_use_the_same_deadline(self):
        self.fixture("""
            time.sleep(45)
        """)
        with self.assertRaises(runners.RunnerError) as caught:
            runners.run("codex", self.binary, self.profile, self.work, "x" * (512 * 1024), 1)
        self.assertEqual(caught.exception.code, "RUNNER_TIMEOUT")

    def test_missing_identity_is_never_substituted(self):
        self.fixture("""
            sys.stdin.read(1)
            emit({'id': 1, 'result': {}})
            emit({'id': 2, 'error': {'message': 'private-account'}})
        """)
        with self.assertRaises(runners.RunnerError) as caught:
            runners.probe("codex", self.binary, self.profile)
        self.assertNotIn("private-account", str(caught.exception))
        self.assertEqual(caught.exception.code, "RUNNER_PROTOCOL")

    def test_commentary_cannot_substitute_a_final_answer(self):
        self.fixture("""
            sys.stdin.read()
            emit({'type':'turn.started'})
            emit({'type':'item.completed','item':{'type':'agent_message','phase':'commentary','text':'progress'}})
            emit({'type':'turn.completed'})
        """)
        self.reject("RUNNER_PROTOCOL")

    def test_dangling_pipe_from_descendant_cannot_outlive_timeout(self):
        self.fixture("""
            sys.stdin.read()
            if os.fork() == 0:
                time.sleep(20)
            else:
                sys.exit(0)
        """)
        self.reject("RUNNER_TIMEOUT", timeout=1)

    def test_no_stderr_or_event_details_in_diagnostic(self):
        self.fixture("""
            sys.stdin.read()
            print('private', file=sys.stderr)
            emit({'type':'turn.failed','error':{'message':'private-peer-text'}})
        """)
        self.reject("RUNNER_FAILED")

    def test_exiting_group_preserves_failure_and_reaps_the_original_child(self):
        self.fixture("""
            sys.stdin.read()
            emit({'type':'item.completed','item':{'type':'error','severity':'error','message':'private'}})
        """)
        started = []
        launch = runners.subprocess.Popen

        def start(*args, **kwargs):
            child = launch(*args, **kwargs)
            started.append(child)
            return child

        with patch.object(runners.subprocess, "Popen", side_effect=start), patch.object(
                os, "killpg", side_effect=PermissionError()) as signal_group:
            try:
                self.reject("RUNNER_PROTOCOL")
                child, = started
                signal_group.assert_called_once_with(child.pid, runners.signal.SIGKILL)
                self.assertIsNotNone(child.returncode)
                self.assertTrue(child.stdin.closed and child.stdout.closed)
            finally:
                for child in started:
                    child.wait(timeout=3)
                    child.stdin.close()
                    child.stdout.close()

    def test_codex_checks_available_quota_only_when_requested(self):
        self.fixture("""
            assert args == ['app-server', '--stdio']
            assert json.loads(input())['method'] == 'initialize'
            assert json.loads(input())['method'] == 'initialized'
            assert json.loads(input())['method'] == 'account/read'
            assert json.loads(input()) == {'id':3, 'method':'account/rateLimits/read'}
            emit({'id':1, 'result':{'userAgent':'th/0.180.0'}})
            emit({'id':2, 'result':{'account':{'type':'chatgpt'}, 'userId':'private',
                 'workspaceRouting':{'chatgptAccountId':'private','backendOrigin':'https://example.invalid'}}})
            emit({'id':3, 'result':{'rateLimits':json.loads(Path("limit").read_text())}})
            assert not sys.stdin.read()
        """)
        def quota(**fields):
            (self.profile / "limit").write_text(json.dumps(dict(limitId="codex", **fields)))
            return runners.probe("codex", self.binary, self.profile, quota=True)["quota"]

        window = dict(usedPercent=20, resetsAt=5000000000)
        self.assertEqual(quota(primary=window)[0]["used_percent"], 20)
        for invalid in [None, {}, dict(window, usedPercent=True), dict(window, resetsAt=0)]:
            with self.assertRaisesRegex(runners.RunnerError, "QUOTA_UNAVAILABLE"):
                quota(primary=invalid)
        for fields in [dict(secondary=dict(window, usedPercent=100)), dict(rateLimitReachedType="limit")]:
            with self.assertRaisesRegex(runners.RunnerError, "QUOTA_EXHAUSTED"):
                quota(primary=window, **fields)
        for reached in (False, None):
            self.assertEqual(quota(primary=window, spendControlReached=reached)[0]["window"], "primary")
        with self.assertRaisesRegex(runners.RunnerError, "QUOTA_EXHAUSTED"):
            quota(primary=window, spendControlReached=True)

    def test_out_of_order_quota_and_account_replies_require_unique_exact_ids(self):
        self.fixture("""
            for _ in range(4): input()
            for row in json.loads(Path("events").read_text()): emit(row)
        """)
        bucket = {"limitId": "codex", "primary": {"usedPercent": 25, "resetsAt": 5000000000},
                  "spendControlReached": False, "individualLimit": None, "rateLimitReachedType": None}
        limits = {"accountId": "fixture", "ordinaryUsageAllowed": True, "rateLimits": bucket,
                  "rateLimitsByLimitId": {"codex": bucket}}
        hello = {"id": 1, "result": {"userAgent": "th/0.180.0"}}
        account = {"id": 2, "result": {"account": {"type": "chatgpt"}, "userId": "fixture-user",
                   "workspaceRouting": {"chatgptAccountId": "fixture", "backendOrigin": "https://example.invalid"}}}
        events = [hello, {"method": "account/updated"}, {"method": "account/rateLimits/updated"},
                  {"id": 3, "result": limits}, account]

        def probe(rows):
            (self.profile / "events").write_text(json.dumps(rows))
            return runners.probe("codex", self.binary, self.profile, quota=True)

        self.assertEqual(probe(events)["quota"][0]["used_percent"], 25)
        for bad in (0, 1, 3, 4, "2", True, 2.0, None, []):
            with self.subTest(bad=bad), self.assertRaisesRegex(runners.RunnerError, "RUNNER_PROTOCOL"):
                probe(events[:-1] + [dict(account, id=bad)])
        for rows in (events[:-1], events + [account], events + [{"result": {}}]):
            with self.assertRaisesRegex(runners.RunnerError, "RUNNER_PROTOCOL"):
                probe(rows)
        for change, error in [
            (dict(ordinaryUsageAllowed=False), "QUOTA_EXHAUSTED"),
            (dict(ordinaryUsageAllowed=1), "QUOTA_UNAVAILABLE"),
            (dict(accountId="different"), "QUOTA_ACCOUNT_MISMATCH"),
            (dict(rateLimitsByLimitId={}), "QUOTA_UNAVAILABLE"),
            (dict(rateLimits=dict(bucket, spendControlReached=True)), "QUOTA_EXHAUSTED"),
            (dict(rateLimits=dict(bucket, individualLimit={"unknown": 1})), "QUOTA_UNAVAILABLE"),
            (dict(rateLimitsByLimitId={"codex": dict(bucket, spendControlReached=1)}),
             "QUOTA_UNAVAILABLE"),
            (dict(rateLimitsByLimitId={"codex": dict(bucket, rateLimitReachedType="limit")}),
             "QUOTA_EXHAUSTED"),
        ]:
            with self.subTest(change=change), self.assertRaisesRegex(runners.RunnerError, error):
                probe([hello, account, {"id": 3, "result": dict(limits, **change)}])

    def test_macos_keychain_home_does_not_select_the_ambient_profile(self):
        import types
        user = types.SimpleNamespace(pw_dir=str(self.root), pw_name="fixture")
        with patch.object(sys, "platform", "darwin"), patch.object(runners.pwd, "getpwuid", return_value=user):
            os.environ["HOME"] = "wrong"
            os.environ["CLAUDE_CONFIG_DIR"] = "wrong"
            cli = runners.adapter("claude")
            env = runners._environment(cli, self.binary, self.profile)
            self.assertEqual(env["HOME"], str(self.root))
            self.assertEqual(env["CLAUDE_CONFIG_DIR"], str(self.profile))
            self.assertEqual(env["USER"], "fixture")
            ordinary = self.root / ".claude"
            ordinary.mkdir()
            for target in (self.root, ordinary):
                with self.assertRaisesRegex(runners.RunnerError, "SEPARATE_PROFILE_REQUIRED"):
                    runners._environment(cli, self.binary, target)
            # Simulate two path spellings resolving to one inode even on Linux.
            for alias in (self.root, ordinary):
                with patch.object(Path, "samefile", side_effect=lambda p: p == alias):
                    with self.assertRaisesRegex(runners.RunnerError, "SEPARATE_PROFILE_REQUIRED"):
                        runners._environment(cli, self.binary, self.profile)
            for key in ("agy", "codex"):
                env = runners._environment(runners.adapter(key), self.binary, self.profile)
                self.assertEqual(env["HOME"], str(self.profile))

    def test_preflight_cancellation_reaps_the_account_probe(self):
        self.fixture("""
            assert args == ["app-server", "--stdio"]
            Path("probing").write_text(str(os.getpid()))
            time.sleep(30)
        """)
        pidfile = self.profile / "probing"
        with self.assertRaisesRegex(runners.RunnerError, "RUNNER_CANCELLED"):
            runners.probe("codex", self.binary, self.profile, quota=True, cancelled=pidfile.exists)
        with self.assertRaises(ProcessLookupError):
            os.kill(int(pidfile.read_text()), 0)

    def test_exiting_probe_group_permission_race_preserves_failure_and_reaps_child(self):
        self.fixture("""
            Path("pid").write_text(str(os.getpid()))
            emit({"id": 1, "error": {"message": "private"}})
        """)
        with patch.object(os, "killpg", side_effect=PermissionError()) as signal_group:
            with self.assertRaisesRegex(runners.RunnerError, "RUNNER_PROTOCOL") as failure:
                runners.probe("codex", self.binary, self.profile)
        signal_group.assert_called_once()
        self.assertIsNotNone(failure.exception.exit_code)
        with self.assertRaises(ProcessLookupError):
            os.kill(int((self.profile / "pid").read_text()), 0)

    def test_claude_only_accepts_a_separate_verified_first_party_login(self):
        self.fixture("""
            import pwd
            home = pwd.getpwuid(os.getuid()).pw_dir if sys.platform == "darwin" else os.environ["CLAUDE_CONFIG_DIR"]
            assert home == os.environ["HOME"]
            assert "ANTHROPIC_API_KEY" not in os.environ and "CLAUDECODE" not in os.environ
            if args == ['--version']:
                print('2.1.358 (Claude Code)')
            else:
                assert args == ['auth', 'status', '--json']
                account = json.loads(Path("fixture").read_text())
                emit(account)
                sys.exit(0 if account["loggedIn"] else 1)
        """)
        os.environ.update(ANTHROPIC_API_KEY="private", CLAUDECODE="1")
        def probe(**changes):
            status = dict(loggedIn=True, apiProvider="firstParty", authMethod="claude.ai",
                          orgId="private-org", email="private@example.invalid",
                          configDirectory=str(self.profile))
            status.update(changes)
            (self.profile / "fixture").write_text(json.dumps(status))
            return runners.probe("claude", self.binary, self.profile)

        evidence = probe()
        self.assertNotIn("private", json.dumps(evidence))
        self.assertEqual(evidence["version"], "2.1.358")
        self.assertNotEqual(evidence["principal"], probe(orgId="other")["principal"])
        self.assertIsNone(probe(email="")["principal"])
        self.assertFalse(probe(loggedIn=False, authMethod="none")["authenticated"])
        with self.assertRaisesRegex(runners.RunnerError, "PROFILE_MISMATCH"):
            probe(configDirectory="/other")
        for method in ("api_key", "third_party", "api_key_helper", "oauth_token"):
            with self.assertRaisesRegex(runners.RunnerError, "AUTH_UNSUPPORTED"):
                probe(authMethod=method)

    def test_claude_render_notification_does_not_replace_session_initialization(self):
        # A fresh Claude Code 2.1.358 print stream can start with this UI event.
        session = "40adada5-70c4-4866-83ec-438fa821f14f"
        render = dict(type="system", subtype="ui_invalidate", event="ui.render", session_id=session,
                      uuid="d4b6033f-35f3-433a-9741-608fe5048e8a", written_at="2026-08-01T10:00:00.000Z")
        init = dict(type="system", subtype="init", session_id=session, permissionMode="dontAsk",
                    tools=[], mcp_servers=[])
        reply = dict(type="assistant", session_id=session, message={"content": [{"type": "text", "text": "ok"}]})
        final = dict(type="result", subtype="success", session_id=session, num_turns=1,
                     is_error=False, stop_reason="end_turn", result="ok", usage={"output_tokens": 1})
        self.fixture("""
            sys.stdin.read()
            for row in json.loads(Path("events").read_text()): emit(row)
        """)

        def stream(*rows):
            (self.work / "events").write_text(json.dumps(rows))

        stream(render, init, reply, final)
        self.assertEqual(self.run_case("claude"), {"text": "ok", "usage": {"output_tokens": 1}})
        for prefix in (
            (dict(render, event="unknown"), init),
            (dict(render, subtype="unknown"), init),
            (dict(render, session_id="another"), init),
            (dict(render, session_id=None), init),
            (dict(render, error="private"), init),
            (render, render, init),
            (render,),
            (init, render),
        ):
            with self.subTest(prefix=prefix):
                stream(*prefix, reply, final)
                self.reject("RUNNER_PROTOCOL", "claude")
        stream(render, dict(init, tools=["Write"]), reply, final)
        self.reject("RUNNER_PERMISSIONS", "claude")
        stream(render, init, reply, dict(final, num_turns=2))
        self.reject("RUNNER_PERMISSIONS", "claude")
        stream(render, init, dict(reply, message={"content": [{"type": "tool_use"}]}), final)
        self.reject("RUNNER_TOOL_CALL", "claude")

    def test_claude_permissions_and_single_turn_result(self):
        init = dict(type="system", subtype="init", session_id="private", permissionMode="dontAsk",
                    tools=[], mcp_servers=[])
        final = dict(type="result", subtype="success", session_id="private", num_turns=1,
                     is_error=False, stop_reason="end_turn", result="ok",
                     usage=dict(input_tokens=8, output_tokens=2, cache_read_input_tokens=5),
                     total_cost_usd=0.1)

        def stream(*rows, code=0):
            self.fixture(f"""
                assert "private-prompt" in sys.stdin.read()
                assert args[args.index("--tools") + 1] == ""
                assert args[args.index("--permission-mode") + 1] == "dontAsk"
                assert args[args.index("--disallowedTools") + 1] == "mcp__*"
                assert args[args.index("--max-turns") + 1] == "1"
                assert {{"--restricted", "--safe-mode", "--strict-mcp-config", "--disable-slash-commands",
                        "--no-session-persistence", "--print", "--verbose"}} <= set(args)
                assert "--dangerously-skip-permissions" not in args and "--bare" not in args
                for row in {rows!r}: emit(row)
                sys.exit({code})
            """)

        stream(init, final)
        self.assertEqual(self.run_case("claude"), {"text": "ok", "usage": final["usage"]})
        stream(init, final, code=8)
        with self.assertRaises(runners.RunnerError) as error:
            self.run_case("claude")
        self.assertEqual(error.exception.exit_code, 8)
        self.assertEqual(error.exception.usage, final["usage"])
        for change in (dict(tools=["Bash"]), dict(mcp_servers=["test"]), dict(permissionMode="auto")):
            stream(dict(init, **change), final)
            self.reject("RUNNER_PERMISSIONS", "claude")
        for change in (dict(num_turns=2), dict(num_turns=True), dict(permission_denials=["tool"])):
            stream(init, dict(final, **change))
            self.reject("RUNNER_PERMISSIONS", "claude")
        for change in (dict(is_error=True), dict(stop_reason="max_tokens")):
            stream(init, dict(final, **change))
            self.reject("RUNNER_FAILED", "claude")
        stream(init, dict(type="assistant", session_id="private",
                          message={"content": [{"type": "tool_use"}]}))
        self.reject("RUNNER_TOOL_CALL", "claude")
        stream(init, dict(final, session_id="another"))
        self.reject("RUNNER_PROTOCOL", "claude")

    def test_cancellation_closes_a_silent_runner_and_reaps_only_its_child(self):
        self.fixture("""
            sys.stdin.read()
            Path("pid").write_text(str(os.getpid()))
            time.sleep(30)
        """)
        pidfile = self.work / "pid"
        with self.assertRaisesRegex(runners.RunnerError, "RUNNER_CANCELLED"):
            runners.run("claude", self.binary, self.profile, self.work, "example", 5,
                        cancelled=pidfile.exists)
        with self.assertRaises(ProcessLookupError):
            os.kill(int(pidfile.read_text()), 0)

    def test_agy_cannot_start_a_turn_without_verified_identity_and_permissions(self):
        with patch.object(runners, "_call") as call:
            self.reject("IDENTITY_UNAVAILABLE", "agy")
            call.assert_not_called()
        args = runners.adapter("agy").arguments(5)
        self.assertTrue({"--no-server", "--sandbox", "--disable-slash-commands"} <= set(args))
        self.assertEqual(args[args.index("--mode") + 1], "plan")
        self.assertNotIn("--dangerously-skip-permissions", args)

    def test_agy_quota_response_is_not_identity_or_an_allowance(self):
        self.fixture("""
            if args == ["--version"]:
                print("1.6.1")
            elif args == ["login", "--status"]:
                sys.exit(0)
            else:
                assert args == ["usage", "--json"]
                emit({"private": 100})
        """)
        result = runners.probe("agy", self.binary, self.profile, quota=True)
        self.assertEqual(result["quota_response"], "unverified")
        self.assertNotIn("private", str(result))
        self.assertIsNone(result["principal"])
        self.assertNotIn("quota", result)

    def test_agy_documented_stream_fixtures_reject_tools_and_multiple_turns(self):
        receive = runners.adapter("agy").receive
        init = dict(event="init", conversation_id="fixture",
                    init={"tools": [], "permission_mode": "request-review"})
        result = dict(started=False)
        # ACP may exit 0 after an authentication error. Its RPC response is
        # neither a print-mode initialization nor evidence of a result.
        auth_error = {"jsonrpc": "2.0", "id": 2, "error": {"code": -32000, "message": "Authentication required"}}
        with self.assertRaisesRegex(runners.RunnerError, "RUNNER_PROTOCOL"):
            receive(auth_error, result)
        with self.assertRaisesRegex(runners.RunnerError, "RUNNER_PERMISSIONS"):
            receive(dict(init, init={"tools": ["run_command"], "permission_mode": "request-review"}), result)
        receive(init, result)
        for kind in ("tool", "subagent"):
            with self.assertRaisesRegex(runners.RunnerError, "RUNNER_TOOL_CALL"):
                receive(dict(event="step_update", step_update={"conversation_id": "fixture",
                                                               "step_type": kind}), result)
        step = dict(conversation_id="fixture", status="SUCCESS", num_turns=1, response="ok",
                    usage=dict(input_tokens=15, output_tokens=2, private="ignored"))
        for fields in (dict(status="ERROR"), dict(num_turns=2)):
            with self.assertRaisesRegex(runners.RunnerError, "RUNNER_FAILED"):
                receive(dict(event="result", result=dict(step, **fields)), result)
        receive(dict(event="result", result=step), result)
        self.assertTrue(result["done"])
        self.assertEqual(result["text"], "ok")
        self.assertEqual(result["usage"], {"input_tokens": 15, "output_tokens": 2})


if __name__ == "__main__":
    unittest.main()
