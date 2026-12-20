# SPDX-License-Identifier: GPL-3.0-or-later
"""Text-only ACP access to one Run's pinned Jewel model."""
from __future__ import annotations

from contextlib import closing, suppress
from dataclasses import dataclass
from http.client import HTTPConnection, HTTPResponse, HTTPSConnection
from ipaddress import IPv4Address, IPv6Address
import json
import os
import re
import socket
import ssl
import threading
from time import monotonic
from uuid import UUID


_REQUEST_LIMIT = 256 * 1024
_RESPONSE_LIMIT = 256 * 1024
_TEXT_LIMIT = 32 * 1024
_TIMEOUT = 60
_CANCELLED = ('', 'cancelled')


class GatewayError(Exception):
    """Safe to report without exposing any upstream details."""


def _origin(value: str) -> tuple[bool, str, int]:
    # Match the original bytes: URL parsers can silently remove whitespace,
    # empty query delimiters and other non-origin components.
    match = re.fullmatch(r'(https?)://(\[[0-9a-fA-F:.]+\]|[A-Za-z0-9.-]{1,253})(?::([1-9][0-9]{0,4}))?', value)
    if not match:
        raise ValueError
    scheme, host, port = match.groups()
    if scheme == 'http' and (not port or host not in ('127.0.0.1', '[::1]')):
        raise ValueError
    if port and int(port) > 65535:
        raise ValueError
    if host.startswith('['):
        host = str(IPv6Address(host[1:-1]))
    elif re.fullmatch(r'[0-9]+|0[xX][0-9a-fA-F]+', host.split('.')[-1]):
        host = str(IPv4Address(host))
    elif not all(re.fullmatch(r'[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?', label)
                 for label in host.split('.')):
        raise ValueError
    return scheme == 'https', host, int(port or 443)


def _request(run: str, messages: list[dict[str, str]]) -> bytes:
    if not isinstance(messages, list) or not 1 <= len(messages) <= 128:
        raise ValueError
    history = []
    remaining = _REQUEST_LIMIT
    for message in messages:
        if not isinstance(message, dict) or message.keys() != {'role', 'content'}:
            raise ValueError
        role, text = message['role'], message['content']
        if role not in ('user', 'assistant') and (history or role != 'system'):
            raise ValueError
        if not isinstance(text, str) or len(text) > remaining or not text.strip() or '\0' in text:
            raise ValueError
        history.append(dict(role=role, content=text))
        remaining -= len(text)
    if history[-1]['role'] != 'user':
        raise ValueError
    body = dict(run_id=run, messages=history, max_tokens=256, stream=False)
    return json.dumps(body, ensure_ascii=False, separators=(',', ':')).encode()


def _read(response: HTTPResponse) -> bytes:
    headers = response.headers
    if (response.status != 200 or len(headers.get_all('Content-Type', [])) != 1
            or headers.get_content_type() != 'application/json' or headers.get('Content-Encoding')):
        raise ValueError
    sizes = headers.get_all('Content-Length', [])
    encodings = headers.get_all('Transfer-Encoding', [])
    if encodings and (sizes or len(encodings) != 1 or not response.chunked):
        raise ValueError
    if sizes and (len(sizes) != 1 or not re.fullmatch('[0-9]+', sizes[0]) or int(sizes[0]) > _RESPONSE_LIMIT):
        raise ValueError
    raw = bytearray(_RESPONSE_LIMIT + 1)
    size = response.readinto(raw)
    if not 0 < size <= _RESPONSE_LIMIT or (sizes and size != int(sizes[0])):
        raise ValueError
    return bytes(raw[:size])


def _unique(pairs: list[tuple]) -> dict:
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError
    return obj


def _fields(obj: dict, allowed: set[str]) -> None:
    if not isinstance(obj, dict) or not obj.keys() <= allowed:
        raise ValueError


def _chat(value: dict) -> tuple[str | None, str]:
    # Jewel also normalizes OpenAI Responses into this shape, including
    # explicit null content for filtered or incomplete Responses turns.
    _fields(value, {'object', 'choices', 'model', 'id', 'created', 'usage', 'error', 'service_tier', 'system_fingerprint'})
    if value.get('object', 'chat.completion') != 'chat.completion' or not isinstance(value['choices'], list):
        raise ValueError
    choice, = value['choices']
    _fields(choice, {'message', 'finish_reason', 'index', 'logprobs'})
    if 'index' in choice and (type(choice['index']) is not int or choice['index'] != 0):
        raise ValueError
    reason = {'stop': 'end_turn', 'length': 'max_tokens', 'content_filter': 'refusal'}[choice['finish_reason']]
    msg = choice['message']
    _fields(msg, {'role', 'content', 'refusal', 'tool_calls', 'function_call', 'annotations', 'audio', 'reasoning_content'})
    if (msg.get('role', 'assistant') != 'assistant' or msg.get('tool_calls') not in (None, [])
            or msg.get('function_call') is not None or msg.get('audio') is not None
            or msg.get('annotations') not in (None, []) or msg.get('reasoning_content') not in (None, '')):
        raise ValueError
    text = msg['content']
    if msg.get('refusal') is not None:
        if text not in (None, '') or reason == 'max_tokens' or not isinstance(msg['refusal'], str):
            raise ValueError
        return msg['refusal'], 'refusal'
    return text, reason


