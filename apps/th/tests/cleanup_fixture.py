"""Keep active, pending, rollback, unowned and offline data through housekeeping."""
import fcntl
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import schema_check

cli = Path(sys.argv[1]).resolve()
old = int(time.time()) - 40 * 86400


def age(p):
    os.utime(p, (old, old))


def th(*args):
    result = subprocess.run([cli, "--json", *args], cwd=home, env=env,
                            capture_output=True, text=True, timeout=20)
    assert result.returncode == 0, (args, result.returncode, result.stdout)
    data = json.loads(result.stdout)["data"]
    schema_check.check(args, data)
    return data


def release(version):
    dest = store / "releases" / version
    (dest / "skills/th").mkdir(parents=True)
    shutil.copy(sys.argv[2], dest / "th")
    (dest / "VERSION").write_text(version + "\n")
    (dest / "skills/th/SKILL.md").write_text("fixture")
    files = ["th", "VERSION", "skills/th/SKILL.md"]
    (dest / "manifest").write_text("".join(
        hashlib.sha256((dest / f).read_bytes()).hexdigest() + "  " + f + "\n" for f in files))
    return dest


with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    env = dict(os.environ, HOME=str(home), TH_AUTO_UPDATE="0", GIT_CONFIG_GLOBAL=os.devnull)
    store = home / ".th"
    local_id = th("init", "daily")["local_id"]
    offline = th("init", "offline")["local_id"]
    (home / "offline").rename(home / "detached")
    locations = [release(f"0.1.{n}") for n in range(9)]
    # A newer unexecutable copy must not replace the last usable rollback.
    (locations[6] / "th").chmod(0o600)
    (store / "current").symlink_to("releases/0.1.7")
    (store / "pending").symlink_to("releases/0.1.8")
    (locations[0] / "notes").write_text("private")
    (locations[1] / "th").write_text("modified")
    (locations[2] / "manifest").unlink()
    (locations[2] / "manifest").symlink_to(locations[1] / "manifest")
    logdir = store / "logs/schedules" / local_id / hashlib.sha256(b'"check"').hexdigest()
    logdir.mkdir(parents=True)
    def log():
        p = logdir / f"1234567890-{uuid.uuid4()}.json"
        p.write_text(json.dumps(dict(task="check", local_id=local_id, run_id=str(uuid.uuid4()))))
        return p
    expired, fresh = log(), log()
    age(expired)
    stage = store / ".stage.abcdefgh"
    stage.mkdir()
    (stage / "latest").write_text("0.1.1")
    age(stage / "latest")
    age(stage)
    link = store / ".stage.abcdef12"
    link.symlink_to(locations[0])
    session = store / "credentials/fixture"
    session.parent.mkdir(exist_ok=True)
    session.write_text("keep")
    age(session)
    assert not (store / "update.lock").exists()
    assert not th("cleanup", "--dry-run", "--workspace", "daily")["removed"]
    proc = subprocess.Popen([locations[3] / "th"], env=dict(env, TH_FIXTURE_HOLD="1"))
    try:
        time.sleep(.2)
        assert proc.poll() is None
        plan = th("cleanup", "--dry-run")
        expected = {str(expired), str(locations[4]), str(stage)}
        assert {r["path"] for r in plan["candidates"]} == expected, plan
        assert not plan["removed"] and not (store / "update.lock").exists()
        assert any(r["reason"] == "WORKSPACE_UNAVAILABLE" for r in plan["protected"])
        with (store / "update.lock").open("w") as held:
            fcntl.flock(held.fileno(), fcntl.LOCK_EX)
            busy = th("cleanup", "--dry-run")
            assert busy["warnings"][0]["code"] == "BUSY"
        applied = th("cleanup")
        assert {r["path"] for r in applied["removed"]} == expected, applied
        assert not th("cleanup")["removed"]
        assert session.read_text() == "keep" and link.is_symlink() and fresh.exists()
        assert all(p.exists() == (i != 4) for i,p in enumerate(locations))
        assert not expired.exists() and not stage.exists()
        assert len(th("workspace", "list")["items"]) == 2
    finally:
        proc.terminate()
        proc.wait(timeout=5)
