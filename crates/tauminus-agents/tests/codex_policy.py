# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Observe the pinned Codex TUI's own /status through a disposable Linux PTY."""

import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import tomllib
import uuid


def observe(root, argv, file_policy):
    home, work = root / "home", root / "project"
    settings = home / ".codex" / "config.toml"
    settings.parent.mkdir(parents=True)
    work.mkdir()
    settings.write_text(
        f'approval_policy = "{file_policy}"\n'
        'model = "gpt-5.2-codex"\nmodel_provider = "fixture"\n'
        'check_for_update_on_startup = false\n'
        '[tui]\nstatus_line = ["session-id"]\n'
        f'[projects.{json.dumps(str(work))}]\ntrust_level = "trusted"\n'
        '[model_providers.fixture]\nname = "Offline fixture"\n'
        'base_url = "http://127.0.0.1:9/v1"\nwire_api = "responses"\n',
        encoding="utf-8",
    )
    env = {
        **os.environ,
        "HOME": str(home),
        "CODEX_HOME": str(settings.parent),
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "SHELL": "/bin/sh",
    }
    version = subprocess.check_output(
        [argv[0], "--version"], env=env, cwd=work, text=True, timeout=10
    )
    assert version.strip() == "codex-cli 0.143.0", version
    child, fd = pty.fork()
    if child == 0:
        try:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 65, 180, 0, 0))
            os.chdir(work)
            os.execve(argv[0], argv, env)
        finally:
            os._exit(127)

    captured = bytearray()

    def wait_for(pattern):
        deadline = time.monotonic() + 40
        start = len(captured)
        while time.monotonic() < deadline:
            if not select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
                break
            try:
                chunk = os.read(fd, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            # crossterm asks the terminal for its cursor position on startup.
            previous = len(captured)
            captured.extend(chunk)
            if b"\x1b[6n" in captured[max(0, previous - 3):]:
                os.write(fd, b"\x1b[1;1R")
            plain = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", captured[start:])
            screen = plain.decode(errors="replace")
            if re.search(pattern, screen):
                return screen
        raise AssertionError(f"Codex did not display {pattern!r}: {captured[-1200:]!r}")

    try:
        session_pattern = r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"
        startup = wait_for(session_pattern)
        started_session = uuid.UUID(re.search(session_pattern, startup)[0])
        os.write(fd, b"/status")
        wait_for("show current session configuration")
        os.write(fd, b"\r")
        report = wait_for(r"Token usage:\s+0 total\s+\(0 input \+ 0 output\)")
        permissions = re.search(r"Permissions:\s+([^\r\n│]+)", report)
        session = re.search(r"Session:\s+([0-9a-f-]{36})", report)
        assert permissions is not None and session is not None, report
        assert uuid.UUID(session[1]) == started_session, report
        configured = tomllib.loads(settings.read_text(encoding="utf-8"))
        assert configured["approval_policy"] == file_policy, configured["approval_policy"]
        return permissions[1].strip(), started_session
    finally:
        try:
            os.killpg(child, signal.SIGKILL)
        except ProcessLookupError:
            pass
        os.waitpid(child, 0)
        os.close(fd)


def main():
    argv = sys.argv[1:]
    # The control retains the planner's sandbox and environment.
    pos = argv.index("--ask-for-approval")
    control = argv[:pos] + argv[pos + 2:]
    observed_sessions = set()
    for label, args, file_policy, expected in [
        ("control", control, "on-request", "Workspace (Ask for approval)"),
        ("planned", argv, "on-request", "Custom (workspace, untrusted)"),
        ("edited", argv, "never", "Custom (workspace, untrusted)"),
    ]:
        with tempfile.TemporaryDirectory(prefix="tauminus-codex-") as scratch:
            actual, session = observe(Path(scratch), args, file_policy)
        assert actual == expected, (
            f"{label} session {session}: expected {expected!r}, saw {actual!r}"
        )
        assert session not in observed_sessions, f"{label} reused session {session}"
        observed_sessions.add(session)


if __name__ == "__main__":
    main()