def _anthropic(value: dict) -> tuple[str, str]:
    _fields(value, {'id', 'model', 'role', 'type', 'content', 'stop_reason', 'stop_sequence', 'usage', 'error',
                    'container', 'context_management'})
    if (value.get('type', 'message') != 'message' or value.get('role', 'assistant') != 'assistant'
            or not isinstance(value['content'], list)):
        raise ValueError
    reason = {'end_turn': 'end_turn', 'stop_sequence': 'end_turn', 'max_tokens': 'max_tokens',
              'refusal': 'refusal'}[value['stop_reason']]
    parts = []
    for block in value['content']:
        _fields(block, {'type', 'text', 'citations'})
        if block['type'] != 'text' or block.get('citations') not in (None, []):
            raise ValueError
        parts.append(block['text'])
    return ''.join(parts), reason


def _reply(raw: bytes, token: str) -> tuple[str, str]:
    value = json.loads(raw.decode(), object_pairs_hook=_unique)
    # Re-encode to check decoded strings (including escaped tokens in metadata)
    # and reject non-finite numbers accepted by Python's JSON parser.
    if not isinstance(value, dict) or value.get('error') is not None or token in json.dumps(value, allow_nan=False):
        raise ValueError
    text, reason = _chat(value) if 'choices' in value else _anthropic(value)
    if text is None and reason in ('max_tokens', 'refusal'):
        return '', reason
    if not isinstance(text, str) or not text.strip() or '\0' in text or token in text or len(text.encode()) > _TEXT_LIMIT:
        raise ValueError
    return text, reason


def _expire(sock: socket.socket) -> None:
    # A per-operation socket timeout alone permits indefinite trickle reads.
    with suppress(OSError):
        sock.shutdown(socket.SHUT_RDWR)


@dataclass(frozen=True, slots=True, repr=False)
class Gateway:
    _secure: bool
    _host: str
    _port: int
    _model: str
    _run: str
    _token: str

    @classmethod
    def from_env(cls) -> Gateway:
        try:
            origin = _origin(os.environ['JEWEL_ACP_ORIGIN'])
            model = os.environ['JEWEL_ACP_MODEL_ID']
            run = os.environ['JEWEL_ACP_RUN_ID']
            token = os.environ['JEWEL_ACP_TOKEN']
            if (str(UUID(model)) == model and str(UUID(run)) == run
                    and re.fullmatch('[A-Za-z0-9_-]{43}', token)):
                return cls(*origin, model, run, token)
        except (KeyError, ValueError):
            pass
        # Raise outside the handler so even __context__ cannot contain input.
        raise GatewayError('Invalid gateway configuration')

    def _connection(self) -> HTTPConnection:
        # Direct HTTP(S) only: no proxy discovery, redirects or automatic retries.
        if not self._secure:
            return HTTPConnection(self._host, self._port, timeout=_TIMEOUT)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.load_default_certs()
        return HTTPSConnection(self._host, self._port, timeout=_TIMEOUT, context=context)

    def _post(self, body: bytes, cancelled: threading.Event) -> tuple[str, str]:
        deadline = monotonic() + _TIMEOUT
        with closing(self._connection()) as conn:
            conn.set_debuglevel(0)
            conn.connect()
            if cancelled.is_set():
                return _CANCELLED
            remaining = deadline - monotonic()
            if remaining <= 0:
                raise TimeoutError
            timer = threading.Timer(remaining, _expire, (conn.sock,))
            timer.daemon = True
            timer.start()
            try:
                headers = {'Content-Type': 'application/json', 'x-jewel-gateway-token': self._token}
                conn.request('POST', f'/api/v1/models/{self._model}/chat', body, headers)
                with conn.getresponse() as response:
                    raw = _read(response)
            finally:
                timer.cancel()
        # A forced shutdown can look like a normal EOF for close-delimited JSON.
        if monotonic() >= deadline:
            raise TimeoutError
        return _reply(raw, self._token)

    def ask(self, messages: list[dict[str, str]], cancelled: threading.Event) -> tuple[str, str]:
        if cancelled.is_set():
            return _CANCELLED
        try:
            body = _request(self._run, messages)
            if len(body) > _REQUEST_LIMIT or self._token.encode() in body:
                raise ValueError
            result = self._post(body, cancelled)
            return _CANCELLED if cancelled.is_set() else result
        except Exception:
            if cancelled.is_set():
                return _CANCELLED
        raise GatewayError('Gateway request failed')
