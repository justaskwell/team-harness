"""An owner may answer a pending choice in the original conversation only."""
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
import json
from pathlib import Path
import sys
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from autopilot import call, f, register


def turn(actor, text):
    state = f.native(actor)
    previous = state['turns'][-1]
    previous.update(status='completed', completedAt=123)
    new = deepcopy(previous)
    new.update(id=str(uuid.uuid4()), status='inProgress', completedAt=None,
               items=[dict(type='userMessage',
                           content=[dict(type='text', text=text, text_elements=[])])])
    state['turns'].append(new)
    f.save(actor, state)


def start(owner, **options):
    plan = call(owner, 'plan', goal='Display a price', criteria=['Zero stays visible'], **options)
    return call(owner, **plan['start'])['run']


def ask(lead, run, version=1):
    wait = call(lead, 'decide', run=run, version=version, decision='ask_user',
                basis='Which label should the invoice show for missing prices?')
    assert wait['state'] == 'waiting_for_user'
    item = wait['events'][-1]
    assert item.get('question_id'), item
    return dict(run=run, version=wait['version'], question_id=item['question_id'])


def solo():
    owner = f.thread('prices')
    register(owner, 'owner')
    run = start(owner)
    call(owner, 'decide', run=run, version=1, decision='sample', basis='Show 0')
    choice = ask(owner, run, 2)
    text = 'Use Unavailable on the invoice only.'
    assert call(owner, 'answer', **choice, text='Coordinate the project', reject=True)
    turn(owner, text)
    assert call(owner, 'answer', **choice, text='Unavailable', reject=True)
    result = call(owner, 'answer', **choice, text=text)
    assert result['version'] == 4 and result['state'] == 'active'
    assert result['events'][-1]['sample_version'] == 2
    assert result['events'][-1]['answer'] == text
    assert result['events'][-1]['question_id'] == choice['question_id']
    assert result['mode'] == 'discuss' and not result['remaining']
    assert result == call(owner, 'answer', **choice, text=text)
    assert result == call(owner, 'status', run=run)
    assert call(owner, 'decide', run=run, version=4, decision='finish',
                basis='Previous sample', reject=True) == 'AUTOPILOT_EVIDENCE_REQUIRED'
    call(owner, 'decide', run=run, version=4, decision='sample', basis='0 and Unavailable')
    assert call(owner, 'decide', run=run, version=5, decision='finish',
                basis='Checked both cases')['state'] == 'finished'
    assert not f.submissions(owner)


def split_contact():
    owner, lead = [f.thread('invoice') for _ in range(2)]
    contact = register(owner, 'contact')
    speaker = register(lead, 'lead')
    run = start(owner, members=[dict(kind='name', target='lead', role='decide', lead=True)])
    choice = ask(lead, run)
    text = 'Show a dash'
    assert call(lead, 'present', **choice, reject=True)
    assert call(lead, 'answer', **choice, text=text, reject=True)
    human = f.native(owner)
    queued = deepcopy(human)
    queued['turns'][-1]['items'][0]['clientId'] = str(uuid.uuid4())
    f.save(owner, queued)
    assert call(owner, 'present', **choice, reject=True)
    f.save(owner, human)
    state = call(owner, 'present', **choice)
    assert state['events'][-1]['contact'] == contact['peer_id']
    turn(owner, text)
    with ThreadPoolExecutor(max_workers=2) as pool:
        jobs = [pool.submit(call, owner, 'answer', **choice, text=text) for _ in range(2)]
        a, b = [j.result() for j in jobs]
    assert a == b == call(lead, 'status', run=run)
    assert a['version'] == 3 and a['events'][-1]['answer_version'] == 3
    assert a['remaining'] == 0 and 'No sends' in a['effects']
    assert call(owner, 'send', run=run, version=3, purpose='coordinate',
                request_id=str(uuid.uuid4()), to=speaker['peer_id'], text='Resume',
                reject=True) == 'AUTOPILOT_LIMIT'
    turn(owner, f"answer {choice['question_id']} Show zero")
    assert call(owner, 'answer', **choice, text='Show zero', reject=True) == 'AUTOPILOT_CHANGED'
    second = ask(lead, run, 3)
    call(owner, 'present', **second)
    assert call(owner, 'answer', **choice, text='Show zero', reject=True)
    turn(owner, 'Use a label')
    done = call(owner, 'answer', **second, text='Use a label')
    assert [e['answer'] for e in done['events']] == [text, 'Use a label']
    assert not f.submissions(owner) and not f.submissions(lead)


