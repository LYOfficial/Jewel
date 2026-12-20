# SPDX-License-Identifier: GPL-3.0-or-later
import json
from http.server import BaseHTTPRequestHandler, HTTPServer


def health():
    return {"status": "ok"}


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/download':
            chunk = bytes(range(256)) * 256
            self.send_response(200, 'OK')
            self.send_header('Content-Type', 'application/octet-stream')
            self.send_header('Content-Length', str(128 * len(chunk)))
            self.end_headers()
            for _ in range(128):
                self.wfile.write(chunk)
            return
        if self.path == '/events':
            self.send_response(200, 'OK')
            self.send_header('Content-Type', 'text/event-stream')
            self.end_headers()
            self.wfile.write(b'data: ready\n\n')
            return
        if self.path == '/headers':
            self.send_response(200, 'OK')
            self.end_headers()
            self.wfile.write(json.dumps({k.lower(): v for k, v in self.headers.items()
                                         if k.lower().startswith('x-forwarded-')}).encode())
            return
        if self.path == '/ws' and self.headers.get('Upgrade') == 'websocket':
            import base64
            import hashlib
            key = self.headers['Sec-WebSocket-Key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'
            self.protocol_version = 'HTTP/1.1'
            self.send_response(101)
            self.send_header('Upgrade', 'websocket')
            self.send_header('Connection', 'Upgrade')
            self.send_header('Sec-WebSocket-Accept', base64.b64encode(hashlib.sha1(key.encode()).digest()).decode())
            self.end_headers()
            self.wfile.write(b'\x81\x05ready')
            return
        if self.path not in ("/", "/healthz"):
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(health()).encode())


if __name__ == "__main__":
    import os

    with HTTPServer(("127.0.0.1", 8080), Handler) as server:
        # Listening and healthy are different: the failure revision must serve 503.
        if (fd := os.environ.pop('DEMO_LISTEN_FD', None)) is not None:
            with os.fdopen(int(fd), 'wb') as ready:
                ready.write(b'1')
        server.serve_forever()
