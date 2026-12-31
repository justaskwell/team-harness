"""A local answer can continue its original run only in the exact native turn."""
import sys
import uuid
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from autopilot import call, f, ready, register
from agent_orders import held_response


def delegated_turns():
    actor = f.thread("delegated")
    register(actor, "delegated")
    plan = dict(goal="Review a sample", criteria=["Checked"])
    pending = call(actor, "plan", **plan)["start"]
    profile = f.native(actor)
    for name in ("create_thread", "send_message_to_thread"):
        profile["turns"][-1]["items"] = [
            dict(type="functionCallOutput", namespace="codex_app", kind="delegation",
                 name=name, output="private-marker"),
            dict(type="agentMessage"),
        ]
        f.save(actor, profile)
        for attempt in [dict(action="plan", **plan), pending]:
            assert call(actor, **attempt, reject=True) == "AUTOPILOT_DIRECT_INPUT_REQUIRED"
    assert not (f.home / ".th/agents/autopilot" / (pending["run"] + ".json")).exists()
    assert not f.submissions(actor)


def exercise():
    owner, guest = f.thread("returns"), f.thread("returns")
    register(owner, "caller")
    peer = register(guest, "reviewer")
    plan = dict(goal="Verify the response", criteria=["One return"],
                members=[dict(kind="self", role="lead", lead=True),
                         dict(kind="name", target="reviewer", role="review", review=True)],
                max_sends=1)
    first, other = [call(owner, **call(owner, "plan", **plan)["start"])["run"] for _ in range(2)]
    pending = call(owner, "plan", **plan)["start"]
    request = str(uuid.uuid4())
    call(owner, "send", run=first, version=1, request_id=request,
         to=peer["peer_id"], purpose="review", text="Inspect this sample.")
    ready(owner, "running")
    ready(guest, "running")
    assert f.th("daemon", "start")["listener_ready"]
    assert f.wait(guest, request, "question_attempt", "running")["current_input"]
    f.agent(guest, "reply", request, "Reviewed")
    ready(guest, "cold")
    answer = f.wait(owner, request, "reply_attempt", "running")
    assert answer["current_input"] and answer["authorized"]
    assert call(owner, "status", run=first)["state"] == "active"
    assert call(owner, "status", run=other, reject=True) == "AGENT_ACCESS_REQUIRED"
    assert call(owner, **pending, reject=True) == "AGENT_ACCESS_REQUIRED"
    # A copied reference with a different client ID, edited content or a
    # later native turn cannot become a regular command or keep the proof.
    original = f.native(owner)
    for kind in ("copy", "edited", "later"):
        changed = deepcopy(original)
        turn = changed["turns"][-1]
        if kind == "copy":
            turn["items"][0]["clientId"] = str(uuid.uuid4())
        elif kind == "edited":
            turn["items"][0]["content"][0]["text"] += " extra text"
        else:
            turn["id"] = str(uuid.uuid4())
        f.save(owner, changed)
        assert call(owner, "status", run=first, reject=True) == "AGENT_ACCESS_REQUIRED"
        assert call(owner, "plan", **plan, reject=True) == "AGENT_ACCESS_REQUIRED"
    assert len(f.submissions(owner)) == len(f.submissions(guest)) == 1


def withdraw_during_preflight():
    owner, lead, guest = [f.thread("withdraw") for _ in range(3)]
    register(owner, "owner")
    speaker = register(lead, "lead")
    peer = register(guest, "reviewer")
    plan = call(owner, "plan", goal="Review", criteria=["Sample"], max_sends=2,
                members=[dict(kind="name", target="lead", role="lead", lead=True),
                         dict(kind="name", target="reviewer", role="review", review=True)])
    run = call(owner, **plan["start"])["run"]
    request = str(uuid.uuid4())
    ready(lead, "running")
    call(owner, "send", run=run, version=1, request_id=request,
         to=speaker["peer_id"], purpose="coordinate", text="Review a sample.")
    assert f.th("daemon", "start")["listener_ready"]
    assert f.wait(lead, request, "question_attempt", "running")["current_input"]
    # The input stays live while the sender withdraws the question.
    # Preflight must not hold the registry lock or admit this follow-up.
    next_id = str(uuid.uuid4())
    with ThreadPoolExecutor(1) as pool:
        with held_response(guest, "thread/read") as wait:
            send = pool.submit(call, lead, "send", run=run, version=1,
                               request_id=next_id, to=peer["peer_id"], purpose="review",
                               text="Check another example.", reject=True)
            wait()
            assert not f.agent(owner, "cancel", request)["authorized"]
        assert send.result() == "AGENT_ACCESS_REQUIRED"
    assert not (f.home / ".th/agents/requests" / (next_id + ".json")).exists()
    assert not f.submissions(guest)