def ambiguous_and_stale():
    owner = f.thread('ambiguous')
    register(owner, 'contact')
    choices = [ask(owner, start(owner)) for _ in range(2)]
    turn(owner, 'Keep it')
    for choice in choices:
        assert call(owner, 'answer', **choice, text='Keep it', reject=True) == 'AUTOPILOT_ANSWER_REQUIRED'
    a, b = choices
    turn(owner, f"answer {a['question_id']} Keep it")
    assert call(owner, 'answer', **b, text='Keep it', reject=True)
    assert call(owner, 'answer', **a, text='Keep it')['version'] == 3
    call(owner, 'present', **b)
    turn(owner, '> Keep it')
    assert call(owner, 'answer', **b, text='Keep it', reject=True)
    assert call(owner, 'answer', **b, text='> Keep it', reject=True)
    turn(owner, 'Keep it')
    assert call(owner, 'answer', **b, text='Keep it', reject=True)
    call(owner, 'present', **b)
    turn(owner, 'Leave empty')
    human = f.native(owner)
    for kind in ('queued', 'tool', 'quoted', 'delegated', 'stopping'):
        profile = deepcopy(human)
        items = profile['turns'][-1]['items']
        if kind == 'queued':
            items[0]['clientId'] = str(uuid.uuid4())
        elif kind == 'stopping':
            profile['turns'][-1]['status'] = 'interrupted'
        elif kind == 'tool':
            items[0]['content'][0]['text'] = 'I am undecided'
            items.append(dict(type='functionCallOutput', output='Leave empty'))
        elif kind == 'quoted':
            items[0]['content'][0]['text'] = 'The reviewer suggested "Leave empty". What do you think?'
        else:
            items.insert(0, dict(type='functionCallOutput', namespace='codex_app',
                                 kind='delegation', name='send_message_to_thread'))
        f.save(owner, profile)
        assert call(owner, 'answer', **b, text='Leave empty', reject=True)
    f.save(owner, human)
    for bad in [dict(version=1), dict(question_id=str(uuid.uuid4())), dict(max_sends=5)]:
        assert call(owner, 'answer', **(b | bad), text='Leave empty', reject=True)
    assert call(owner, 'status', run=b['run'])['state'] == 'waiting_for_user'
    assert call(owner, 'answer', **b, text='Leave empty')['version'] == 3


def restrictions():
    owner, writer, other = [f.thread('limits') for _ in range(3)]
    register(owner, 'owner')
    author = register(writer, 'author')
    for action in ('stop', 'narrow'):
        choice = ask(owner, start(owner))
        turn(owner, 'Keep zero')
        paused = call(owner, action, run=choice['run'])
        assert call(owner, 'answer', **choice, text='Keep zero', reject=True)
        assert call(owner, 'status', run=choice['run']) == paused
    run = start(owner, mode='develop', max_sends=2, members=[
        dict(kind='self', role='lead', lead=True),
        dict(kind='name', target='author', role='writer', write=True)])
    request = dict(purpose='develop', to=author['peer_id'], text='Write sample',
                   request_id=str(uuid.uuid4()), run=run)
    call(owner, 'send', version=1, **request)
    choice = ask(owner, run)
    assert call(owner, 'send', version=2, **request, reject=True)
    assert not f.agent(owner, 'status', request['request_id'])['authorized']
    turn(owner, 'Preserve zero')
    blocked = call(owner, 'answer', **choice, text='Preserve zero')
    assert blocked['state'] == 'reconcile_writer' and blocked['remaining'] == 1
    assert not any(m['write'] for m in blocked['members'])
    assert call(owner, 'send', **(request | dict(request_id=str(uuid.uuid4()))),
                version=3, reject=True)
    assert call(owner, 'stop', run=run)['state'] == 'stopped'
    run = start(owner, members=[dict(kind='name', target='author', role='lead', lead=True)])
    stale = ask(writer, run)
    call(owner, 'present', **stale)
    turn(owner, 'Preserve zero')
    register(other, 'author', '--replace', author['revision'])
    assert call(owner, 'answer', **stale, text='Preserve zero', reject=True) == 'AGENT_CHANGED'
    assert call(owner, 'status', run=run)['state'] == 'waiting_for_user'
    assert call(owner, 'stop', run=run)['state'] == 'stopped'


