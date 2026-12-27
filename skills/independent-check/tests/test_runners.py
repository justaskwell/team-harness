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
            "assert Path(os.environ['HOME']).name == 'profile'\n"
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

    def test_agy_uses_single_sandboxed_input_and_disallows_tool_events(self):
        self.fixture("""
            assert 'CODEX_HOME' not in os.environ
            assert 'private-prompt' in sys.stdin.read()
            assert '--no-server' in args and '--sandbox' in args and '--disable-slash-commands' in args
            assert args[args.index('--mode') + 1] == 'plan'
            assert '--dangerously-skip-permissions' not in args
            emit({'type':'system','subtype':'init'})
            emit({'type':'assistant','message':{'content':[{'type':'tool_use','name':'private'}]}})
            time.sleep(30)
        """)
        self.reject("RUNNER_TOOL_CALL", "agy")

    def test_agy_uses_only_the_confirmed_result(self):
        self.fixture("""
            assert 'private-prompt' in sys.stdin.read()
            emit({'type':'system','subtype':'init','session_id':'private'})
            emit({'type':'assistant','message':{'content':[{'type':'text','text':'intermediate'}]}})
            emit({'type':'result','subtype':'success','result':'ok','usage':{
                'input_tokens':15,'output_tokens':2,'private':'ignored'}})
        """)
        self.assertEqual(self.run_case("agy"), {
            "text":"ok", "usage":{"input_tokens":15,"output_tokens":2}})


if __name__ == "__main__":
    unittest.main()
