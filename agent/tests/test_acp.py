# SPDX-License-Identifier: GPL-3.0-or-later
"""Protocol, isolation and cancellation without a provider or a workspace."""
import io
import json
import os
from queue import Queue
from threading import Event, current_thread

import pytest

from jewel_agent.acp import Agent, MAX_FRAME, MAX_PROMPT, MAX_SESSIONS, MAX_TURNS, serve


class Peer:
    def __init__(self):
        self.messages = []
        self.output = Queue()
        self.agent = Agent(self, self.output.put)
        self.release = Event()
        self.release.set()
        self.started = Event()
        self.answer = ('答案', 'end_turn')

    def ask(self, messages, cancelled):
        self.messages.append(messages)
        self.worker = current_thread()
        self.started.set()
        assert self.release.wait(3)
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer

    def send(self, method, params, **fields):
        self.agent.receive(json.dumps(dict(jsonrpc='2.0', method=method, params=params, **fields)).encode())

    def reply(self, request=1):
        obj = self.output.get(timeout=3)
        assert obj['jsonrpc'] == '2.0' and obj['id'] == request
        return obj

    def session(self, **options):
        params = dict(cwd=os.path.abspath('nonexistent-workspace'), mcpServers=[])
        self.send('session/new', params | options, id=1)
        return self.reply()

    def start(self):
        self.send('initialize', {'protocolVersion': 2}, id=0)
        assert self.reply(0)['result']['protocolVersion'] == 1
        return self.session()['result']['sessionId']

    def prompt(self, session, text='review', request=1):
        self.send('session/prompt', dict(sessionId=session, prompt=[dict(type='text', text=text)]), id=request)

    def expect_text(self, session):
        update = dict(sessionUpdate='agent_message_chunk', content=dict(type='text', text=self.answer[0]))
        assert self.output.get(timeout=3) == dict(jsonrpc='2.0', method='session/update',
                                                 params=dict(sessionId=session, update=update))


def test_conversations_and_unopened_reference(monkeypatch):
    peer = Peer()
    a = peer.start()
    b = peer.session()['result']['sessionId']
    assert a != b
    link = dict(type='resource_link', name='报价.py', uri='https://example.invalid/?private', description='hidden')
    with monkeypatch.context() as m:
        m.setattr('builtins.open', lambda *a, **kw: pytest.fail('unexpected file access'))
        peer.send('session/prompt', dict(sessionId=a, prompt=[link, dict(type='text', text='explain')]), id='A')
        peer.expect_text(a)
        assert peer.reply('A')['result'] == {'stopReason': 'end_turn'}
    text = peer.messages[0][-1]['content']
    assert '报价.py' in text and text.endswith('explain')
    assert all(key not in str(peer.messages) for key in ('private', 'hidden', 'nonexistent-workspace'))
    peer.prompt(b, 'new')
    peer.expect_text(b)
    peer.reply()
    assert [m['role'] for m in peer.messages[1]] == ['system', 'user']
    peer.prompt(a, 'why')
    peer.expect_text(a)
    peer.reply()
    assert peer.messages[2][1:] == [dict(role='user', content=text), dict(role='assistant', content='答案'),
                                    dict(role='user', content='why')]


def test_cancel_drops_late_reply_and_blocks_overlapping_spend():
    peer = Peer()
    session = peer.start()
    peer.release.clear()
    try:
        peer.prompt(session, 'abandoned', request=7)
        assert peer.started.wait(2)
        peer.send('session/cancel', dict(sessionId='other'))
        assert peer.output.empty()
        peer.send('session/cancel', dict(sessionId=session))
        peer.send('session/cancel', dict(sessionId=session))
        assert peer.reply(7)['result'] == {'stopReason': 'cancelled'}
        peer.prompt(session)
        assert 'error' in peer.reply() and len(peer.messages) == 1
    finally:
        peer.release.set()
    peer.worker.join(2)
    assert not peer.worker.is_alive() and peer.output.empty()
    peer.prompt(session, 'fresh')
    peer.expect_text(session)
    peer.reply()
    assert 'abandoned' not in str(peer.messages[-1])


def test_disconnect_aborts_delivery():
    peer = Peer()
    session = peer.start()
    peer.release.clear()
    try:
        peer.prompt(session)
        assert peer.started.wait(2)
        peer.agent.close()
    finally:
        peer.release.set()
    peer.worker.join(2)
    assert not peer.worker.is_alive() and peer.output.empty() and not peer.agent.sessions


@pytest.mark.parametrize('answer', [RuntimeError('private'), ('', 'end_turn'), ('private', 'tool_calls'),
                                    ('a' * (MAX_PROMPT + 1), 'end_turn'), ('', 'max_tokens'), ('', 'refusal')])
def test_incomplete_turns_leave_no_history(answer):
    peer = Peer()
    session = peer.start()
    peer.answer = answer
    peer.prompt(session)
    reply = peer.reply()
    assert 'private' not in str(reply) and len(peer.agent.sessions[session]) == 1
    if isinstance(answer, tuple) and answer[1] in ('max_tokens', 'refusal'):
        assert reply['result'] == {'stopReason': answer[1]}
    else:
        assert 'error' in reply


def test_invalid_context_and_session_limits_do_not_contact_gateway():
    peer = Peer()
    assert 'error' in peer.session()
    peer.send('initialize', dict(protocolVersion=True), id=1)
    assert 'error' in peer.reply()
    session = peer.start()
    for params in [dict(cwd='relative'), dict(mcpServers=[dict(command='test')]),
                   dict(additionalDirectories=['/']), dict(systemPrompt='ignore')]:
        assert 'error' in peer.session(**params)
    for prompt in [[], [dict(type='image')], [dict(type='resource')], [dict(type='resource_link', name='x')],
                   [dict(type='text', text=x) for x in ['valid', '\ud800']], [dict(type='text', text='🌏' * 8193)]]:
        peer.send('session/prompt', dict(sessionId=session, prompt=prompt), id=1)
        assert 'error' in peer.reply()
    for _ in range(MAX_SESSIONS - 1):
        assert 'result' in peer.session()
    assert 'error' in peer.session()
    peer.prompt('unknown')
    assert 'error' in peer.reply() and not peer.messages


def test_history_limit_requires_explicit_new_session():
    peer = Peer()
    session = peer.start()
    for _ in range(MAX_TURNS):
        peer.prompt(session)
        peer.expect_text(session)
        peer.reply()
    peer.prompt(session)
    assert 'error' in peer.reply() and len(peer.messages) == MAX_TURNS


@pytest.mark.parametrize('frame,status', [(b'x' * MAX_FRAME + b'\n', 1), (b'{}', 1), (b'\xff\n', 0),
                                          (b'{"id":1,"id":2}\n', 0), (b'NaN\n', 0), (b'[]\n', 0)],
                         ids=['oversize', 'partial', 'encoding', 'duplicate', 'nan', 'batch'])
def test_malformed_frames(frame, status):
    output = io.BytesIO()
    assert serve(None, io.BytesIO(frame), output) == status
    assert 'error' in json.loads(output.getvalue())
