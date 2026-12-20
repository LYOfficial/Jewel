# SPDX-License-Identifier: GPL-3.0-or-later
"""Check read-only proxy access summaries in Chrome with a built Jewel and mocked proxy replies."""
import os
import runpy
from pathlib import Path
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
SIZES = ((1440, 900), (390, 844), (360, 800))
RULES = {'app.example': (3, 2), 'public.example': (0, 0), 'deny.example': (0, 64), 'paused.example': (64, 0)}
NETWORKS = ('192.0.2.0/24', '2001:db8::/32')


def settings():
    target = dict(id=str(uuid4()), run_id=str(uuid4()), revision='a' * 40, server_id='fixture',
                  created_at='2026-12-15 11:10:00', updated_at='2026-12-15 11:12:00',
                  state='succeeded', health='healthy', rollback_revision=None)
    items = []
    for host, (allow, deny) in RULES.items():
        enabled = host != 'paused.example'
        traffic = dict(requests=0, errors_5xx=0, samples=0, p95_us=None) if enabled else None
        items.append(dict(hostname=host, port=8080, server_id=target['server_id'], deployment_id=target['id'],
                          generation=str(uuid4()), enabled=enabled, active=enabled, current=True, source='none',
                          expires=None, last_error=None, retry_at=0, failures=0, upstream_rtt_us=None, probed_at=None,
                          traffic=traffic, access=dict(allow=allow, deny=deny)))
    return dict(enabled=True, targets=[target], items=items, suffixes=['example'], acme=False,
                directory='https://ca.example/directory', global_rps=120, domain_rps=50, hsts_seconds=None)


def check_width(view):
    assert view.evaluate('''el => document.documentElement.scrollWidth <= innerWidth &&
        [el, ...el.querySelectorAll('section, p')].every(node => {
            const box = node.getBoundingClientRect();
            return box.left >= 0 && box.right <= innerWidth && node.scrollWidth <= node.clientWidth + 1;
        })'''), (view.page.locator('html').get_attribute('lang'), view.page.viewport_size)


def check_layout(page, view, lang, width):
    m = messages[lang]
    expect(view.get_by_text(m['proxyAccessHint'], exact=True)).to_be_visible()
    for host, counts in RULES.items():
        card = view.locator('section').filter(has=page.get_by_role('heading', name=host, exact=True))
        summary = m['proxyAccessRules'].format(*counts) if any(counts) else m['proxyAccessOpen']
        expect(card.get_by_text(summary, exact=True)).to_be_visible()
        action = 'enable' if host == 'paused.example' else 'disable'
        expect(card.get_by_role('button')).to_have_text([m[action], m['delete']])
        expect(card.locator('input, select, textarea, a, [contenteditable]')).to_have_count(0)
    check_width(view)
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        page.screenshot(path=Path(folder) / f'proxy-access-{width}-{lang}.png', full_page=True)


def invalid_items(items):
    # Corrupt only the final (disabled) domain. A partial list could imply other domains are open.
    last = items[-1].copy()
    del last['access']
    yield [*items[:-1], last]
    for access in (None, [], {}, dict(allow=0), dict(deny=0), dict(allow=0, deny=0, cidrs=NETWORKS)):
        yield [*items[:-1], dict(last, access=access)]
    for field in ('allow', 'deny'):
        for value in (-1, 65, 1.5, True, '0', None, NETWORKS):
            access = dict(allow=0, deny=0)
            access[field] = value
            yield [*items[:-1], dict(last, access=access)]


def exercise(page, password):
    base = fixture['api'].__globals__['base']
    url = base + '/api/v1/proxy'
    errors, writes = [], []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.goto(base)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    login.press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    config = settings()
    items = config['items']
    unrestricted = [dict(row, access=dict(allow=0, deny=0)) for row in items]

    def respond(route):
        if route.request.method != 'GET' or route.request.url != url:
            writes.append((route.request.method, route.request.url))
            return route.abort()
        route.fulfill(json=config)

    page.route(url, respond)
    page.route(url + '/**', respond)
    page.goto(base + '/#/servers/proxy')
    view = page.locator('#view')
    picker = page.locator('main > header select:has(option[value="zh-TW"])')
    alert = view.get_by_role('alert')

    def refresh(m, rows):
        config['items'] = rows
        with page.expect_response(url):
            view.get_by_role('button', name=m['refresh'], exact=True).click()

    # Spread the invalid responses over all nine combinations, recovering after each one.
    invalid = list(invalid_items(items))
    variants = [(lang, width, height) for lang in messages for width, height in SIZES]
    for index, (lang, width, height) in enumerate(variants):
        m = messages[lang]
        page.set_viewport_size(dict(width=width, height=height))
        picker.select_option(lang)
        check_layout(page, view, lang, width)
        refresh(m, unrestricted)
        expect(view.get_by_text(m['proxyAccessOpen'], exact=True)).to_have_count(len(items))
        hint = view.get_by_text(m['proxyAccessHint'], exact=True)
        expect(hint).to_have_count(0)
        check_width(view)
        refresh(m, items)
        expect(hint).to_be_visible()
        for bad in invalid[index::len(variants)]:
            refresh(m, bad)
            expect(alert).to_have_text(m['couldNotLoadDataTryAgain'])
            expect(view.locator('section')).to_have_count(0)
            expect(view.get_by_role('button')).to_have_text([m['refresh']])
            expect(hint).to_have_count(0)
            html = view.inner_html()
            assert all(network not in html for network in NETWORKS)
            check_width(view)
            refresh(m, items)
            expect(view.get_by_text(m['proxyAccessRules'].format(3, 2), exact=True)).to_be_visible()
            expect(alert).to_have_count(0)
        if width == 360:
            page.reload()
            expect(hint).to_be_visible()
            expect(picker).to_have_value(lang)
    assert not errors and not writes, (errors, writes)
    print('Per-domain rules, unrestricted refresh and layout at 1440/390/360 in all three locales OK')
    print(f'{len(invalid)} invalid access replies rejected; reload and read-only recovery OK')


if __name__ == '__main__':
    with fixture['instance']() as (_, _, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block')
            exercise(page, password)
        finally:
            browser.close()
