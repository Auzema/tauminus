# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Run in the fresh network namespace created by the Rust test."""
import select
import socket
import subprocess
import sys


def ip(*args):
    subprocess.run(["ip", *args], check=True)


assert socket.if_nameindex() == [(1, "lo")]
ip("link", "set", "lo", "up")
name = "taumtest"
ip("link", "add", name, "type", "dummy")
index = socket.if_nametoindex(name)
numeric = str(index)
ip("link", "add", numeric, "type", "dummy")
address = "fe80::189"
for interface in (name, numeric):
    ip("link", "set", interface, "up")
    ip("-6", "addr", "add", address + "/64", "dev", interface, "nodad")

with socket.socket(socket.AF_INET6) as intended, socket.socket(socket.AF_INET6) as other, socket.socket() as ipv4:
    ipv4.bind(("127.0.0.1", 0))
    ipv4.listen()
    intended.bind((address, 0, 0, index))
    port = intended.getsockname()[1]
    other.bind((address, port, 0, socket.if_nametoindex(numeric)))
    intended.listen()
    other.listen()
    rows = subprocess.check_output(["sh", "-c", sys.argv[1]], universal_newlines=True).splitlines()
    assert "n127.0.0.1:" + str(ipv4.getsockname()[1]) in rows
    endpoints = [row[1:].rsplit(":", 1)[0] for row in rows
                 if row.startswith("n" + address) and row.endswith(":" + str(port))]
    assert sorted(endpoints) == sorted([address, address + "%" + name]), endpoints
    zone = next(host for host in endpoints if "%" in host)
    with socket.create_connection((zone, port), timeout=3) as client:
        client.sendall(b"scope")
        readable, _, _ = select.select([intended, other], [], [], 3)
        assert readable == [intended]
        with intended.accept()[0] as connection:
            assert connection.makefile("rb").read(5) == b"scope"
