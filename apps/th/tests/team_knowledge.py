"""Share a reviewed check with a second isolated CLI home and Git checkout."""
import json
import os
from pathlib import Path
import subprocess
import sys
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from team_agent import completed, device


def run(client, *args):
    # Reproduction uses only the receiving checkout and its own home.
    env = dict(HOME=str(client.home), PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1")
    return subprocess.check_output(args, cwd=client.project, env=env, timeout=8,
                                   stdin=subprocess.DEVNULL).decode()


def reproduce(client, script):
    for state, outcome in [("fresh", "accept"), ("expired", "reject")]:
        result = run(client, sys.executable, "-IB", script, state)
        assert result.strip() == outcome


with device("alex", "author") as author, device("blair", "reader") as reader:
    for client in [author, reader]:
        client.cli("init", client.project, "--team", "demo")
    assert author.cli("whoami")["account_id"] == "alex"
    assert reader.cli("whoami")["account_id"] == "blair"

    draft, secret, chat = ["private-" + uuid.uuid4().hex for _ in range(3)]

    def public(text):
        assert not any(item in text for item in (draft, secret, chat)), "private marker escaped"

    private = author.project / ".local"
    private.mkdir(exist_ok=True)
    (private / "draft").write_text(draft)
    (private / "dummy-credential").write_text(secret)
    earlier = dict(id="unrelated", status="completed", completedAt=1, itemsView="full",
                   items=[dict(type="agentMessage", text=chat)])
    author.profile.write_text(json.dumps(dict(cwd=str(author.project), turns=[earlier])))
    other = author.project / "docs/other.md"
    other.parent.mkdir(exist_ok=True)
    other.write_text("Unselected public change.\n")
    skill = Path(".agents/skills/check-signin")
    (author.project / skill).mkdir(parents=True)
    guide, script = skill / "SKILL.md", skill / "check.py"
    (author.project / guide).write_text(
        "---\nname: check-signin\ndescription: Check a synthetic sign-in state.\n---\n"
        "Run python3 -IB check.py STATE from this directory. Only fresh should be accepted.\n")
    (author.project / script).write_text(
        'import sys\nprint("accept" if sys.argv[1] == "fresh" else "reject")\n')
    reproduce(author, script)
    selected = {str(guide), str(script)}
    preview = author.cli("publish", "--all", "--dry-run")
    assert set(preview["paths"]) == selected | {"docs/other.md"}
    review = author.cli("publish", skill, "--review", "-m", "Verify sign-in states")
    assert set(review["paths"]) == selected
    public(json.dumps([preview, review]))
    published = author.cli("publish", "--confirm", review["review_id"])
    assert published["tree"] == review["expected_tree"] and published["status"] == "confirmed"
    commit = published["commit"]
    assert not (reader.project / script).exists()
    public(json.dumps(reader.cli("sync")))
    changes = run(reader, "git", "diff-tree", "--no-commit-id", "-r", "--name-only", commit)
    assert set(changes.splitlines()) == selected
    public(run(reader, "git", "show", "--format=full", commit))
    assert not (reader.project / "docs/other.md").exists()
    for path in (guide, script):
        assert (reader.project / path).read_bytes() == (author.project / path).read_bytes()
    assert not (reader.home / ".th/agents/registry.json").exists()
    assert not (reader.home / ".th/daemon/control.sock").exists()
    reproduce(reader, script)

    # A separate notice carries just the selected revision. No previous
    # native turn, private note or unrelated change belongs in the message.
    author.enroll()
    destination = reader.enroll()["peer_id"]
    public(json.dumps(reader.cli("agent", "find", "--team", "demo")))
    text = "Check published revision " + commit
    request = author.cli("agent", "tell", "--team", "demo", destination, text)
    assert not request["listener_ready"]
    author.cli("daemon", "start")
    rid = request["request_id"]
    author.wait(rid, "notice stored", lambda r: r["remote"]["stored"])
    reader.cli("daemon", "start")
    row = reader.wait(rid, "one notice", lambda r: completed(r, "question_attempt"))
    assert row["text"] == text and len(reader.turns()) == 1
    for client in [author, reader]:
        public(json.dumps(client.cli("agent", "inbox")))
        public(json.dumps(client.cli("daemon", "status")))
        client.cli("agent", "unregister", client.project.name)
        client.wait_routes(0)
    public(json.dumps(reader.turns()))
    assert len(author.turns()) == 1 and author.turns()[0] == earlier
    for path in reader.home.rglob("*"):
        if path.is_file() and not path.is_symlink():
            public(path.read_bytes().decode(errors="ignore"))
    print("One reviewed commit", commit, "with two files. Both members reproduced both cases. "
          "Private draft, dummy credential and prior turn stayed local.", flush=True)
