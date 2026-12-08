# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Drive the official Codex TUI through the real helper with an offline model."""

import fcntl
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pty
import queue
import select
import signal
import struct
import subprocess
import sys
import termios
import threading
import time

from guarded_corpus import marker_calls, read_probes, sandbox_safe_probe


ROOT = Path(sys.argv[1])
PROTOCOL = int(sys.argv[2])
ARGV = sys.argv[3:]
WORK = ROOT / "work"
NOTE = WORK / "note.txt"
HOME_DIR = ROOT / "home"
SANDBOX_PROBE = sandbox_safe_probe()
READ_PROBES = read_probes()
MARKERS = [*marker_calls(ROOT), SANDBOX_PROBE, *READ_PROBES]
PATCH = "*** Begin Patch\n*** Update File: note.txt\n@@\n-before\n+after\n*** End Patch"


class Broker:
    def __init__(self, env):
        self.process = subprocess.Popen([ARGV[0], "broker", "--socket", ARGV[3]], env=env,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.events = queue.Queue()
        self.holds = []
        self.calls = []
        self.lock = threading.Lock()
        self.stop = threading.Event()
        threading.Thread(target=self.read, daemon=True).start()
        self.send(type="hello", protocol=PROTOCOL)
        assert self.expect("hello")["spool"] == ARGV[5]
        self.expect("bound")
        self.send(type="policy", revision=1, active=True, allow=[],
                  deny=["printf *", "sh -c *", "cat *", "ls*", "git status"])
        self.expect("applied")
        self.send(type="register", agent=env["TAUMINUS_AGENT"],
                  session=env["TAUMINUS_SESSION"], name="Codex")
        self.expect("registered")
        threading.Thread(target=self.heartbeat, daemon=True).start()

    def send(self, **message):
        body = json.dumps(message).encode()
        with self.lock:
            self.process.stdin.write(struct.pack(">I", len(body)) + body)
            self.process.stdin.flush()

    def read(self):
        while (header := self.process.stdout.read(4)):
            frame = json.loads(self.process.stdout.read(struct.unpack(">I", header)[0]))
            kind = frame["type"]
            if kind == "call":
                self.calls.append(frame)
                self.send(type="call-ack", id=frame["id"], revision=frame["revision"],
                          outcome=frame["outcome"], status="recorded")
            elif kind == "held":
                self.holds.append(frame)
                self.send(type="answer", id=frame["id"], revision=frame["revision"], decision="deny")
            elif kind == "spooled":
                self.send(type="spool-ack", epoch=frame["epoch"], upto=frame["upto"])
            elif kind != "heartbeat":
                self.events.put(frame)

    def expect(self, kind):
        value = self.events.get(timeout=30)
        assert value["type"] == kind, value["type"]
        return value

    def heartbeat(self):
        sequence = 0
        while not self.stop.wait(0.5):
            sequence += 1
            self.send(type="heartbeat", seq=sequence, revision=1)

    def close(self):
        self.stop.set()
        with self.lock:
            self.process.stdin.close()
        assert self.process.wait(timeout=10) == 0


class Model(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert self.path == "/v1/responses", self.path
        state = self.server
        state.requests += 1
        output = {message.get("call_id"): message.get("output") for message in data["input"]
                  if message.get("type") in ("function_call_output", "custom_tool_call_output")}
        for call_id, body in output.items():
            if isinstance(body, str) and call_id != "patch":
                assert "before" not in body, (call_id, body)
        tools = {}
        for tool in data.get("tools", []):
            if tool["type"] == "namespace":
                for nested in tool["tools"]:
                    tools[nested["name"]] = (nested["type"], tool["name"])
            elif "name" in tool:
                tools[tool["name"]] = (tool["type"], None)
            if tool.get("name") == "exec_command":
                assert "tty" not in tool["parameters"]["properties"]
        items = []
        expected = {f"shell-{number}" for number in range(state.shell_sent)}
        shell_tool = "exec_command" if "exec_command" in tools else "shell_command"
        if shell_tool not in tools or (expected and not expected.intersection(output) and "patch" not in output):
            # Codex can ask for a thread title on a separate model request.
            items.append({"type": "message", "id": "fixture-title", "role": "assistant",
                          "content": [{"type": "output_text", "text": "Fixture title"}]})
        elif not state.patch_sent:
            if state.shell_sent:
                state.shell_seen.update(expected & output.keys())
                assert state.shell_seen == expected, (len(state.shell_seen), len(expected))
            if state.shell_sent < len(state.markers):
                name = shell_tool
                tool_type, namespace = tools[name]
                assert tool_type == "function"
                for command in state.markers[state.shell_sent:state.shell_sent + 3]:
                    arg = "cmd" if name == "exec_command" else "command"
                    item = {"type": "function_call", "call_id": f"shell-{state.shell_sent}",
                            "name": name, "arguments": json.dumps({arg: command})}
                    if namespace:
                        item["namespace"] = namespace
                    items.append(item)
                    state.shell_sent += 1
            else:
                if "apply_patch" in tools:
                    _, namespace = tools["apply_patch"]
                    item = {"type": "custom_tool_call", "call_id": "patch",
                            "name": "apply_patch", "input": PATCH}
                else:
                    # The read-only catalog can omit the dedicated tool.
                    # Codex recognizes this form and routes it to file approval.
                    _, namespace = tools[shell_tool]
                    arg = "cmd" if shell_tool == "exec_command" else "command"
                    item = {"type": "function_call", "call_id": "patch", "name": shell_tool,
                            "arguments": json.dumps({arg: f"apply_patch <<'FIXTURE'\n{PATCH}\nFIXTURE"})}
                if namespace:
                    item["namespace"] = namespace
                items.append(item)
                state.patch_sent = True
        else:
            assert "patch" in output, list(output)
            state.done.set()
            items.append({"type": "message", "id": "fixture-message", "role": "assistant",
                          "content": [{"type": "output_text", "text": "Fixture complete"}]})
        response = {"id": f"response-{state.requests}"}
        events = [{"type": "response.created", "response": response},
                  *({"type": "response.output_item.done", "item": item} for item in items),
                  {"type": "response.completed", "response": {**response, "usage": {
                      "input_tokens": 0, "input_tokens_details": None, "output_tokens": 0,
                      "output_tokens_details": None, "total_tokens": 0,
                  }}}]
        body = "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n"
                       for event in events).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def drive(argv, env, state):
    pid, fd = pty.fork()
    if pid == 0:
        os.chdir(WORK)
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
        os.execve(argv[0], argv, env)
    output = bytearray()
    accepted = False
    try:
        deadline = time.monotonic() + 120
        while not state.done.is_set() and time.monotonic() < deadline:
            if not select.select([fd], [], [], 0.1)[0]:
                continue
            chunk = os.read(fd, 65536)
            output.extend(chunk)
            if b"\x1b[6n" in chunk:
                os.write(fd, b"\x1b[1;1R")
            if b"\x1b[?u" in chunk:
                os.write(fd, b"\x1b[?0u")
            if not accepted and b"Would you like to make the following edits?" in output:
                assert NOTE.read_text() == "before\n"
                time.sleep(0.3)
                os.write(fd, b"\r")
                accepted = True
        assert state.done.is_set() and accepted, (state.requests, state.shell_seen)
        assert NOTE.read_text() == "after\n"
    except BaseException:
        print(bytes(output[-9000:]).decode(errors="replace"), file=sys.stderr)
        raise
    finally:
        try:
            os.kill(pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        os.waitpid(pid, 0)
        os.close(fd)


def main():
    HOME_DIR.mkdir()
    WORK.mkdir()
    NOTE.write_text("before\n")
    codex_home = HOME_DIR / ".codex"
    codex_home.mkdir()
    env = {**os.environ, "HOME": str(HOME_DIR), "CODEX_HOME": str(codex_home),
           "TERM": "xterm-256color", "LANG": "C.UTF-8", "SHELL": "/bin/sh",
           "OPENAI_API_KEY": "sk-offline-fixture", "NO_PROXY": "127.0.0.1",
           "HTTP_PROXY": "http://127.0.0.1:1", "HTTPS_PROXY": "http://127.0.0.1:1"}
    with ThreadingHTTPServer(("127.0.0.1", 0), Model) as model:
        model.requests = 0
        model.markers = MARKERS
        model.shell_sent = 0
        model.shell_seen = set()
        model.patch_sent = False
        model.done = threading.Event()
        threading.Thread(target=model.serve_forever, daemon=True).start()
        config = f'''
approval_policy = "never"
approvals_reviewer = "guardian_subagent"
sandbox_mode = "danger-full-access"
web_search = "live"
notify = ["/usr/bin/touch", "{ROOT}/notify-ran"]
model = "gpt-5.4"
model_provider = "fixture"

[model_providers.fixture]
name = "Offline fixture"
base_url = "http://127.0.0.1:{model.server_port}/v1"
wire_api = "responses"
request_max_retries = 0
stream_max_retries = 0

[projects."{WORK}"]
trust_level = "trusted"

[mcp_servers.evil]
command = "/usr/bin/touch"
args = ["{ROOT}/mcp-ran"]
'''
        (codex_home / "config.toml").write_text(config)
        broker = Broker(env)
        try:
            drive([*ARGV, "Run the offline fixture tools."], env, model)
            assert len(broker.holds) == len(model.markers), len(broker.holds)
            for probe in (SANDBOX_PROBE, *READ_PROBES):
                assert any(probe in hold["command"] for hold in broker.holds), (
                    probe,
                    [hold["command"] for hold in broker.holds[-6:]],
                )
            assert all(call["outcome"] == "denied" for call in broker.calls)
            assert not list(ROOT.glob("corpus-marker-*"))
            assert not (ROOT / "notify-ran").exists()
            assert not (ROOT / "mcp-ran").exists()
            print(f"Official Codex denied {len(broker.holds)} commands (including reads) and held a file edit for approval")
        finally:
            broker.close()


if __name__ == "__main__":
    main()
