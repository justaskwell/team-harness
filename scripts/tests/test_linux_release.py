"""Offline controls for the Linux release operator and the evidence recipient."""
from argparse import Namespace
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import check_linux_release as check


VERSION = "1.2.3"
JOB = "ab" * 16
EXECUTABLE = b"test only"
GUIDE = b'---\nname: th\nmetadata:\n  cli-version: "1.2.3"\n---\n'


def archive(*, guide=GUIDE, mode=0o755, duplicate=False, link=False):
    data = io.BytesIO()
    entries = [("th", EXECUTABLE), ("VERSION", (VERSION + "\n").encode()), ("skills/th/SKILL.md", guide)]
    if duplicate:
        entries.append(entries[0])
    with tarfile.open(mode="w:gz", fileobj=data) as out:
        for name, body in entries:
            item = tarfile.TarInfo(name)
            item.mode = mode if name == "th" else 0o644
            if link and name == "th":
                item.type = tarfile.SYMTYPE
                item.linkname = "outside"
                body = b""
            item.size = len(body)
            out.addfile(item, io.BytesIO(body))
    return data.getvalue()


def packet():
    return dict(version=VERSION, request=JOB, archive=sha256(archive()).hexdigest(),
                executable=sha256(EXECUTABLE).hexdigest(), target="linux-x86_64",
                run="bc" * 16, profiles={"p-01abe431": "LOGIN_REQUIRED", "p-ff12b5e0": "CREDENTIAL_STORE_UNAVAILABLE"})


