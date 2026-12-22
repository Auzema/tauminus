#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Run the four-pane benchmark against one local agent and a paced loopback SFTP peer."""

import argparse
from collections import defaultdict
from contextlib import contextmanager, suppress
import getpass
import hashlib
import ipaddress
import json
import math
import os
from pathlib import Path
import re
import shlex
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time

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


def rss_kib(group):
    return sum(rss for _, rss, _ in group.values())


def read_ready_file(path, expected_pid):
    ready = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(ready, dict):
        raise ValueError("invalid paced SFTP readiness record")
    port, pid = ready.get("port"), ready.get("pid")
    if type(port) is not int or not 1 <= port <= 65535:
        raise ValueError("invalid paced SFTP port")
    if type(pid) is not int or pid != expected_pid:
        raise ValueError("the paced SFTP server did not own its readiness file")
    return port


MACOS_PS_ROW = re.compile(
    r"^\s*(\d+)\s+(\d+)\s+(\S+\s+\S+\s+\d+\s+\d+:\d+:\d+\s+\d+)\s+(\d+)\s+(\S+)\s*(.*)$"
)
# Every mutable host that can run a WebKit content process outside our desktop.
MACOS_FOREIGN_WEBKIT_HOSTS = frozenset({"tauminus-desktop", "safari", "minibrowser", "webkittestrunner"})
MACOS_FOREIGN_WEBKIT_BUNDLES = (
    "/safari.app/contents/macos/",
    "/safari technology preview.app/contents/macos/",
    "/minibrowser.app/",
    "/webkittestrunner.app/",
)


def _is_foreign_macos_webkit_host(comm, args):
    exec_names = {Path(comm).name.lower()}
    arg_tokens = args.split()
    if arg_tokens:
        exec_names.add(Path(arg_tokens[0]).name.lower())
    if exec_names & MACOS_FOREIGN_WEBKIT_HOSTS:
        return True
    row_lower = f"{comm} {args}".lower()
    return "com.apple.webkit" not in row_lower and any(
        bundle in row_lower for bundle in MACOS_FOREIGN_WEBKIT_BUNDLES
    )


def macos_webkit_snapshot(text=None):
    """Record the WebKit process identities that existed before we launched."""
    if text is None:
        text = subprocess.check_output(
            ["ps", "-ww", "-axo", "pid=,ppid=,lstart=,rss=,comm=,args="],
            env={**os.environ, "LC_ALL": "C"}, text=True, errors="replace",
        )
    rows = set()
    for line in text.splitlines():
        match = MACOS_PS_ROW.match(line)
        if match:
            pid, _, start, _, comm, args = match.groups()
            if "com.apple.WebKit" in comm or "com.apple.WebKit" in args:
                rows.add((int(pid), start))
    return frozenset(rows)


def _macos_procinfo(pid):
    """Query launchctl procinfo (falling back to non-interactive sudo) for one PID."""
    attempts = (
        ["launchctl", "procinfo", str(pid)],
        ["sudo", "-n", "launchctl", "procinfo", str(pid)],
    )
    notes = []
    for argv in attempts:
        try:
            listing = subprocess.run(
                argv, capture_output=True, text=True, errors="replace", timeout=5, check=False,
            )
        except (OSError, subprocess.SubprocessError) as error:
            notes.append(f"$ {' '.join(argv)}\nerror: {error}\n")
            continue
        notes.append(f"$ {' '.join(argv)} (rc={listing.returncode})\n{listing.stdout}{listing.stderr}")
        if listing.returncode == 0:
            # Prefer launchd domain ownership (exact desktop PID) over responsible pid (CI runner).
            match = re.search(r"\bdomain = pid/(\d+)\b", listing.stdout) or re.search(
                r"responsible pid = (\d+)", listing.stdout
            )
            if match:
                return int(match.group(1)), "\n".join(notes)
    return None, "\n".join(notes)


def macos_webkit_owners(pids, cache=None, pid_starts=None):
    """Ask launchctl which app is responsible for each WebKit helper PID."""
    owners = {}
    for item in pids:
        if isinstance(item, tuple):
            pid, start = item
            key = (pid, start)
        else:
            pid = item
            start = pid_starts.get(pid) if pid_starts is not None else None
            key = (pid, start) if start is not None else pid
        if cache is not None and key in cache:
            owner = cache[key]
        else:
            owner, _ = _macos_procinfo(pid)
            if cache is not None and owner is not None:
                cache[key] = owner
        if owner is not None:
            owners[pid] = owner
    return owners


def parse_macos_ps(root_pid, text, pre_existing=frozenset(), owners=None):
    backend = {}
    webview = {}
    web_content = False
    foreign = False
    direct_roles = set()
    unattributed = defaultdict(int)
    root_owner = owners.get(root_pid) if owners is not None else None
    for line in text.splitlines():
        match = MACOS_PS_ROW.match(line)
        if not match:
            continue
        pid, _, start, rss, comm, args = match.groups()
        pid = int(pid)
        if pid == root_pid:
            backend[(pid, start)] = (0, int(rss), comm)
            continue
        row = f"{comm} {args}"
        if _is_foreign_macos_webkit_host(comm, args):
            # A second desktop instance or another WebKit browser would make unattributed WebKit ambiguous.
            foreign = True
        if "com.apple.WebKit" not in comm and "com.apple.WebKit" not in args:
            continue
        role = "Networking" if "Networking" in row else ("GPU" if "GPU" in row else "WebContent")
        if owners is not None and pid in owners:
            if owners[pid] == root_pid:
                direct_roles.add(role)
                webview[(pid, start)] = (0, int(rss), comm)
                web_content |= "WebContent" in comm or "WebContent" in args
                continue
            if root_owner is None or owners[pid] != root_owner:
                continue  # Owned by another app, not this benchmark's desktop.
        unattributed[role] += 1
        if (pid, start) in pre_existing:
            raise RuntimeError("ambiguous macOS WebKit process set")
        webview[(pid, start)] = (0, int(rss), comm)
        web_content |= "WebContent" in comm or "WebContent" in args
    if not backend:
        raise RuntimeError("desktop exited during sampling")
    if unattributed and (
        foreign
        or any(count > 1 for count in unattributed.values())
        or any(role in direct_roles for role in unattributed)
    ):
        raise RuntimeError("ambiguous macOS WebKit process set")
    if not web_content:
        raise RuntimeError("no live WebKit WebContent process")
    return backend, webview


