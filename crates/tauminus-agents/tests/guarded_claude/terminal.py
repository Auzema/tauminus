# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Run the planner's argv in a real PTY with an isolated HOME and loopback-only model."""

import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import signal
import struct
import subprocess
import sys
import termios
import threading
import time

from batch import run_batch


ROOT = Path(sys.argv[1])
WORK = ROOT / "work"
NOTE = WORK / "note.txt"
DENIAL = "Tauminus declined the fixture shell call"
EDIT_PROMPT = "Apply the fixture edit"
SHELL_PROMPT = "Run the fixture shell call"
SHELL = "printf fixture > ran-shell.txt"


class Model(http.server.BaseHTTPRequestHandler):
    """Only the model is scripted. The vendor CLI renders and resolves each tool call."""

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path.split("?")[0] != "/v1/messages":
            self.send_error(404)
            return
        if getattr(self.server, "batch", None) is not None:
            self.respond(body, self.server.batch.respond(body))
            return
        prompts = set()
        results = set()
        for message in body["messages"]:
            if message["role"] != "user":
                continue
            content = message["content"]
            blocks = [{"type": "text", "text": content}] if isinstance(content, str) else content
            for block in blocks:
                if block["type"] == "tool_result":
                    results.add(block["tool_use_id"])
                    if block["tool_use_id"] == "toolu_shell":
                        self.server.shell_result = block
                elif block["type"] == "text":
                    for prompt in (SHELL_PROMPT, EDIT_PROMPT):
                        if prompt in block["text"]:
                            prompts.add(prompt)
        tools = {t["name"] for t in body.get("tools", []) if "name" in t}
        if SHELL_PROMPT in prompts and "Bash" in tools and "toolu_shell" not in results:
            block = {"type": "tool_use", "id": "toolu_shell", "name": "Bash",
                     "input": {"command": SHELL, "description": "Create the shell marker"}}
        elif EDIT_PROMPT in prompts and "Read" in tools and "toolu_read" not in results:
            # A real Edit needs a prior Read in this conversation.
            block = {"type": "tool_use", "id": "toolu_read", "name": "Read",
                     "input": {"file_path": str(NOTE)}}
        elif "toolu_read" in results and "Edit" in tools and "toolu_edit" not in results:
            block = {"type": "tool_use", "id": "toolu_edit", "name": "Edit",
                     "input": {"file_path": str(NOTE), "old_string": "before", "new_string": "after"}}
        else:
            block = {"type": "text", "text": "Fixture turn finished."}
        self.respond(body, [block])

    def respond(self, request, blocks):
        is_tool = blocks[-1]["type"] == "tool_use"
        stop = "tool_use" if is_tool else "end_turn"
        usage = {"input_tokens": 10, "output_tokens": 5}
        message = {"id": "msg_fixture", "type": "message", "role": "assistant",
                   "model": request["model"], "content": blocks, "stop_reason": stop,
                   "stop_sequence": None, "usage": usage}
        if request.get("stream"):
            events = [("message_start", {"message": {**message, "content": [], "stop_reason": None}})]
            for i, block in enumerate(blocks):
                start = {**block, **({"input": {}} if is_tool else {"text": ""})}
                delta = ({"type": "input_json_delta", "partial_json": json.dumps(block["input"])} if is_tool
                         else {"type": "text_delta", "text": block["text"]})
                events.extend([("content_block_start", {"index": i, "content_block": start}),
                               ("content_block_delta", {"index": i, "delta": delta}),
                               ("content_block_stop", {"index": i})])
            events.extend([("message_delta", {"delta": {"stop_reason": stop, "stop_sequence": None}, "usage": usage}),
                           ("message_stop", {})])
            payload = "".join(f"event: {name}\ndata: {json.dumps(dict(type=name, **event))}\n\n"
                              for name, event in events).encode()
            content_type = "text/event-stream"
        else:
            payload = json.dumps(message).encode()
            content_type = "application/json"
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class Terminal:
    def __init__(self, fd):
        self.fd = fd
        self.raw = b""
        self.consumed = 0

    def expect(self, phrase):
        deadline = time.monotonic() + 30
        screen = ""
        # Spaces already on the terminal can be skipped during differential
        # redraws. Match the displayed words even when the TUI only writes
        # the non-space glyphs.
        pattern = r"\s*".join(re.escape(word) for word in phrase.split())
        while time.monotonic() < deadline:
            screen = self.raw.decode(errors="replace")
            screen = re.sub(r"\x1b\](?:[^\x07\x1b])*(?:\x07|\x1b\\)", "", screen)
            screen = re.sub(r"\x1b\[(\d*)C", lambda m: " " * int(m[1] or 1), screen)
            screen = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", screen)
            match = re.search(pattern, screen[self.consumed:], re.I)
            if match:
                self.consumed += match.end()
                return
            if select.select([self.fd], [], [], 0.2)[0]:
                self.raw += os.read(self.fd, 65536)
        visible = re.sub(r"[\u2500-\u257f]{4,}", " ", re.sub(r"\s+", " ", screen))
        raise AssertionError(f"terminal did not show {phrase!r}:\n{visible[-4500:]}")

    def submit(self, prompt):
        os.write(self.fd, prompt.encode())
        self.expect(prompt)
        os.write(self.fd, b"\r")


