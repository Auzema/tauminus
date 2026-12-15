# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Read the official Codex TUI's /status for a fresh and a resumed supervised thread."""

import json
import os
from pathlib import Path
import queue
import re
import subprocess
import sys
import tempfile
import threading
import time
import tomllib
import uuid

sys.dont_write_bytecode = True
from supervised_codex_consent import HISTORY_PROMPT, approval_provider, decline


SESSION = r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"
SUPERVISED = "Read Only (Ask for approval)"


def saved_thread(executable, env, work, large_history):
    """Persist a saved conversation using an inert note or local text-only turns."""
    with subprocess.Popen(
        [executable, "app-server", "--listen", "stdio://"], env=env, cwd=work, text=True,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
    ) as server:
        replies = queue.Queue()

        def read():
            for line in server.stdout:
                replies.put(json.loads(line))
            replies.put(None)

        threading.Thread(target=read, daemon=True).start()

        def send(message):
            server.stdin.write(json.dumps(message) + "\n")
            server.stdin.flush()

        def call(request, method, params):
            send({"id": request, "method": method, "params": params})
            deadline = time.monotonic() + 180
            while True:
                packet = replies.get(timeout=max(0, deadline - time.monotonic()))
                assert packet is not None, method
                if packet.get("id") == request:
                    assert "result" in packet, (method, packet.get("error"))
                    return packet["result"]

        try:
            call(1, "initialize", {
                "clientInfo": {"name": "tauminus-policy-fixture", "version": "1"},
                "capabilities": {"experimentalApi": True},
            })
            send({"method": "initialized"})
            start = call(2, "thread/start", {"cwd": str(work), "ephemeral": False})
            assert start["approvalPolicy"] == "never", start["approvalPolicy"]
            assert start["approvalsReviewer"] in {"auto_review", "guardian_subagent"}
            assert start["sandbox"]["type"] == "workspaceWrite", start["sandbox"]
            thread = start["thread"]["id"]
            if large_history:
                for number in range(1, 6):
                    turn = call(3 + number, "turn/start", {"threadId": thread, "input": [{
                        "type": "text", "text": f"{HISTORY_PROMPT}{number}.",
                    }]})["turn"]["id"]
                    end = time.monotonic() + 90
                    while True:
                        notice = replies.get(timeout=max(0, end - time.monotonic()))
                        assert notice is not None, turn
                        if (notice.get("method") == "turn/completed"
                                and notice["params"]["turn"]["id"] == turn):
                            assert notice["params"]["turn"]["status"] == "completed", turn
                            break
                items = call(12, "thread/items/list", {"threadId": thread, "limit": 100})
                size = len(json.dumps(items).encode())
                page = call(13, "thread/items/list", {"threadId": thread, "limit": 8})
                first_size = len(json.dumps(page).encode())
                assert size >= first_size > 4 * 1024 * 1024, (size, first_size)
                print(f"Saved five text-only turns, full history {size} bytes, "
                      f"eight-entry page {first_size} bytes", flush=True)
            else:
                call(3, "thread/inject_items", {"threadId": thread, "items": [{
                    "type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "Offline history fixture."}],
                }]})
            server.stdin.close()
            try:
                server.wait(timeout=5)
            except subprocess.TimeoutExpired:
                # Daemon-capable releases can outlive their stdio client. The
                # resumed TUI must still recover this ID and its saved item.
                server.terminate()
                server.wait(timeout=10)
            return str(uuid.UUID(thread))
        finally:
            if server.poll() is None:
                server.kill()


def tui(root, env, work, argv, expected=None, resumed=None, consent=None, history=None, refusal=False):
    """A private tmux socket renders incremental cursor updates into complete rows."""
    ctl = ["tmux", "-S", str(root / f"tmux-{uuid.uuid4().hex[:8]}.sock"), "-f", "/dev/null"]

    def command(*args, check=True):
        return subprocess.run(ctl + list(args), env=env, cwd=work, check=check,
                              capture_output=True, text=True, timeout=10)

    def wait(pattern, timeout=100):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            pane = command("capture-pane", "-p", "-t", "fixture", check=False)
            assert pane.returncode == 0, f"Codex exited before {pattern!r}: {pane.stderr}"
            if "Pane is dead" in pane.stdout:
                history = command("capture-pane", "-p", "-S", "-100", "-t", "fixture", check=False)
                raise AssertionError(f"Codex exited before {pattern!r}: {history.stdout.strip()[-1800:]}")
            if re.search(pattern, pane.stdout):
                return pane.stdout
            time.sleep(0.1)
        raise AssertionError(f"Timed out waiting for {pattern!r}: {pane.stdout[-1600:]}")

    def key(*args):
        command("send-keys", "-t", "fixture", *args)

    def status():
        key("-l", "/status")
        wait("show current session configuration")
        key("Enter")
        return wait(r"Session status|Permissions:")

    try:
        command("new-session", "-d", "-s", "fixture", "-x", "180", "-y", "65",
                "-c", str(work), "sleep", "120")
        command("set-option", "-t", "fixture", "remain-on-exit", "on")
        command("respawn-pane", "-k", "-t", "fixture", "-c", str(work), *argv)
        if refusal:
            end = time.monotonic() + 90
            while time.monotonic() < end:
                state = command("display-message", "-p", "-t", "fixture",
                                "#{pane_dead} #{pane_dead_status}").stdout.strip()
                if state.startswith("1 "):
                    assert state == "1 2", state
                    page = command("capture-pane", "-p", "-S", "-100", "-t", "fixture").stdout
                    assert "Cannot verify supervised Codex startup" in page, page[-1000:]
                    assert not re.search(SESSION, page), page[-1000:]
                    return
                time.sleep(0.1)
            raise AssertionError("The launch did not refuse the conflicting managed reviewer")
        first = wait(r"for shortcuts|Ask Codex|›")
        if history:
            wait(re.escape(history))
        if consent is not None:
            decline(consent, key, wait)
            return
        if not re.search(SESSION, first):
            # The first keystroke can create a thread and redraw the composer.
            # Keep it as an unsent draft until the TUI displays the session ID.
            key("-l", "fixture")
            wait(SESSION)
            key("C-u")
        page = wait(SESSION)
        session = str(uuid.UUID(re.search(SESSION, page)[0]))
        if resumed:
            assert session == resumed, (resumed, session)
        page = status()
        tabbed = "Session status" in page
        if tabbed:
            wait(r"0 input \+ 0 output")
            key("Right")
        else:
            wait(r"0 input \+ 0 output")
        # Older releases append each /status card to the current screen.
        # Only the newest card describes this request.
        page = wait(r"Permissions:\s*" + re.escape(expected) + r"(?s:(?!Permissions:).)*\Z")
        label = re.findall(r"Permissions:\s*([^\n│]+)", page)[-1].strip()
        assert label == expected, label
        return session
    finally:
        command("kill-server", check=False)