def preflight_changes():
    owner, target = f.thread("preflight"), f.thread("preflight")
    register(owner, "owner")
    peer = register(target, "reviewer")
    plan = call(owner, "plan", goal="Verify", criteria=["Sample"], max_sends=1,
                members=[dict(kind="self", role="lead", lead=True),
                         dict(kind="name", target="reviewer", role="review", review=True)])
    run = call(owner, **plan["start"])["run"]
    request = dict(run=run, version=1, request_id=str(uuid.uuid4()),
                   to=peer["peer_id"], purpose="review", text="Inspect this sample.")
    original = f.native(owner)
    for change in ("turn", "input", "stopped", "approval"):
        f.save(owner, original)
        with ThreadPoolExecutor(1) as pool:
            with held_response(target, "thread/read") as wait:
                send = pool.submit(call, owner, "send", reject=True, **request)
                wait()
                changed = deepcopy(original)
                turn = changed["turns"][-1]
                if change == "turn":
                    turn["id"] = str(uuid.uuid4())
                elif change == "input":
                    turn["items"][0]["content"][0]["text"] = "A different task"
                elif change == "stopped":
                    turn.update(status="interrupted", completedAt=123)
                else:
                    changed["mode"] = "approval"
                f.save(owner, changed)
            assert send.result() in ("AGENT_ACCESS_REQUIRED", "AGENT_HOST_STOPPED", "AGENT_HOST_APPROVAL")
        assert not (f.home / ".th/agents/requests" / (request["request_id"] + ".json")).exists()
    # The same reservation can proceed only after restoring live authority.
    f.save(owner, original)
    saved = call(owner, "send", **request)
    assert saved["remaining"] == 0 and len(saved["requests"]) == 1


def writer_handoff():
    owner, writer, qa = [f.thread("develop") for _ in range(3)]
    register(owner, "lead")
    dev=register(writer,"author")
    examiner=register(qa,"examiner")
    plan = call(owner, "plan", goal="Show the output", criteria=["Visible zero"],
                members=[dict(kind="self",role="decide",lead=True),
                         dict(kind="name",target="author",role="make sample",write=True),
                         dict(kind="name",target="examiner",role="inspect",qa=True)],
                max_sends=2, mode='develop')
    run = call(owner, **plan['start'])['run']
    question = str(uuid.uuid4())
    call(owner, "send", run=run, version=1, request_id=question, purpose="develop",
         to=dev["peer_id"], text="Show zero")
    ready(owner, "running")
    ready(writer, "running")
    f.th("daemon","start")
    f.wait(writer, question, "question_attempt", "running")
    f.agent(writer, "reply", question, "display 0")
    ready(writer,"cold")
    f.wait(owner, question, "reply_attempt", "running")
    call(owner, 'decide', run=run, version=1, decision='sample', basis='Display 0')
    call(owner, 'send', run=run, version=2, request_id=str(uuid.uuid4()),
         purpose='qa', to=examiner["peer_id"], text='Check display')
    assert call(owner, 'status', run=run)['remaining']==0
    call(owner, 'narrow', run=run)
    assert call(owner, 'status', run=run, reject=True)
    assert not f.agent(owner,'status',question)['authorized']

if __name__ == "__main__":
    for scenario in (preflight_changes, delegated_turns, exercise, writer_handoff, withdraw_during_preflight):
        with f.session():
            scenario()
