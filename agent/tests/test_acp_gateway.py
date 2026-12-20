# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline ACP gateway contract tests; only the local HTTP fixture is contacted."""
from contextlib import redirect_stderr, redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer
from io import StringIO
import json
import os
import ssl
from threading import Event, Thread
import unittest
from unittest.mock import patch

from jewel_agent import acp_gateway
from jewel_agent.acp_gateway import Gateway, GatewayError


TOKEN = 'acp-_' + 'x' * 37 + 'A'
MODEL = '0193b635-3a7d-7873-b210-aa0011223344'
RUN = '0193b635-3a7d-7873-b210-aa0011223345'
ENV = dict(JEWEL_ACP_ORIGIN='https://jewel.example', JEWEL_ACP_MODEL_ID=MODEL,
           JEWEL_ACP_RUN_ID=RUN, JEWEL_ACP_TOKEN=TOKEN)
MESSAGES = [dict(role='system', content='Answer only.'), dict(role='user', content='你好')]


def chat(text='回答', finish='stop', **extra):
    msg = dict(role='assistant', content=text, **extra)
    return dict(object='chat.completion', choices=[dict(index=0, finish_reason=finish, message=msg)],
                usage=dict(prompt_tokens=11, completion_tokens=7))


def anthropic(*parts, reason='end_turn'):
    return dict(type='message', role='assistant', stop_reason=reason,
                content=[dict(type='text', text=part) for part in parts])


class Configuration(unittest.TestCase):
    def test_origins_and_verified_tls(self):
        with patch.dict(os.environ, ENV):
            for origin in ('https://jewel.example', 'https://example:8443', 'https://[2001:db8::1]',
                           'https://192.0.2.1', 'http://127.0.0.1:80', 'http://[::1]:65535'):
                with self.subTest(origin=origin):
                    os.environ['JEWEL_ACP_ORIGIN'] = origin
                    gateway = Gateway.from_env()
                    self.assertNotIn(TOKEN, repr(gateway))
            os.environ['JEWEL_ACP_ORIGIN'] = ENV['JEWEL_ACP_ORIGIN']
            with patch.object(acp_gateway, 'HTTPSConnection') as connection:
                Gateway.from_env()._connection()
                ctx = connection.call_args.kwargs['context']
                self.assertTrue(ctx.check_hostname)
                self.assertEqual(ctx.verify_mode, ssl.CERT_REQUIRED)
                self.assertIsNone(ctx.keylog_filename)

    def test_bad_or_missing_environment(self):
        invalid = {
            'ORIGIN': ['http://example:3000', 'http://127.0.0.1', 'http://localhost:80', 'http://[::1]',
                       'http://127.0.0.2:80', 'http://127.1:80', 'http://[::ffff:127.0.0.1]:80',
                       'http://127.0.0.1:080', ' https://host', 'https://host\n', 'https://ho\tst',
                       'https://host/', 'https://host/path', 'https://host?', 'https://host#', 'https://host:',
                       'https://host:0', 'https://host:65536', 'https://host:８', 'https://host..com',
                       'https://bad%20host', 'https://[::1]evil', 'https://[::1%1]', 'https://host\\foo',
                       f'https://user:{TOKEN}@host', 'https://@host', 'https://-bad', 'https://127.1',
                       'https://2130706433', 'file:///tmp', 'ftp://host'],
            'MODEL_ID': [MODEL.upper(), MODEL.replace('-', ''), '../' + MODEL, 'urn:uuid:' + MODEL],
            'RUN_ID': [RUN.upper(), RUN.replace('-', ''), '{' + RUN + '}', RUN + '\n'],
            'TOKEN': [TOKEN[:-1], TOKEN + '=', TOKEN[:-1] + '+', TOKEN[:-1] + '/', TOKEN[:-1] + '\n'],
        }
        for field, values in invalid.items():
            key = 'JEWEL_ACP_' + field
            for value in [None, '', *values]:
                with self.subTest(field=field), patch.dict(os.environ, ENV):
                    if value is None:
                        del os.environ[key]
                    else:
                        os.environ[key] = value
                    with self.assertRaises(GatewayError) as raised:
                        Gateway.from_env()
                    self.assertIsNone(raised.exception.__context__)
                    self.assertNotIn(TOKEN, repr(raised.exception))


