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
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
key = secrets.token_hex(24)


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, value):
        assert self.headers['Authorization'] == 'Bearer ' + key
        self.server.calls.append((self.command, self.path))
        data = json.dumps(value).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        assert self.path == '/prefix/v1/responses' and request['store'] is False
        assert request['tools'][0]['name'] == 'jewel_ping' and request['max_output_tokens'] == 256
        call = dict(type='function_call', id='fc_1', status='completed', name='jewel_ping',
                    call_id='call_1', arguments='{"value":"ready"}')
        self.reply(dict(id='resp_1', object='response', status='completed', model=request['model'],
                        output=[call], usage=dict(input_tokens=21, output_tokens=11)))

    def do_GET(self):
        assert self.path == '/prefix/v1/models/coder-1'
        self.reply(dict(id='coder-1', context_window=131072, max_input_tokens=120000))


def exercise(page, provider, admin, password):
    base = api.__globals__['base']
    endpoint = f'http://127.0.0.1:{provider.server_port}/prefix/v1/'
    path = 'repositories/admin/sample/models'
    api('repositories', dict(owner='admin', name='sample'), admin, 201)
    api('models', dict(name='older', model='old', base_url='https://example.invalid'), admin, 201)
    errors = []
    page.on('pageerror', lambda e: errors.append(str(e)))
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
            Path(folder).mkdir(exist_ok=True)
            locator.screenshot(path=Path(folder) / f'responses-{locale}-{width}-{label}.png')

    snapshots = {}
    for i, (locale, width, height) in enumerate([('en', 1440, 900), ('zh-TW', 390, 844), ('zh-CN', 360, 800)]):
        m = messages[locale]
        name, model = f'profile-{i}', f'coder-{i}'
        page.set_viewport_size(dict(width=1440, height=900))
        page.goto(base + '/#/models')
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        page.set_viewport_size(dict(width=width, height=height))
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
        card = page.locator('.j-card').filter(has=page.get_by_role('heading', name=name, exact=True))
        expect(card).to_contain_text('OpenAI Responses')
        choices = card.get_by_role('combobox', name=m['probeCapability'])
        expect(choices.locator('option')).to_have_count(2)
        assert choices.locator('option').evaluate_all('els=>els.map(o=>o.value)') == ['tools', 'context']
        expect(page.locator('.j-card').filter(has=page.get_by_role('heading', name='older', exact=True))
               .locator('select[name=capability] option')).to_have_count(6)
        capability = 'context' if i == 1 else 'tools'
        choices.select_option(capability)
        with page.expect_response(base + f'/api/v1/models/{mid}/probe') as probe:
            press(card.get_by_role('button', name=m['probeStart'], exact=True))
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
    print('Responses: three locales, keyboard and touch, tools/metadata, save, reload, task creation and pinned Runs OK')


if __name__ == '__main__':
    with fixture['instance'](extra_secrets=(key,)) as (_, admin, password), \
            ThreadingHTTPServer(('127.0.0.1', 0), Provider) as provider, sync_playwright() as playwright:
        provider.calls = []
        browser = playwright.chromium.launch(channel='chrome')
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block', has_touch=True)
            exercise(page, provider, admin, password)
        finally:
            provider.shutdown()
            browser.close()