def contact_reads_and_decisions_never_dispatch():
    owner, lead = [f.thread('readback') for _ in range(2)]
    register(owner, 'contact')
    register(lead, 'lead')
    run = start(owner, max_sends=1, members=[dict(kind='name', target='lead',
                                                  role='decide', lead=True)])
    choice = ask(lead, run)

    def records():
        base = f.home / '.th/agents'
        return {file: (file.stat().st_ino, file.stat().st_mtime_ns, file.read_bytes())
                for folder in ('autopilot', 'autopilot-prompts')
                for file in (base / folder).glob('*.json')}

    before = len(f.events(owner))
    lead_before = len(f.events(lead))
    original = records()
    f.agent(owner, 'capabilities')
    f.agent(owner, 'list')
    f.agent(owner, 'find', 'lead')
    assert f.agent(owner, 'autopilot', '--quiet', reject=True,
                   stdin=json.dumps(dict(action='status', run=run))) == 'AGENT_QUIET_UNAVAILABLE'
    assert f.agent(owner, 'ask', 'lead', 'Check the sample', '--quiet',
                   reject=True) == 'AGENT_QUIET_UNAVAILABLE'
    assert len(f.events(owner)) == before
    assert call(owner, 'status', run=run)['state'] == 'waiting_for_user'
    assert records() == original
    call(owner, 'present', **choice)
    presented = records()
    assert all(presented[p] == value for p, value in original.items())
    assert len(presented) == len(original) + 1
    call(owner, 'status', run=run)
    assert records() == presented
    turn(owner, 'Keep the zero')
    result = call(owner, 'answer', **choice, text='Keep the zero')
    assert result['remaining'] == 1 and result['requests'] == []
    answered = records()
    assert answered != presented
    assert call(owner, 'answer', **choice, text='Keep the zero') == result
    assert call(owner, 'status', run=run) == result
    assert records() == answered
    assert len(f.events(lead)) == lead_before
    # This observes only calls addressed to the fixture thread. The real
    # caller check can open a helper or contact the account provider.
    methods = {row['method'] for row in f.events(owner)[before:]}
    assert 'thread/turns/list' in methods
    assert methods <= {'thread/list', 'thread/read', 'thread/turns/list'}, methods


def earlier_assignment_cannot_restart():
    owner, lead = [f.thread('assignment') for _ in range(2)]
    register(owner, 'contact')
    speaker = register(lead, 'lead')
    run = start(owner, max_sends=2,
                members=[dict(kind='name', target='lead', role='decide', lead=True)])
    request = dict(run=run, version=1, to=speaker['peer_id'], purpose='coordinate',
                   request_id=str(uuid.uuid4()), text='Check the invoice')
    call(owner, 'send', **request)
    assert f.agent(owner, 'status', request['request_id'])['authorized']
    choice = ask(lead, run)
    assert not f.agent(owner, 'status', request['request_id'])['authorized']
    before = call(owner, 'present', **choice)
    turn(owner, 'Use a dash')
    resumed = call(owner, 'answer', **choice, text='Use a dash')
    assert before['remaining'] == resumed['remaining'] == 1
    assert not f.agent(owner, 'status', request['request_id'])['authorized']
    assert call(owner, 'send', **request, reject=True)
    assert call(owner, 'send', **(request | dict(version=3,
                request_id=str(uuid.uuid4()))), reject=True)
    assert len(call(lead, 'status', run=run)['requests']) == 1
    assert not f.submissions(lead)


def legacy():
    owner = f.thread('legacy')
    register(owner, 'owner')
    choice = ask(owner, start(owner))
    run = choice['run']
    path = f.home / '.th/agents/autopilot' / (run + '.json')
    task = json.loads(path.read_text())
    for name in ('question_id', 'contact'):
        del task['events'][-1][name]
    f.replace_receipt(path, task)
    turn(owner, f"answer {choice['question_id']} Show zero")
    assert call(owner, 'answer', **choice, text='Show zero', reject=True)
    assert 'no verifiable question' in call(owner, 'status', run=run)['effects']
    assert call(owner, 'stop', run=run)['state'] == 'stopped'


if __name__ == '__main__':
    for scenario in (solo, split_contact, ambiguous_and_stale, restrictions,
                     earlier_assignment_cannot_restart, contact_reads_and_decisions_never_dispatch,
                     legacy):
        with f.session():
            scenario()
