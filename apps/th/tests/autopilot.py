"""Local task ownership, model interpretation boundary and durable delivery guards."""
import json
from pathlib import Path
import sys
import uuid
sys.path.insert(0, str(Path(__file__).resolve().parent))
import agent_fixture as f

def call(who, action, reject=False, **kwargs):
    return f.agent(who, 'autopilot', stdin=json.dumps(dict(action=action, **kwargs)), reject=reject)

def verified_reply(actor, request):
    # The first status read can span two different snapshots. For example,
    # the question finishes while the first reply turn becomes visible.
    # Receiving "running" alone does not prove it is the current input.
    row = f.wait(actor, request, "reply_attempt", "running")
    attempt = row["reply_attempt"]
    assert row["authorized"] and not row["cancelled"]
    if not row["current_input"]:
        assert not row["blocker"] and attempt["turn_id"]
        row = f.agent(actor, "status", request)
        again = row["reply_attempt"]
        assert again["stage"] == "running"
        assert (again["id"], again["turn_id"]) == (attempt["id"], attempt["turn_id"])
    assert row["authorized"] and row["current_input"] and not row["cancelled"]
    return row


def active(who):
    profile=f.native(who)
    profile['turns']=[dict(id=str(uuid.uuid4()), itemsView='full', status='inProgress', completedAt=None,
        items=[dict(type='userMessage',content=[dict(type='text',text='Coordinate the project',text_elements=[])])])]
    f.save(who,profile)

def register(who, name, *flags):
    active(who)
    return f.agent(who, 'register', name, '--charter', 'Product scope checks', *flags)['peer']

def exercise():
    a, b, c, d, other = [f.thread('sample') for _ in range(5)]
    host = register(a, 'caller')
    lead = register(b, 'coord')
    dev = register(c, 'developer')
    qa = register(d, 'requirements')
    register(other, 'outsider')
    common = dict(goal="Compare prices", criteria=["Contract: zero is a price"])
    one = call(a, 'plan', **common)
    assert one['state'] == 'planned' and len(one['members']) == 1
    assert one['members'][0]['peer_id'] == host['peer_id']
    assert call(a,'status',run=one['run'],reject=True)
    plan = one['start']
    assert call(a, **(plan | dict(goal='Publish')), reject=True)
    active = call(a, **plan)
    assert active == call(a, **plan)
    task = dict(run=active['run'], version=active['version'])
    assert call(a,'decide',**task,decision='end',basis='No changes needed')['state']=='ended'
    assert call(a,'decide',**task,decision='advance',basis='retired',reject=True)
    f.agent(a, 'invite', 'chatgpt', '--peer', qa['peer_id'])
    members = [dict(kind="name",target="coord",role="lead",lead=True),
               dict(kind="id",target=dev['peer_id'],role="implement",write=True),
               dict(kind="host",target="codex",role="challenge and test",review=True,qa=True)]
    group = call(a,'plan',members=members,mode='develop',max_sends=4,**common)
    assert [m['peer_id'] for m in group['members']] == [p['peer_id'] for p in (lead,dev,qa)]
    state = call(a, **group['start'])
    r = state['run']
    v = state['version']
    assert call(other, 'status', run=r, reject=True)
    assert call(a,'decide',run=r,version=v,decision='finish',basis="I am the requester",reject=True)
    assert call(c,'assess',run=r,version=v,verdict='pass',basis='Self-test',reject=True)
    assert call(b,'decide',run=r,version=v,decision='finish',basis='Guess',reject=True)
    call(d,'assess',run=r,version=v,verdict='concern',basis='No rule for absent prices')
    assert call(b,'decide',run=r,version=v,decision='sample',basis='no work returned',reject=True)=='AUTOPILOT_WRITER_REQUIRED'
    ready(c,"running")
    f.th("daemon","start")
    def write_sample(revision):
        token=str(uuid.uuid4())
        call(b,'send',run=r,version=revision,to=dev['peer_id'],purpose='develop',
             text='Implement a price example',request_id=token)
        assert f.wait(c,token,'question_attempt','running')['current_input']
        f.agent(c,'reply',token,'Example returned')
        ready(c,"running")
    write_sample(v)
    current=call(b,'decide',run=r,version=v,decision='sample',basis='revision 1 preserves zero')
    v2=current['version']
    assert v2>v
    assert call(d,'assess',run=r,version=v,verdict='pass',basis='old',reject=True)
    call(d,'assess',run=r,version=v2,verdict='fail',basis='Zero was hidden')
    assert call(b,'decide',run=r,version=v2,decision='finish',basis='ignore',reject=True)
    assert call(d,'assess',run=r,version=v2,verdict='pass',basis='override',reject=True)
    work=call(b,'decide',run=r,version=v2,decision='advance',basis='Keep zero')['version']
    assert call(b,'decide',run=r,version=work,decision='sample',basis='old reply',reject=True)=='AUTOPILOT_WRITER_REQUIRED'
    write_sample(work)
    v3=call(b,'decide',run=r,version=work,decision='sample',basis='revision 2')['version']
    call(d,'assess',run=r,version=v3,verdict='pass',basis='Current fixture matches contract')
    assert call(b,'send',run=r,version=v3,to=dev['peer_id'],purpose='develop',
                text='new artifact behind the same approval',request_id=str(uuid.uuid4()),reject=True)
    # A reviewer who also tests cannot carry the v1 scope review into v3.
    assert call(b,'decide',run=r,version=v3,decision='finish',basis='QA alone',reject=True)=='AUTOPILOT_EVIDENCE_REQUIRED'
    call(d,'assess',run=r,version=v3,verdict='clear',basis='No new assumptions on v3')
    done=call(b,'decide',run=r,version=v3,decision='finish',basis='Verified fixture and coverage')
    assert done['state']=='finished'
    assert call(a,**group['start'])['state']=='finished'
    assert str(f.home) not in json.dumps(done)

