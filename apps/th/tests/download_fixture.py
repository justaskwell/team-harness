"""Exercise the shipped installer with a simulated clock and interrupted downloads."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
from package_cli import package


def curl(args):
    home = Path.home()
    url = next(x for x in args if x.startswith("https:"))
    assert url.startswith("https://github.com/justaskwell/team-harness/releases/")
    assert args[0] == "-q" and "-k" not in args and "--insecure" not in args
    for option in ("--proto", "--proto-redir"):
        assert args[args.index(option) + 1] == "=https"
    file = url.split("/")[-1]
    body = (home / "release" / file).read_bytes()
    target = Path(args[args.index("-o") + 1])
    limit = int(args[args.index("--max-time") + 1])
    resume = "--continue-at" in args
    prior = target.read_bytes() if target.exists() else b""
    if resume:
        assert args[args.index("--continue-at") + 1] == "-" and prior
        assert body.startswith(prior)
        body = body[len(prior):]
        if os.getenv("CORRUPT_SUFFIX"):
            body = b"corrupt" + body
    with (home / "calls").open("a") as log:
        print(json.dumps([file, limit, resume, len(prior)]), file=log)
    plan = json.loads((home / "plan").read_text())
    seconds, code, *diagnostic = plan.pop(0)
    if diagnostic:
        print(diagnostic[0], file=sys.stderr)
    (home / "plan").write_text(json.dumps(plan))
    clock = home / "now"
    clock.write_text(str(int(clock.read_text()) + min(limit, seconds)) + "\n")
    if limit < seconds:
        code = 28
    if file.endswith(".tar.gz"):
        assert int(args[args.index("--max-filesize") + 1]) == 134217728
        assert int(args[args.index("--speed-time") + 1]) > 0
        assert int(args[args.index("--speed-limit") + 1]) > 0
    if code in (33, 35):
        return code
    with target.open("ab" if resume else "wb") as output:
        output.write(body[:17] if code else body)
    return code


class Downloads(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        tools = self.home / "tools"
        tools.mkdir()
        self.env = dict(HOME=str(self.home), PATH=f"{tools}:/usr/bin:/bin", CI="true",
                        PYTHON=sys.executable, FIXTURE=str(Path(__file__).resolve()))
        for name, command in (
            ("curl", 'exec "$PYTHON" -IB "$FIXTURE" curl "$@"'),
            ("date", 'cat "$HOME/now"'),
            ("sleep", 'echo "$(( $(cat "$HOME/now") + $1 ))" > "$HOME/now"'),
        ):
            script = tools / name
            script.write_text("#!/bin/sh\n" + command + "\n")
            script.chmod(0o700)
        fake = self.home / "th"
        fake.write_text("#!/bin/sh\necho th 9.0.0\n")
        fake.chmod(0o700)
        self.archive = package(fake, self.home / "release").name
        self.root = self.home / ".th"
        (self.root / "releases/8.0.0").mkdir(parents=True)
        (self.root / "current").symlink_to("releases/8.0.0")
        (self.root / "current/th").write_bytes(fake.read_bytes())
        (self.root / "current/th").chmod(0o700)
        (self.root / "bin").mkdir()
        (self.root / "bin/th").symlink_to("../current/th")

    def prepare(self, steps, expected=0):
        (self.home / "now").write_text("1000\n")
        (self.home / "plan").write_text(json.dumps(steps))
        result = subprocess.run(["sh", ROOT / "skills/th/scripts/install.sh", "--prepare"],
                                env=self.env, cwd=self.home, timeout=12, capture_output=True)
        self.assertEqual(result.returncode, expected, result.stderr)
        if expected == 28:
            self.assertIn(b"Download timed out", result.stderr)
        self.assertNotIn(b"private-url", result.stderr + result.stdout)
        self.assertEqual(os.readlink(self.root / "current"), "releases/8.0.0")
        self.assertFalse(list(self.root.glob(".stage.*")))
        self.assertFalse((self.root / ".install-lock").exists())
        self.assertEqual((self.root / "pending").is_symlink(), expected == 0)
        if not expected:
            self.assertEqual(os.readlink(self.root / "pending"), "releases/9.0.0")
        else:
            self.assertFalse((self.root / "releases/9.0.0").exists())
        return [json.loads(line) for line in (self.home / "calls").read_text().splitlines()]

    def test_slow_archive_can_outlast_the_former_parent_timeout(self):
        calls = self.prepare([(2, 0), (3, 0), (170, 0)])
        self.assertEqual([x[0] for x in calls], ["VERSION", "SHA256SUMS", self.archive])
        self.assertEqual([x[1] for x in calls], [45, 45, 295])

    def test_metadata_restarts_but_versioned_archive_resumes(self):
        calls = self.prepare([(1, 18), (2, 0), (3, 0), (110, 28), (15, 0)])
        self.assertEqual(calls[1][2:], [False, 0])
        self.assertEqual(calls[-1], [self.archive, 182, True, 17])

    def test_range_refused_restarts_once(self):
        calls = self.prepare([(1, 0), (1, 0), (45, 18), (1, 33), (120, 0)])
        self.assertEqual([x[2:] for x in calls[-2:]], [[True, 17], [False, 0]])

    def test_corrupt_resumed_archive_is_never_staged(self):
        self.env["CORRUPT_SUFFIX"] = "1"
        calls = self.prepare([(1, 0), (1, 0), (50, 18), (30, 0)], expected=1)
        self.assertEqual(calls[-1][2:], [True, 17])

    def test_only_interrupted_tls_handshake_is_retryable(self):
        error = "curl: (35) LibreSSL SSL_connect: SSL_ERROR_SYSCALL in connection to private-url"
        calls = self.prepare([(5, 35, error), (2, 0), (1, 0), (30, 0)])
        self.assertEqual([x[0] for x in calls[:2]], ["VERSION", "VERSION"])
        self.assertEqual(calls[-1][1], 291)

    def test_exhaustion_does_not_extend_the_deadline(self):
        calls = self.prepare([(2, 0), (2, 0), (290, 56), (20, 0)], expected=28)
        self.assertEqual(calls[-1][1], 5)

    def test_attempt_cap_and_permanent_errors(self):
        for code, attempts in ((28, 3), (22, 1), (35, 1), (60, 1)):
            with self.subTest(code=code):
                (self.home / "calls").write_text("")
                calls = self.prepare([(1, 0), (1, 0)] + [(1, code)] * 4,
                                     expected=28 if code == 28 else 1)
                self.assertEqual(len(calls), 2 + attempts)


if __name__ == "__main__":
    if sys.argv[1:2] == ["curl"]:
        sys.exit(curl(sys.argv[2:]))
    unittest.main()
