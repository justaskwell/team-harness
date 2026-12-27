"""Exercise approvals and result handoff in disposable Git repositories, without model calls."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import time
import unittest
import uuid
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import job

PROMPT = "synthetic-input-not-for-status"
ANSWER = "synthetic-answer-only-for-inspection"
RESULT = {"text": ANSWER, "usage": {"input_tokens": 18, "output_tokens": 5}}


class Jobs(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        home = Path(folder.name).resolve()
        self.root = home / "case repository"
        self.profile = home / "runner profile"
        self.root.mkdir(mode=0o700)
        self.profile.mkdir(mode=0o700)
        self.binary = Path("/usr/bin/true").resolve(strict=True)
        env = patch.dict(os.environ, {"HOME": str(home), "PATH": os.defpath,
                                      "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull},
                         clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.git("init", "-q", "-b", "main")
        (self.root / ".gitignore").write_text(".local/\n")
        self.case = self.root / "case.txt"
        self.case.write_text(PROMPT)
        self.git("add", ".gitignore", "case.txt")
        self.git("commit", "-qm", "Initial synthetic input")

        self.identity = dict(authenticated=True, principal="a" * 64,
                             version="0.180.0-alpha.5.1", usage={})
        for kind, result in (("probe", self.identity), ("run", RESULT)):
            mock = patch.object(job.runners, kind, autospec=True, return_value=result)
            setattr(self, kind + "_mock", mock.start())
            self.addCleanup(mock.stop)

    def git(self, *args):
        subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
                        "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false", *args],
                       cwd=self.root, check=True, capture_output=True, timeout=10)

    def command(self, *args, code=0, error=None):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            actual = job.main(["--root", str(self.root), *args])
        self.assertNotIn(PROMPT, out.getvalue() + err.getvalue())
        self.assertEqual(err.getvalue(), "")
        data = json.loads(out.getvalue())
        self.assertIsInstance(data, dict)
        if args[0] not in ("inspect", "verify") or code:
            self.assertNotIn(ANSWER, out.getvalue())
            self.assertNotIn("result", data)
        self.assertEqual(actual, code, data)
        if code:
            self.assertTrue(data.get("error"), data)
        if error:
            self.assertEqual(data["error"], error)
        return data

    def prepare(self, provider="codex", **kwargs):
        return self.command("prepare", "--provider", provider, "--binary", str(self.binary),
                            "--profile", str(self.profile), "--input", "case.txt", "--timeout", "60",
                            **kwargs)

    def pending(self):
        receipt = self.prepare()
        self.assertEqual(receipt["status"], "pending")
        return receipt["id"]

    def approved(self):
        ident = self.pending()
        self.assertEqual(self.command("approve", "--id", ident)["status"], "approved")
        return ident

    def tick(self, **kwargs):
        with patch.dict(os.environ, TH_RUN_ID=str(uuid.uuid4()), TH_WORKSPACE_ROOT=str(self.root)):
            return self.command("run", **kwargs)

    def inspect(self, ident, **kwargs):
        return self.command("inspect", "--id", ident, **kwargs)

    def test_decline_survives_another_tick_and_cannot_be_approved(self):
        ident = self.pending()
        self.assertEqual(self.inspect(ident)["status"], "pending")
        self.assertEqual(self.tick()["status"], "idle")
        self.assertEqual(self.command("decline", "--id", ident)["status"], "declined")
        self.command("approve", "--id", ident, code=1, error="CLOSED")
        self.assertEqual(self.tick()["status"], "idle")
        self.assertEqual(self.inspect(ident)["status"], "declined")
        self.run_mock.assert_not_called()

    def test_completed_result_is_readable_without_spending_another_turn(self):
        ident = self.approved()
        self.assertEqual(self.inspect(ident)["status"], "approved")
        run = self.tick()
        self.assertEqual(run["id"], ident)
        self.assertEqual(run["status"], "completed")
        self.assertEqual(run["coverage"], "complete")
        self.assertEqual(self.tick()["status"], "idle")
        for elapsed in (0, 7200):
            with patch.object(time, "time", return_value=time.time() + elapsed):
                data = self.inspect(ident)
                self.assertEqual(data["id"], ident)
                self.assertEqual(data["run_id"], run["run_id"])
                self.assertEqual(data["status"], "completed")
                self.assertEqual(data["result"], RESULT)
                self.assertEqual(self.tick()["status"], "idle")
        self.run_mock.assert_called_once()

    def test_grant_is_consumed_only_by_the_bound_schedule_and_one_worker(self):
        ident = self.approved()
        self.command("run", code=1, error="SCHEDULE_REQUIRED")
        with patch.dict(os.environ, TH_RUN_ID=str(uuid.uuid4()), TH_WORKSPACE_ROOT=str(self.profile)):
            self.command("run", code=1, error="SCHEDULE_REQUIRED")
        self.assertEqual(self.inspect(ident)["status"], "approved")
        self.run_mock.assert_not_called()

        def overlap(provider, binary, profile, work, prompt, timeout, *, cancelled):
            self.assertFalse(cancelled())
            self.assertEqual((provider, binary, profile), ("codex", self.binary, self.profile))
            self.assertEqual((prompt, timeout), (PROMPT, 60))
            self.assertEqual(list(work.iterdir()), [work / ".git"])
            # Deterministic overlap while the first worker holds its claim.
            self.tick(code=1, error="BUSY")
            return RESULT

        self.run_mock.side_effect = overlap
        self.assertEqual(self.tick()["status"], "completed")
        self.assertEqual(self.tick()["status"], "idle")
        self.run_mock.assert_called_once()

    def test_withdraw_approved_job_and_approve_only_the_next_one(self):
        first = self.approved()
        second = self.pending()
        self.assertNotEqual(first, second)
        self.command("approve", "--id", second, code=1, error="BUSY")
        self.command("decline", "--id", first)
        self.assertEqual(self.tick()["status"], "idle")
        self.command("approve", "--id", second)
        self.assertEqual(self.tick()["id"], second)
        self.assertEqual(self.inspect(first)["status"], "declined")
        self.run_mock.assert_called_once()

    def test_unidentified_login_does_not_authorize_a_runner_or_fallback(self):
        self.probe_mock.return_value = dict(self.identity, principal=None)
        self.prepare(provider="agy", code=1, error="IDENTITY_UNAVAILABLE")
        self.assertEqual(self.tick()["status"], "idle")
        self.run_mock.assert_not_called()

    def test_principal_change_after_approval_stops_execution(self):
        ident = self.approved()
        self.probe_mock.return_value = dict(self.identity, principal="b" * 64)
        self.tick(code=1, error="DRIFT")
        self.assertEqual(self.inspect(ident)["status"], "blocked")
        self.probe_mock.return_value = self.identity
        self.assertEqual(self.tick()["status"], "idle")
        self.run_mock.assert_not_called()

    def test_mid_run_principal_change_withholds_output_and_does_not_replay(self):
        ident = self.approved()

        def switch_account(*args, **kwargs):
            self.probe_mock.return_value = dict(self.identity, principal="b" * 64)
            return RESULT

        self.run_mock.side_effect = switch_account
        self.tick(code=1, error="DRIFT")
        self.probe_mock.return_value = self.identity
        outcome = self.inspect(ident)
        self.assertEqual(outcome["status"], "uncertain")
        self.assertNotIn("result", outcome)
        self.assertEqual(outcome["phase"], "verification")
        self.assertEqual(outcome["usage"], RESULT["usage"])
        self.assertEqual(self.tick()["status"], "idle")
        self.run_mock.assert_called_once()

    def test_probe_cannot_replace_approved_input(self):
        self.approved()

        def edit(*args, **kwargs):
            self.case.write_text("different input")
            return self.identity

        self.probe_mock.side_effect = edit
        self.tick(code=1, error="DRIFT")
        self.run_mock.assert_not_called()

    def test_ignoring_only_a_probe_or_tracking_state_is_insufficient(self):
        ignore = self.root / ".gitignore"
        ignore.write_text(".local/independent-check/probe\n")
        self.prepare(code=1)
        ignore.write_text(".local/\n")
        path = self.root / ".local/independent-check/tracked"
        path.parent.mkdir(parents=True)
        path.touch()
        self.git("add", "-f", str(path))
        self.prepare(code=1)
        self.run_mock.assert_not_called()

    def test_isolated_checkout_receives_only_selected_input(self):
        self.approved()
        (self.root / "AGENTS.md").write_text("unrelated project guidance")

        def verify(provider, binary, profile, cwd, prompt, timeout, *, cancelled):
            self.assertFalse(cancelled())
            self.assertNotIn(self.root, cwd.parents)
            self.assertNotIn(profile, cwd.parents)
            self.assertEqual([p.name for p in cwd.iterdir()], [".git"])
            self.assertEqual(prompt, PROMPT)
            return RESULT

        self.run_mock.side_effect = verify
        self.tick()

    def test_replaced_binary_at_the_same_path_cannot_use_a_grant(self):
        self.binary = self.profile.parent / "mock-client"
        self.binary.write_text("#!/bin/sh\nexit 1\n")
        self.binary.chmod(0o700)
        self.approved()
        self.probe_mock.reset_mock()
        self.binary.write_text("#!/bin/sh\nexit 2\n")
        self.tick(code=1, error="DRIFT")
        self.probe_mock.assert_not_called()
        self.run_mock.assert_not_called()

    def test_expired_grant_does_not_launch(self):
        self.approved()
        with patch.object(time, "time", return_value=time.time() + 7200):
            self.tick(code=1, error="EXPIRED")
        self.run_mock.assert_not_called()

    def test_changed_input_does_not_launch_even_at_the_same_commit(self):
        self.approved()
        self.case.write_text("updated synthetic input")
        self.tick(code=1, error="DRIFT")
        self.run_mock.assert_not_called()

    def test_changed_commit_does_not_launch_even_with_identical_input(self):
        self.approved()
        self.git("commit", "-qm", "Different revision", "--allow-empty")
        self.tick(code=1, error="DRIFT")
        self.run_mock.assert_not_called()

    def test_stale_result_is_withheld_on_handoff(self):
        ident = self.approved()
        self.assertEqual(self.tick()["status"], "completed")
        self.case.write_text("different task")
        self.inspect(ident, code=1, error="DRIFT")
        self.run_mock.assert_called_once()

    def test_tampered_completion_is_withheld_without_a_new_turn(self):
        ident = self.approved()
        self.assertEqual(self.tick()["status"], "completed")
        record = self.root / ".local" / "independent-check" / (ident + ".json")
        data = json.loads(record.read_text())
        data["result"]["text"] = "different"
        record.write_text(json.dumps(data))
        self.inspect(ident, code=1, error="DRIFT")
        self.tick(code=1, error="DRIFT")
        self.run_mock.assert_called_once()

    def test_unrelated_project_does_not_gain_access_from_the_id(self):
        ident = self.approved()
        self.assertEqual(self.tick()["status"], "completed")
        self.root = self.root.parent / "unrelated"
        self.root.mkdir()
        self.git("init", "-q", "-b", "main")
        (self.root / ".gitignore").write_text(".local/\n")
        self.git("add", ".gitignore")
        self.git("commit", "-qm", "Unrelated revision")
        self.inspect(ident, code=1, error="NOT_FOUND")
        self.run_mock.assert_called_once()

    def test_runner_failure_leaves_an_uncertain_receipt_without_retry(self):
        ident = self.approved()
        self.run_mock.side_effect = job.runners.RunnerError("RUNNER_TIMEOUT")
        self.tick(code=1, error="RUNNER_TIMEOUT")
        self.assertEqual(self.inspect(ident)["status"], "uncertain")
        self.assertEqual(self.tick()["status"], "idle")
        self.assertEqual(self.inspect(ident)["status"], "uncertain")
        self.run_mock.assert_called_once()

    def test_hard_budget_and_missing_quota_block_before_approval(self):
        for provider in job.runners.ADAPTERS:
            base = ("prepare", "--binary", str(self.binary), "--profile", str(self.profile),
                    "--provider", provider, "--input", "case.txt")
            self.command(*base, "--max-usd", "1", code=1, error="HARD_SPEND_CAP_UNAVAILABLE")
        self.probe_mock.assert_not_called()
        self.command("probe", "--provider", "claude", "--binary", str(self.binary),
                     "--profile", str(self.profile), "--require-quota", code=1, error="QUOTA_UNAVAILABLE")
        self.prepare("agy", code=1, error="IDENTITY_UNAVAILABLE")
        self.run_mock.assert_not_called()

    def test_checked_quota_is_refreshed_before_execution(self):
        self.probe_mock.return_value = dict(self.identity, quota=[{"used_percent": 10}])
        pending = self.command("prepare", "--binary", str(self.binary), "--profile", str(self.profile),
                               "--provider", "codex", "--input", "case.txt", "--require-quota")
        self.command("approve", "--id", pending["id"])
        self.probe_mock.side_effect = job.runners.RunnerError("QUOTA_EXHAUSTED")
        self.tick(code=1, error="QUOTA_EXHAUSTED")
        self.assertEqual(self.inspect(pending["id"])["status"], "blocked")
        self.assertEqual(self.tick()["status"], "idle")
        self.run_mock.assert_not_called()

    def test_profile_must_be_independent_and_private(self):
        self.profile.chmod(0o755)
        self.prepare("claude", code=1, error="PRIVATE_PROFILE_REQUIRED")
        self.profile = self.root
        self.prepare("claude", code=1, error="SEPARATE_PROFILE_REQUIRED")
        self.probe_mock.assert_not_called()

    def test_cancel_only_the_exact_claim_and_never_retry_it(self):
        ident = self.approved()

        def active(*args, cancelled):
            run_id = self.inspect(ident)["run_id"]
            self.command("cancel", "--id", ident, "--run-id", str(uuid.uuid4()),
                         code=1, error="NOT_RUNNING")
            self.assertFalse(cancelled())
            for _ in range(2):
                self.command("cancel", "--id", ident, "--run-id", run_id)
                self.assertTrue(cancelled())
            raise job.runners.RunnerError("RUNNER_CANCELLED")

        self.run_mock.side_effect = active
        self.tick(code=1, error="RUNNER_CANCELLED")
        obj = self.inspect(ident)
        self.assertTrue(obj["cancellation_requested"])
        self.assertEqual(obj["status"], "uncertain")
        self.assertEqual(obj["accounting"], "unmeasured")
        self.assertNotIn("result", obj)
        self.command("cancel", "--id", ident, "--run-id", obj["run_id"], code=1, error="NOT_RUNNING")
        self.assertEqual(self.tick()["status"], "idle")
        self.run_mock.assert_called_once()

    def test_cancel_during_preflight_closes_the_grant_before_model_launch(self):
        ident = self.approved()

        def checking(*args, cancelled, **kwargs):
            active = self.inspect(ident)
            self.assertEqual((active["status"], active["phase"]), ("uncertain", "preflight"))
            self.command("cancel", "--id", ident, "--run-id", str(uuid.uuid4()),
                         code=1, error="NOT_RUNNING")
            self.assertFalse(cancelled())
            self.command("cancel", "--id", ident, "--run-id", active["run_id"])
            self.assertTrue(cancelled())
            # Even a probe that completes just as cancellation arrives cannot launch.
            return self.identity

        self.probe_mock.side_effect = checking
        self.tick(code=1, error="RUNNER_CANCELLED")
        closed = self.inspect(ident)
        self.assertEqual((closed["status"], closed["phase"]), ("blocked", "preflight"))
        self.assertTrue(closed["cancellation_requested"])
        self.assertNotIn("started", closed)
        self.assertEqual(self.tick()["status"], "idle")
        self.run_mock.assert_not_called()

    def test_lost_preflight_worker_cannot_reopen_the_grant(self):
        ident = self.approved()
        self.probe_mock.side_effect = KeyboardInterrupt()
        with self.assertRaises(KeyboardInterrupt):
            self.tick()
        claim = self.inspect(ident)
        self.assertEqual((claim["status"], claim["phase"]), ("uncertain", "preflight"))
        self.assertEqual(self.tick()["status"], "idle")
        self.command("approve", "--id", ident, code=1, error="CLOSED")
        self.run_mock.assert_not_called()

    def test_every_desktop_can_request_and_verify_offline_without_inheriting_a_grant(self):
        for requester, provider in (("chatgpt", "claude"), ("gemini", "codex"), ("claude", "codex")):
            pending = self.command("prepare", "--binary", str(self.binary), "--profile", str(self.profile),
                                   "--provider", provider, "--input", "case.txt", "--requester", requester)
            ident = pending["id"]
            self.command("approve", "--id", ident)
            run_id = self.tick()["run_id"]
            self.probe_mock.reset_mock()
            self.command("handoff", "--id", ident, "--run-id", str(uuid.uuid4()),
                         code=1, error="UNVERIFIED_RUN")
            summary = self.command("handoff", "--id", ident, "--run-id", run_id)
            self.assertEqual(summary["requester"], requester)
            self.assertEqual(summary["provider"], provider)
            self.assertEqual(summary["accounting"], "measured")
            self.assertFalse(summary["authorized"])
            for private in ("principal", "profile", "binary", "plan", "result"):
                self.assertNotIn(private, summary)
            args = ("verify", "--id", ident, "--run-id", run_id, "--revision", summary["revision"])
            self.command(*args, "--reviewer", requester, "--result-sha256", "0" * 64,
                         code=1, error="DRIFT")
            for reviewer in ("chatgpt", "gemini", "claude"):
                receipt = self.command(*args, "--reviewer", reviewer, "--result-sha256",
                                       summary["result_sha256"])
                self.assertEqual(receipt["result"], RESULT)
                self.assertTrue(receipt["receipt_verified"])
                self.assertFalse(receipt["authorized"])
            self.command("approve", "--id", ident, code=1, error="CLOSED")
            self.assertEqual(self.tick()["status"], "idle")
            self.probe_mock.assert_not_called()
        self.assertEqual(self.run_mock.call_count, 3)

    def test_cli_receipt_and_active_cancellation_with_a_disposable_staged_runner(self):
        # Execute the complete Python package, including the entry point that a
        # scheduler launches, without running any desktop or provider software.
        binary = self.profile.parent / "fixture"
        binary.write_text("#!" + sys.executable + " -I\n" + textwrap.dedent("""
            import json, os, sys, time
            from pathlib import Path
            env = os.environ
            profile = Path(env["CLAUDE_CONFIG_DIR"])
            import pwd
            expected = pwd.getpwuid(os.getuid()).pw_dir if sys.platform == "darwin" else str(profile)
            assert expected == env["HOME"]
            assert {"TH_RUN_ID", "TH_WORKSPACE_ROOT", "ANTHROPIC_API_KEY"}.isdisjoint(env)
            args = sys.argv[1:]
            if args == ["--version"]:
                print("2.1.358 (Claude Code)")
            elif args == ["auth", "status", "--json"]:
                print(json.dumps(dict(configDirectory=str(profile), loggedIn=True,
                    authMethod="claude.ai", apiProvider="firstParty", orgId="fixture",
                    email="unused@example.invalid")))
            else:
                assert "--print" in args and "--restricted" in args
                assert set(Path.cwd().iterdir()) == {Path.cwd() / ".git"}
                assert "synthetic-input-not-for-status" in sys.stdin.read()
                with (profile / "calls").open("a") as f:
                    print(os.getpid(), file=f)
                if (profile / "wait").exists():
                    time.sleep(30)
                print(json.dumps(dict(type="system", subtype="init", session_id="fake",
                    tools=[], mcp_servers=[], permissionMode="dontAsk")))
                print(json.dumps(dict(type="result", subtype="success", session_id="fake",
                    num_turns=1, stop_reason="end_turn", is_error=False,
                    result="synthetic-answer-only-for-inspection")))
        """))
        binary.chmod(0o700)
        env = dict(os.environ, TH_WORKSPACE_ROOT=str(self.root), ANTHROPIC_API_KEY="unused")
        cli = [sys.executable, "-IB", str(job.HERE / "job.py")]

        def invoke(*args):
            out = subprocess.run(cli + list(args), env=env, cwd=self.root, capture_output=True,
                                 text=True, timeout=10, stdin=subprocess.DEVNULL)
            self.assertEqual((out.returncode, out.stderr), (0, ""), out.stdout)
            self.assertNotIn("unused", out.stdout)
            return json.loads(out.stdout)

        opts = ("--provider", "claude", "--binary", str(binary), "--profile", str(self.profile))
        self.assertEqual(invoke("probe", *opts)["status"], "identified")
        calls = self.profile / "calls"
        for n in (1, 2):
            plan = invoke("prepare", *opts, "--input", "case.txt")
            ident = plan["id"]
            invoke("approve", "--id", ident)
            env["TH_RUN_ID"] = str(uuid.uuid4())
            if n == 1:
                self.assertEqual(invoke("run")["status"], "completed")
                summary = invoke("handoff", "--id", ident, "--run-id", env["TH_RUN_ID"])
                self.assertEqual(summary["accounting"], "unmeasured")
                self.assertNotIn("result", summary)
                self.assertEqual(invoke("inspect", "--id", ident)["result"]["text"], ANSWER)
            else:
                (self.profile / "wait").touch()
                with subprocess.Popen([sys.executable, str(job.HERE / "job.py"), "run"],
                                      env=env, cwd=self.root, text=True, stdin=subprocess.DEVNULL,
                                      stdout=subprocess.PIPE, stderr=subprocess.PIPE) as running:
                    deadline = time.monotonic() + 8
                    while len(calls.read_text().splitlines()) < n and time.monotonic() < deadline:
                        time.sleep(0.05)
                    try:
                        invoke("cancel", "--id", ident, "--run-id", env["TH_RUN_ID"])
                        stdout, stderr = running.communicate(timeout=6)
                    finally:
                        if running.poll() is None:
                            running.kill()
                    self.assertEqual(json.loads(stdout), {"error": "RUNNER_CANCELLED"})
                    self.assertEqual((running.returncode, stderr), (1, ""))
                failed = invoke("inspect", "--id", ident)
                self.assertEqual(failed["status"], "uncertain")
                self.assertLess(failed["exit_code"], 0)
                with self.assertRaises(ProcessLookupError):
                    os.kill(int(calls.read_text().splitlines()[-1]), 0)
            self.assertEqual(invoke("run")["status"], "idle")
            self.assertEqual(len(calls.read_text().splitlines()), n)


if __name__ == "__main__":
    unittest.main()