def delivery():
    contact, lead, dev, alt = [f.thread("pilot") for _ in range(4)]
    register(contact,"contact")
    l=register(lead,"leader")
    w=register(dev,"writer")
    goal=dict(goal='Review one sample',criteria=['zero stays zero'],mode='develop',max_sends=2,
              members=[dict(kind="name",target="leader",role="lead",lead=True),
                       dict(kind="name",target="writer",role="code",write=True)])
    preview=call(contact,'plan',**goal)
    later=call(contact,'plan',**goal)
    run=call(contact,**preview['start'])['run']
    assert call(contact,'stop',run=run,approve=True,reject=True)
    def req(peer,kind):
        return dict(run=run,version=1,to=peer['peer_id'],purpose=kind,text="Check the fixture",request_id=str(uuid.uuid4()))
    kickoff=req(l,'coordinate')
    assert call(dev,'send',**kickoff,reject=True)
    assert call(contact,'send',**kickoff)['remaining']==1
    assert call(contact,'send',**kickoff)['remaining']==1
    assert call(contact,'send',**(kickoff|dict(text="Changed")),reject=True)
    assert call(lead,'send',**req(w,'develop'))['remaining']==0
    assert call(lead,'decide',run=run,version=1,decision='sample',basis='premature',reject=True)
    assert call(lead,'send',**req(w,'consult'),reject=True)=='AUTOPILOT_LIMIT'
    assert call(dev,'stop',run=run,reject=True)
    assert call(contact,'narrow',run=run)['state']=='discussion_only'
    assert not f.agent(lead,'status',kickoff['request_id'])['authorized']
    assert call(contact,'stop',run=run)['state']=='stopped'
    assert call(contact,'stop',run=run)['state']=='stopped'
    assert call(lead,'decide',run=run,version=1,decision='advance',basis='restart',reject=True)
    pending=call(contact,**later['start'])['run']
    newer=call(contact,'plan',**goal)
    current=register(alt,'writer','--replace',w['revision'])
    assert w['peer_id']==current['peer_id'] and w['revision']!=current['revision']
    assert call(contact,**newer['start'],reject=True)
    assert call(lead,'send',**(req(w,'develop')|dict(run=pending)),reject=True)
    assert call(alt,'status',run=pending,reject=True)
    assert call(contact,'stop',run=pending)['state']=='stopped'
    for actor in (lead,dev):
        profile=f.native(actor)
        profile['turns'][-1].update(status="completed",completedAt=1)
        f.save(actor,profile)
    assert f.th("daemon","start")["listener_ready"]
    r=f.agent(contact,'ask',l['peer_id'],'unrelated live control')
    f.wait(contact,r['request_id'],'question_attempt','completed')
    assert len(f.submissions(lead))==1
    assert not (f.home/(dev+'.events.jsonl')).exists() or not f.submissions(dev)
    assert call(contact,'status',run=run)['state']=='stopped'


