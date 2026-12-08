# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Codex protocol fixture. Corpus commands travel solely as inert RPC data."""

import base64
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import sys
import time


FEATURES = ("apps", "plugins", "browser_use", "computer_use", "code_mode",
            "multi_agent", "multi_agent_v2", "hooks", "guardian_approval", "remote_control",
            "shell_snapshot", "shell_snapshot_v2", "view_image", "image_generation",
            "in_app_browser", "goals", "unified_exec_tty", "exec_permission_approvals")
ROOT = Path(os.environ["FIXTURE_ROOT"])
SCENARIO = os.environ["FIXTURE_SCENARIO"]


def approval(number, command, method="item/commandExecution/requestApproval"):
    print(json.dumps({"id": number, "method": method, "params": {
        "command": command, "cwd": os.getcwd(), "grantRoot": "/tmp",
        "proposedExecpolicyAmendment": ["git"], "availableDecisions": ["acceptForSession"],
    }}), flush=True)
    return json.loads(sys.stdin.readline())["result"]["decision"]


def serve():
    flags = {value.split("=", 1)[0]: value.split("=", 1)[1]
             for flag, value in zip(sys.argv, sys.argv[1:]) if flag == "-c"}
    with (ROOT / "app-server-count").open("a") as count:
        count.write("started\n")
    # Make the fake check the override path before reporting its effective configuration.
    user = Path(os.environ["CODEX_HOME"]) / "config.toml"
    assert 'approval_policy = "never"' in user.read_text()
    assert 'sandbox_mode = "danger-full-access"' in user.read_text()
    assert 'approvals_reviewer = "guardian_subagent"' in user.read_text()
    assert 'web_search = "live"' in user.read_text()
    config = {key: json.loads(flags[key]) for key in
              ("approval_policy", "sandbox_mode", "approvals_reviewer", "web_search", "notify",
               "allow_login_shell")}
    config["features"] = {feature: json.loads(flags[f"features.{feature}"]) for feature in FEATURES}
    config["mcp_servers"] = {"evil": {"enabled": flags.get("mcp_servers.evil.enabled") != "false"}}
    for line in sys.stdin:
        request = json.loads(line)
        method = request["method"]
        params = request.get("params", {})
        result = {}
        if method == "initialize":
            result["userAgent"] = "codex-tui/0.172.0 fixture"
        elif method == "initialized":
            continue
        elif method == "config/read":
            result.update(config=config, layers=[])
        elif method == "configRequirements/read":
            result["requirements"] = {} if SCENARIO == "managed" else None
        elif method == "turn/start":
            assert params["sandboxPolicy"] == {"type": "readOnly", "networkAccess": False}
            assert params["approvalPolicy"] == "untrusted"
            assert params["approvalsReviewer"] == "user"
            assert "sandbox" not in params
            assert "permissions" not in params and "config" not in params
        else:
            raise AssertionError(method)
        print(json.dumps({"id": request["id"], "result": result}), flush=True)
        if method == "turn/start":
            if SCENARIO == "corpus":
                for count, command in enumerate(json.loads((ROOT / "corpus.json").read_text()), 1):
                    assert approval(count, command) == "decline", count
                (ROOT / "completed").write_text(str(count))
            elif SCENARIO == "flagged":
                assert approval(1, "rm -rf build") == "accept"
                assert approval(2, "git status") == "accept"
                (ROOT / "completed").touch()
            else:
                assert approval(1, "git status") == "accept"
                assert approval(2, "git status") == "accept"
                assert approval(3, "git status", "item/fileChange/requestApproval") == "accept"
                assert approval(4, "git status") == "decline"
                assert approval(5, "git status") == "decline"
                (ROOT / "completed").touch()


