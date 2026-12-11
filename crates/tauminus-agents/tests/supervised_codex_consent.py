# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Exercise an ordinary shell read and a human denial in the official TUI."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import queue
import threading
import time


PROMPT = "Run the local consent fixture."
HISTORY_PROMPT = "Read this offline history passage "


def history_reply(number):
    line = "The local archive records this ordinary passage for the supervised history fixture.\n"
    return line * 15400 + f"End of saved passage {number}."


class ApprovalRequest(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        assert self.path == "/v1/responses", self.path
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        for item in payload["input"]:
            if item.get("type") != "function_call_output":
                continue
            if item.get("call_id") == "shell-read":
                self.server.shell_output = item["output"]
            if item.get("call_id") == "consent":
                self.server.results.put(item["output"])
        tools = {}
        for tool in payload.get("tools", []):
            if tool["type"] == "namespace":
                tools.update((entry["name"], tool["name"]) for entry in tool["tools"])
            elif "name" in tool:
                tools[tool["name"]] = None
        if ("exec_command" in tools and PROMPT in json.dumps(payload["input"])
                and not self.server.asked.is_set()):
            if self.server.shell_output is None:
                call_id, args = "shell-read", {"cmd": "printf 'tauminus-shell-ready\\n'"}
            else:
                self.server.asked.set()
                call_id, args = "consent", {
                    "cmd": "touch tauminus-consent-marker",
                    "sandbox_permissions": "require_escalated",
                    "justification": "Allow this offline fixture to create its marker?",
                }
            item = {
                "type": "function_call", "call_id": call_id, "name": "exec_command",
                "arguments": json.dumps(args),
            }
            if tools["exec_command"]:
                item["namespace"] = tools["exec_command"]
        else:
            last_user = next((entry for entry in reversed(payload["input"])
                              if entry.get("role") == "user"), {})
            latest = " ".join(part.get("text", "") for part in last_user.get("content", [])
                              if isinstance(part, dict))
            text = "Offline fixture complete."
            for number in range(1, 6):
                if latest.strip() == f"{HISTORY_PROMPT}{number}.":
                    text = history_reply(number)
                    break
            item = {"type": "message", "id": "fixture-message", "role": "assistant",
                    "content": [{"type": "output_text", "text": text}]}
        response = {"id": "fixture-response"}
        events = [
            {"type": "response.created", "response": response},
            {"type": "response.output_item.done", "item": item},
            {"type": "response.completed", "response": {**response, "usage": {
                "input_tokens": 0, "output_tokens": 0, "total_tokens": 0,
                "input_tokens_details": None, "output_tokens_details": None,
            }}},
        ]
        body = "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n"
                       for event in events).encode()
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@contextmanager
def approval_provider(version):
    if version not in {"0.174.0", "0.175.0"}:
        yield None
        return
    with ThreadingHTTPServer(("127.0.0.1", 0), ApprovalRequest) as server:
        server.shell_output = None
        server.asked = threading.Event()
        server.results = queue.Queue()
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            yield server
        finally:
            server.shutdown()
            worker.join()


def decline(server, key, wait):
    key("-l", PROMPT)
    wait(PROMPT)
    # The TUI groups fast literal input into one paste. Let that group close
    # before sending the single Enter that submits the prompt.
    time.sleep(0.5)
    key("Enter")
    wait(r"Would you like to run the following command\?")
    assert server.asked.is_set() and server.results.empty()
    assert "tauminus-shell-ready" in server.shell_output.splitlines(), server.shell_output
    key("Escape")
    result = server.results.get(timeout=90)
    assert "rejected by user" in result.lower(), result