def ready(actor, mode):
    profile = f.native(actor)
    profile['turns'][-1].update(status='completed', completedAt=1)
    profile['mode']=mode
    f.save(actor, profile)

def scoped_exchange():
    contact, lead, reviewer = [f.thread("sample") for _ in range(3)]
    register(contact, "operator")
    speaker=register(lead, "manager")
    checker=register(reviewer, "qa")
    goal=dict(goal='Compare prices',criteria=['Zero is a price'],max_sends=2,
              members=[dict(kind='name',target='manager',role='decide',lead=True),
                       dict(kind='name',target='qa',role='test',qa=True)])
    def start():
        return call(contact,**call(contact,'plan',**goal)['start'])['run']
    first, other=start(),start()
    ready(lead,'running')
    ready(reviewer,'running')
    msg=str(uuid.uuid4())
    call(contact,'send',run=first,version=1,to=speaker['peer_id'],request_id=msg,purpose='coordinate',text='Choose a sample')
    f.th("daemon","start")
    status=f.wait(lead,msg,"question_attempt","running")
    assert status['current_input'] and status['authorized']
    assert call(lead,'plan',**goal,reject=True)
    assert call(lead,'status',run=other,reject=True)
    progress=call(lead,'decide',run=first,version=1,decision='sample',basis='v1: outputs zero')
    assert progress['version']==2
    assert call(lead,'status',run=first)['state']=='active'
    verify=str(uuid.uuid4())
    call(lead,'send',run=first,version=2,to=checker['peer_id'],request_id=verify,purpose='qa',text='Check zero')
    assert f.wait(reviewer,verify,'question_attempt','running')['current_input']
    assert call(reviewer,'assess',run=first,version=2,verdict='pass',basis='0 == 0')['review']
    assert call(reviewer,'decide',run=first,version=2,decision='end',basis='not the lead',reject=True)
    call(contact,'stop',run=first)
    assert call(reviewer,'status',run=first,reject=True)
    assert f.agent(reviewer,'reply',verify,'too late',reject=True)
    assert not f.agent(contact,'status',msg)['authorized']
    assert len(f.submissions(lead))==len(f.submissions(reviewer))==1
    assert call(contact,'status',run=other)['state']=='active'
    call(contact,'stop',run=other)


def writer_receipt_expiry():
    # Keep delivery paused. Advance the clock on one fixture receipt at a time.
    lead, dev = f.thread("expiry"), f.thread("expiry")
    register(lead, "manager")
    author = register(dev, "developer")
    plan = call(lead, "plan", mode="develop", goal="Display zero", criteria=["Visible zero"],
                max_sends=3, members=[dict(kind="self", role="lead", lead=True),
                                      dict(kind="name", target="developer", role="code", write=True)])
    run = call(lead, **plan["start"])["run"]

    def answer(version):
        rid = str(uuid.uuid4())
        call(lead, "send", run=run, version=version, request_id=rid, purpose="develop",
             to=author["peer_id"], text="Make a sample")
        f.agent(dev, "reply", rid, "Sample returned")
        path = f.home / ".th/agents/requests" / (rid + ".json")
        return path, json.loads(path.read_text())

    def expire(path, row):
        row["exchange"]["expires_at"] = 1
        f.replace_receipt(path, row)
        assert f.agent(lead, "status", path.stem)["stage"] == "expired"

    def decide(version, decision, reject=False):
        return call(lead, "decide", run=run, version=version, decision=decision,
                    basis="Check the sample", reject=reject)

    first, row = answer(1)
    assert decide(1, "sample")["version"] == 2
    expire(first, row)
    # A higher counter alone is not evidence of a checked decision.
    path = f.home / ".th/agents/autopilot" / (run + ".json")
    task = json.loads(path.read_text())
    boundary = task["events"][0]
    for events in ([], [dict(boundary, version=1)], [dict(boundary, decision="ask_user")]):
        f.replace_receipt(path, dict(task, events=events))
        assert decide(2, "advance", True) == "AUTOPILOT_WRITER_PENDING"
    f.replace_receipt(path, task)
    assert decide(2, "advance")["version"] == 3
    assert decide(3, "sample", True) == "AUTOPILOT_WRITER_REQUIRED"
    second, row = answer(3)
    assert decide(3, "advance")["version"] == 4
    expire(second, row)
    current, row = answer(4)
    original = json.loads(current.read_text())
    expire(current, row)
    for action in ("sample", "advance"):
        assert decide(4, action, True) == "AUTOPILOT_WRITER_PENDING"
    f.replace_receipt(current, original)
    assert decide(4, "sample")["version"] == 5
    expire(current, row)
    stopped = dict(id=str(uuid.uuid4()), stage="stopped", error="AGENT_HOST_STOPPED",
                   submitted=True, updated=1, retry=False)
    for change in (dict(withdrawn=True), dict(response=stopped),
                   dict(answer=dict(row["answer"], outcome="blocked")),
                   dict(exchange=dict(row["exchange"], text="Different request"))):
        f.replace_receipt(current, dict(row, **change))
        assert decide(5, "finish", True) == "AUTOPILOT_WRITER_PENDING"
    f.replace_receipt(current, row)
    assert decide(5, "finish")["state"] == "finished"


