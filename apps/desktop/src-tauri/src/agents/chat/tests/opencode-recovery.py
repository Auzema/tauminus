# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Local OpenCode fixture for a refused Chat-to-CLI switch."""

import fcntl
import json
import os
from pathlib import Path
import signal
import sys

session = "ses_fixture"
history = Path("history.json")
if sys.argv[1] == "db":
    query = f"SELECT id, directory, revert IS NOT NULL AS reverted FROM session WHERE id = '{session}'"
    assert sys.argv[2:] == [query, "--format", "json"]
    print(json.dumps([{"id": session, "directory": os.getcwd(), "reverted": int(Path("reverted").exists())}]))
    sys.exit(0)

with open("writer.lock", "w") as writer:
    fcntl.flock(writer, fcntl.LOCK_EX | fcntl.LOCK_NB)
    if sys.argv[1] == "--session":
        assert sys.argv[2] == session
        Path("candidate.pid").write_text(str(os.getpid()))
        sys.stdout.buffer.write(b"x" * (256 * 1024 + 1))
        sys.stdout.buffer.flush()
        signal.pause()

    assert sys.argv[1:] == ["acp"]

    def emit(body):
        print(json.dumps({"jsonrpc": "2.0", **body}), flush=True)

    def chunk(role, index, text):
        emit({"method": "session/update", "params": {"sessionId": session, "update": {
            "sessionUpdate": role + "_message_chunk", "messageId": f"msg_{role}{index}",
            "content": {"type": "text", "text": text},
        }}})

    for line in sys.stdin:
        req = json.loads(line)
        method = req["method"]
        if method == "initialize":
            result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": True},
                      "agentInfo": {"name": "OpenCode"}}
        else:
            assert req["params"]["sessionId"] == session
            turns = json.loads(history.read_text())
            if method == "session/load":
                assert Path(req["params"]["cwd"]).samefile(".")
                for i, (question, answer) in enumerate(turns):
                    chunk("user", i, question)
                    chunk("agent", i, answer)
                result = {}
            else:
                assert method == "session/prompt"
                question = req["params"]["prompt"][0]["text"]
                answer = "Reply to " + question
                chunk("agent", len(turns), answer)
                turns.append([question, answer])
                history.write_text(json.dumps(turns))
                result = {"stopReason": "end_turn"}
        emit({"id": req["id"], "result": result})
