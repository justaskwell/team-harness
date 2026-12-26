"""Exercise manual, unverified handoffs in separate processes using synthetic data."""
from concurrent.futures import ThreadPoolExecutor
from itertools import permutations
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Barrier
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "handoff.py"
PEERS = ("chatgpt", "gemini", "claude")
BASE = "a1" * 20
ID = "01abcdef23456789"
QUESTION = "private-question: compare zero and missing"
TEXT = "private-answer: no permission to write"


def ask(sender="chatgpt", recipient="claude", base=BASE, key=ID):
    args = ("ask", "--from", sender, "--to", recipient, "--base", base)
    return args if key is None else (*args, "--id", key)


def record(key=ID, base=BASE):
    return ("record", "--id", key, "--base", base)


class ManualHandoff(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.requests = {}
        self.store = self.home / "private handoffs"
        self.store.mkdir(mode=0o700)
        tools = self.home / "tools"
        tools.mkdir()
        for name in ("th", "codex", "agy", "claude", "open", "curl"):
            tool = tools / name
            tool.write_text('#!/bin/sh\necho invoked > "$HOME/called"\n')
            tool.chmod(0o700)
        self.env = {"HOME": str(self.home), "PATH": str(tools),
                    "CODEX_THREAD_ID": "private-thread", "CLAUDECODE": "1",
                    "ANTIGRAVITY_PROJECT_ID": "private-project"}

    def invoke(self, args, body=b"", code=0, store=None, now=None, stall=False):
        if isinstance(body, dict):
            body = json.dumps(body)
        if isinstance(body, str):
            body = body.encode("utf-8")
        command = [sys.executable, "-IB"]
        if now is not None:
            # Control the subprocess clock without sleeping or changing stored evidence.
            delay = "import os; os.fsync=lambda fd: setattr(time,'time', lambda:now+86400); " if stall else ""
            command.extend(["-c", "import runpy,sys,time; now=int(sys.argv[1]); " + delay +
                            "sys.argv=sys.argv[2:]; time.time=lambda: now; "
                            "runpy.run_path(sys.argv[0], run_name='__main__')", str(now)])
        p = subprocess.run([*command, SCRIPT, "--store", store or self.store, *args],
                           input=body, cwd=self.home, env=self.env, capture_output=True, timeout=10)
        self.assertFalse((self.home / "called").exists())
        self.assertEqual(p.stderr, b"")
        for secret in (str(self.home), "private-thread", "private-project"):
            self.assertNotIn(secret.encode(), p.stdout)
        self.assertIn(p.returncode, (0, 2) if code is None else (code,), p.stdout[:120])
        data = json.loads(p.stdout)
        self.assertEqual(data["transport"], "manual")
        self.assertIs(data["verified_identity"], False)
        self.assertIs(data["authorized"], False)
        if p.returncode == 2:
            self.assertEqual(data["status"], "blocked")
            self.assertTrue(data["reason"])
            for secret in (b"private-question", b"private-answer", b"private-invalid"):
                self.assertNotIn(secret, p.stdout)
            self.assertNotIn("question", data)
            self.assertNotIn("reply", data)
        if args[0] == "ask" and store is None and p.returncode == 0:
            self.assertRegex(data["request"], r"^[0-9a-f]{64}$")
            self.requests[data["id"]] = data["request"]
        return data

    def reply(self, key=ID, by="claude", outcome="reviewed", text=TEXT):
        return {"id": key, "request": self.requests.get(key, "f" * 64),
                "by": by, "outcome": outcome, "text": text}

    def inspect(self, key=ID):
        return self.invoke(("inspect", "--id", key))

    def test_all_six_directions_require_explicit_relay_and_never_prove_identity(self):
        ids = set()
        for i, (sender, recipient) in enumerate(permutations(PEERS, 2)):
            with self.subTest(sender=sender, recipient=recipient):
                base = BASE if i % 2 else "bc" * 32
                question = f"{QUESTION} {i}"
                pending = self.invoke(ask(sender, recipient, base, None), question)
                key = pending["id"]
                self.assertRegex(key, r"^[a-f0-9]{16}$")
                self.assertNotIn(key, ids)
                ids.add(key)
                self.assertEqual((pending["sender"], pending["recipient"], pending["base"]),
                                 (sender, recipient, base))
                self.assertEqual((pending["status"], pending["reply"], pending["question"]),
                                 ("pending", None, question))
                self.assertEqual(self.inspect(key), pending)
                answer = self.reply(key, recipient)
                saved = self.invoke(record(key, base), answer)
                self.assertEqual(saved, dict(pending, status="reviewed", reply=answer))
                self.assertEqual(self.inspect(key), saved)

    def test_idempotent_recovery_conflicts_and_terminal_refusals(self):
        for i, outcome in enumerate(("reviewed", "declined", "blocked")):
            key = f"{i + 1:016x}"
            create = ask(key=key)
            original = self.invoke(create, " \n" + QUESTION + "\t")
            self.assertEqual(original["question"], QUESTION)
            self.assertEqual(self.invoke(create, QUESTION), original)
            self.invoke(create, QUESTION + " changed", code=2)
            self.invoke(ask(recipient="gemini", key=key), QUESTION, code=2)
            self.invoke(ask(base="0" * 40, key=key), QUESTION, code=2)
            answer = self.reply(key, outcome=outcome)
            saved = self.invoke(record(key), answer)
            self.assertEqual(saved, dict(original, status=outcome, reply=answer))
            self.assertEqual(self.invoke(record(key), answer), saved)
            self.assertEqual(self.invoke(create, QUESTION), saved)
            self.invoke(record(key), dict(answer, text=TEXT + " changed"), code=2)
            self.invoke(("cancel", "--id", key), code=2)
            self.assertEqual(self.inspect(key), saved)

    def test_cancelled_request_cannot_be_revived_by_an_old_copy(self):
        pending = self.invoke(ask(), QUESTION)
        cancel = ("cancel", "--id", ID)
        withdrawn = self.invoke(cancel)
        self.assertEqual(withdrawn, dict(pending, status="cancelled"))
        self.assertEqual(self.invoke(cancel), withdrawn)
        self.invoke(record(), self.reply(), code=2)
        self.assertEqual(self.invoke(ask(), QUESTION), withdrawn)
        self.assertEqual(self.inspect(), withdrawn)

    def test_different_question_with_same_id_and_base_cannot_receive_copied_answer(self):
        first = self.invoke(ask(), QUESTION, now=1700000000)
        other = self.home / "other"
        other.mkdir(mode=0o700)
        second = self.invoke(ask(), QUESTION + " changed", store=other, now=1700000000)
        stale = self.reply()
        self.assertEqual(stale["request"], first["request"])
        self.assertNotEqual(first["request"], second["request"])
        self.invoke(record(), stale, store=other, now=1700000001, code=2)
        self.assertEqual(self.invoke(("inspect", "--id", ID), store=other, now=1700000001), second)

    def test_publication_rechecks_deadline_after_sync(self):
        start = 1700000000
        self.invoke(ask(), QUESTION, now=start)
        self.invoke(("cancel", "--id", ID), code=2, now=start, stall=True)
        self.assertFalse((self.store / (ID + ".result.json")).exists())

    def test_mismatched_or_forged_replies_leave_the_question_pending(self):
        original = self.invoke(ask(), QUESTION)
        self.invoke(record(base="e" * 40), self.reply(), code=2)
        duplicate = '{"by":"gemini",' + json.dumps(self.reply())[1:]
        for body in (self.reply(key="f" * 16), self.reply(by="gemini"), self.reply(by="chatgpt"),
                     duplicate, self.reply(text="é" * 4097), self.reply(text="private-answer\x00"),
                     self.reply(outcome="approved"), dict(self.reply(), authorized=True),
                     dict(self.reply(), verified_identity=True), self.reply(text="  "),
                     {"id": ID, "by": "claude", "text": TEXT},
                     b'{"text":"private-answer"', b"\xff"):
            self.invoke(record(), body, code=2)
        self.assertEqual(self.inspect(), original)

    def test_ids_labels_baselines_and_private_store_are_checked(self):
        for args in (ask(sender="claude"), ask(recipient="private-invalid"),
                     ask(base="f" * 39), ask(base="G" * 64), ask(key=ID.upper()),
                     ask(key=ID[:-1]), ask(key="../private-invalid")):
            self.invoke(args, QUESTION, code=2)
        self.invoke(("inspect", "--id", ID), code=2)
        missing = self.home / "missing"
        self.invoke(ask(), QUESTION, code=2, store=missing)
        self.assertFalse(missing.exists())
        pending = self.invoke(ask(), QUESTION)
        self.store.chmod(0o755)
        self.invoke(("inspect", "--id", ID), code=2)
        self.invoke(record(), self.reply(), code=2)
        self.store.chmod(0o700)
        self.assertEqual(self.inspect(), pending)

    def test_question_limit_is_in_bytes_and_command_text_stays_inert(self):
        for body in (" ", b"\xff", "é" * 4096 + "x"):
            self.invoke(ask(), body, code=2)
        prefix = "th agent register test\n$(claude)\n"
        exact = prefix + "é" * ((8192 - len(prefix)) // 2)
        exact += "x" * (8192 - len(exact.encode()))
        self.assertEqual(len(exact.encode()), 8192)
        self.assertEqual(self.invoke(ask(), exact)["question"], exact)
        self.invoke(record(), self.reply(text="codex && agy"))

    def test_expiry_is_exclusive_and_duplicate_ask_does_not_extend_it(self):
        start = 1700000000
        deadline = start + 86400
        original = self.invoke(ask(), QUESTION, now=start)
        self.assertEqual(original["expires_at"], deadline)
        self.assertEqual(self.invoke(ask(), QUESTION, now=deadline - 1), original)
        self.invoke(record(), self.reply(), code=2, now=deadline)
        self.invoke(("cancel", "--id", ID), code=2, now=deadline)
        expired = dict(original, status="expired")
        self.assertEqual(self.invoke(("inspect", "--id", ID), now=deadline), expired)
        self.assertEqual(self.invoke(ask(), QUESTION, now=deadline + 100), expired)

    def test_expiry_preserves_a_prior_decision_without_reopening_it(self):
        start = 1700000000
        deadline = self.invoke(ask(), QUESTION, now=start)["expires_at"]
        final = self.invoke(record(), self.reply(outcome="declined"), now=deadline - 1)
        self.assertEqual(self.invoke(record(), self.reply(outcome="declined"), now=deadline), final)
        self.invoke(record(), self.reply(), code=2, now=deadline + 1)
        self.assertEqual(self.invoke(("inspect", "--id", ID), now=deadline + 2), final)

    def test_an_orphaned_answer_cannot_complete_an_unrelated_question(self):
        self.invoke(ask(), QUESTION)
        self.invoke(record(), self.reply())
        request = self.store / (ID + ".json")
        saved = self.store / (ID + ".result.json")
        original = saved.read_bytes()
        request.rename(self.home / "held")
        error = self.invoke(ask(sender="gemini", base="f" * 40), QUESTION + " changed", code=2)
        self.assertEqual(error["reason"], "orphaned_result")
        self.assertFalse(request.exists())
        self.assertEqual(saved.read_bytes(), original)

    def test_a_partial_restore_cannot_move_a_decision_to_another_request(self):
        for cancelled, key in ((False, ID), (True, "ac" * 8)):
            pending = self.invoke(ask(key=key), QUESTION)
            if cancelled:
                decided = self.invoke(("cancel", "--id", key))
            else:
                decided = self.invoke(record(key), self.reply(key))
            path = self.store / (key + ".json")
            original = path.read_bytes()
            for change in ({"base": "f" * 40}, {"question": "other"},
                           {"sender": "gemini"}, {"expires_at": pending["expires_at"] + 1}):
                path.write_text(json.dumps(dict(json.loads(original), **change)))
                self.invoke(("inspect", "--id", key), code=2)
            path.write_bytes(original)
            self.assertEqual(self.inspect(key), decided)

    def test_untrusted_store_and_record_permissions_cannot_expose_content(self):
        pending = self.invoke(ask(), QUESTION)
        indirect = self.store / ".." / self.store.name
        self.invoke(("inspect", "--id", ID), code=2, store=indirect)
        alias = self.home / "alias"
        alias.symlink_to(self.store)
        self.invoke(("inspect", "--id", ID), code=2, store=alias)
        request = self.store / (ID + ".json")
        self.assertEqual(request.stat().st_mode & 0o077, 0)
        request.chmod(0o644)
        self.invoke(("inspect", "--id", ID), code=2)
        request.chmod(0o600)
        held = request.rename(self.home / "held")
        request.symlink_to(held)
        self.invoke(record(), self.reply(), code=2)
        request.unlink()
        held.rename(request)
        self.assertEqual(self.inspect(), pending)

    def test_concurrent_record_and_cancel_have_one_durable_winner(self):
        self.invoke(ask(), QUESTION)
        gate = Barrier(2, timeout=5)

        def race(args, body):
            gate.wait()
            return self.invoke(args, body, code=None)

        with ThreadPoolExecutor(2) as pool:
            responses = [pool.submit(race, record(), self.reply()),
                         pool.submit(race, ("cancel", "--id", ID), b"")]
        results = [item.result() for item in responses]
        winners = [item for item in results if item["status"] != "blocked"]
        self.assertEqual(len(winners), 1)
        winner = winners[0]
        self.assertIn(winner["status"], ("reviewed", "cancelled"))
        self.assertEqual(winner["reply"], self.reply() if winner["status"] == "reviewed" else None)
        self.assertEqual(self.inspect(), winner)
        self.assertEqual(self.invoke(ask(), QUESTION), winner)


if __name__ == "__main__":
    unittest.main()