class Exchange(unittest.TestCase):
    def setUp(self):
        self.requests = []
        self.cancelled = Event()
        self.status = 200
        self.headers = [('Content-Type', 'application/json; charset=utf-8')]
        self.body = json.dumps(chat()).encode()
        self.on_request = lambda: None
        case = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_POST(self):
                body = self.rfile.read(int(self.headers['Content-Length']))
                case.requests.append((self.path, self.headers, body))
                case.on_request()
                self.send_response(case.status)
                for key, value in case.headers:
                    self.send_header(key, value)
                self.end_headers()
                self.wfile.write(case.body)

        server = HTTPServer(('127.0.0.1', 0), Handler)
        self.addCleanup(server.server_close)
        thread = Thread(target=server.serve_forever, args=(0.01,), daemon=True)
        thread.start()
        self.addCleanup(thread.join, 2)
        self.addCleanup(server.shutdown)
        self.origin = 'http://127.0.0.1:' + str(server.server_port)
        with patch.dict(os.environ, dict(ENV, JEWEL_ACP_ORIGIN=self.origin)):
            self.gateway = Gateway.from_env()

    def ask(self, value):
        self.body = value if isinstance(value, bytes) else json.dumps(value).encode()
        return self.gateway.ask(MESSAGES, self.cancelled)

    def test_only_run_header_and_text_history(self):
        out = StringIO()
        self.headers.append(('Content-Length', str(len(self.body))))
        history = [*MESSAGES, dict(role='assistant', content='回答'), dict(role='user', content='下一题')]
        proxy = 'http://127.0.0.1:1'
        with (patch.dict(os.environ, http_proxy=proxy, HTTP_PROXY=proxy, NO_PROXY='', no_proxy=''),
              patch.object(acp_gateway.HTTPConnection, 'debuglevel', 1), redirect_stderr(out), redirect_stdout(out)):
            self.assertEqual(self.gateway.ask(history, self.cancelled), ('回答', 'end_turn'))
        self.assertEqual(out.getvalue(), '')
        (path, headers, body), = self.requests
        self.assertEqual(path, f'/api/v1/models/{MODEL}/chat')
        self.assertEqual(headers.get_content_type(), 'application/json')
        self.assertEqual(headers.get_all('x-jewel-gateway-token'), [TOKEN])
        self.assertNotIn('Authorization', headers)
        self.assertNotIn(TOKEN.encode(), body)
        self.assertEqual(json.loads(body), dict(run_id=RUN, messages=history, stream=False, max_tokens=256))

    def test_chat_responses_and_anthropic(self):
        for value, expected in [
            (dict(choices=[dict(message=dict(content='ok'), finish_reason='stop')]), ('ok', 'end_turn')),
            (chat(refusal=None, tool_calls=[], annotations=[]), ('回答', 'end_turn')),
            (chat('partial', 'length'), ('partial', 'max_tokens')),
            (chat(None, 'length'), ('', 'max_tokens')),
            (chat(None, 'content_filter'), ('', 'refusal')),
            (chat(None, refusal='declined'), ('declined', 'refusal')),
            (anthropic('a', '文'), ('a文', 'end_turn')),
            (anthropic('bye', reason='stop_sequence'), ('bye', 'end_turn')),
            (anthropic('part', reason='max_tokens'), ('part', 'max_tokens')),
            (anthropic('no', reason='refusal'), ('no', 'refusal')),
        ]:
            with self.subTest(expected=expected):
                self.assertEqual(self.ask(value), expected)

    def test_invalid_input_never_sent(self):
        for messages in [[], MESSAGES * 65, [dict(role='tool', content='data')], MESSAGES[::-1],
                         [dict(role='user', content='x', tools=[])], [dict(role='user', content=['data'])],
                         *[[dict(role='user', content=text)] for text in
                           (' ', 'text\0', '\ud800', 'prefix' + TOKEN, '文' * 90000, 'x' * 300000)]]:
            with self.assertRaises(GatewayError):
                self.gateway.ask(messages, self.cancelled)
        self.assertFalse(self.requests)

    def test_invalid_tool_ambiguous_or_sensitive_replies(self):
        choice = chat()['choices'][0]
        text = anthropic('first')['content'][0]
        for value in [
            b'', b'\xff', b'{}{}', b'{"choices":[],' + self.body[1:], b'{"id":NaN,' + self.body[1:],
            {}, [], None, dict(choices=[]), dict(choices=[choice, choice]), dict(choices=[dict(choice, index=False)]),
            dict(chat(), error=dict(message=TOKEN)), dict(chat(), output=[]), dict(chat(), content=[text]),
            dict(chat(), tool_calls=[{}]), dict(chat(), object='response'), dict(output=[dict(type='message')]),
            dict(choices=[dict(message={'content': 'missing reason'})]), chat('ok', 'unknown'), chat('ok', 'tool_calls'),
            chat('ok', tool_calls=[dict(name='shell')]), chat('ok', function_call={}), chat('ok', refusal='no'),
            chat(reasoning_content='hidden'), chat([text]), chat(None), chat('   '), chat('nul\0'), chat('\udfff'),
            chat('文' * 12000), chat('x' * 300000), chat('prefix' + TOKEN), dict(chat(), id=TOKEN),
            anthropic(TOKEN[:10], TOKEN[10:]), anthropic(), anthropic('ok', reason='tool_use'),
            dict(anthropic('ok'), role='user'), dict(anthropic('ok'), content=[text, dict(type='tool_use')]),
            dict(anthropic('ok'), content=[dict(type='thinking', text='hidden')]),
        ]:
            with self.assertRaises(GatewayError) as raised:
                self.ask(value)
            self.assertIsNone(raised.exception.__context__)
            self.assertEqual(str(raised.exception), 'Gateway request failed')

    def test_http_errors_do_not_redirect_retry_or_disclose(self):
        self.headers.append(('Location', self.origin + '/redirected'))
        for index, status in enumerate((201, 301, 307, 401, 429, 503), 1):
            self.status = status
            with self.assertRaises(GatewayError) as raised:
                self.ask(chat('private ' + TOKEN))
            self.assertEqual(len(self.requests), index)
            self.assertEqual(str(raised.exception), 'Gateway request failed')
            self.assertIsNone(raised.exception.__context__)

    def test_response_framing(self):
        content_type = self.headers.copy()
        for extra in [[('Content-Type', 'text/html')], [('Content-Encoding', 'gzip')], [('Content-Length', '900000')],
                      [('Content-Length', 'bad')], [('Content-Length', '20')] * 2, [('Transfer-Encoding', 'deflate')],
                      [('Content-Length', str(len(self.body) + 1))]]:
            self.headers = content_type + extra
            with self.assertRaises(GatewayError):
                self.ask(chat())
        self.headers = [('Content-Type', 'text/event-stream')]
        with self.assertRaises(GatewayError):
            self.ask(chat())

    def test_chunked_response(self):
        self.headers.append(('Transfer-Encoding', 'chunked'))
        raw = self.body
        chunk = f'{len(raw):x}\r\n'.encode() + raw + b'\r\n'
        self.assertEqual(self.ask(chunk + b'0\r\n\r\n'), ('回答', 'end_turn'))
        with self.assertRaises(GatewayError):
            self.ask(chunk)
        self.headers.append(('Content-Length', str(len(raw))))
        with self.assertRaises(GatewayError):
            self.ask(chunk + b'0\r\n\r\n')

    def test_cancellation_before_and_during_exchange(self):
        self.cancelled.set()
        self.assertEqual(self.ask(chat()), ('', 'cancelled'))
        self.assertFalse(self.requests)
        self.cancelled.clear()
        self.on_request = self.cancelled.set
        self.assertEqual(self.ask(chat()), ('', 'cancelled'))
        self.assertEqual(len(self.requests), 1)

    def test_timeout_is_sanitized(self):
        with (patch.object(acp_gateway.HTTPConnection, 'connect', side_effect=TimeoutError(TOKEN)) as connect,
              self.assertRaises(GatewayError) as raised):
            self.ask(chat())
        connect.assert_called_once()
        self.assertEqual(str(raised.exception), 'Gateway request failed')
        self.assertIsNone(raised.exception.__context__)

    def test_late_response_after_deadline_is_discarded(self):
        with (patch.object(acp_gateway, 'monotonic', side_effect=[0, 1, 1 + acp_gateway._TIMEOUT]),
              self.assertRaises(GatewayError)):
            self.ask(chat('late response'))
        self.assertEqual(len(self.requests), 1)
