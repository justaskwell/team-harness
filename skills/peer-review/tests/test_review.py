"""Exercise the offline handoff as separate processes in disposable checkouts."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "review.py"
FILES = ("check.py", "src/rate card.py")
EXPECT = ("--expect", "missing=unavailable", "--expect", "zero=0")
SEEN = ("--observe", "missing=unavailable", "--observe", "zero=0")
PRIVATE = "fixture-private"


class Handoff(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.author, self.peer = self.root / "one", self.root / "two"
        self.candidate = self.root / "candidate.json"
        for base in (self.author, self.peer):
            (base / "src").mkdir(parents=True)
            (base / "src/rate card.py").write_text("price = 0\n")
            # Even an executable check is just file content to this tool.
            (base / "check.py").write_text(
                "#!/bin/sh\ntouch executed\n# " + PRIVATE + "\n")
            (base / "check.py").chmod(0o755)
            (base / ".local").mkdir()
            (base / ".local/draft").write_text(PRIVATE)

    def run_cli(self, *args, code=0):
        before = self.inventory()
        proc = subprocess.run([sys.executable, "-IB", SCRIPT, *args], cwd=self.root,
                              stdin=subprocess.DEVNULL, timeout=5, capture_output=True,
                              env={"HOME": str(self.root), "PATH": "/usr/bin:/bin"}, text=True)
        self.assertEqual(self.inventory(), before)
        self.assertNotIn(PRIVATE, proc.stdout + proc.stderr)
        self.assertNotIn(str(self.root), proc.stdout + proc.stderr)
        self.assertEqual(proc.returncode, code, proc.stdout + proc.stderr)
        return json.loads(proc.stdout)

    def inventory(self):
        return {p: (s.st_ino, s.st_mode, s.st_size, s.st_mtime_ns)
                for p in self.root.rglob("*") for s in [p.lstat()]}

    def prepare(self, by="one"):
        data = self.run_cli("propose", "--root", self.author, "--by", by, *EXPECT, *FILES)
        self.candidate.write_text(json.dumps(data))
        self.key = data["id"]
        return data

    def read(self, verb, *args, paths=FILES, code=0):
        return self.run_cli(verb, "--root", self.peer, "--candidate", self.candidate,
                            "--id", self.key, *args, *paths, code=code)

    def test_equal_roles_and_combined_check(self):
        for first, second in (("chatgpt", "gemini"), ("gemini", "chatgpt")):
            data = self.prepare(first)
            other = self.run_cli("propose", "--root", self.peer, "--by", first,
                                 *EXPECT, *reversed(FILES))
            self.assertEqual(data, other)
            self.assertEqual(self.read("check")["status"], "current")
            review = self.read("review", "--by", second, *SEEN)
            self.assertEqual(review["status"], "matched")
            self.assertEqual(review["id"], self.key)
            self.assertFalse(review["publication_authorized"])
            self.read("review", "--by", first.upper(), *SEEN, code=2)
            self.author, self.peer = self.peer, self.author

    def test_disagreement_and_product_choice_preserve_other_work(self):
        self.prepare()
        args = ("review", "--by", "two", "--observe", "zero=0")
        partial = self.read(*args, code=1)
        self.assertEqual(partial["status"], "incomplete")
        self.assertEqual(partial["missing"], ["missing"])
        dispute = self.read(*args, "--observe", "missing=0", code=1)
        self.assertEqual(dispute["status"], "disputed")
        self.assertEqual(dispute["disputed"]["missing"],
                         {"expected": "unavailable", "observed": "0"})
        pending = self.read(*args, "--observe", "missing=unavailable",
                            "--decision", "price_policy", code=1)
        self.assertEqual(pending["status"], "needs_decision")
        self.assertEqual(pending["decisions"], ["price_policy"])
        for result in (partial, dispute, pending):
            self.assertIn("zero", result["matched"])
            self.assertFalse(result["publication_authorized"])
        self.read(*args, "--observe", "zero=1", code=2)
        self.read(*args, "--observe", "unplanned=pass", code=2)

    def test_drift_and_tampered_expectation(self):
        data = self.prepare()
        (self.peer / "check.py").chmod(0o644)
        self.assertEqual(self.read("check", code=1)["status"], "changed")
        (self.peer / "check.py").chmod(0o755)
        self.read("check")
        (self.peer / "src/rate card.py").write_text("price = None\n")
        after = self.read("review", "--by", "two", *SEEN, code=1)
        self.assertEqual(after["status"], "changed")
        data["expect"]["zero"] = "missing"
        self.candidate.write_text(json.dumps(data))
        self.read("check", code=2)
        self.candidate.write_text('{"id":"a","id":"b"}')
        self.read("check", code=2)
        self.candidate.write_text("[" * 2000)
        self.read("check", code=2)

    def test_explicit_scope_and_unsafe_inputs(self):
        self.prepare()
        self.read("check", paths=("check.py",), code=2)
        self.read("check", paths=(*FILES, "extra"), code=2)
        self.key = "a" * 64
        self.read("check", code=2)
        os.mkfifo(self.author / "pipe")
        (self.author / "alias").symlink_to(self.peer, target_is_directory=True)
        (self.author / "redirect").symlink_to(self.peer / "check.py")
        for path in ("../two/check.py", str(self.peer / "check.py"), ".local/draft",
                     "pipe", "alias/check.py", "redirect", "src", "src//rate card.py"):
            self.run_cli("propose", "--by", "one", "--root", self.author,
                         *EXPECT, path, code=2)

    def test_invalid_and_oversized_evidence(self):
        data = self.prepare()
        del data["id"]
        # A correct digest still cannot make a malformed receipt valid.
        data["files"]["check.py"]["executable"] = 1
        raw = json.dumps(data, sort_keys=True, separators=(",", ":")).encode()
        self.key = hashlib.sha256(raw).hexdigest()
        self.candidate.write_text(json.dumps(dict(data, id=self.key)))
        self.read("check", code=2)
        self.candidate.write_bytes(b" " * (256 * 1024 + 1))
        self.read("check", code=2)
        with (self.author / "large").open("wb") as file:
            file.truncate(64 * 1024 * 1024 + 1)
        self.run_cli("propose", "--by", "one", "--root", self.author,
                     *EXPECT, "large", code=2)
        self.run_cli("propose", "--by", "one", "--root", self.author,
                     *EXPECT, "--expect", "zero=0", *FILES, code=2)


if __name__ == "__main__":
    unittest.main()