def main():
    args = sys.argv[1:]
    managed = args[:1] == ["--managed"]
    version, *plan = args[1:] if managed else args
    executable = plan[plan.index("--codex") + 1]
    with (tempfile.TemporaryDirectory(prefix="tauminus-codex-supervised-") as temp,
          approval_provider(None if managed else version) as provider):
        root = Path(temp)
        home, work = root / "home", root / "project"
        codex = home / ".codex"
        codex.mkdir(parents=True)
        work.mkdir()
        env = {name: os.environ[name] for name in ("PATH", "TAUMINUS_AGENT", "TAUMINUS_SESSION")
               if name in os.environ}
        env.update(HOME=str(home), CODEX_HOME=str(codex),
                   TERM="xterm-256color", LANG="C.UTF-8", SHELL="/bin/sh",
                   HTTP_PROXY="http://127.0.0.1:9", HTTPS_PROXY="http://127.0.0.1:9",
                   ALL_PROXY="http://127.0.0.1:9", NO_PROXY="127.0.0.1,localhost",
                   TOKIO_WORKER_THREADS="2", OTEL_SDK_DISABLED="true")
        settings = codex / "config.toml"
        port = provider.server_port if provider else 9
        config = (
            'approval_policy = "never"\napprovals_reviewer = "guardian_subagent"\n'
            'sandbox_mode = "workspace-write"\nmodel = "gpt-5.2-codex"\n'
            'model_provider = "fixture"\ncheck_for_update_on_startup = false\n'
            '[agents]\nenabled = true\n[features]\nplugins = false\n[analytics]\nenabled = false\n'
            '[feedback]\nenabled = false\n[tui]\nstatus_line = ["session-id"]\n'
            f'[projects.{json.dumps(str(work))}]\ntrust_level = "trusted"\n'
            '[model_providers.fixture]\nname = "Offline fixture"\n'
            f'base_url = "http://127.0.0.1:{port}/v1"\nwire_api = "responses"\n'
        )
        settings.write_text(config, encoding="utf-8")
        reported = subprocess.check_output([executable, "--version"], env=env,
                                           cwd=work, text=True, timeout=90)
        assert reported.strip() == f"codex-cli {version}", reported
        help_text = subprocess.check_output([executable, "--help"], env=env,
                                            cwd=work, text=True, timeout=90)
        control = [executable] + (["--no-daemon"] if "--no-daemon" in help_text else [])
        if managed:
            assert version in {"0.174.0", "0.175.0"}
            fixture = Path(__file__).with_name("supervised_codex_requirements.toml")
            installed = Path("/etc/codex/requirements.toml")
            assert tomllib.loads(installed.read_text()) == tomllib.loads(fixture.read_text())
            ordinary = [*control, "-c", 'approval_policy="on-request"',
                        "-c", 'sandbox_mode="read-only"', "-c", 'approvals_reviewer="user"']
            tui(root, env, work, ordinary, "Read Only (Approve for me)")
            tui(root, env, work, plan, refusal=True)
            print("Managed automatic reviewer: ordinary TUI opened, supervised start refused; zero turns")
            return
        print(f"Codex {version}: checking saved settings", flush=True)
        stored = saved_thread(executable, env, work, provider is not None)
        print(f"Codex {version}: checking ordinary control", flush=True)
        baseline = tui(root, env, work, control, "Custom (workspace, never)")
        print(f"Codex {version}: checking fresh supervised TUI", flush=True)
        fresh = tui(root, env, work, plan, SUPERVISED)
        assert len({baseline, stored, fresh}) == 3
        settings.write_text(config.replace("workspace-write", "danger-full-access"),
                            encoding="utf-8")
        print(f"Codex {version}: checking resumed supervised TUI", flush=True)
        tui(root, env, work, [*plan, "resume", stored], SUPERVISED, stored,
            history="End of saved passage 5." if provider else None)
        if provider is not None:
            print(f"Codex {version}: checking a human denial", flush=True)
            tui(root, env, work, plan, consent=provider)
            assert not (work / "tauminus-consent-marker").exists()
        file = tomllib.loads(settings.read_text(encoding="utf-8"))
        assert (file["approval_policy"], file["approvals_reviewer"], file["sandbox_mode"]) == (
            "never", "guardian_subagent", "danger-full-access")
        evidence = "human denial verified locally" if provider else "no model turns"
        print(f"Codex {version}: control, fresh and resumed policy verified; {evidence}")


if __name__ == "__main__":
    main()