class TestArchive(unittest.TestCase):
    def test_exact_bytes_and_version(self):
        raw = archive()
        self.assertEqual(check.unpack(raw, sha256(raw).hexdigest(), VERSION), EXECUTABLE)
        for bad in (archive(guide=b"wrong"), archive(mode=0o644), archive(duplicate=True),
                    archive(link=True), archive(guide=GUIDE + GUIDE), b"not a tar"):
            with self.subTest(digest=sha256(bad).hexdigest()[:8]), self.assertRaises(check.Inconclusive):
                check.unpack(bad, sha256(bad).hexdigest(), VERSION)
        with self.assertRaises(check.Inconclusive):
            check.unpack(raw, "0" * 64, VERSION)
        with self.assertRaises(check.Inconclusive):
            check.unpack(raw, sha256(raw).hexdigest(), "1.2.4")

    def test_refuse_wrong_target_before_execution(self):
        with patch.object(check.platform, "system", return_value="Darwin"), patch.object(
                check.subprocess, "run") as process, self.assertRaises(check.Inconclusive):
            check.require_target()
        process.assert_not_called()

    def test_collection_requires_nonroot_offline_x86_linux(self):
        for arch, uid, names in [("aarch64", 1000, ["lo"]), ("x86_64", 0, ["lo"]),
                                 ("x86_64", 1000, ["lo", "eth0"]), ("x86_64", 1000, [])]:
            with self.subTest(arch=arch, uid=uid, interfaces=names), patch.object(
                    check.platform, "system", return_value="Linux"), patch.object(
                    check.platform, "machine", return_value=arch), patch.object(
                    check.os, "geteuid", return_value=uid), patch.object(
                    Path, "iterdir", return_value=map(Path, names)), patch.object(
                    check, "verified_binary") as read, self.assertRaises(check.Inconclusive):
                check.collect(Namespace())
            read.assert_not_called()

    def test_receipt_and_archive_limits(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "archive"
            path.write_bytes(b"ab")
            self.assertEqual(check.bounded(path, 2), b"ab")
            with self.assertRaises(check.Inconclusive):
                check.bounded(path, 1)
            with self.assertRaises(check.Inconclusive):
                check.bounded(path.parent, 100)
            for value in ("", "1234", JOB.upper(), JOB + "\n"):
                with self.subTest(value=value), patch.object(check, "unpack") as unpack, self.assertRaises(
                        check.Inconclusive):
                    check.verified_binary(Namespace(request=value))
                unpack.assert_not_called()


class TestCheck(unittest.TestCase):
    def test_machine_response_only(self):
        for code in ["LOGIN_REQUIRED", "CREDENTIAL_STORE_UNAVAILABLE"]:
            reply = dict(code=code, status="access_required", message="do not share", data={"private": 1})
            self.assertEqual(check.response(3, json.dumps(reply).encode()), code)
            for bad in [dict(reply, code="UNKNOWN"), dict(reply, status="ok"), None, {}]:
                with self.assertRaises(check.Inconclusive):
                    check.response(3, json.dumps(bad).encode())
            with self.assertRaises(check.Inconclusive):
                check.response(0, json.dumps(reply).encode())
        for raw in [b'{"status":"access_required","code":"OTHER","code":"LOGIN_REQUIRED"}', b"invalid"]:
            with self.assertRaises(check.Inconclusive):
                check.response(3, raw)

    def test_distinguish_fixture_from_release_failures(self):
        calls = []
        def invoke(binary, home, *args):
            if args == ("--version",):
                return 0, b"th 1.2.3\n"
            directory = home / ".th/credentials"
            mode = directory.stat().st_mode & 0o777
            calls.append(mode)
            code = "LOGIN_REQUIRED" if mode == 0o700 else "CREDENTIAL_STORE_UNAVAILABLE"
            return 3, json.dumps(dict(code=code, status="access_required")).encode()

        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            result = check.profiles(base, base / "th", invoke)
            self.assertCountEqual(calls, [0o700, 0o755])
            for label in result:
                self.assertRegex(label, "^p-[a-f0-9]{8}$")
            self.assertCountEqual(result.values(), ["LOGIN_REQUIRED", "CREDENTIAL_STORE_UNAVAILABLE"])
        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(check.Inconclusive):
            root = Path(tmp)
            check.profiles(root, root / "th", lambda *a: (3, b'{"code":"LOGIN_REQUIRED","status":"access_required"}'))

    def test_private_fixture_independent_of_launcher_umask(self):
        def inspect(binary, home, *args):
            for path, expected in [(home, 0o700), (home / ".th", 0o700), (home / ".th/config.json", 0o600)]:
                self.assertEqual(path.stat().st_mode & 0o777, expected)
            mode = (home / ".th/credentials").stat().st_mode & 0o777
            code = check.LOGIN if mode == 0o700 else check.STORAGE
            return 3, json.dumps(dict(code=code, status="access_required")).encode()

        for mask in (0, 0o002, 0o022, 0o077):
            with self.subTest(mask=mask), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                old = os.umask(mask)
                try:
                    rows = check.profiles(root, root / "th", inspect)
                    self.assertEqual(sorted(rows.values()), sorted([check.STORAGE, check.LOGIN]))
                finally:
                    os.umask(old)

    def test_configuration_error_stays_inconclusive(self):
        with self.assertRaisesRegex(check.Inconclusive, "configuration"):
            check.response(4, b'{"code":"BAD_CONFIG","status":"conflict","message":"private-data"}')

    def test_change_to_empty_store_is_detected(self):
        def writes(binary, home, *args):
            (home / ".th/credentials/extra").touch()
            return 3, b'{"code":"LOGIN_REQUIRED","status":"access_required"}'

        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(check.Inconclusive):
            root = Path(tmp)
            check.profiles(root, root / "th", writes)

    def test_ambient_credentials_do_not_enter_client(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, TH_TEST_SESSION="not-an-account",
            CODEX_HOME="/unused", GIT_DIR="/unused", XDG_CONFIG_HOME="/unused"), patch.object(
                check.subprocess, "run", return_value=subprocess.CompletedProcess([], 3, stdout=b"")) as p:
            root = Path(tmp)
            check.invoke(root / "th", root, "whoami")
            env = p.call_args.kwargs["env"]
            self.assertEqual(env["HOME"], tmp)
            self.assertEqual(env["TH_AUTO_UPDATE"], "0")
            self.assertFalse(set(env) & {"TH_TEST_SESSION", "CODEX_HOME", "GIT_DIR", "XDG_CONFIG_HOME"})
            self.assertLessEqual(p.call_args.kwargs["timeout"], 30)


class TestRecipient(unittest.TestCase):
    def test_portable_review_does_not_execute_the_release(self):
        with tempfile.TemporaryDirectory() as folder, patch.object(check.subprocess, "run") as run:
            root = Path(folder)
            raw = archive()
            args = Namespace(archive=root / "package", receipt=root / "receipt", version=VERSION,
                             request=JOB, sha256=sha256(raw).hexdigest())
            args.archive.write_bytes(raw)
            good = dict(packet(), archive=args.sha256)
            args.receipt.write_text(json.dumps(good))
            self.assertEqual(check.review(args), dict(version=VERSION, request=JOB, run="bc" * 16,
                             login_required="p-01abe431", storage_unavailable="p-ff12b5e0"))
            for bad in ["[]", "{", " " * 4097, '{"request":"copied",' + json.dumps(good)[1:]]:
                args.receipt.write_text(bad)
                with self.assertRaises(check.Inconclusive):
                    check.review(args)
            args.receipt.unlink()
            args.receipt.symlink_to(args.archive)
            with self.assertRaises(check.Inconclusive):
                check.review(args)
            run.assert_not_called()

    def test_check_exact_request_release_and_profiles(self):
        receipt = packet()
        args = (JOB, VERSION, receipt["archive"], receipt["executable"])
        self.assertEqual(check.decide(receipt, *args), "p-01abe431")
        other = dict(receipt, profiles=dict(zip(("p-ff12b5e0", "p-01abe431"), receipt["profiles"].values())))
        self.assertEqual(check.decide(other, *args), "p-ff12b5e0")
        with self.assertRaises(check.Inconclusive):
            check.decide(dict(receipt, profiles={"../../private": check.LOGIN, "free text": check.STORAGE}), *args)
        for edits in [dict(request="de" * 16), dict(version="1.2.2"), dict(archive="ff" * 32),
                      dict(executable="bad"), dict(executable="01" * 32), dict(target="macos"), dict(profiles={}), dict(extra="do not share"),
                      dict(profiles={"p-11ab4cde": "LOGIN_REQUIRED", "p-33cd2d31": "LOGIN_REQUIRED"}),
                      dict(profiles=dict(first="CREDENTIAL_STORE_UNAVAILABLE", second="LOGIN_REQUIRED", third="UNKNOWN"))]:
            with self.subTest(keys=list(edits)), self.assertRaises(check.Inconclusive):
                check.decide(dict(receipt, **edits), *args)


if __name__ == "__main__":
    unittest.main()
