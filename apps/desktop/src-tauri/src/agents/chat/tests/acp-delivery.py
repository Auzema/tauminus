# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Synthetic ACP peer for the streamed-turn and lost-receipt regression."""

import json
import time
from pathlib import Path


def read():
    return json.loads(input())


def send(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def chunk(kind, message_id, text):
    send({
        "method": "session/update",
        "params": {
            "sessionId": "ses_fixture",
            "update": {
                "sessionUpdate": kind,
                "messageId": message_id,
                "content": {"type": "text", "text": text},
            },
        },
    })


def wait_for(name):
    deadline = time.monotonic() + 10
    while not Path(name).exists():
        if time.monotonic() >= deadline:
            raise TimeoutError(name)
        time.sleep(0.01)


def prompt():
    request = read()
    assert request["method"] == "session/prompt"
    assert request["params"]["sessionId"] == "ses_fixture"
    text = request["params"]["prompt"][0]["text"]
    with Path("accepted").open("a", encoding="utf-8") as accepted:
        accepted.write(text + "\n")
    return request["id"], text


Path("ready").touch()
request_id, question = prompt()
chunk("agent_message_chunk", "msg_progress", "Checking the project.")
send({
    "method": "session/update",
    "params": {
        "sessionId": "ses_fixture",
        "update": {"sessionUpdate": "tool_call", "toolCallId": "call_1", "title": "Read", "status": "completed"},
    },
})
chunk("agent_message_chunk", "msg_answer", "Part ")
Path("streamed").touch()
wait_for("finish")
chunk("agent_message_chunk", "msg_answer", "two")
send({"id": request_id, "result": {"stopReason": "end_turn"}})
load = read()
assert load["method"] == "session/load"
Path("loading").touch()
wait_for("saved")
chunk("user_message_chunk", "msg_question", question)
chunk("agent_message_chunk", "msg_progress", "Checking the project.")
chunk("agent_message_chunk", "msg_answer", "Part two")
send({"id": load["id"], "result": {}})
prompt()  # The agent accepted this request, then lost its connection before acknowledgement.