def one_handoff():
    """A lead can close through the task record without a second message."""
    contact, lead = [f.thread("sample") for _ in range(2)]
    register(contact, "coordinator")
    target = register(lead, "owner")
    plan = call(contact, "plan", goal="Check display", criteria=["Show zero"],
                max_sends=1, members=[dict(kind="name", target="owner",
                                          role="decide", lead=True)])
    run = call(contact, **plan["start"])["run"]
    token = str(uuid.uuid4())
    ready(lead, "running")
    call(contact, "send", run=run, version=1, request_id=token, purpose="coordinate",
         to=target["peer_id"], text="Report the sample in the task")
    f.th("daemon", "start")
    assert f.wait(lead, token, "question_attempt", "running")["current_input"]
    call(lead, "decide", run=run, version=1, decision="sample", basis="0.00")
    call(lead, "decide", run=run, version=2, decision="finish", basis="Verified zero")
    result = call(contact, "status", run=run)
    assert result["state"] == "finished" and result["remaining"] == 0
    assert result["events"][-1]["basis"] == "Verified zero"
    assert f.agent(lead, "reply", token, "too late", reject=True)
    assert len(f.submissions(lead)) == 1


def terminal_history():
    lead, peer = [f.thread("receipt") for _ in range(2)]
    register(lead, "receipt-owner")
    reviewer = register(peer, "reviewer")
    plan = call(lead, 'plan', goal='Check zero', max_sends=1, criteria=['Preserve zero'],
                members=[dict(kind='self', role='lead', lead=True),
                         dict(kind='name', target='reviewer', role='QA', qa=True)])
    r = call(lead, **plan['start'])['run']
    call(lead, 'decide', run=r, version=1, decision='sample', basis='v2 shows 0')
    token = str(uuid.uuid4())
    call(lead, 'send', run=r, version=2, request_id=token, to=reviewer['peer_id'],
         purpose='qa', text='Verify the display')
    for actor in (lead, peer):
        ready(actor, 'running')
    f.th('daemon', 'start')
    assert f.wait(peer, token, 'question_attempt', 'running')['current_input']
    call(peer, 'assess', run=r, version=2, verdict='pass', basis='0 displayed')
    f.agent(peer,'reply',token,'0 displayed')
    ready(peer,'cold')
    verified_reply(lead, token)
    result=call(lead,'decide',run=r,version=2,decision='finish',basis='confirmed')
    assert result['state']=='finished'
    assert not f.agent(lead,'status',token)['authorized']
    ready(lead,'cold')
    f.th('daemon','stop')
    counts=[len(f.submissions(p)) for p in (lead,peer)]
    assert counts==[1,1]
    f.th('daemon','start')
    for field in ['reply_attempt','question_attempt']:
        assert not f.wait(lead,token,field,'completed')['authorized']
    assert counts==[len(f.submissions(p)) for p in (lead,peer)]

if __name__ == '__main__':
    with f.session():
        exercise()
    with f.session():
        delivery()
    with f.session():
        scoped_exchange()
    with f.session():
        writer_receipt_expiry()
    with f.session():
        terminal_history()
    with f.session():
        one_handoff()
