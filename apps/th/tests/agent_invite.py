"""Exercise the installed CLI protocol with disposable identities and a real local journal."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import fcntl
import json
import sys
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agent_fixture as f
from agent_fixture import agent, thread


def new_id():
    return str(uuid.uuid4())


def register(actor, name):
    return agent(actor, "register", name, "--charter", "Check an independent decision")["peer"]


def exercise():
    lead, other, target, extra = [thread("shared") for _ in range(4)]
    remote = thread("unrelated")
    register(lead, "initiator")
    register(other, "second")
    peer = register(target, "reviewer")
    foreign = register(remote, "unrelated")
    assert agent(extra, "invite", "chatgpt", reject=True) == "AGENT_ACCESS_REQUIRED"
    assert not agent(lead, "list", "--bound")["items"]
    # A matching name, checkout or even the only active reviewer is not a binding.
    assert agent(lead, "invite", "chatgpt", "--existing")["targets"][0]["peer_id"] is None
    assert agent(lead, "invite", "chatgpt", "--peer", foreign["peer_id"], reject=True)
    assert agent(lead, "invite", "claude", "--peer", peer["peer_id"], reject=True)
    assert agent(lead, "invite", "chatgpt", "--project", str(f.projects[remote]), reject=True)
    assert agent(lead, "ask", "--desktop", "chatgpt", "Check", reject=True)
    for args in [("gemini", "gemini"), ("zed",), ("chatgpt", "--new", "--existing"),
                 ("gemini", "--blind", "--peer", peer["peer_id"]),
                 ("gemini", "claude", "--peer", peer["peer_id"])]:
        assert agent(lead, "invite", *args, reject=True)
    assert agent(lead, "tell", "--desktop", "chatgpt", "Check", "--team", "test", reject=True)
    preview = new_id()
    plan = agent(lead, "invite", "gemini", "claude", "--task", "Design", "--dry-run", "--request-id", preview)
    assert plan["dry_run"] and len(plan["targets"]) == 2
    assert agent(lead, "status", preview, reject=True) == "UNKNOWN_REQUEST"
    assert f.home.as_posix() not in json.dumps(plan)
    key = new_id()
    args = ("invite", "chatgpt", "--peer", peer["peer_id"], "--task", "Check", "--request-id", key)
    with ThreadPoolExecutor(2) as pool:
        a, b = pool.map(lambda _: agent(lead, *args), range(2))
    child = a["targets"][0]["request_id"]
    assert b["targets"][0]["request_id"] == child and child != key
    assert agent(lead, "status", child)["recipient"]["peer_id"] == peer["peer_id"]
    assert agent(lead, "status", key)["targets"][0]["peer_id"] == peer["peer_id"]
    assert len(agent(target, "inbox")["items"]) == 1
    assert agent(lead, "invite", "chatgpt", "Different", "--request-id", key, reject=True) == "REQUEST_ID_CONFLICT"
    assert agent(other, "status", key, reject=True) == "AGENT_ACCESS_REQUIRED"
    assert agent(other, "cancel", key, reject=True) == "AGENT_ACCESS_REQUIRED"
    assert agent(other, "ask", "--desktop", "chatgpt", "No grant", reject=True)
    assert not agent(other, "list", "--bound")["items"]
    assert [p["peer_id"] for p in agent(lead, "list", "--bound")["items"]] == [peer["peer_id"]]
    assert agent(lead, "invite", "chatgpt", "--existing")["targets"][0]["peer_id"] == peer["peer_id"]
    question = agent(lead, "ask", "--desktop", "chatgpt", "Follow-up")
    assert question["recipient"]["peer_id"] == peer["peer_id"]
    locks = f.home / ".th/agents/locks"
    with (locks / child).open("rb") as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        result = agent(lead, "cancel", key)
        assert result["stage"] == "withdrawal_pending", result["stage"]
        assert not agent(lead, "status", child)["authorized"]
    agent(lead, "cancel", key)
    assert agent(lead, "status", child)["cancelled"]
    assert agent(lead, "recover", key)["cancelled"]
    assert not agent(lead, "status", question["request_id"])["cancelled"]
    pending = agent(lead, "invite", "claude", "gemini", "--task", "Design")
    assert len(pending["targets"]) == 2
    assert all(t["peer_id"] is None and t["next_action"] for t in pending["targets"])
    assert agent(lead, "invite", "claude")["targets"][0]["blocker"] == "INVITATION_PENDING"
    agent(lead, "cancel", pending["request_id"])
    first = agent(other, "invite", "chatgpt", "--new", "--task", "Inspect")
    ticket = first["targets"][0]["invitation"]
    assert agent(remote, "register", "--invitation", ticket, reject=True)
    assert agent(target, "register", "--invitation", ticket, reject=True)
    receipt = agent(extra, "register", "--invitation", ticket)
    assert receipt["registered"]
    assert agent(extra, "register", "--invitation", ticket)["peer"] == receipt["peer"]
    assert agent(other, "recover", first["request_id"])["targets"][0]["peer_id"] == receipt["peer"]["peer_id"]
    assert len(agent(extra, "inbox")["items"]) == 1
    assert agent(lead, "tell", "--desktop", "chatgpt", "Note")["recipient"]["peer_id"] == peer["peer_id"]
    # An interrupted explicit choice cannot overwrite a newer preference.
    newer = thread("shared")
    newest = register(newer, "latest")
    delayed = thread("shared")
    old = register(delayed, "later")
    profile = f.native(delayed)
    f.save(delayed, dict(profile, mode="archived"))
    earlier = agent(lead, "invite", "chatgpt", "--peer", old["peer_id"])
    assert earlier["targets"][0]["blocker"]
    agent(lead, "invite", "chatgpt", "--peer", newest["peer_id"])
    f.save(delayed, profile)
    assert agent(lead, "recover", earlier["request_id"])["targets"][0]["blocker"] == "AGENT_CHANGED"
    assert agent(lead, "list", "--bound")["items"][0]["peer_id"] == newest["peer_id"]
    assert agent(lead, "ask", "--desktop", "chatgpt", "Follow-up", "--request-id", question["request_id"])["recipient"]["peer_id"] == peer["peer_id"]
    assert agent(lead, "invite", "chatgpt", "--blind")["targets"][0]["blocker"] == "CONTEXT_ISOLATION_UNVERIFIED"
    agent(lead, "invite", "chatgpt", "--peer", old["peer_id"], "--temporary")
    assert agent(lead, "list", "--bound")["items"][0]["peer_id"] == newest["peer_id"]
    agent(newer, "unregister", "latest")
    agent(target, "unregister", "reviewer")
    assert not agent(lead, "list", "--bound")["items"]
    assert agent(lead, "ask", "--desktop", "chatgpt", "Don't redirect", reject=True)
    assert agent(lead, "invite", "chatgpt")["targets"][0]["blocker"] == "AGENT_CHANGED"
    assert agent(lead, "status", child)["recipient"]["peer_id"] == peer["peer_id"]


def interrupted_handoffs():
    lead = thread("handoff")
    register(lead, "lead")
    directory = f.home / ".th/agents"
    # An issued click without an observed target is neither a new activation
    # opportunity nor permission to reuse a ticket at a different host.
    launch = agent(lead, "invite", "gemini", "claude", "--task", "Measure")
    path = directory / "invitations" / (launch["request_id"] + ".json")
    batch = json.loads(path.read_text())
    gem, claude = batch["targets"]
    gem.update(activation="launched", blocker="AGENT_OUTCOME_UNCERTAIN")
    path.write_text(json.dumps(batch))
    for verb in ["status", "recover", "recover"]:
        pending, other = agent(lead, verb, batch["id"])["targets"]
        assert pending["stage"] == "uncertain" and not pending["invitation"]
        assert other["stage"] == "awaiting_registration" and other["invitation"] == claude["ticket"]
        assert not list((directory / "requests").glob("*.json"))
    assert agent(lead, "register", "--invitation", claude["ticket"], reject=True)
    prior = register(thread("handoff"), "prior")
    assert agent(lead, "ask", prior["peer_id"], "Wrong namespace", "--request-id",
                 batch["id"], reject=True) == "REQUEST_ID_CONFLICT"
    assert not agent(lead, "inbox")["items"]
    assert agent(lead, "cancel", batch["id"])["cancelled"]
    assert agent(thread("handoff"), "register", "--invitation", gem["ticket"], reject=True)
    assert not agent(lead, "list", "--bound")["items"]
    # Pin a provisional assignment before the registry commit. Simulate an
    # interrupted commit by restoring this fixture's earlier registry image.
    with ThreadPoolExecutor(2) as pool:
        parallel = list(pool.map(lambda _: agent(lead, "invite", "chatgpt"), range(2)))
    first, second = sorted(parallel, key=lambda row: row["stage"] == "blocked")
    assert second["targets"][0]["pending_invitation"] == first["request_id"]
    ticket = first["targets"][0]["invitation"]
    registry = directory / "registry.json"
    original = registry.read_bytes()
    recipient = thread("handoff")
    granted = agent(recipient, "register", "--invitation", ticket)["peer"]
    registry.write_bytes(original)
    assert agent(thread("handoff"), "register", "--invitation", ticket, reject=True)
    assert agent(recipient, "register", "--invitation", ticket)["peer"] == granted
    assert agent(lead, "recover", first["request_id"])["stage"] == "complete"
    assert agent(lead, "list", "--bound")["items"][0]["peer_id"] == granted["peer_id"]
    assert not agent(lead, "inbox")["items"]
    # Revocation cannot be undone by reusing a ticket or recovering a parent.
    agent(recipient, "unregister", granted["name"])
    assert agent(recipient, "register", "--invitation", ticket, reject=True)
    assert not agent(lead, "list", "--bound")["items"]
    assert agent(lead, "recover", first["request_id"])["stage"] == "blocked"


if __name__ == "__main__":
    with f.session():
        exercise()
    with f.session():
        interrupted_handoffs()
