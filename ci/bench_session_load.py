#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Measure the release desktop on Linux. Run on a fresh X display and session bus."""

import argparse
from collections import defaultdict
from contextlib import contextmanager
import json
import math
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time


EXPECTED_MISS = {
    "backend RSS < 128 MiB": "#223",
    "idle CPU < 1% of one core over 60 s": "#223",
}


@contextmanager
def running(argv, log, **options):
    with log.open("wb") as stream:
        proc = subprocess.Popen(argv, stdout=stream, stderr=subprocess.STDOUT, **options)
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


def wait_for(path, proc, seconds):
    deadline = time.monotonic() + seconds
    while not path.exists():
        if proc.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError(f"{path.name} missing, {proc.args[0]} exit {proc.poll()}")
        time.sleep(0.1)


def sshd_fixture(scratch, user):
    for name in ("host", "client"):
        subprocess.run(
            ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", name],
            cwd=scratch, check=True,
        )
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    (scratch / "port").write_text(str(port))
    config = scratch / "sshd_config"
    config.write_text(
        f"ListenAddress 127.0.0.1\nPort {port}\nHostKey {scratch}/host\n"
        f"PidFile {scratch}/sshd.pid\nAuthorizedKeysFile {scratch}/client.pub\n"
        f"AllowUsers {user}\nForceCommand /bin/cat\nDisableForwarding yes\n"
        "StrictModes no\nUsePAM no\nAuthenticationMethods publickey\nPermitTTY no\n"
    )
    home = scratch / "home"
    ssh = home / ".ssh"
    ssh.mkdir(mode=0o700, parents=True)
    (ssh / "known_hosts").write_text(f"[127.0.0.1]:{port} " + (scratch / "host.pub").read_text())
    return config, home


def process_sample(root):
    children = defaultdict(list)
    stats = {}
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text(errors="replace")
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
        name, fields = stat.rsplit(")", 1)
        fields = fields.split()  # starts with field 3 (state)
        pid = int(entry.name)
        children[int(fields[1])].append(pid)
        stats[pid] = (name.split("(", 1)[1], int(fields[19]), int(fields[11]) + int(fields[12]), int(fields[21]))
    if root not in stats:
        raise RuntimeError("desktop exited during sampling")
    backend = {}
    webview = {}
    web_content = False
    todo = [root]
    page_kib = os.sysconf("SC_PAGE_SIZE") // 1024
    while todo:
        pid = todo.pop()
        todo.extend(children[pid])
        name, start, ticks, rss = stats[pid]
        if pid == root:
            backend[(pid, start)] = (ticks, rss * page_kib, name)
        elif name.startswith("WebKit"):
            webview[(pid, start)] = (ticks, rss * page_kib, name)
            web_content |= name.startswith("WebKitWeb")
    if not web_content:
        raise RuntimeError("no live WebKit web-content process under the desktop")
    return backend, webview


def cpu_percent(start, end, seconds, hz):
    if start.keys() != end.keys():
        raise RuntimeError("measured processes changed inside the idle interval")
    ticks = sum(end[pid][0] - start[pid][0] for pid in start)
    return 100 * ticks / hz / seconds


def rss_kib(group):
    return sum(rss for _, rss, _ in group.values())


def idle_window(pid):
    start = process_sample(pid)
    peak = [rss_kib(group) for group in start]
    began = time.monotonic()
    while (remaining := 60 - (time.monotonic() - began)) > 0:
        time.sleep(min(1, remaining))
        end = process_sample(pid)
        for i, group in enumerate(end):
            if start[i].keys() != group.keys():
                raise RuntimeError("backend or WebKit process restarted during idle")
            peak[i] = max(peak[i], rss_kib(group))
    elapsed = time.monotonic() - began
    hz = os.sysconf("SC_CLK_TCK")
    backend_cpu, web_cpu = [cpu_percent(a, b, elapsed, hz) for a, b in zip(start, end)]
    ticks_by_comm = defaultdict(int)
    for identity, (ticks, _, comm) in end[1].items():
        ticks_by_comm[comm] += ticks - start[1][identity][0]
    status = Path(f"/proc/{pid}/status").read_text().splitlines()
    parts = {line.split(":")[0]: int(line.split()[1]) for line in status
             if line.startswith(("RssAnon:", "RssFile:", "RssShmem:"))}
    return {"idle_seconds": elapsed, "backend_idle_peak_rss_kib": peak[0],
            "webview_idle_peak_rss_kib": peak[1], "backend_cpu_pct": backend_cpu,
            "webview_cpu_pct": web_cpu, "idle_cpu_pct": backend_cpu + web_cpu,
            "webview_cpu_pct_by_comm": {comm: 100 * ticks / hz / elapsed for comm, ticks in ticks_by_comm.items()},
            "backend_end_rss_kib": parts}


