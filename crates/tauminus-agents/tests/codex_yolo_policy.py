# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Read the official Codex TUI's own /status for interactive local YOLO (#1040).

Runs `codex <args>` in a disposable Linux PTY with an offline model provider
and a throwaway CODEX_HOME, so nothing reaches a network or a real account,
and reports the effective permissions the TUI shows for each case. The YOLO
flag must give Full Access over the config file and the user's arguments,
and Codex must refuse it together with `--ask-for-approval`; what
`--sandbox` and a `-c` override do beside it is recorded.

    codex_yolo_policy.py VERSION CODEX [YOLO_ARG...] -- [EXTRA_ARG...]

prints one JSON line per case and exits non-zero when a case is not what the
fixture expects.
"""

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

SESSION = r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"
FULL_ACCESS = "Full Access"


def setup(root, file_policy, file_sandbox):
    home, work = root / "home", root / "project"
    settings = home / ".codex" / "config.toml"
    settings.parent.mkdir(parents=True)
    work.mkdir()
    settings.write_text(
        f'approval_policy = "{file_policy}"\n'
        f'sandbox_mode = "{file_sandbox}"\n'
        'model = "gpt-5.2-codex"\nmodel_provider = "fixture"\n'
        'check_for_update_on_startup = false\n'
        '[tui]\nstatus_line = ["session-id"]\n'
        f'[projects.{json.dumps(str(work))}]\ntrust_level = "trusted"\n'
        '[model_providers.fixture]\nname = "Offline fixture"\n'
        'base_url = "http://127.0.0.1:9/v1"\nwire_api = "responses"\n',
        encoding="utf-8",
    )
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "CODEX_HOME": str(settings.parent),
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "SHELL": "/bin/sh",
        "HTTP_PROXY": "http://127.0.0.1:9",
        "HTTPS_PROXY": "http://127.0.0.1:9",
        "ALL_PROXY": "http://127.0.0.1:9",
        "NO_PROXY": "127.0.0.1,localhost",
    }
    return env, work


def stop_daemons(home):
    """Kills what still runs with `home` as CODEX_HOME. From 0.179.0 the TUI
    starts an app-server daemon in its own session, so killing the TUI's
    process group leaves it running after the case, and its home, behind."""
    wanted = f"CODEX_HOME={home}".encode()
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            environ = (entry / "environ").read_bytes()
        except OSError:
            continue
        if wanted in environ.split(b"\0"):
            try:
                os.kill(int(entry.name), signal.SIGKILL)
            except ProcessLookupError:
                pass


def observe(codex, args, env, work):
    """What Codex does with `args` in a PTY: ("refused", its error) when it
    exits before its TUI starts, else ("permissions", what /status shows)."""
    child, fd = pty.fork()
    if child == 0:
        try:
            fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", 65, 180, 0, 0))
            os.chdir(work)
            os.execve(codex, [codex, *args], env)
        finally:
            os._exit(127)
    captured = bytearray()
    ended = False

    def plain(start=0):
        text = re.sub(rb"\x1b\[[0-?]*[ -/]*[@-~]", b"", captured[start:])
        return text.decode(errors="replace")

    def wait_for(pattern, wait=40):
        nonlocal ended
        deadline = time.monotonic() + wait
        start = len(captured)
        while time.monotonic() < deadline and not ended:
            if not select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
                break
            try:
                chunk = os.read(fd, 65536)
            except OSError as error:
                if error.errno == errno.EIO:
                    ended = True
                    break
                raise
            if not chunk:
                ended = True
                break
            previous = len(captured)
            captured.extend(chunk)
            # crossterm asks the terminal for its cursor position on startup.
            if b"\x1b[6n" in captured[max(0, previous - 3):]:
                os.write(fd, b"\x1b[1;1R")
            if re.search(pattern, plain(start)):
                return plain(start)
        if ended:
            return None
        raise AssertionError(f"Codex did not display {pattern!r}: {captured[-1200:]!r}")

    try:
        # Offline, the app-server daemon the TUI starts took 5 to 69 s
        # before the session id showed (0.179.0 and 0.180.0).
        if wait_for(SESSION, 150) is None:
            lines = [l.strip() for l in plain().splitlines() if "error" in l.lower()]
            return "refused", lines[:2]
        os.write(fd, b"/status")
        wait_for("show current session configuration")
        os.write(fd, b"\r")
        report = wait_for(r"Token usage:|Permissions:")
        if "Permissions:" not in report:
            # 0.179.0 shows /status in tabs; permissions are on Configuration.
            os.write(fd, b"\x1b[C")
            report = wait_for(r"Permissions:\s*[A-Z][^\r\n]{12}")
        after = report[report.index("Permissions:") + len("Permissions:"):]
        # Cursor moves between words vanish with the escapes: compare
        # without spaces.
        return "permissions", re.sub(r"\s+", "", after)
    finally:
        try:
            os.killpg(child, signal.SIGKILL)
        except ProcessLookupError:
            pass
        os.waitpid(child, 0)
        os.close(fd)
        stop_daemons(env["CODEX_HOME"])


def main():
    version, codex, *rest = sys.argv[1:]
    split = rest.index("--")
    yolo, extra = rest[:split], rest[split + 1:]
    shown = subprocess.check_output([codex, "--version"], text=True, timeout=10).strip()
    assert shown == f"codex-cli {version}", shown
    # (label, args, file approval, file sandbox, expected): "refused", or
    # the permissions /status shows, spaces removed.
    workspace = "Workspace(Askforapproval)"
    full = FULL_ACCESS.replace(" ", "")
    cases = [
        ("control", [], "on-request", "workspace-write", workspace),
        ("yolo", yolo, "on-request", "workspace-write", full),
        ("yolo over a read-only file", yolo, "on-request", "read-only", full),
        ("yolo with user args", [*yolo, *extra], "on-request", "workspace-write", full),
        ("yolo and ask-for-approval", [*yolo, "--ask-for-approval", "on-request"],
         "on-request", "workspace-write", "refused"),
        ("yolo and sandbox", [*yolo, "--sandbox", "read-only"],
         "on-request", "workspace-write", None),
        ("yolo and a config override", [*yolo, "-c", 'approval_policy="on-request"'],
         "on-request", "workspace-write", None),
    ]
    failed = False
    for label, args, file_policy, file_sandbox, expected in cases:
        with tempfile.TemporaryDirectory(
            prefix="tauminus-yolo-", ignore_cleanup_errors=True
        ) as scratch:
            env, work = setup(Path(scratch), file_policy, file_sandbox)
            kind, shown = observe(codex, args, env, work)
        actual = "refused" if kind == "refused" else shown
        # None: recorded, not judged here; the planner decides these.
        ok = expected is None or actual.startswith(expected)
        print(json.dumps({"case": label, "result": actual, "detail": shown, "ok": ok}))
        failed |= not ok
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
