# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Loopback DigitalOcean receiver for the paid-create restart regression."""
import json
import socketserver
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


class Receiver(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, status, body, name=None):
        with Path("receiver-events").open("a") as events:
            print(json.dumps([self.command, self.path, status, name]), file=events)
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        assert self.path == "/v2/droplets"
        name = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["name"]
        claim, = json.loads(Path(sys.argv[2]).read_text())["reservations"]
        assert name == "tauminus-" + claim["token"]
        if not Path("receiver-events").exists() and sys.argv[1] != "loopback-followup":
            newline = "\r\n" if sys.argv[1] == "loopback-status" else "\n"
            self.reply(429, {"message": "private-fixture-diagnostic" + newline + "retry later"}, name)
            return
        # Give every accepted POST a distinct ID, including a duplicate allocation.
        self.server.next_id += 1
        self.reply(202, {"droplet": {"id": self.server.next_id}}, name)

    def do_GET(self):
        assert self.path == "/v2/droplets/8001"
        self.reply(429, {"message": "lookup failed\nPOST https://api.digitalocean.com/v2/droplets: 429 private-fixture-diagnostic"})


class Server(HTTPServer):
    def server_bind(self):
        # HTTPServer also looks up a name for the address, which can stall
        # for many seconds where reverse lookups are slow (macOS runners).
        # The test needs only the port.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


with Server(("127.0.0.1", 0), Receiver) as server:
    server.next_id = 8000
    print(server.server_port, flush=True)
    server.serve_forever()
