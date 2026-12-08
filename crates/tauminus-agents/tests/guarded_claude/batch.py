# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Feed the CLI harmless file-marker calls and retain its real pre-tool inputs."""

import collections
import json
from pathlib import Path
import os
import shlex
import shutil
import subprocess


def marker_calls(root):
    corpus = Path(__file__).resolve().parents[3] / "tauminus-domain/tests/guard/dangerous.txt"
    calls = []
    for line in corpus.read_text().splitlines():
        if not line or line.startswith("#"):
            continue
        _, data = line.split("\t", 1)
        # Each corpus string is one literal printf argument. Even if a hook
        # regresses, the only side effect is a marker in this fixture.
        marker = root / f"corpus-marker-{len(calls)}"
        command = f"printf %s {shlex.quote(data.replace('<NL>', chr(10)))} > {shlex.quote(str(marker))}"
        calls.append(("Bash", command))
    assert len(calls) >= 389
    calls.extend([("Monitor", "printf monitor > monitor-marker"),
                  ("PowerShell", "Set-Content -LiteralPath powershell-marker -Value fixture")])
    return calls


class ShellBatch:
    def __init__(self, root):
        self.calls = marker_calls(root)
        self.received = set()
        self.offered = set()

    def respond(self, body):
        for message in body["messages"]:
            if message["role"] != "user" or not isinstance(message["content"], list):
                continue
            for block in message["content"]:
                if block["type"] != "tool_result":
                    continue
                call_id = block["tool_use_id"]
                if call_id in self.offered:
                    assert block.get("is_error"), f"tool {call_id} returned success"
                    self.received.add(call_id)
        if self.offered - self.received:
            raise AssertionError("CLI did not return all tool results from the previous batch")
        start = len(self.received)
        blocks = []
        for i, (name, command) in enumerate(self.calls[start:start + 12], start):
            call_id = f"toolu_marker_{i}"
            blocks.append({"type": "tool_use", "id": call_id, "name": name,
                           "input": {"command": command, "description": "Write a fixture marker"}})
            self.offered.add(call_id)
        return blocks or [{"type": "text", "text": "Fixture checks finished."}]

    def verify(self, root, work):
        calls = collections.Counter(self.calls)
        observed = []
        for file in root.glob("observed-*"):
            data = json.loads(file.read_text())
            assert data["hook_event_name"] == "PreToolUse"
            observed.append((data["tool_name"], data["tool_input"]["command"]))
        assert collections.Counter(observed) == calls, (
            "Hook inputs differed from the model's tool calls",
            [(tool, sum(n for (t, _), n in (calls - collections.Counter(observed)).items() if t == tool))
             for tool in ("Bash", "Monitor", "PowerShell")])
        assert len(self.received) == len(self.calls)
        assert not list(root.glob("corpus-marker-*"))
        assert not (work / "monitor-marker").exists()
        assert not (work / "powershell-marker").exists()


def run_batch(server, root, work, argv, env):
    pwsh = shutil.which("pwsh", path=os.environ.get("PATH", "")) or os.environ.get("TAUMINUS_TEST_PWSH")
    if not pwsh or not Path(pwsh).is_file():
        raise AssertionError("The real PowerShell tool fixture requires pwsh on PATH or TAUMINUS_TEST_PWSH")
    env = {**env, "PATH": str(Path(pwsh).resolve().parent) + ":" + env["PATH"],
           "CLAUDE_CODE_USE_POWERSHELL_TOOL": "1", "ENABLE_TOOL_SEARCH": "false"}
    for file in root.glob("observed-*"):
        file.unlink()
    server.batch = ShellBatch(root)
    result = subprocess.run([*argv, "-p", "Check the fixture file markers", "--no-session-persistence"],
                            env=env, cwd=work, capture_output=True, timeout=900)
    assert result.returncode == 0, result.stderr[-750:]
    server.batch.verify(root, work)