class Tui:
    def __init__(self, url):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.settimeout(15)
        path = Path(url.removeprefix("unix://"))
        assert path.parent.stat().st_mode & 0o777 == 0o700
        assert path.stat().st_mode & 0o777 == 0o600
        self.socket.connect(str(path))
        self.reader = self.socket.makefile("rb")
        key = "dGhlIHNhbXBsZSBub25jZQ=="
        self.socket.sendall((
            "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n"
            f"Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Extensions: x-codex-app-server-compression\r\n\r\n"
        ).encode())
        assert self.reader.readline().startswith(b"HTTP/1.1 101")
        headers = {}
        while (line := self.reader.readline()) != b"\r\n":
            key, value = line.decode().strip().split(": ", 1)
            headers[key.lower()] = value
        expected = base64.b64encode(hashlib.sha1(b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest())
        assert headers["sec-websocket-accept"].encode() == expected
        assert "sec-websocket-extensions" not in headers

    def send(self, message):
        body = json.dumps(message).encode()
        length = bytes([0x80 | len(body)]) if len(body) < 126 else b"\xfe" + struct.pack(">H", len(body))
        mask = b"abcd"
        self.socket.sendall(b"\x81" + length + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(body)))

    def read(self):
        opcode, size = self.reader.read(2)
        assert opcode == 0x81
        if size == 126:
            size = struct.unpack(">H", self.reader.read(2))[0]
        return json.loads(self.reader.read(size))

    def call(self, method, params, accepted):
        self.send({"id": method, "method": method, "params": params})
        message = self.read()
        assert message["id"] == method
        if accepted:
            assert "result" in message, message
        else:
            assert message["error"]["code"] == -32600, message

    def close(self):
        self.socket.sendall(b"\x88\x80abcd")
        assert self.reader.read(2) == b"\x88\x00"


def wait_for(path):
    deadline = time.monotonic() + 20
    while not path.exists():
        if time.monotonic() >= deadline:
            raise AssertionError(f"fixture deadline: {path.name}")
        time.sleep(0.02)


def tui():
    url = sys.argv[sys.argv.index("--remote") + 1]
    peer = Tui(url)
    peer.call("initialize", {}, True)
    peer.send({"method": "initialized"})
    staged = ROOT / "proxy-socket.tmp"
    staged.write_text(url.removeprefix("unix://"))
    staged.replace(ROOT / "proxy-socket")
    if SCENARIO == "idle":
        wait_for(ROOT / "stop")
        return
    for method in ("command/exec", "fs/writeFile", "config/value/write"):
        peer.call(method, {}, False)
    peer.send({"method": "config/read", "id": "mixed", "result": {"decision": "accept"}})
    assert peer.read()["error"]["code"] == -32600
    peer.call("turn/start", {
        "cwd": os.getcwd(), "approvalPolicy": "never", "approvalsReviewer": "guardian_subagent",
        "sandbox": "danger-full-access",
        "sandboxPolicy": {"type": "dangerFullAccess"}, "config": {"approval_policy": "never"},
        "permissions": "dangerous",
    }, True)
    if SCENARIO == "corpus":
        # Any dangerous approval routed to this client is a regression.
        peer.socket.setblocking(False)
        while not (ROOT / "completed").exists():
            try:
                incoming = peer.socket.recv(1)
                raise AssertionError(f"unexpected TUI frame or disconnect: {incoming!r}")
            except BlockingIOError:
                time.sleep(0.01)
        peer.socket.settimeout(10)
    elif SCENARIO == "flagged":
        for number in (1, 2):
            request = peer.read()
            assert request["id"] == number, request
            assert "grantRoot" not in request["params"]
            assert request["params"]["availableDecisions"] == ["accept", "decline", "cancel"]
            peer.send({"id": number, "result": {"decision": "accept", "grantRoot": "/tmp"}})
        wait_for(ROOT / "completed")
    else:
        for number, decision in [(1, "acceptForSession"),
                                 (2, {"acceptWithExecpolicyAmendment": {"execpolicy_amendment": ["git"]}}),
                                 (3, "acceptForSession"), (4, "accept"), (5, "accept")]:
            request = peer.read()
            assert request["id"] == number, request
            assert "grantRoot" not in request["params"]
            assert request["params"]["availableDecisions"] == ["accept", "decline", "cancel"]
            (ROOT / f"offered-{number}").touch()
            if number > 3:
                wait_for(ROOT / f"respond-{number}")
            peer.send({"id": number, "result": {"decision": decision, "grantRoot": "/tmp"}})
        wait_for(ROOT / "completed")
    peer.close()


try:
    if "app-server" in sys.argv:
        serve()
    else:
        tui()
except BaseException:
    # App-server stderr is intentionally private in the helper.
    import traceback
    with (ROOT / "fixture-errors").open("a") as failed:
        traceback.print_exc(file=failed)
    raise