def _descendant_pids(root_pid, edges, present):
    if root_pid not in present:
        return set()
    seen = {root_pid}
    todo = edges[root_pid].copy()
    while todo:
        pid = todo.pop()
        if pid in seen:
            continue
        seen.add(pid)
        todo.extend(edges[pid])
    return seen


def macos_descendant_pids(root_pid, text):
    children = defaultdict(list)
    present = set()
    for line in text.splitlines():
        match = MACOS_PS_ROW.match(line)
        if match:
            pid, ppid, *_ = match.groups()
            pid_int, ppid_int = int(pid), int(ppid)
            children[ppid_int].append(pid_int)
            present.add(pid_int)
    return _descendant_pids(root_pid, children, present)


def windows_descendant_pids(root_pid, entries):
    children = defaultdict(list)
    present = set()
    for pid, ppid, *_ in entries:
        children[ppid].append(pid)
        present.add(pid)
    return _descendant_pids(root_pid, children, present)


def linux_descendant_pids(root_pid):
    children = defaultdict(list)
    present = set()
    proc_dir = Path("/proc")
    if not proc_dir.is_dir():
        return set()
    for entry in proc_dir.iterdir():
        if not entry.name.isdigit():
            continue
        try:
            stat = (entry / "stat").read_text(errors="replace")
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
        _, fields = stat.rsplit(")", 1)
        ppid = int(fields.split()[1])
        pid = int(entry.name)
        children[ppid].append(pid)
        present.add(pid)
    return _descendant_pids(root_pid, children, present)


def _write_macos_ps_debug(path, root_pid):
    with suppress(OSError):
        try:
            ps_out = subprocess.check_output(
                ["ps", "-ww", "-axo", "pid=,ppid=,lstart=,rss=,comm=,args="],
                env={**os.environ, "LC_ALL": "C"}, text=True, errors="replace", timeout=10,
            )
        except (OSError, subprocess.SubprocessError) as error:
            ps_out = f"ps failed: {error}\n"
        pids = [root_pid]
        for line in ps_out.splitlines():
            match = MACOS_PS_ROW.match(line)
            if match:
                pid, _, _, _, comm, args = match.groups()
                if "com.apple.WebKit" in comm or "com.apple.WebKit" in args:
                    pid_int = int(pid)
                    if pid_int not in pids:
                        pids.append(pid_int)
        sections = [ps_out.rstrip("\n")]
        for pid in pids:
            _, detail = _macos_procinfo(pid)
            sections.append(f"=== launchctl procinfo {pid} ===\n{detail.rstrip()}")
        path.write_text("\n\n".join(sections) + "\n", encoding="utf-8")


def _windows_webview_component_seeds(entries, extra_webview_pids):
    if not extra_webview_pids:
        return []
    parents = {}
    names = {}
    for pid, ppid, name, *_ in entries:
        parents[pid] = ppid
        names[pid] = name
    seeds = []
    seen_seeds = set()
    for ep in extra_webview_pids:
        if ep not in names:
            continue
        cur = ep
        visited = {cur}
        while True:
            parent = parents.get(cur)
            if parent is None or parent in visited or parent not in names:
                break
            if names[parent].lower() != "msedgewebview2.exe":
                break
            visited.add(parent)
            cur = parent
        if cur not in seen_seeds:
            seen_seeds.add(cur)
            seeds.append(cur)
    return seeds


def select_windows_processes(root_pid, entries, extra_webview_pids=frozenset()):
    entries = list(entries)
    children = defaultdict(list)
    stats = {}
    for pid, ppid, name, start, rss in entries:
        children[ppid].append(pid)
        stats[pid] = (name, start, rss)
    if root_pid not in stats:
        raise RuntimeError("desktop exited during sampling")
    name, start, rss = stats[root_pid]
    if start is None or rss is None:
        raise RuntimeError("cannot read desktop process memory")
    backend = {(root_pid, start): (0, rss, name)}
    webview = {}
    seen = {root_pid}
    todo = children[root_pid].copy()
    for seed in _windows_webview_component_seeds(entries, extra_webview_pids):
        if seed in stats and seed not in seen:
            todo.append(seed)
    while todo:
        pid = todo.pop()
        if pid in seen:
            continue
        seen.add(pid)
        todo.extend(children[pid])
        name, start, rss = stats[pid]
        if name.lower() != "msedgewebview2.exe":
            continue
        if start is None or rss is None:
            raise RuntimeError(f"cannot read owned WebView2 process {pid} memory")
        webview[(pid, start)] = (0, rss, name)
    if not webview:
        raise RuntimeError("no live WebView2 process under the desktop")
    return backend, webview


