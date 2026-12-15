# SPDX-License-Identifier: GPL-3.0-or-later
"""Run via test-proxy.py inside the disposable deployment network namespace."""
from http.client import HTTPConnection, HTTPSConnection
import json
from math import ceil
import ssl
import sys
from time import perf_counter


def measure(clients, path, expected, count):
    # Rotate the starting route. Keep one request in flight; exclude connection
    # warmup and payload checks from the reported response times.
    timings = {name: [] for name in clients}
    headers = {name: [] for name in clients}
    reused = dict.fromkeys(clients, 0)
    names = list(clients)
    for i in range(count + 1):
        offset = i % len(names)
        for name in names[offset:] + names[:offset]:
            client = clients[name]
            previous = client.sock
            start = perf_counter()
            client.request('GET', path)
            with client.getresponse() as response:
                head_time = perf_counter() - start
                data = response.read(len(expected) + 1)
                elapsed = perf_counter() - start
                if response.status != 200 or data != expected:
                    raise ValueError((name, path, response.status, len(data)))
            if i:
                timings[name].append(elapsed)
                headers[name].append(head_time)
                reused[name] += int(previous is not None and client.sock is previous)
    medians = {name: sorted(times)[ceil(count / 2) - 1] for name, times in timings.items()}
    for name, times in timings.items():
        rate = count / sum(times)
        print(json.dumps(dict(
            route=name, path=path, count=count, bytes=len(expected),
            reused=reused[name], headers_p50_ms=round(sorted(headers[name])[ceil(count / 2) - 1] * 1000, 3),
            p50_ms=round(medians[name] * 1000, 3), p95_ms=round(sorted(times)[ceil(count * .95) - 1] * 1000, 3),
            delta_direct_ms=round((medians[name] - medians['direct']) * 1000, 3),
            delta_nginx_ms=round((medians[name] - medians['nginx']) * 1000, 3),
            requests_s=round(rate, 2), mib_s=round(rate * len(expected) / 2**20, 3),
        )))


def main(root):
    clients = {
        'direct': HTTPConnection('127.0.0.1', 8080, timeout=10),
        'nginx': HTTPConnection('127.0.0.1', 8081, timeout=10),
        'jewel-http': HTTPConnection('plain.app.test', 5002, timeout=10),
        'jewel-https': HTTPSConnection('app.test', 8443, context=ssl.create_default_context(cadata=root), timeout=10),
    }
    try:
        measure(clients, '/healthz', json.dumps(dict(status='ok', version=1)).encode(), 100)
        measure(clients, '/download', bytes(range(256)) * 32768, 20)
    finally:
        for client in clients.values():
            client.close()


if __name__ == '__main__':
    main(sys.argv[1])
