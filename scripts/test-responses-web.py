# SPDX-License-Identifier: GPL-3.0-or-later
"""Register, probe and bind Responses profiles in a disposable Jewel and Chrome."""
import json
import os
import runpy
import secrets
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).with_name('test-web-feedback.py')))
image_answer = runpy.run_path(str(Path(__file__).with_name('test-agent-gateway.py')))['image_answer']
gateway = runpy.run_path(str(Path(__file__).with_name('test-responses-gateway.py')))
stream_body = gateway['stream_body']
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
key = secrets.token_hex(24)
STREAM_PROMPT = 'Reply with only the word ready.'
STREAM_PRIVATE = (gateway['KEY'], gateway['STREAM_WRONG'], STREAM_PROMPT, 'response.output_text.delta')
VISION_PROMPT = ('Name the six vertical color bands from left to right. Use black, blue, green, red, white and yellow '
                 'once each. Reply only with the six words separated by spaces.')
VISION_USAGE = dict(input_tokens=147, output_tokens=9)


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, value):
        assert self.headers['Authorization'] == 'Bearer ' + key
        stream = isinstance(value, bytes)
        data = value if stream else json.dumps(value).encode()
        self.send_response(200)
        self.send_header('Content-Type', gateway['SSE'] if stream else 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        self.server.calls.append((self.command, self.path))
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        assert self.path == '/prefix/v1/responses' and request['store'] is False
        assert request['max_output_tokens'] == 256
        assert request['parallel_tool_calls'] is False
        model = request['model']
        if model in self.server.stream_cases:
            assert request['stream'] is True and type(request['max_output_tokens']) is int
            self.server.stream_requests.append(request)
            return self.reply(stream_body(model, self.server.stream_cases[model]))
        assert request['stream'] is False
        if model.startswith('vision-'):
            return self.vision(request)
        assert request['tools'][0]['name'] == 'jewel_ping'
        call = dict(type='function_call', id='fc_1', status='completed', name='jewel_ping',
                    call_id='call_1', arguments='{"value":"ready"}')
        self.reply(dict(id='resp_1', object='response', status='completed', model=request['model'],
                        output=[call], usage=dict(input_tokens=21, output_tokens=11)))

    def vision(self, request):
        model = request['model']
        assert request.keys() == {'model', 'input', 'store', 'stream', 'parallel_tool_calls', 'max_output_tokens'}
        url = request['input'][0]['content'][0]['image_url']
        assert request['input'] == [dict(role='user', content=[dict(type='input_image', image_url=url),
                                                              dict(type='input_text', text=VISION_PROMPT)])]
        # Only adapt the envelope. The shared decoder reads the actual six bands from the PNG pixels.
        answer = image_answer(dict(type='image_url', image_url=dict(url=url)), False)
        if model == 'vision-wrong':
            answer = ' '.join(reversed(answer.split()))
        content = [dict(type='output_text', text=answer, annotations=[])]
        item = dict(type='message', role='assistant', id='msg_1', status='completed', content=content)
        value = dict(id='resp_vision', object='response', status='completed', model=model, output=[item],
                     usage=VISION_USAGE, metadata=dict(private=key))
        if model == 'vision-truncated':
            value.update(status='incomplete', incomplete_details=dict(reason='max_output_tokens'))
        elif model == 'vision-refused':
            content.append(dict(type='refusal', refusal=key))
        elif model == 'vision-malformed':
            item['status'] = 'in_progress'
        self.server.answers[model] = answer
        self.reply(value)

    def do_GET(self):
        self.server.calls.append((self.command, self.path))
        assert self.path == '/prefix/v1/models/coder-1'
        self.reply(dict(id='coder-1', context_window=131072, max_input_tokens=120000))


def exercise(page, provider, admin, password):
    base = api.__globals__['base']
    endpoint = f'http://127.0.0.1:{provider.server_port}/prefix/v1/'
    path = 'repositories/admin/sample/models'
    api('repositories', dict(owner='admin', name='sample'), admin, 201)
    api('models', dict(name='older', model='old', base_url='https://example.invalid'), admin, 201)
    errors, probes = [], []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.on('request', lambda r: probes.append(r.url) if r.url.partition('?')[0].endswith('/probe') else None)
    page.goto(base)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    login.press('Enter')
    page.locator('aside nav').wait_for(state='attached')

    def press(control):
        control.evaluate("el => el.scrollIntoView({block:'center'})")
        if width < 820:
            control.tap()
        else:
            control.focus()
            expect(control).to_be_focused()
            page.keyboard.press('Enter')

    def layout(locator, label):
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (locale, width, label)
        assert locator.evaluate('el=>el.scrollWidth<=el.clientWidth+1'), (locale, width, label)
        if folder := os.environ.get('JEWEL_UI_SCREENSHOTS'):
            Path(folder).mkdir(parents=True, exist_ok=True)
            locator.screenshot(path=Path(folder) / f'responses-{locale}-{width}-{label}.png')

    def viewport(locale, width, height):
        page.set_viewport_size(dict(width=1440, height=900))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        page.set_viewport_size(dict(width=width, height=height))

    def controls(name):
        card = page.locator('.j-card').filter(has=page.get_by_role('heading', name=name, exact=True))
        expect(card).to_contain_text('OpenAI Responses')
        choices = card.get_by_role('combobox', name=m['probeCapability'])
        expect(choices).to_have_value('tools')
        options = choices.locator('option')
        expect(options).to_have_text([m['testConnectionAndToolCalls'], m['probeStream'], m['probeVision'], m['probeContext']])
        assert options.evaluate_all('els=>els.map(o=>o.value)') == ['tools', 'streaming', 'vision', 'context']
        return card, choices, card.get_by_role('button', name=m['probeStart'], exact=True)

    def touch_targets(choices, start, case):
        if width == 390:
            for control in (choices, start):
                box = control.bounding_box()
                assert box and min(box['width'], box['height']) >= 44, (locale, case, box)

    snapshots = {}
    for i, (locale, width, height) in enumerate([('en', 1440, 900), ('zh-TW', 390, 844), ('zh-CN', 360, 800)]):
        m = messages[locale]
        name, model = f'profile-{i}', f'coder-{i}'
        page.goto(base + '/#/models')
        viewport(locale, width, height)
        press(page.get_by_role('button', name=m['addModel'], exact=True))
        form = page.get_by_role('dialog', name=m['addModel'])
        protocol = form.locator('select[name=protocol]')
        expect(protocol).to_have_value('openai_compatible')
        protocol.select_option('openai_responses')
        expect(form.locator('#responses-hint')).to_have_text(m['responsesHint'])
        form.get_by_placeholder('primary', exact=True).fill(name)
        form.get_by_placeholder('gpt-4.1', exact=True).fill(model)
        form.locator('input[type=url]').fill(endpoint)
        layout(form, 'register')
        form.locator('input[type=password]').fill(key)
        with page.expect_response(base + '/api/v1/models') as registered:
            press(form.locator('button[type=submit]'))
        assert registered.value.status == 201 and key not in registered.value.text()
        profile = registered.value.json()
        assert profile['protocol'] == 'openai_responses'
        mid = profile['id']
        card, choices, start = controls(name)
        expect(page.locator('.j-card').filter(has=page.get_by_role('heading', name='older', exact=True))
               .locator('select[name=capability] option')).to_have_count(6)
        capability = 'context' if i == 1 else 'tools'
        choices.select_option(capability)
        with page.expect_response(base + f'/api/v1/models/{mid}/probe') as probe:
            press(start)
        assert probe.value.status == 200 and probe.value.json()['result'] == ('context' if i == 1 else 'tool_call')
        expect(card.get_by_text(m['probeAdvertised' if i == 1 else 'connectedValidToolCallReceived'], exact=True)).to_be_visible()
        layout(card, 'probe')
        page.goto(base + '/#/r/admin~sample/settings')
        bindings = page.locator('#repo-models')
        field = bindings.locator('select[name=coder]')
        field.select_option(mid)
        with page.expect_response(base + '/api/v1/' + path) as saved:
            press(bindings.get_by_role('button', name=m['saveAssignments'], exact=True))
        assert saved.value.status == 200 and saved.value.request.method == 'PUT'
        expect(bindings.get_by_text(m['assignmentsSaved'])).to_be_visible()
        page.reload()
        expect(field).to_have_value(mid)
        expect(bindings.locator('small').filter(has_text=f'{name} · {model} · OpenAI Responses · jewel-native@1')).to_be_visible()
        layout(bindings, 'bound')
        selected, = api(path, token=admin)['items']
        assert (selected['model_id'], selected['protocol'], selected['role']) == (mid, 'openai_responses', 'coder')
        press(page.get_by_role('button', name=m['newTask'], exact=True).first)
        task = page.locator('dialog.j-task')
        expect(task.locator('dl')).to_contain_text(f'{model} · OpenAI Responses · jewel-native@1')
        task.locator('[name=title]').fill(f'Confirm {model}')
        task.locator('dl').scroll_into_view_if_needed()
        layout(task, 'task')
        with page.expect_response(base + '/api/v1/task-runs') as created:
            press(task.locator('button[type=submit]'))
        assert created.value.status == 201 and created.value.request.post_data_json['preview']['models'] == [selected]
        run = created.value.json()['id']
        page.wait_for_url(base + '/#/run/' + run)
        snapshots[run] = selected
        assert not errors, errors
    for run, selected in snapshots.items():
        assert api(f'runs/{run}/models', token=admin) == dict(run_id=run, items=[selected])
    assert provider.calls == [('POST', '/prefix/v1/responses'), ('GET', '/prefix/v1/models/coder-1'),
                              ('POST', '/prefix/v1/responses')]
    assert len(probes) == 3
    print('Responses: three locales, keyboard and touch, tools/metadata, save, reload, task creation and pinned Runs OK')

    # Each real challenge has its own profile; no sleeps or changes to Jewel's cooldown clock.
    screens = [(lang, w, h) for lang in messages for w, h in [(1440, 900), (390, 844)]]
    cases = [(lang, w, h, f'{lang}-{w}', 'vision') for lang, w, h in screens]
    cases += [('en', 1440, 900, 'wrong', 'invalid_response'), ('zh-TW', 390, 844, 'truncated', 'truncated'),
              ('zh-CN', 1440, 900, 'refused', 'invalid_response'), ('en', 390, 844, 'malformed', 'invalid_response')]
    profiles = {}
    for _, _, _, case, _ in cases:
        profile = api('models', dict(name='test-' + case, model='vision-' + case, protocol='openai_responses',
                                     base_url=endpoint, api_key=key), admin, 201)
        profiles[case] = base + f"/api/v1/models/{profile['id']}/probe"
    expected_probes, expected_calls = probes.copy(), provider.calls.copy()
    page.goto(base + '/#/models')
    page.reload()
    page.locator('aside nav').wait_for(state='attached')
    for locale, width, height, case, verdict in cases:
        m = messages[locale]
        viewport(locale, width, height)
        card, choices, start = controls('test-' + case)
        url = profiles[case]
        passed = card.get_by_text(m['probePassed'].format(m['probeVision']), exact=True)
        expect(card).to_contain_text(m['responsesHint'])
        expect(card.get_by_text(m['responsesToolHint'], exact=True)).to_be_visible()
        choices.select_option(label=m['probeVision'])
        expect(choices).to_have_value('vision')
        expect(card.get_by_text(m['sendsOneFixedRequestWithUpTo'], exact=True)).to_be_visible()
        expect(card.locator('input[type=file], input[type=url]')).to_have_count(0)
        touch_targets(choices, start, case)
        if verdict == 'vision':
            layout(card, 'vision-ready')
        assert probes == expected_probes and provider.calls == expected_calls
        with page.expect_response(url) as probe:
            press(start)
        response = probe.value
        assert response.request.method == 'POST' and response.request.post_data_json == {'capability': 'vision'}
        assert response.status == 200, (case, response.status)
        report = response.json()
        assert report['capability'] == 'vision' and report['result'] == verdict, case
        assert type(report['elapsed_ms']) is int and report['elapsed_ms'] >= 0
        expected_probes.append(url)
        expected_calls.append(('POST', '/prefix/v1/responses'))
        assert probes == expected_probes and provider.calls == expected_calls, case
        if verdict == 'vision':
            assert report['usage'] == VISION_USAGE
            expect(passed).to_be_visible()
            expect(card).to_contain_text(m['tokenUsage'].format(147, 9))
        else:
            expect(card.get_by_text(m['probeUnconfirmed'], exact=True)).to_be_visible()
            expect(passed).to_have_count(0)
        expect(start).to_be_enabled()
        for secret in (key, provider.answers['vision-' + case], 'data:image/png;base64,'):
            assert secret not in response.text() and secret not in card.inner_text()
        layout(card, 'vision-passed' if verdict == 'vision' else 'vision-' + case)

        # Reload immediately after the result. Even a replay blocked by Jewel's cooldown is a failure.
        page.reload()
        expect(choices).to_have_value('tools')
        expect(start).to_be_enabled()
        expect(passed).to_have_count(0)
        expect(card.get_by_text(m['probeUnconfirmed'], exact=True)).to_have_count(0)
        assert probes == expected_probes and provider.calls == expected_calls, case

        # The retry goes to Jewel, even across capabilities, but never to the provider.
        retry = 'tools' if width == 1440 else 'vision'
        choices.select_option(retry)
        with page.expect_response(url) as denied:
            press(start)
        expected_probes.append(url)
        assert denied.value.request.post_data_json == {'capability': retry}
        assert denied.value.status == 429 and denied.value.headers['retry-after'] == '30'
        expect(card.get_by_text(m['tooManyTestsTryAgainInSeconds'], exact=True)).to_be_visible()
        expect(passed).to_have_count(0)
        if verdict == 'vision':
            layout(card, 'vision-cooldown')
        assert probes == expected_probes and provider.calls == expected_calls, case
        assert not errors, errors
    print('Responses vision: six locale/viewport combinations, PNG order, usage, 44px touch, failures, cooldown and reload OK')

    # Only intercept these vision receipt checks. Hold each one to see the pending state and stale result removal.
    locale, width, height = 'en', 390, 844
    m = messages[locale]
    viewport(locale, width, height)
    card, choices, start = controls('test-en-1440')
    url = profiles['en-1440']
    choices.select_option('vision')
    passed = card.get_by_text(m['probePassed'].format(m['probeVision']), exact=True)
    valid = dict(capability='vision', result='vision', elapsed_ms=25, usage=VISION_USAGE)
    unconfirmed = card.get_by_text(m['probeUnconfirmed'], exact=True)
    pending = []
    for status, bad in [(200, dict(valid, capability='tools')), (200, dict(valid, result='tool_call')),
                        (200, dict(valid, elapsed_ms=-1)), (200, dict(valid, usage=dict(VISION_USAGE, output_tokens=-1))),
                        (200, dict(valid, error='unexpected')), (202, valid)]:
        page.route(url, lambda route: pending.append(route), times=1)
        with page.expect_request(url) as request:
            press(start)
        expected_probes.append(url)
        assert request.value.post_data_json == {'capability': 'vision'}
        expect(choices).to_be_disabled()
        expect(card.get_by_role('button', name=m['testing'], exact=True)).to_be_disabled()
        expect(unconfirmed).to_have_count(0)
        pending.pop().fulfill(status=status, json=bad)
        expect(unconfirmed).to_be_visible()
        expect(passed).to_have_count(0)
        expect(card.get_by_text(m['connectedValidToolCallReceived'], exact=True)).to_have_count(0)
        expect(start).to_be_enabled()
    layout(card, 'vision-unconfirmed')
    assert probes == expected_probes and provider.calls == expected_calls
    assert not errors, errors
    print('Responses vision: pending lock, malformed and mismatched browser receipts rejected OK')

    # Pair two independent profiles per viewport so one reload checks both results without waiting for cooldown.
    failures = ('wrong', 'partial', 'truncated')
    stream_profiles = {}
    for i, screen in enumerate(screens):
        pair = []
        for case in ('valid', failures[i % len(failures)]):
            model = f'stream-{i}-{len(pair)}'
            profile = api('models', dict(name=model, model=model, protocol='openai_responses',
                                         base_url=endpoint, api_key=key), admin, 201)
            provider.stream_cases[model] = case
            pair.append((model, base + f"/api/v1/models/{profile['id']}/probe", case))
        stream_profiles[screen] = pair

    page.reload()
    expected_streams = []
    for (locale, width, height), pair in stream_profiles.items():
        m = messages[locale]
        viewport(locale, width, height)
        passed = m['probePassed'].format(m['probeStream'])
        for model, url, case in pair:
            card, choices, start = controls(model)
            status = card.locator('[role=status][aria-live=polite]')
            expect(status).to_be_empty()
            if width == 1440:
                choices.press('ArrowDown')
            else:
                choices.select_option(label=m['probeStream'])
            expect(choices).to_have_value('streaming')
            expect(card).to_contain_text(m['responsesHint'])
            expect(card.get_by_text(m['responsesToolHint'], exact=True)).to_be_visible()
            touch_targets(choices, start, case)
            assert probes == expected_probes and provider.calls == expected_calls
            with page.expect_response(url) as probe:
                press(start)
            response = probe.value
            assert response.request.method == 'POST' and response.request.post_data_json == {'capability': 'streaming'}
            assert response.status == 200, (case, response.status)
            report = response.json()
            verdict = {'valid': 'streaming', 'truncated': 'truncated'}.get(case, 'invalid_response')
            assert type(report['elapsed_ms']) is int and report['elapsed_ms'] >= 0
            usage = gateway['USAGE'] if case in ('valid', 'truncated') else None
            assert report == dict(capability='streaming', result=verdict, elapsed_ms=report['elapsed_ms'], usage=usage), case
            expected_probes.append(url)
            expected_calls.append(('POST', '/prefix/v1/responses'))
            expected_streams.append(dict(model=model, input=[dict(role='user', content=STREAM_PROMPT)], store=False,
                                         stream=True, parallel_tool_calls=False, max_output_tokens=256))
            assert provider.stream_requests == expected_streams, case
            feedback_text = passed if case == 'valid' else m['probeUnconfirmed']
            expect(status.get_by_text(feedback_text, exact=True)).to_be_visible()
            details = f"{report['elapsed_ms']} {m['ms']}"
            if usage is not None:
                details += m['tokenUsage'].format(usage['input_tokens'], usage['output_tokens'])
            expect(status.locator('p')).to_have_text([feedback_text, details])
            expect(choices).to_be_enabled()
            expect(start).to_be_enabled()
            text = response.text() + '\n' + card.inner_text()
            for secret in (key, *STREAM_PRIVATE, 'ready', 'response.created', 'response.completed', 'response.incomplete',
                           'max_output_tokens', 'msg_final'):
                assert secret not in text, case
            layout(card, 'streaming-' + case)
            assert probes == expected_probes and provider.calls == expected_calls, case

        page.reload()
        for model, _, _ in pair:
            card, choices, start = controls(model)
            expect(start).to_be_enabled()
            expect(card.locator('[role=status][aria-live=polite]')).to_be_empty()
        assert probes == expected_probes and provider.calls == expected_calls
        assert not errors, errors


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('This integration test requires Python assertions')
    private = [key, *STREAM_PRIVATE]
    with fixture['instance'](extra_secrets=private) as (_, admin, password), \
            ThreadingHTTPServer(('127.0.0.1', 0), Provider) as provider, sync_playwright() as playwright:
        provider.calls = []
        provider.answers = {}
        provider.stream_cases = {}
        provider.stream_requests = []
        browser = playwright.chromium.launch(channel='chrome')
        thread = threading.Thread(target=provider.serve_forever, daemon=True)
        thread.start()
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block', has_touch=True)
            exercise(page, provider, admin, password)
            private.extend(provider.answers.values())
        finally:
            provider.shutdown()
            thread.join()
            browser.close()
    print('Responses streaming: six locale/viewport pairs, keyboard and touch, exact single requests, '
          'wrong/partial/truncated SSE, private output and reload without replay OK')