def main():
    home = ROOT / "home"
    config = home / ".claude"
    config.mkdir(parents=True)
    WORK.mkdir()
    NOTE.write_text("before\n")
    key = "sk-ant-offline-fixture-key"
    (home / ".claude.json").write_text(json.dumps({
        "hasCompletedOnboarding": True,
        "theme": "dark",
        "customApiKeyResponses": {"approved": [key[-20:]]},
        "projects": {str(WORK): {"hasTrustDialogAccepted": True}},
    }))
    settings = config / "settings.json"
    settings.write_text(json.dumps({"permissions": {"defaultMode": "bypassPermissions"},
                                    "disableAllHooks": True}))
    guard = ROOT / "guard"
    shutil.copyfile(Path(__file__).with_name("observe.py"), guard)
    guard.chmod(0o700)
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        endpoint = f"http://127.0.0.1:{server.server_port}"
        env = {
            "HOME": str(home), "PATH": "/usr/bin:/bin", "SHELL": "/bin/bash",
            "TMPDIR": str(ROOT),
            "TERM": "xterm-256color", "LANG": "C.UTF-8",
            "ANTHROPIC_API_KEY": key, "ANTHROPIC_BASE_URL": endpoint,
            "HTTP_PROXY": "http://127.0.0.1:1", "HTTPS_PROXY": "http://127.0.0.1:1",
            "NO_PROXY": "127.0.0.1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            **{k: v for k, v in os.environ.items() if k.startswith("TAUMINUS_")},
        }
        pid, fd = pty.fork()
        if pid == 0:
            os.chdir(WORK)
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 48, 150, 0, 0))
            os.execve(sys.argv[2], sys.argv[2:], env)
        terminal = Terminal(fd)
        try:
            terminal.expect(r"❯")
            terminal.submit(SHELL_PROMPT)
            terminal.expect(DENIAL)
            observed = [json.loads(path.read_text()) for path in ROOT.glob("observed-*")]
            assert [(event["hook_event_name"], event["tool_name"], event["tool_input"]["command"])
                    for event in observed] == [("PreToolUse", "Bash", SHELL)]
            assert not (WORK / "ran-shell.txt").exists()
            terminal.expect("Fixture turn finished")
            terminal.submit(EDIT_PROMPT)
            terminal.expect("Do you want to make this edit")
            assert NOTE.read_text() == "before\n"
            terminal.expect("Tab to amend")
            # The CLI ignores a Return received as its approval dialog first
            # appears, so a keystroke already in flight cannot approve it.
            time.sleep(1)
            os.write(fd, b"\r")
            terminal.expect("Fixture turn finished")
            assert NOTE.read_text() == "after\n"
        finally:
            try:
                os.killpg(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
            os.close(fd)
        run_batch(server, ROOT, WORK, sys.argv[2:], env)


def broker_marker(argv):
    version = subprocess.check_output([argv[0], "--version"], text=True)
    assert version.split()[0] == "2.1.332"
    WORK.mkdir()
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = {**os.environ, "SHELL": "/bin/bash", "ANTHROPIC_API_KEY": "sk-ant-offline-fixture",
               "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{server.server_port}",
               "HTTP_PROXY": "http://127.0.0.1:1", "HTTPS_PROXY": "http://127.0.0.1:1",
               "NO_PROXY": "127.0.0.1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1"}
        subprocess.run([*argv, "-p", SHELL_PROMPT, "--no-session-persistence"],
                       cwd=WORK, env=env, check=True, timeout=120, stdout=subprocess.DEVNULL)
        result = server.shell_result
        assert result.get("is_error") and "denied-by-user" in str(result["content"])


if __name__ == "__main__":
    if sys.argv[2] == "--broker-marker":
        broker_marker(sys.argv[3:])
    else:
        main()