def measure(binary, out, scratch, report):
    import pwd  # Linux runner; the budget checks also run on Windows.

    user = pwd.getpwuid(os.getuid()).pw_name
    config, home = sshd_fixture(scratch, user)
    env = {**os.environ, "HOME": str(home), "USER": user, "SHELL": "/bin/sh",
           "XDG_CONFIG_HOME": str(home / "config"), "XDG_DATA_HOME": str(home / "data"),
           "XDG_STATE_HOME": str(home / "state"), "XDG_CACHE_HOME": str(home / "cache"),
           "TAUMINUS_SESSION_LOAD": str(scratch)}
    for variable in ("SSH_AUTH_SOCK", "BASH_ENV", "ENV", "ZDOTDIR"):
        env.pop(variable, None)
    with running(["/usr/sbin/sshd", "-D", "-e", "-f", config], out / "session-load-sshd.log") as server:
        wait_for(scratch / "sshd.pid", server, 10)
        if int((scratch / "sshd.pid").read_text()) != server.pid:
            raise RuntimeError("wrong fixture sshd pid")
        with running([binary], out / "session-load.log", env=env, cwd=home) as app:
            wait_for(scratch / "baseline", app, 120)
            report["one_tab_baseline"] = idle_window(app.pid)
            (scratch / "baseline-sampled").touch()
            wait_for(scratch / "idle", app, 300)
            report.update(idle_window(app.pid))
            (scratch / "idle-sampled").touch()
            app.wait(timeout=120)
    native = json.loads((scratch / "native.json").read_text())
    if "error" in native:
        raise RuntimeError(native["error"])
    if app.returncode != 0:
        raise RuntimeError(f"desktop exited {app.returncode}")
    report.update(native)


def check(report):
    for phase, sample in (("one-tab", report["one_tab_baseline"]), ("loaded", report)):
        if not 60 <= sample["idle_seconds"] < math.inf:
            raise ValueError(f"{phase} idle window must cover at least 60 finite seconds")
        if not 0 <= sample["idle_cpu_pct"] < math.inf:
            raise ValueError(f"{phase} idle CPU must be finite and nonnegative")
        if not (0 < sample["backend_idle_peak_rss_kib"] < math.inf
                and 0 < sample["webview_idle_peak_rss_kib"] < math.inf):
            raise ValueError(f"{phase} idle sample needs positive finite backend and webview RSS")
    samples = report["status_ms"]
    if len(samples) != 40 or any(not math.isfinite(n) or n <= 0 for n in samples):
        raise ValueError("expected 40 positive, finite event-to-list observations")
    p95 = sorted(samples)[math.ceil(0.95 * len(samples)) - 1]
    report["status_p95_ms"] = p95
    checks = {
        "fixture population": [report[k] for k in ("attached", "detached", "hosts", "journal_readers")] == [64, 500, 20, 20],
        "backend RSS < 128 MiB": report["backend_idle_peak_rss_kib"] < 128 * 1024,
        "idle CPU < 1% of one core over 60 s": report["idle_cpu_pct"] < 1,
        "event to Agents list p95 < 100 ms": p95 < 100,
        "65th stream refused": report["cap_reason"] == "at most 64 agent sessions can be attached at once: detach one first"
        and report["terminal_cap_reason"] == "cannot open more than 64 sessions",
    }
    failed = [name for name, passed in checks.items() if not passed]
    report["expected_misses"] = {}
    for name, issue in EXPECTED_MISS.items():
        if name in failed:
            failed.remove(name)
            report["expected_misses"][name] = issue
        else:
            failed.append(f"{name} now passes. Remove its {issue} exemption.")
    return failed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="tauminus-load-") as temp:
        scratch = Path(temp)
        report = {}
        try:
            measure(args.binary.resolve(), args.output.resolve(), scratch, report)
            report["failed"] = check(report)
        except (OSError, KeyError, TypeError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
            details = scratch / "native.json"
            report["failed"] = [str(error)]
            if details.exists():
                try:
                    report["native"] = json.loads(details.read_text())
                except (OSError, ValueError) as native_error:
                    report["native"] = {"error": f"could not read native.json: {native_error}"}
            # Preserve the completed samples even when a rejected reading is NaN or infinity.
            report = json.loads(json.dumps(report), parse_constant=lambda _: None)
    text = json.dumps(report, indent=2, allow_nan=False)
    (args.output / "session-load.json").write_text(text + "\n")
    for name, issue in report.get("expected_misses", {}).items():
        print(f"::warning::{name} missed ({issue})")
    print(text)
    return int(bool(report["failed"]))


if __name__ == "__main__":
    raise SystemExit(main())
