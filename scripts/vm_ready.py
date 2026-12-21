# SPDX-License-Identifier: GPL-3.0-or-later
"""Relay filtered guest stdout and time the first verified readiness on the host."""
import re
import sys
import time


TARGET_NS = 600_000_000_000
CENTISECOND_NS = 10_000_000
SECONDS = r'((?:0|[1-9][0-9]{0,9})\.[0-9]{2})s'
KEY = re.compile(r'Key generation through first verified /readyz: ' + SECONDS)
LOAD = re.compile(r'Local archive load through first verified /readyz: ' + SECONDS +
                  r' \(600s target: (met|missed)\)')
TIMING = re.compile(r'first verified /readyz|^\s*(?:Key generation|Local archive load|VM start)\b', re.I)
LATER = re.compile(r'Private push verified:|jewel-install-[^:]+: ready,')


def displayed_ns(match):
    return int(match[1].replace('.', '')) * CENTISECOND_NS


def relay(lines, start_ns, clock) -> bool:
    """Drain even an invalid stream so SSH can finish the demo and cleanup."""
    valid = type(start_ns) is int and start_ns > 0
    key_ns = None
    ready = False
    on_time = False
    for raw in lines:
        line = raw.removesuffix('\n')
        if not TIMING.search(line):
            if not ready and (key_ns is not None or LATER.match(line)):
                valid = False
            print(line, flush=True)
            continue

        # Never accept a guest-supplied host receipt or restart after an error.
        if not valid or ready:
            valid = False
            continue
        if key_ns is None:
            key = KEY.fullmatch(line)
            if not key:
                valid = False
                continue
            key_ns = displayed_ns(key)
            print(line, flush=True)
            continue

        load = LOAD.fullmatch(line)
        if not load:
            valid = False
            continue
        now = clock()
        if type(now) is not int or now < start_ns:
            valid = False
            continue
        elapsed = now - start_ns
        load_ns = displayed_ns(load)
        missed = load[2] == 'missed'
        # Guest values are rounded to 10 ms. At 600.00s either verdict is
        # possible, but a guest miss always implies a host miss.
        if (not key_ns <= load_ns <= elapsed + CENTISECOND_NS // 2
                or (missed and (load_ns < TARGET_NS or elapsed <= TARGET_NS))
                or (not missed and load_ns > TARGET_NS)):
            valid = False
            continue
        ready = True
        on_time = not missed and elapsed <= TARGET_NS
        verdict = 'met' if on_time else 'missed'
        print(line, flush=True)
        print(f'VM start through first verified /readyz: {elapsed / 1e9:.2f}s '
              f'(600s target: {verdict})', flush=True)
    return valid and ready and on_time


if __name__ == '__main__':
    arg = sys.argv[1] if len(sys.argv) == 2 else ''
    start = int(arg) if re.fullmatch(r'[1-9][0-9]{0,18}', arg) else 0
    if not relay(sys.stdin, start, time.monotonic_ns):
        sys.exit('Invalid readiness evidence or missed 600s installation target')
