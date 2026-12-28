"""The Claude Code entry point is a metadata check, even for executable files."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
sys.path.insert(0, str(SCRIPTS))


class ClaudeDiagnostic(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.tools = self.root / "private bin"
        self.tools.mkdir()
        self.claude = self.tools / "claude"
        self.env = {"HOME": str(self.root), "PATH": str(self.tools),
                    "TH_WORKSPACE_ROOT": str(self.root), "CODEX_THREAD_ID": "private-thread",
                    "ANTHROPIC_API_KEY": "dummy-credential", "CLAUDECODE": "1"}

    def trap(self, binary):
        binary.write_text("#!/bin/sh\necho invoked > called\n")
        binary.chmod(0o700)

    def invoke(self, script, *args):
        result = subprocess.run([sys.executable, "-B", SCRIPTS / script, *args],
                                env=self.env, cwd=self.root, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, timeout=10)
        self.assertFalse((self.root / "called").exists())
        self.assertFalse((self.root / ".local").exists())
        for value in (str(self.root), "dummy-credential", "private-thread"):
            self.assertNotIn(value, result.stdout + result.stderr)
        return result

    def diagnose(self, reason, *args):
        result = self.invoke("diagnose.py", "--provider", "claude", *args)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr, "")
        self.assertEqual(json.loads(result.stdout), {
            "provider": "claude", "status": "blocked", "reason": reason,
            "principal_verified": False, "usage_verified": False,
            "authorized": False, "can_run": False,
        })

    def test_missing_never_uses_the_current_directory_or_another_runner(self):
        for candidate in (self.root / "claude", self.tools / "codex", self.tools / "agy"):
            self.trap(candidate)
        self.env["PATH"] = os.pathsep.join(["", ".", str(self.tools)])
        self.diagnose("NOT_FOUND")

    def test_path_and_explicit_candidates_cannot_establish_identity(self):
        self.trap(self.claude)
        self.diagnose("IDENTITY_UNAVAILABLE")
        self.diagnose("IDENTITY_UNAVAILABLE", "--binary", self.claude)
        self.diagnose("NOT_FOUND", "--binary", self.tools / "absent")
        self.assertEqual(self.invoke("diagnose.py", "--provider", "claude",
                                     "--binary", "claude").returncode, 2)

    def test_invalid_arguments_do_not_echo_paths_or_credentials(self):
        for args in [("--provider", "claude", "--profile", self.root),
                     ("--provider", "dummy-credential")]:
            self.assertEqual(self.invoke("diagnose.py", *args).returncode, 2)

    def test_non_programs_and_unreadable_metadata_are_distinct(self):
        self.claude.touch(mode=0o600)
        self.diagnose("NOT_EXECUTABLE")
        self.claude.unlink()
        self.claude.mkdir()
        self.diagnose("NOT_EXECUTABLE")
        self.claude.rmdir()
        os.mkfifo(self.claude, 0o700)
        self.diagnose("NOT_EXECUTABLE")
        self.claude.unlink()
        self.claude.symlink_to(self.claude)
        self.diagnose("INSPECTION_UNAVAILABLE")

    def test_all_providers_have_an_offline_metadata_only_check(self):
        for name in ("codex", "agy", "claude"):
            self.trap(self.tools / name)
            result = self.invoke("diagnose.py", "--provider", name)
            self.assertEqual(result.returncode, 0)
            self.assertEqual(json.loads(result.stdout)["reason"], "IDENTITY_UNAVAILABLE")

    def test_unregistered_workspace_cannot_launch_a_claude_probe(self):
        self.trap(self.claude)
        result = self.invoke("job.py", "prepare", "--provider", "claude",
                             "--binary", self.claude, "--profile", self.root, "--input", "case.txt")
        self.assertEqual(result.returncode, 1)


if __name__ == "__main__":
    unittest.main()
