# SPDX-License-Identifier: GPL-3.0-or-later
import json
from http.server import BaseHTTPRequestHandler, HTTPServer


def health():
    return {"status": "ok"}


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/healthz":
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(json.dumps(health()).encode())


if __name__ == "__main__":
    HTTPServer(("127.0.0.1", 8080), Handler).serve_forever()