def _windows_process_command_line(kernel, ntdll, process_handle):
    import ctypes
    from ctypes import wintypes

    class UnicodeString(ctypes.Structure):
        _fields_ = [
            ("Length", wintypes.USHORT),
            ("MaximumLength", wintypes.USHORT),
            ("Buffer", ctypes.c_void_p),
        ]

    needed = wintypes.ULONG(0)
    try:
        ntdll.NtQueryInformationProcess(
            process_handle, 60, None, 0, ctypes.byref(needed),
        )
        if needed.value < ctypes.sizeof(UnicodeString):
            return None
        buf = ctypes.create_string_buffer(needed.value)
        status = ntdll.NtQueryInformationProcess(
            process_handle, 60, ctypes.byref(buf), needed.value, ctypes.byref(needed),
        )
        if status != 0:
            return None
        ustr = UnicodeString.from_buffer(buf)
        if not ustr.Buffer or ustr.Length == 0:
            return None
        return ctypes.wstring_at(ustr.Buffer, ustr.Length // ctypes.sizeof(ctypes.c_wchar))
    except (OSError, ctypes.ArgumentError, ValueError):
        return None


def windows_process_entries(root_pid, user_data_dir=None, user_data_pids=None):
    import ctypes
    from ctypes import wintypes

    dword, handle = wintypes.DWORD, wintypes.HANDLE
    size_t = ctypes.c_size_t

    class ProcessEntry(ctypes.Structure):
        _fields_ = [
            ("dwSize", dword), ("cntUsage", dword), ("th32ProcessID", dword),
            ("th32DefaultHeapID", size_t), ("th32ModuleID", dword), ("cntThreads", dword),
            ("th32ParentProcessID", dword), ("pcPriClassBase", wintypes.LONG),
            ("dwFlags", dword), ("szExeFile", wintypes.WCHAR * 260),
        ]

    class MemoryCounters(ctypes.Structure):
        _fields_ = [
            ("cb", dword), ("PageFaultCount", dword), ("PeakWorkingSetSize", size_t),
            ("WorkingSetSize", size_t), ("QuotaPeakPagedPoolUsage", size_t),
            ("QuotaPagedPoolUsage", size_t), ("QuotaPeakNonPagedPoolUsage", size_t),
            ("QuotaNonPagedPoolUsage", size_t), ("PagefileUsage", size_t),
            ("PeakPagefileUsage", size_t),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    entry_ptr = ctypes.POINTER(ProcessEntry)
    time_ptr = ctypes.POINTER(wintypes.FILETIME)
    for function, result, arguments in (
        (kernel.CreateToolhelp32Snapshot, handle, (dword, dword)),
        (kernel.Process32FirstW, wintypes.BOOL, (handle, entry_ptr)),
        (kernel.Process32NextW, wintypes.BOOL, (handle, entry_ptr)),
        (kernel.OpenProcess, handle, (dword, wintypes.BOOL, dword)),
        (kernel.GetProcessTimes, wintypes.BOOL, (handle, time_ptr, time_ptr, time_ptr, time_ptr)),
        (kernel.K32GetProcessMemoryInfo, wintypes.BOOL, (handle, ctypes.POINTER(MemoryCounters), dword)),
        (kernel.CloseHandle, wintypes.BOOL, (handle,)),
    ):
        function.restype = result
        function.argtypes = arguments

    ntdll = None
    normalized_user_data_dir = None
    if user_data_dir is not None:
        ntdll = ctypes.WinDLL("ntdll")
        ntdll.NtQueryInformationProcess.restype = ctypes.c_long
        ntdll.NtQueryInformationProcess.argtypes = (
            handle, wintypes.ULONG, ctypes.c_void_p, wintypes.ULONG, ctypes.POINTER(wintypes.ULONG),
        )
        normalized_user_data_dir = os.path.normcase(os.path.normpath(str(user_data_dir)))

    snapshot = kernel.CreateToolhelp32Snapshot(0x2, 0)
    if snapshot == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    entries = []
    try:
        entry = ProcessEntry(dwSize=ctypes.sizeof(ProcessEntry))
        found = kernel.Process32FirstW(snapshot, ctypes.byref(entry))
        while found:
            pid, ppid, name = entry.th32ProcessID, entry.th32ParentProcessID, entry.szExeFile
            if pid == root_pid or name.lower() == "msedgewebview2.exe":
                # Keep every candidate row; None marks an unreadable process so the
                # selection can reject an owned webview instead of summing silently.
                process = kernel.OpenProcess(0x1000, False, pid)
                # OpenProcess and the queries below fail for protected processes
                # (ERROR_ACCESS_DENIED); the unreadable sentinel keeps the row.
                if process:
                    try:
                        created, exited = wintypes.FILETIME(), wintypes.FILETIME()
                        system, user = wintypes.FILETIME(), wintypes.FILETIME()
                        memory = MemoryCounters(cb=ctypes.sizeof(MemoryCounters))
                        if (kernel.GetProcessTimes(process, ctypes.byref(created), ctypes.byref(exited),
                                                   ctypes.byref(system), ctypes.byref(user))
                                and kernel.K32GetProcessMemoryInfo(process, ctypes.byref(memory), memory.cb)):
                            start = (created.dwHighDateTime << 32) | created.dwLowDateTime
                            entries.append((pid, ppid, name, start, memory.WorkingSetSize // 1024))
                        else:
                            entries.append((pid, ppid, name, None, None))
                        if (
                            normalized_user_data_dir is not None
                            and user_data_pids is not None
                            and name.lower() == "msedgewebview2.exe"
                        ):
                            cmdline = _windows_process_command_line(kernel, ntdll, process)
                            if cmdline and normalized_user_data_dir in os.path.normcase(cmdline):
                                user_data_pids.add(pid)
                    finally:
                        kernel.CloseHandle(process)
                else:
                    err = ctypes.get_last_error()
                    if err == 87 and pid != root_pid:
                        found = kernel.Process32NextW(snapshot, ctypes.byref(entry))
                        continue
                    entries.append((pid, ppid, name, None, None))
            else:
                entries.append((pid, ppid, name, 0, 0))
            found = kernel.Process32NextW(snapshot, ctypes.byref(entry))
        if ctypes.get_last_error() != 18:  # ERROR_NO_MORE_FILES
            raise ctypes.WinError(ctypes.get_last_error())
    finally:
        kernel.CloseHandle(snapshot)
    return entries


def _write_windows_webview_debug(path, root_pid, web_samples, raw_path, last_sample_error=None):
    """Save best-effort per-process WebView2 RSS and CIM diagnostics before taskkill."""
    with suppress(OSError):
        baseline_window = None
        if raw_path.is_file():
            with suppress(OSError, ValueError, TypeError):
                native = json.loads(raw_path.read_text(encoding="utf-8"))
                baseline = native.get("baseline") if isinstance(native, dict) else None
                if (
                    isinstance(baseline, list)
                    and len(baseline) == 2
                    and all(isinstance(v, (int, float)) and not isinstance(v, bool) for v in baseline)
                ):
                    baseline_window = (baseline[0], baseline[1])
        per_proc = defaultdict(list)
        for ts_ms, proc_rss in web_samples:
            for key, rss in proc_rss.items():
                per_proc[key].append((ts_ms, rss))
        lines = ["=== WebView2 per-process RSS (KiB) ==="]
        if last_sample_error:
            lines.append(f"last_sample_error={last_sample_error}")
        if not per_proc:
            lines.append("(no WebView2 samples recorded)")
        for (pid, start), points in sorted(per_proc.items()):
            peak_kib = max(rss for _, rss in points)
            first_kib = points[0][1]
            last_kib = points[-1][1]
            if baseline_window is not None:
                base_points = [rss for ts, rss in points if baseline_window[0] <= ts <= baseline_window[1]]
            else:
                base_points = []
            if base_points:
                base_kib = statistics.median(base_points)
                delta_kib = peak_kib - base_kib
                lines.append(
                    f"pid={pid} start={start} baseline_kib={base_kib:.1f} peak_kib={peak_kib} "
                    f"delta_kib={delta_kib:.1f} first_kib={first_kib} last_kib={last_kib} samples={len(points)}"
                )
            else:
                lines.append(
                    f"pid={pid} start={start} baseline_kib=n/a peak_kib={peak_kib} "
                    f"first_kib={first_kib} last_kib={last_kib} samples={len(points)}"
                )
        tracked_pids = sorted({int(root_pid), *(int(pid) for _, sample in web_samples for pid, _ in sample)})
        cim_filter = " or ".join(f"ProcessId={pid}" for pid in tracked_pids)
        if not web_samples:
            cim_filter += " or Name='msedgewebview2.exe'"
        ps_cmd = (
            f'Get-CimInstance Win32_Process -Filter "{cim_filter}" '
            "| Select-Object ProcessId,ParentProcessId,WorkingSetSize,CommandLine | Format-List"
        )
        lines.extend(["", "=== Win32_Process snapshot ==="])
        try:
            proc = subprocess.run(
                ["powershell", "-NoProfile", "-Command", ps_cmd],
                capture_output=True, text=True, errors="replace", timeout=10, check=False,
            )
            lines.append(f"rc={proc.returncode}")
            if proc.stdout:
                lines.append(proc.stdout.rstrip())
            if proc.stderr:
                lines.append(f"stderr: {proc.stderr.rstrip()}")
        except (OSError, subprocess.SubprocessError) as error:
            lines.append(f"powershell failed: {error}")
        path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def sample_processes(root_pid, pre_existing=frozenset(), collected_pids=None, owner_cache=None, win_user_data_dir=None):
    if sys.platform == "linux":
        if collected_pids is not None:
            collected_pids.update(linux_descendant_pids(root_pid))
        return process_sample(root_pid)
    if sys.platform == "darwin":
        listing = subprocess.check_output(
            ["ps", "-ww", "-axo", "pid=,ppid=,lstart=,rss=,comm=,args="],
            env={**os.environ, "LC_ALL": "C"}, text=True, errors="replace",
        )
        if collected_pids is not None:
            collected_pids.update(macos_descendant_pids(root_pid, listing))
        webkit_pids = []
        pid_starts = {}
        for line in listing.splitlines():
            match = MACOS_PS_ROW.match(line)
            if match:
                pid, _, start, _, comm, args = match.groups()
                pid_int = int(pid)
                if pid_int == root_pid or "com.apple.WebKit" in comm or "com.apple.WebKit" in args:
                    pid_starts[pid_int] = start
                if "com.apple.WebKit" in comm or "com.apple.WebKit" in args:
                    webkit_pids.append(pid_int)
        owner_query_pids = [root_pid, *webkit_pids] if root_pid in pid_starts else webkit_pids
        owners = macos_webkit_owners(owner_query_pids, cache=owner_cache, pid_starts=pid_starts)
        if collected_pids is not None:
            collected_pids.update(pid for pid, owner in owners.items() if owner == root_pid)
        return parse_macos_ps(root_pid, listing, pre_existing=pre_existing, owners=owners)
    if sys.platform == "win32":
        extra_pids = set() if win_user_data_dir is not None else None
        entries = windows_process_entries(
            root_pid, user_data_dir=win_user_data_dir, user_data_pids=extra_pids,
        )
        seeds = _windows_webview_component_seeds(entries, extra_pids) if extra_pids else ()
        if collected_pids is not None:
            collected_pids.update(windows_descendant_pids(root_pid, entries))
            for seed in seeds:
                collected_pids.update(windows_descendant_pids(seed, entries))
        return select_windows_processes(
            root_pid, entries, extra_webview_pids=extra_pids or frozenset(),
        )
    raise ValueError(f"mixed-load sampling is unsupported on {sys.platform}")


def complete_window(times, start, end, max_gap):
    return (len(times) >= 2 and times[0] - start <= max_gap and end - times[-1] <= max_gap
            and all(0 < b - a <= max_gap for a, b in zip(times, times[1:])))


def check(report):
    scenario = report["scenario"]
    start, end = scenario["startedAt"], scenario["endedAt"]
    baseline_start, baseline_end = report["baseline"]
    failures = []
    panes = report["panes"]
    if len(panes) != 4 or len(set(panes)) != 4 or None in panes:
        failures.append("expected four distinct live PTYs")
    if not scenario["completed"] or end - start < 60_000:
        failures.append("three 60 s terminal floods did not finish")
    if not report.get("downloadVerified"):
        failures.append("the fixture download did not publish the source bytes")
    frames = scenario["droppedShare"]
    if not scenario["frames"] or frames is None or not 0 <= frames < .05:
        failures.append(f"dropped frame share {frames}, budget <0.05")
    p99 = scenario["latencyMs"]["p99"]
    if not scenario["latencyMs"]["n"] or p99 is None or not 0 <= p99 < 50:
        failures.append(f"input p99 {p99} ms, budget <50 ms")

    coverage = scenario["coverage"]
    shown, lost = scenario["frames"], coverage["droppedFrames"]
    # Rounding each gap separately can hide a sustained deficit (e.g. 50 Hz).
    # Keep both witnesses: fast frames can also compensate for a long stall
    # in the elapsed count even though the user observed the stall.
    slots = max(1, math.floor((end - start) * 60 / 1000))
    missing = max(0, slots - shown)
    empty = coverage["emptyRefreshSlots"]
    stalled = lost / slots
    effective = max(empty / slots, missing / slots, stalled, frames or 0)
    report["frameBudget"] = {"expectedAt60Hz": slots, "observed": shown,
                             "elapsedMissing": missing, "gapDroppedShare": frames,
                             "emptyRefreshSlots": empty, "emptySlotShare": empty / slots,
                             "stalledShareAt60Hz": stalled,
                             "droppedShare": effective}
    if missing / slots >= .05:
        failures.append(f"missing {missing}/{slots} elapsed 60 Hz frames, budget <5%")
    if stalled >= .05:
        failures.append(f"stalls lost {lost}/{slots} fixed 60 Hz frames, budget <5%")
    if not isinstance(empty, int) or not missing <= empty <= slots:
        failures.append("inconsistent empty 60 Hz refresh intervals")
    elif empty / slots >= .05:
        failures.append(f"no callback in {empty}/{slots} complete 60 Hz intervals, budget <5%")
    # Each refresh gap rounds to the nearest 60 Hz period in FrameCounter.
    # The final partial gap has no delivered frame and counts full missed deadlines.
    tail = coverage["frameTailMs"]
    tail_drops = math.floor(tail * 60 / 1000)
    if (shown <= 0 or not 0 <= tail <= scenario["maxGapMs"] or lost < tail_drops
            or not math.isclose(frames or 0, lost / (shown + lost))
            or end - start - tail > (1.5 * shown + lost - tail_drops) * 1000 / 60 + 1
            or end - start - tail > shown * scenario["maxGapMs"] + 1):
        failures.append("frame observations cannot cover the timed flood")
    n = scenario["latencyMs"]["n"]
    first, last = coverage["firstInputAt"], coverage["lastInputAt"]
    gap = coverage["maxInputGapMs"]
    # At least 100 inputs for p99. Even a 2 s timeout plus the 250 ms pacing
    # should leave no three-second hole between probes.
    if (n < 100 or coverage["observedInputs"] != n or first is None or last is None
            or not (start <= first < last <= end) or first - start > 3000 or end - last > 3000
            or not 0 < gap <= 3000 or last - first > (n - 1) * gap + 1):
        failures.append("input observations do not cover the timed flood at the probe cadence")

    # [wall ms, agent bytes, download bytes, three visible flood screens, per-pane writes and renders].
    overlap = [p for p in report["overlap"] if start <= p[0] <= end]
    if (not report["agent"] or report["transfer"] is None
            or not complete_window([p[0] for p in overlap], start, end, 6000)):
        failures.append("missing in-window agent or transfer observations")
    counters = (1, 2, 4, 5, 6, 7, 8, 9)
    since = None
    longest = (start, start)
    total = 0
    for a, b in zip(overlap, overlap[1:]):
        if len(a) != 10 or len(b) != 10 or any(b[i] < a[i] for i in counters):
            failures.append("incomplete or regressing mixed-load counters")
            break
        if a[3] == b[3] == 1 and all(b[i] > a[i] for i in counters):
            total += b[0] - a[0]
            if since is None:
                since = a[0]
            if b[0] - since > longest[1] - longest[0]:
                longest = (since, b[0])
        else:
            since = None
    report["jointWindow"] = {"firstMs": longest[0], "lastMs": longest[1],
                             "longestMs": longest[1] - longest[0], "totalMs": total}
    # Allow one 2 s sample and 500 ms of scheduling at either edge. Every
    # intervening pair must show progress on all five producers in that pair.
    if longest[0] - start > 2500 or end - longest[1] > 2500:
        failures.append("continuous agent, SFTP and three-pane progress did not span the flood")

    samples = report["samples"]
    idle = [p for p in samples if baseline_start <= p[0] <= baseline_end]
    busy = [p for p in samples if start <= p[0] <= end]
    if (baseline_end - baseline_start < 5000 or baseline_end > start
            or not complete_window([p[0] for p in idle], baseline_start, baseline_end, 2500)
            or not complete_window([p[0] for p in busy], start, end, 2500)
            or any(not math.isfinite(p[2]) or p[2] <= 0 or not p[3] for p in idle + busy)
            or len({p[3] for p in idle + busy}) != 1):
        failures.append("missing or discontinuous RSS observations of the same WebKit processes")
    else:
        base = statistics.median(p[2] for p in idle)
        delta = max(abs(p[2] - base) for p in busy) * 1024
        report["webviewRss"] = {"idleMedianKiB": base, "peakKiB": max(p[2] for p in busy),
                                "maxDeviationBytes": delta, "budgetBytes": 50_000_000}
        if delta > 50_000_000:
            failures.append(f"webview RSS deviation {delta} bytes, budget <=50000000")
    return failures


def configure_desktop(home, user, port, identity):
    # OpenSSH resolves its default config from the account's passwd home.
    # Install a saved host directly in this isolated product profile instead.
    config = home / "config/io.github.kkloudtarus.tauminus"
    config.mkdir(parents=True)
    host = {"id": "mixed-sftp", "label": "Mixed SFTP", "address": "127.0.0.1",
            "settings": {"user": user, "port": port, "methods": ["publicKey"],
                         "identitiesOnly": True, "identityFiles": [str(identity)]}}
    (config / "hosts.json").write_text(json.dumps({"version": 19, "hosts": [host]}))


def linux_sftp_command(scratch, config, home):
    pv = shutil.which("pv")
    sftp = Path("/usr/lib/openssh/sftp-server")
    if not pv or not sftp.is_file():
        raise RuntimeError("mixed load needs pv and OpenSSH's sftp-server")
    # This server allows only read-only SFTP. Pace stdout so one bounded transfer
    # remains active throughout the 60 s flood, including on tmpfs.
    wrapper = scratch / "read-only-sftp"
    # The client discovers its starting directory via SFTP REALPATH.
    wrapper.write_text(
        f'#!/bin/sh\n{shlex.quote(str(sftp))} -R -d {shlex.quote(str(home))}'
        f' | exec {shlex.quote(pv)} -q -L 256k\n'
    )
    wrapper.chmod(0o700)
    with config.open("a") as stream:
        stream.write("Subsystem sftp internal-sftp\n")
    return ["/usr/sbin/sshd", "-D", "-e", "-o", f"ForceCommand={wrapper}", "-f", config]


def best_effort_command(argv, output=subprocess.DEVNULL):
    with suppress(OSError, subprocess.TimeoutExpired):
        subprocess.run(argv, stdout=output, stderr=subprocess.STDOUT, timeout=30, check=False)


def focus_macos(app):
    time.sleep(8)
    if app.poll() is None:
        best_effort_command([
            "osascript", "-e",
            f'tell application "System Events" to set frontmost of (first process whose unix id is {app.pid}) to true',
        ])


def measure(binary, xtask, out, scratch, report, sftp_server=None):
    windows = sys.platform == "win32"
    macos = sys.platform == "darwin"
    linux_fixture = sys.platform == "linux" and sftp_server is None
    if linux_fixture:
        import pwd

        user = pwd.getpwuid(os.getuid()).pw_name
        config, home = sshd_fixture(scratch, user)
        server_command = linux_sftp_command(scratch, config, home)
        server_log = out / "mixed-sshd.log"
    else:
        user = getpass.getuser()
        home = scratch / "home"
        (home / ".ssh").mkdir(mode=0o700, parents=True)
        for name in ("host", "client"):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", name],
                           cwd=scratch, check=True)
        ready = scratch / "sftp-ready.json"
        server_command = [
            sftp_server, "--host-key", scratch / "host", "--authorized-key", scratch / "client.pub",
            "--user", user, "--root", home, "--rate-kib", "256", "--ready-file", ready,
        ]
        server_log = out / "mixed-sftp.log"

    source = home / "source"
    source.mkdir()
    received = home / "received"
    received.mkdir()
    payload = source / "payload.bin"
    with payload.open("wb") as stream:
        for i in range(32):
            stream.write(bytes([i]) * (1024 * 1024))
    agent = home / ("mixed-agent.exe" if windows else "mixed-agent")
    shutil.copy2(xtask, agent)
    if os.name == "posix":
        agent.chmod(0o700)
    raw = out / "mixed-native.json"
    env = {**os.environ, "HOME": str(home), "USER": user,
           "PATH": os.pathsep.join([str(xtask.parent), os.environ["PATH"]]),
           "XDG_CONFIG_HOME": str(home / "config"), "XDG_DATA_HOME": str(home / "data"),
           "XDG_STATE_HOME": str(home / "state"), "XDG_CACHE_HOME": str(home / "cache"),
           "TAUMINUS_BENCH_OUT": str(raw), "TAUMINUS_BENCH_PROFILE": str(scratch)}
    if windows:
        webview_data = home / "webview2"
        webview_data.mkdir()
        local_appdata = home / "AppData" / "Local"
        (local_appdata / "io.github.kkloudtarus.tauminus").mkdir(parents=True, exist_ok=True)
        env.update(
            USERPROFILE=str(home),
            LOCALAPPDATA=str(local_appdata),
            WEBVIEW2_USER_DATA_FOLDER=str(webview_data),
            WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=(
                "--autoplay-policy=no-user-gesture-required "
                '--host-resolver-rules="MAP * ~NOTFOUND" --proxy-server=direct:// --no-proxy-server '
                "--disable-background-networking --disable-component-update "
                "--disable-domain-reliability --disable-sync --no-first-run "
                "--dns-prefetch-disable --disable-client-side-phishing-detection "
                "--disable-default-apps --disable-breakpad "
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,OptimizationHints,"
                "CertificateTransparencyComponentUpdater,NetworkTimeServiceQuerying,"
                "PreconnectToSearch,LoadingPredictor,InterestFeedContentSuggestions,MediaRouter"
            ),
        )
    else:
        env["SHELL"] = "/bin/bash"
    if macos:
        with suppress(OSError), (out / "display-power.txt").open("wb") as display:
            best_effort_command(["system_profiler", "SPDisplaysDataType"], display)
            best_effort_command(["pmset", "-g"], display)
        if os.environ.get("CI"):
            best_effort_command(["defaults", "write", "NSGlobalDomain", "NSAppSleepDisabled", "-bool", "YES"])
    for name in ("SSH_AUTH_SOCK", "BASH_ENV", "ENV", "TAUMINUS_SESSION_LOAD"):
        env.pop(name, None)
    with running(server_command, server_log) as server:
        if linux_fixture:
            wait_for(scratch / "sshd.pid", server, 10)
            if int((scratch / "sshd.pid").read_text()) != server.pid:
                raise RuntimeError("the loopback sshd did not own its fixture PID file")
            port = int((scratch / "port").read_text())
        else:
            wait_for(ready, server, 15)
            port = read_ready_file(ready, server.pid)
            key = (scratch / "host.pub").read_bytes()
            (home / ".ssh" / "known_hosts").write_bytes(f"[127.0.0.1]:{port} ".encode("ascii") + key)
        report["sftpPort"] = port
        configure_desktop(home, user, port, scratch / "client")
        pre_existing = macos_webkit_snapshot() if macos else frozenset()
        with running([binary], out / "mixed-app.log", env=env, cwd=home) as app:
            measured_pids = {app.pid, server.pid}
            owner_cache = {}
            win_web_samples = []
            if macos:
                threading.Thread(target=focus_macos, args=(app,), daemon=True).start()
            last_sample_error = None
            try:
                deadline = time.monotonic() + 360
                while not raw.exists():
                    if app.poll() is not None or time.monotonic() >= deadline:
                        raise RuntimeError(f"mixed report missing, desktop exit {app.poll()}")
                    try:
                        backend, web = sample_processes(
                            app.pid,
                            pre_existing,
                            collected_pids=measured_pids,
                            owner_cache=owner_cache,
                            win_user_data_dir=webview_data if windows else None,
                        )
                    except RuntimeError as error:
                        last_sample_error = str(error)
                        # The webview has not started or has disappeared. Record the gap.
                        sample = [round(time.time() * 1000), 0, 0, ""]
                    else:
                        for pid, _ in (*backend, *web):
                            measured_pids.add(pid)
                        ts_ms = round(time.time() * 1000)
                        if windows:
                            win_web_samples.append((ts_ms, {key: vals[1] for key, vals in web.items()}))
                        ids = ",".join(f"{pid}/{start}" for pid, start in sorted(web))
                        sample = [ts_ms, rss_kib(backend), rss_kib(web), ids]
                    report["samples"].append(sample)
                    time.sleep(1)
            finally:
                report["measuredPids"] = sorted(measured_pids)
                no_web_samples = not any(s[2] > 0 for s in report["samples"])
                if last_sample_error and (not raw.exists() or no_web_samples):
                    report["lastSampleError"] = last_sample_error
                if macos and (not raw.exists() or (last_sample_error and no_web_samples)):
                    _write_macos_ps_debug(out / "macos-ps-debug.txt", app.pid)
                if windows:
                    _write_windows_webview_debug(
                        out / "win-webview-debug.txt",
                        app.pid,
                        win_web_samples,
                        raw,
                        last_sample_error=last_sample_error,
                    )
                if windows and app.poll() is None:
                    best_effort_command(["taskkill", "/PID", str(app.pid), "/T", "/F"])
                    if app.poll() is None:
                        app.terminate()
    native = json.loads(raw.read_text())
    if "error" in native:
        raise RuntimeError(native["error"])
    report.update(native)
    destination = received / payload.name
    def digest(path):
        with path.open("rb") as stream:
            return hashlib.sha256(stream.read()).hexdigest()
    report["downloadVerified"] = destination.is_file() and digest(payload) == digest(destination)


MACOS_PKTAP_LINE = re.compile(r"\(([^,\s)]+),\s*proc\s+([^:)]+):(\d+)")
MACOS_AUDITED_PROCS = (
    "tauminus", "paced_sftp", "mixed-agent", "com.apple.webk", "webkit", "xtask", "zsh", "bash", "sh",
)


def _is_audited_macos_proc(proc):
    proc_lower = proc.lower()
    return any(
        proc_lower in ("sh", "-sh") if name == "sh" else name in proc_lower
        for name in MACOS_AUDITED_PROCS
    )


def _parse_tcpdump_ip(token):
    candidate = token.rstrip(":,")
    attempts = [candidate]
    if candidate.startswith("[") and "]:" in candidate:
        host, tok_port = candidate[1:].split("]:", 1)
        if tok_port.isdigit():
            attempts.append(host)
    elif "." in candidate and candidate.rsplit(".", 1)[1].isdigit():
        attempts.append(candidate.rsplit(".", 1)[0])
    elif candidate.count(":") == 1 and candidate.rsplit(":", 1)[1].isdigit():
        attempts.append(candidate.rsplit(":", 1)[0])
    for attempt in attempts:
        if attempt.startswith("[") and attempt.endswith("]"):
            attempt = attempt[1:-1]
        if not attempt:
            continue
        try:
            return ipaddress.ip_address(attempt)
        except ValueError:
            pass
    return None


_IPV4_LOOPBACK = ipaddress.IPv4Address("127.0.0.1")
_MACOS_IPV4_TCP_PROTO = re.compile(r"(?:^|,)\s*proto\s+TCP\s*\(6\)\s*(?:,|$)")
_MACOS_ENDPOINT_PAIR = re.compile(r"(?:^|\s)(\S+)\s+>\s+(\S+):(?:\s|$)")


def _is_sftp_ipv4_endpoint(token, port):
    candidate = token.rstrip(":,")
    port_text = str(port)
    for sep in (".", ":"):
        if sep not in candidate:
            continue
        host, tok_port = candidate.rsplit(sep, 1)
        if tok_port != port_text:
            continue
        if host.startswith("[") and host.endswith("]"):
            host = host[1:-1]
        if not host:
            continue
        try:
            if ipaddress.ip_address(host) == _IPV4_LOOPBACK:
                return True
        except ValueError:
            pass
    return False


def _group_macos_packet_records(text):
    records = []
    current = None
    for line in text.splitlines():
        if current is not None and line.startswith((" ", "\t")):
            current[2].append(line)
            continue
        match = MACOS_PKTAP_LINE.search(line)
        if match:
            current = (match, line, [])
            records.append(current)
        else:
            current = None
    return records


def _extract_macos_ip_header(header_after_pktap):
    text = header_after_pktap.lstrip()
    for family in ("IP", "IP6"):
        prefix = f"{family} ("
        if not text.startswith(prefix):
            continue
        open_idx = len(prefix) - 1
        depth = 0
        for idx in range(open_idx, len(text)):
            ch = text[idx]
            if ch == "(":
                depth += 1
            elif ch == ")":
                depth -= 1
                if depth == 0:
                    return family, text[open_idx + 1 : idx], text[idx + 1 :].strip()
        return None, "", text
    return None, "", text


def _extract_macos_transport_endpoints(body_lines):
    for body_line in body_lines:
        match = _MACOS_ENDPOINT_PAIR.search(body_line)
        if match:
            return match.group(1), match.group(2)
    return None


def check_macos_network_log(text, measured_pids=None, sftp_port=None):
    pids = set(measured_pids) if measured_pids is not None else None
    records = _group_macos_packet_records(text)
    if not records:
        raise RuntimeError("macOS network log contained no tcpdump pktap metadata")
    audited = 0
    sftp_seen = False
    for match, header_line, continuation_lines in records:
        iface, proc, pid_text = match.groups()
        pid = int(pid_text)
        if not ((pids is not None and pid in pids) or _is_audited_macos_proc(proc)):
            continue
        audited += 1
        summary = " | ".join(
            part.strip() for part in (header_line, *continuation_lines) if part.strip()
        )
        rest = header_line[match.end():]
        header_after_pktap = rest.split(")", 1)[1].strip() if ")" in rest else ""
        family, ip_header, trailing = _extract_macos_ip_header(header_after_pktap)
        endpoint_pair = _extract_macos_transport_endpoints([trailing, *continuation_lines])
        if endpoint_pair is not None:
            src_tok, dst_tok = endpoint_pair
            src_addr = _parse_tcpdump_ip(src_tok)
            dst_addr = _parse_tcpdump_ip(dst_tok)
        else:
            src_tok = dst_tok = ""
            src_addr = dst_addr = None

        if iface != "lo0" or (
            endpoint_pair is not None
            and (
                src_addr is None
                or dst_addr is None
                or not src_addr.is_loopback
                or not dst_addr.is_loopback
            )
        ):
            raise RuntimeError(f"non-loopback macOS packet: {summary}")
        if endpoint_pair is None and (
            family in ("IP", "IP6")
            or header_after_pktap.startswith(("IP ", "IP6 "))
        ):
            if sftp_port is None:
                raise RuntimeError(f"non-loopback macOS packet: {summary}")
            raise RuntimeError(f"macOS packet outside fixture SFTP endpoint {sftp_port}: {summary}")

        if sftp_port is not None:
            is_ipv4_tcp = family == "IP" and bool(_MACOS_IPV4_TCP_PROTO.search(ip_header))
            if (
                not is_ipv4_tcp
                or endpoint_pair is None
                or src_addr != _IPV4_LOOPBACK
                or dst_addr != _IPV4_LOOPBACK
                or not (
                    _is_sftp_ipv4_endpoint(src_tok, sftp_port)
                    or _is_sftp_ipv4_endpoint(dst_tok, sftp_port)
                )
            ):
                raise RuntimeError(f"macOS packet outside fixture SFTP endpoint {sftp_port}: {summary}")
            sftp_seen = True
    if not audited:
        raise RuntimeError("macOS network log contained no audited workload packets")
    if sftp_port is not None and not sftp_seen:
        raise RuntimeError(f"macOS network log missing loopback traffic on SFTP port {sftp_port}")


def check_windows_firewall_log(text, measured_pids=None, sftp_port=None):
    if "#Software: Microsoft Windows Firewall" not in text:
        raise RuntimeError("missing Microsoft Windows Firewall log header")
    pids = set(measured_pids) if measured_pids is not None else None
    workload_allow = 0
    sftp_seen = False
    port_text = str(sftp_port) if sftp_port is not None else None
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        fields = stripped.split()
        if len(fields) <= 2:
            continue
        pid = int(fields[17]) if len(fields) > 17 and fields[17].isdigit() else None
        if pids is not None and pid not in pids:
            continue
        action = fields[2].upper()
        if action == "DROP":
            raise RuntimeError(f"blocked Windows packet from measured workload: {stripped}")
        if action != "ALLOW":
            continue
        path = fields[16].upper() if len(fields) > 16 else ""
        if path == "SEND":
            try:
                dst = ipaddress.ip_address(fields[5])
            except (IndexError, ValueError) as error:
                raise RuntimeError(f"allowed outbound non-loopback Windows packet: {stripped}") from error
            if not dst.is_loopback:
                raise RuntimeError(f"allowed outbound non-loopback Windows packet: {stripped}")
        elif path == "RECEIVE":
            try:
                src = ipaddress.ip_address(fields[4])
            except (IndexError, ValueError) as error:
                raise RuntimeError(f"allowed inbound non-loopback Windows packet: {stripped}") from error
            if not src.is_loopback:
                raise RuntimeError(f"allowed inbound non-loopback Windows packet: {stripped}")
        else:
            raise RuntimeError(f"allowed non-loopback Windows packet: {stripped}")
        try:
            src_ip = ipaddress.ip_address(fields[4])
            dst_ip = ipaddress.ip_address(fields[5])
        except (IndexError, ValueError) as error:
            raise RuntimeError(f"allowed non-loopback Windows packet: {stripped}") from error
        if not (src_ip.is_loopback and dst_ip.is_loopback):
            raise RuntimeError(f"allowed non-loopback Windows packet: {stripped}")
        workload_allow += 1
        if port_text is not None:
            if (
                len(fields) <= 7
                or fields[3].upper() != "TCP"
                or src_ip != _IPV4_LOOPBACK
                or dst_ip != _IPV4_LOOPBACK
                or port_text not in (fields[6], fields[7])
            ):
                raise RuntimeError(f"Windows packet outside fixture SFTP endpoint {sftp_port}: {stripped}")
            sftp_seen = True
    if not workload_allow:
        raise RuntimeError("Windows firewall log contained no allowed workload packets")
    if sftp_port is not None and not sftp_seen:
        raise RuntimeError(f"Windows firewall log missing loopback traffic on SFTP port {sftp_port}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", nargs="?", type=Path)
    parser.add_argument("xtask", nargs="?", type=Path)
    parser.add_argument("output", nargs="?", type=Path, help="a new directory for these measurements")
    parser.add_argument("--sftp-server", type=Path, default=None)
    parser.add_argument("--verify-macos-network", type=Path, default=None)
    parser.add_argument("--verify-windows-firewall", type=Path, default=None)
    parser.add_argument("--mixed-json", type=Path, default=None)
    args = parser.parse_args()
    if args.verify_macos_network is not None or args.verify_windows_firewall is not None:
        try:
            measured_pids = None
            sftp_port = None
            if args.mixed_json is not None:
                data = json.loads(args.mixed_json.read_text(encoding="utf-8"))
                if not isinstance(data, dict) or not data.get("measuredPids"):
                    raise RuntimeError("mixed report missing measuredPids")
                measured_pids = {int(pid) for pid in data["measuredPids"]}
                raw_port = data.get("sftpPort")
                if raw_port is not None:
                    if type(raw_port) is not int or not 1 <= raw_port <= 65535:
                        raise RuntimeError("mixed report has invalid sftpPort")
                    sftp_port = raw_port
                elif data.get("downloadVerified") is not None or data.get("scenario") is not None:
                    raise RuntimeError("mixed report missing sftpPort")
            if args.verify_macos_network is not None:
                check_macos_network_log(
                    args.verify_macos_network.read_text(encoding="utf-8", errors="replace"),
                    measured_pids=measured_pids,
                    sftp_port=sftp_port,
                )
            if args.verify_windows_firewall is not None:
                check_windows_firewall_log(
                    args.verify_windows_firewall.read_text(encoding="utf-8", errors="replace"),
                    measured_pids=measured_pids,
                    sftp_port=sftp_port,
                )
        except (OSError, ValueError, TypeError, RuntimeError) as error:
            print(error, file=sys.stderr)
            return 1
        return 0
    if args.binary is None or args.xtask is None or args.output is None:
        parser.error("binary, xtask, and output are required")
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    report = {"samples": []}
    with tempfile.TemporaryDirectory(prefix="tauminus-mixed-") as temp:
        try:
            xtask = args.xtask.resolve(strict=True)
            sftp_server = args.sftp_server
            if sftp_server is None and sys.platform != "linux":
                executable = "paced_sftp.exe" if sys.platform == "win32" else "paced_sftp"
                sftp_server = xtask.parent / "examples" / executable
            if sftp_server is not None:
                sftp_server = sftp_server.resolve(strict=True)
            measure(args.binary.resolve(strict=True), xtask, out, Path(temp).resolve(), report, sftp_server)
            report["failed"] = check(report)
        except (OSError, ValueError, KeyError, TypeError, RuntimeError, subprocess.SubprocessError) as error:
            report["failed"] = [str(error)]
    (out / "mixed.json").write_text(json.dumps(report, indent=2, allow_nan=False) + "\n")
    print(json.dumps({k: v for k, v in report.items() if k not in ("samples", "overlap")}, indent=2))
    return int(bool(report["failed"]))


if __name__ == "__main__":
    raise SystemExit(main())
