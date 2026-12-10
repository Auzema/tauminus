# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import copy
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

import bench_mixed
from bench_mixed import (
    _is_foreign_macos_webkit_host,
    _is_sftp_ipv4_endpoint,
    _macos_procinfo,
    _write_windows_webview_debug,
    check,
    check_macos_network_log,
    check_windows_firewall_log,
    configure_desktop,
    macos_descendant_pids,
    macos_webkit_owners,
    parse_macos_ps,
    read_ready_file,
    sample_processes,
    select_windows_processes,
    windows_descendant_pids,
)


class ScratchDesktopTest(unittest.TestCase):
    def test_saved_host_matches_the_issued_endpoint(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp) / "home"
            configure_desktop(home, "benchuser", 49173, Path(temp) / "client")
            config = home / "config/io.github.kkloudtarus.tauminus"
            host, = json.loads((config / "hosts.json").read_text())["hosts"]
            self.assertEqual((host["id"], host["address"]), ("mixed-sftp", "127.0.0.1"))
            self.assertEqual(host["settings"]["user"], "benchuser")
            self.assertEqual(host["settings"]["port"], 49173)
            self.assertEqual(host["settings"]["identityFiles"], [str(Path(temp) / "client")])


class MixedBudgetTest(unittest.TestCase):
    def setUp(self):
        self.panes = [1, 2, 3, 4]
        self.report = {
            "baseline": [0, 6000],
            "scenario": {"startedAt": 8000, "endedAt": 68000, "completed": True,
                         "frames": 3421, "droppedShare": 179 / 3600, "maxGapMs": 50,
                         "coverage": {"droppedFrames": 179, "frameTailMs": 0, "emptyRefreshSlots": 179,
                                      "firstInputAt": 8050, "lastInputAt": 67900,
                                      "maxInputGapMs": 310, "observedInputs": 210},
                         "latencyMs": {"n": 210, "p99": 49.99}},
            "panes": self.panes, "agent": "fixture-key", "transfer": 9,
            "overlap": [[t, t + 1, t * 100, 1, t, t, t, t, t, t] for t in range(8000, 68001, 2000)],
            "samples": [[t, 1024, 2048, "wk/7"] for t in range(0, 68001, 1000)],
            "downloadVerified": True,
        }

    def test_observed_load_within_all_budgets(self):
        self.assertEqual(check(self.report), [])

    def test_faster_callbacks_cannot_replace_earlier_empty_slots(self):
        s = self.report["scenario"]
        s.update(frames=3600, droppedShare=0, maxGapMs=20)
        s["coverage"].update(droppedFrames=0, emptyRefreshSlots=200)
        self.assertIn("no callback in 200/3600 complete 60 Hz intervals, budget <5%", check(self.report))

    def test_nine_ms_does_not_add_a_complete_refresh_deadline(self):
        s = self.report["scenario"]
        s.update(endedAt=68009, frames=3600, droppedShare=180 / 3780)
        s["coverage"].update(droppedFrames=180, emptyRefreshSlots=180)
        self.assertIn("stalls lost 180/3600 fixed 60 Hz frames, budget <5%", check(self.report))

    def test_faults_are_independent(self):
        changes = {
            "five percent": lambda r: r["scenario"].update(droppedShare=.05),
            "fifty ms": lambda r: r["scenario"]["latencyMs"].update(p99=50),
            "mid-flood RSS spike": lambda r: r["samples"][35].__setitem__(2, 2048 + 48829),
            "missing webview": lambda r: r["samples"][35].__setitem__(2, 0),
            "replacement webview": lambda r: r["samples"][35].__setitem__(3, "wk/8"),
            "RSS sampling gap": lambda r: r["samples"].__delitem__(slice(11, 21)),
            "static transfer": lambda r: [s.__setitem__(2, 100) for s in r["overlap"]],
            "silent agent": lambda r: [s.__setitem__(1, 100) for s in r["overlap"]],
            "flood never reached a pane": lambda r: [s.__setitem__(3, 0) for s in r["overlap"]],
            "missing pane": lambda r: r.update(panes=[1, 2, 3, 3]),
            "only outside interval": lambda r: r.update(overlap=[[7000, 1, 1, 1], [69000, 9, 9, 1]]),
            "corrupt download": lambda r: r.update(downloadVerified=False),
            "one frame": lambda r: r["scenario"].update(frames=1, droppedShare=0),
            "tail hides a stall": lambda r: r["scenario"]["coverage"].update(frameTailMs=4000),
            "one probe": lambda r: r["scenario"]["latencyMs"].update(n=1),
            "late probes": lambda r: r["scenario"]["coverage"].update(firstInputAt=35000),
            "missing mid-run probes": lambda r: r["scenario"]["coverage"].update(maxInputGapMs=10000),
            "frozen second flood": lambda r: [s.__setitem__(5, 22) for s in r["overlap"]],
            "third flood parsed but never painted": lambda r: [s.__setitem__(9, 0) for s in r["overlap"]],
        }
        for name, change in changes.items():
            with self.subTest(name=name):
                report = copy.deepcopy(self.report)
                change(report)
                self.assertTrue(check(report))

    def test_alternating_agent_and_transfer_progress_is_not_a_shared_interval(self):
        for i, point in enumerate(self.report["overlap"]):
            point[1] = 10 + i // 2
            point[2] = 10 + (i + 1) // 2
        self.assertTrue(check(self.report))

    def test_six_isolated_joint_intervals_do_not_cover_a_minute(self):
        for i, point in enumerate(self.report["overlap"]):
            point[5] = i // 5
        self.assertTrue(check(self.report))
        self.assertEqual(self.report["jointWindow"]["longestMs"], 2000)
        self.assertEqual(self.report["jointWindow"]["totalMs"], 12000)

    def test_steady_slow_refreshes_count_the_missing_60_hz_slots(self):
        for gap, shown, lost in ((20, 3000, 600), (24, 2500, 1100)):
            with self.subTest(gap=gap):
                report = copy.deepcopy(self.report)
                report["scenario"].update(frames=shown, maxGapMs=gap, droppedShare=0)
                report["scenario"]["coverage"]["droppedFrames"] = 0
                self.assertTrue(check(report))
                self.assertEqual(report["frameBudget"]["elapsedMissing"], lost)
                self.assertAlmostEqual(report["frameBudget"]["droppedShare"], lost / 3600)

    def test_fast_callbacks_cannot_hide_stalls_against_the_fixed_60_hz_budget(self):
        scenario = self.report["scenario"]
        scenario.update(frames=4254, maxGapMs=1100, droppedShare=195 / (4254 + 195))
        scenario["coverage"]["droppedFrames"] = 195
        self.assertTrue(check(self.report))
        self.assertAlmostEqual(self.report["frameBudget"]["stalledShareAt60Hz"], 195 / 3600)

    def test_terminal_refresh_deadline_and_exact_five_percent_budget(self):
        for tail, lost, invalid in ((249.999, 14, False), (250, 14, True),
                                    (249.999, 179, False), (250, 180, True)):
            with self.subTest(tail=tail, lost=lost):
                report = copy.deepcopy(self.report)
                scenario = report["scenario"]
                scenario.update(frames=3600, maxGapMs=250, droppedShare=lost / (3600 + lost))
                scenario["coverage"].update(frameTailMs=tail, droppedFrames=lost)
                self.assertEqual(bool(check(report)), invalid)


class ReadyFileTest(unittest.TestCase):
    def test_accepts_the_started_servers_port(self):
        with tempfile.TemporaryDirectory() as temp:
            ready = Path(temp) / "ready"
            for port in (1, 49173, 65535):
                with self.subTest(port=port):
                    ready.write_text(json.dumps({"port": port, "pid": 42}))
                    self.assertEqual(read_ready_file(ready, 42), port)

    def test_rejects_invalid_ready_records(self):
        with tempfile.TemporaryDirectory() as temp:
            ready = Path(temp) / "ready"
            for port, pid in ((True, 1), (0, 1), (65536, 1), ("22", 1), (22, True),
                              (22, 1.0), (22, 2)):
                with self.subTest(port=port, pid=pid):
                    ready.write_text(json.dumps({"port": port, "pid": pid}))
                    with self.assertRaises(ValueError):
                        read_ready_file(ready, 1)
            for invalid in ("{", "[]", "{}"):
                with self.subTest(invalid=invalid):
                    ready.write_text(invalid)
                    with self.assertRaises(ValueError):
                        read_ready_file(ready, 1)


class MacosProcessTest(unittest.TestCase):
    start = "Tue Dec  8 12:00:00 2026"
    desktop = f"  10  1 {start} 512 /tmp/tauminus-desktop /tmp/tauminus-desktop"
    network = f"  11  1 {start} 768 /XPC/com.apple.WebKit.Networking /XPC/com.apple.WebKit.Networking"
    content = f"  12  1 {start} 1024 WebContent /XPC/com.apple.WebKit.WebContent"
    unrelated = f"  13 10 {start} 2048 /bin/bash /bin/bash"

    def test_selects_webkit_xpc_processes_and_ignores_shells(self):
        backend, webview = parse_macos_ps(
            10, "\n".join((self.desktop, self.network, self.content, self.unrelated, "bad row"))
        )
        self.assertEqual(backend, {(10, self.start): (0, 512, "/tmp/tauminus-desktop")})
        self.assertEqual(webview, {
            (11, self.start): (0, 768, "/XPC/com.apple.WebKit.Networking"),
            (12, self.start): (0, 1024, "WebContent"),
        })

    def test_requires_the_desktop(self):
        with self.assertRaisesRegex(RuntimeError, "desktop"):
            parse_macos_ps(10, self.content)

    def test_requires_web_content(self):
        with self.assertRaisesRegex(RuntimeError, "WebContent"):
            parse_macos_ps(10, "\n".join((self.desktop, self.network)))

    def test_isolates_root_pid_when_owners_separates_safari_webkit(self):
        safari = f"  20  1 {self.start} 4096 /Applications/Safari.app/Contents/MacOS/Safari /Applications/Safari.app/Contents/MacOS/Safari"
        safari_net = f"  21  1 {self.start} 512 /XPC/com.apple.WebKit.Networking /XPC/com.apple.WebKit.Networking"
        safari_web = f"  22  1 {self.start} 2048 WebContent /XPC/com.apple.WebKit.WebContent"
        owners = {11: 10, 12: 10, 21: 20, 22: 20}
        backend, webview = parse_macos_ps(
            10,
            "\n".join((self.desktop, self.network, self.content, safari, safari_net, safari_web)),
            pre_existing=frozenset({(21, self.start), (22, self.start)}),
            owners=owners,
        )
        self.assertEqual(backend, {(10, self.start): (0, 512, "/tmp/tauminus-desktop")})
        self.assertEqual(webview, {
            (11, self.start): (0, 768, "/XPC/com.apple.WebKit.Networking"),
            (12, self.start): (0, 1024, "WebContent"),
        })

    def test_rejects_pre_existing_without_owners(self):
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            parse_macos_ps(
                10,
                "\n".join((self.desktop, self.network, self.content)),
                pre_existing=frozenset({(12, self.start)}),
            )

    def test_rejects_safari_or_foreign_desktop_without_owners(self):
        safari = f"  20  1 {self.start} 4096 /Applications/Safari.app/Contents/MacOS/Safari /Applications/Safari.app/Contents/MacOS/Safari"
        foreign_desktop = f"  20  1 {self.start} 512 /tmp/tauminus-desktop /tmp/tauminus-desktop"
        for extra in (safari, foreign_desktop):
            with self.subTest(extra=extra):
                with self.assertRaisesRegex(RuntimeError, "ambiguous"):
                    parse_macos_ps(10, "\n".join((self.desktop, self.network, self.content, extra)))

    def test_ignores_macos_safari_background_daemons_without_owners(self):
        sync_agent = (
            f"  20  1 {self.start} 512 "
            "/System/Library/CoreServices/SafariSupport.bundle/Contents/MacOS/SafariBookmarksSyncAgent "
            "/System/Library/CoreServices/SafariSupport.bundle/Contents/MacOS/SafariBookmarksSyncAgent"
        )
        safe_browsing = (
            f"  21  1 {self.start} 512 "
            "/System/Library/PrivateFrameworks/SafariSafeBrowsing.framework/Versions/A/com.apple.Safari.SafeBrowsing.Service "
            "/System/Library/PrivateFrameworks/SafariSafeBrowsing.framework/Versions/A/com.apple.Safari.SafeBrowsing.Service"
        )
        backend, webview = parse_macos_ps(
            10,
            "\n".join((self.desktop, self.network, self.content, sync_agent, safe_browsing)),
        )
        self.assertEqual(backend, {(10, self.start): (0, 512, "/tmp/tauminus-desktop")})
        self.assertEqual(webview, {
            (11, self.start): (0, 768, "/XPC/com.apple.WebKit.Networking"),
            (12, self.start): (0, 1024, "WebContent"),
        })

        safari = (
            f"  22  1 {self.start} 4096 "
            "/Applications/Safari.app/Contents/MacOS/Safari "
            "/Applications/Safari.app/Contents/MacOS/Safari"
        )
        safari_tp = (
            f"  23  1 {self.start} 4096 "
            "/Applications/Safari Technology Preview.app/Contents/MacOS/Safari Technology Preview "
            "/Applications/Safari Technology Preview.app/Contents/MacOS/Safari Technology Preview"
        )
        for foreign in (safari, safari_tp):
            with self.subTest(foreign=foreign):
                with self.assertRaisesRegex(RuntimeError, "ambiguous"):
                    parse_macos_ps(
                        10,
                        "\n".join((self.desktop, self.network, self.content, sync_agent, safe_browsing, foreign)),
                    )

    def test_rejects_duplicate_webkit_roles_without_owners(self):
        extra_content = f"  14  1 {self.start} 1024 WebContent /XPC/com.apple.WebKit.WebContent"
        extra_network = f"  15  1 {self.start} 768 /XPC/com.apple.WebKit.Networking /XPC/com.apple.WebKit.Networking"
        for extra in (extra_content, extra_network):
            with self.subTest(extra=extra):
                with self.assertRaisesRegex(RuntimeError, "ambiguous"):
                    parse_macos_ps(10, "\n".join((self.desktop, self.network, self.content, extra)))

    def test_shared_root_owner_preserves_desktop_webkit_and_isolates_safari(self):
        safari_net = f"  21  1 {self.start} 512 /XPC/com.apple.WebKit.Networking /XPC/com.apple.WebKit.Networking"
        safari_web = f"  22  1 {self.start} 2048 WebContent /XPC/com.apple.WebKit.WebContent"
        # Desktop (10) and its WebKit helpers (11, 12) share ancestor responsible PID 5 (CI runner),
        # while Safari's helpers (21, 22) belong to PID 20.
        owners = {10: 5, 11: 5, 12: 5, 21: 20, 22: 20}
        backend, webview = parse_macos_ps(
            10,
            "\n".join((self.desktop, self.network, self.content, safari_net, safari_web)),
            pre_existing=frozenset({(21, self.start), (22, self.start)}),
            owners=owners,
        )
        self.assertEqual(backend, {(10, self.start): (0, 512, "/tmp/tauminus-desktop")})
        self.assertEqual(webview, {
            (11, self.start): (0, 768, "/XPC/com.apple.WebKit.Networking"),
            (12, self.start): (0, 1024, "WebContent"),
        })

    def test_shared_root_owner_still_enforces_ambiguity_checks(self):
        extra_content = f"  14  1 {self.start} 1024 WebContent /XPC/com.apple.WebKit.WebContent"
        owners = {10: 5, 11: 5, 12: 5, 14: 5}
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            parse_macos_ps(
                10,
                "\n".join((self.desktop, self.network, self.content, extra_content)),
                owners=owners,
            )
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            parse_macos_ps(
                10,
                "\n".join((self.desktop, self.network, self.content)),
                pre_existing=frozenset({(12, self.start)}),
                owners={10: 5, 11: 5, 12: 5},
            )

    def test_mixed_direct_and_runner_owned_webcontent_is_ambiguous(self):
        extra_content = f"  22  1 {self.start} 2048 WebContent /XPC/com.apple.WebKit.WebContent"
        owners = {10: 1, 11: 10, 12: 10, 22: 1}
        with self.assertRaisesRegex(RuntimeError, "ambiguous"):
            parse_macos_ps(
                10,
                "\n".join((self.desktop, self.network, self.content, extra_content)),
                owners=owners,
            )

    def test_macos_webkit_owners_falls_back_to_sudo_launchctl(self):
        calls = []

        def fake_run(argv, **kwargs):
            calls.append(argv)
            if argv[0] == "launchctl" and argv[-1] == "11":
                return subprocess.CompletedProcess(argv, 0, stdout="responsible pid = 10\n", stderr="")
            if argv[0] == "launchctl" and argv[-1] == "12":
                return subprocess.CompletedProcess(argv, 1, stdout="", stderr="perm denied")
            if argv[:2] == ["sudo", "-n"] and argv[-1] == "12":
                return subprocess.CompletedProcess(argv, 0, stdout="responsible pid = 5\n", stderr="")
            return subprocess.CompletedProcess(argv, 1, stdout="", stderr="")

        with mock.patch.object(bench_mixed.subprocess, "run", side_effect=fake_run):
            owners = macos_webkit_owners([11, 12, 13])
        self.assertEqual(owners, {11: 10, 12: 5})
        self.assertEqual(
            calls,
            [
                ["launchctl", "procinfo", "11"],
                ["launchctl", "procinfo", "12"],
                ["sudo", "-n", "launchctl", "procinfo", "12"],
                ["launchctl", "procinfo", "13"],
                ["sudo", "-n", "launchctl", "procinfo", "13"],
            ],
        )

    def test_macos_procinfo_prefers_domain_pid_over_responsible_pid(self):
        procinfo_both = (
            "program path = /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc\n"
            "responsible pid = 900\n"
            "domain = pid/80714 [tauminus-deskto]\n"
        )
        procinfo_responsible_only = "responsible pid = 900\n"
        with mock.patch.object(
            bench_mixed.subprocess,
            "run",
            side_effect=[
                subprocess.CompletedProcess(["launchctl", "procinfo", "12"], 0, stdout=procinfo_both, stderr=""),
                subprocess.CompletedProcess(["launchctl", "procinfo", "13"], 0, stdout=procinfo_responsible_only, stderr=""),
            ],
        ):
            owner_both, _ = _macos_procinfo(12)
            owner_fallback, _ = _macos_procinfo(13)
        self.assertEqual(owner_both, 80714)
        self.assertEqual(owner_fallback, 900)

    def test_macos_webkit_owners_reuses_cache_without_reinvoking_launchctl(self):
        calls = []

        def fake_run(argv, **kwargs):
            calls.append(argv)
            return subprocess.CompletedProcess(
                argv, 0, stdout=f"domain = pid/{100 + int(argv[-1])}\n", stderr="",
            )

        with mock.patch.object(bench_mixed.subprocess, "run", side_effect=fake_run):
            cache = {}
            starts = {11: self.start, 12: self.start}
            self.assertEqual(macos_webkit_owners([11, 12], cache=cache, pid_starts=starts), {11: 111, 12: 112})
            self.assertEqual(macos_webkit_owners([11, 12], cache=cache, pid_starts=starts), {11: 111, 12: 112})
            self.assertEqual(len(calls), 2)

            # A reused PID with a different start timestamp is not served from the stale entry.
            restarted = {11: self.start, 12: "Tue Dec  8 12:01:00 2026"}
            self.assertEqual(macos_webkit_owners([11, 12], cache=cache, pid_starts=restarted), {11: 111, 12: 112})
            self.assertEqual(len(calls), 3)

            # Backward-compatible pid-keyed cache when pid_starts is omitted.
            pid_cache = {}
            self.assertEqual(macos_webkit_owners([11], cache=pid_cache), {11: 111})
            self.assertEqual(macos_webkit_owners([11], cache=pid_cache), {11: 111})
            self.assertEqual(len(calls), 4)

    def test_macos_webkit_owners_does_not_cache_failed_lookups(self):
        calls = []
        results = iter([
            subprocess.CompletedProcess(["launchctl", "procinfo", "12"], 1, stdout="", stderr="not ready"),
            subprocess.CompletedProcess(["sudo", "-n", "launchctl", "procinfo", "12"], 1, stdout="", stderr="not ready"),
            subprocess.CompletedProcess(["launchctl", "procinfo", "12"], 0, stdout="domain = pid/10\n", stderr=""),
        ])

        def fake_run(argv, **kwargs):
            calls.append(argv)
            return next(results)

        with mock.patch.object(bench_mixed.subprocess, "run", side_effect=fake_run):
            cache = {}
            starts = {12: self.start}
            self.assertEqual(macos_webkit_owners([12], cache=cache, pid_starts=starts), {})
            self.assertNotIn((12, self.start), cache)
            self.assertEqual(macos_webkit_owners([12], cache=cache, pid_starts=starts), {12: 10})
            self.assertEqual(cache[(12, self.start)], 10)
            self.assertEqual(macos_webkit_owners([12], cache=cache, pid_starts=starts), {12: 10})
            self.assertEqual(len(calls), 3)

    def test_is_foreign_macos_webkit_host_ignores_safari_widget_extension(self):
        widget_ext = (
            "/System/Volumes/Preboot/Cryptexes/App/System/Applications/Safari.app"
            "/Contents/Extensions/SafariWidgetExtension.appex/Contents/MacOS/SafariWidgetExtension"
        )
        safari_browser = "/Applications/Safari.app/Contents/MacOS/Safari"
        self.assertFalse(_is_foreign_macos_webkit_host(widget_ext, widget_ext))
        self.assertTrue(_is_foreign_macos_webkit_host(safari_browser, safari_browser))

        widget_row = f"  25  1 {self.start} 512 {widget_ext} {widget_ext}"
        backend, webview = parse_macos_ps(
            10, "\n".join((self.desktop, self.network, self.content, widget_row)),
        )
        self.assertEqual(backend, {(10, self.start): (0, 512, "/tmp/tauminus-desktop")})
        self.assertEqual(webview, {
            (11, self.start): (0, 768, "/XPC/com.apple.WebKit.Networking"),
            (12, self.start): (0, 1024, "WebContent"),
        })

    def test_macos_descendant_pids_collects_full_process_tree(self):
        child = f"  14 13 {self.start} 256 /tmp/mixed-agent /tmp/mixed-agent"
        other = f"  99  1 {self.start} 256 /usr/bin/Runner.Worker /usr/bin/Runner.Worker"
        ps_text = "\n".join((self.desktop, self.unrelated, child, other))
        self.assertEqual(macos_descendant_pids(10, ps_text), {10, 13, 14})


class WindowsProcessTest(unittest.TestCase):
    desktop = (10, 10, "tauminus-desktop.exe", 100, 512)
    shell = (11, 10, "cmd.exe", 110, 768)
    webview = (12, 11, "MSEdgeWebView2.EXE", 120, 1024)
    unrelated = (13, 1, "msedgewebview2.exe", 130, 2048)

    def test_selects_webview_descendants_and_ignores_other_processes(self):
        backend, webview = select_windows_processes(
            10, iter((self.webview, self.unrelated, self.shell, self.desktop))
        )
        self.assertEqual(backend, {(10, 100): (0, 512, "tauminus-desktop.exe")})
        self.assertEqual(webview, {(12, 120): (0, 1024, "MSEdgeWebView2.EXE")})

    def test_requires_the_desktop(self):
        with self.assertRaisesRegex(RuntimeError, "desktop"):
            select_windows_processes(10, (self.shell, self.webview))

    def test_requires_a_webview_descendant(self):
        with self.assertRaisesRegex(RuntimeError, "WebView2"):
            select_windows_processes(10, (self.desktop, self.shell, self.unrelated))

    def test_rejects_unreadable_owned_webview_renderer_even_with_readable_parent(self):
        unreadable_renderer = (14, 12, "msedgewebview2.exe", None, None)
        with self.assertRaisesRegex(RuntimeError, "cannot read owned WebView2 process 14 memory"):
            select_windows_processes(10, (self.desktop, self.shell, self.webview, unreadable_renderer))

    def test_rejects_unreadable_root(self):
        unreadable_root = (10, 1, "tauminus-desktop.exe", None, None)
        with self.assertRaisesRegex(RuntimeError, "desktop process memory"):
            select_windows_processes(10, (unreadable_root, self.shell, self.webview))

    def test_ignores_unreadable_unrelated_webview(self):
        unreadable_unrelated = (15, 1, "msedgewebview2.exe", None, None)
        backend, webview = select_windows_processes(
            10, (self.desktop, self.shell, self.webview, unreadable_unrelated)
        )
        self.assertEqual(backend, {(10, 100): (0, 512, "tauminus-desktop.exe")})
        self.assertEqual(webview, {(12, 120): (0, 1024, "MSEdgeWebView2.EXE")})

    def test_windows_descendant_pids_collects_children_even_without_webview(self):
        agent = (14, 11, "mixed-agent.exe", 0, 0)
        entries = (self.desktop, self.shell, agent, self.unrelated)
        self.assertEqual(windows_descendant_pids(10, entries), {10, 11, 14})

    def test_write_windows_webview_debug_records_baseline_peak_and_cim_snapshot(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            debug_path = root / "win-webview-debug.txt"
            raw_path = root / "mixed-native.json"
            raw_path.write_text(json.dumps({"baseline": [1000, 3000]}), encoding="utf-8")
            web_samples = [
                (1000, {(12, 120): 1000, (14, 140): 2000}),
                (2000, {(12, 120): 1200, (14, 140): 2400}),
                (3000, {(12, 120): 1400, (14, 140): 2200}),
                (5000, {(12, 120): 3500, (14, 140): 2600}),
            ]
            with mock.patch.object(
                bench_mixed.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(
                    ["powershell"], 0, stdout="ProcessId : 12\nWorkingSetSize : 3584000\n", stderr="",
                ),
            ) as run_mock:
                _write_windows_webview_debug(debug_path, 10, web_samples, raw_path)
            text = debug_path.read_text(encoding="utf-8")
            self.assertIn("pid=12 start=120 baseline_kib=1200.0 peak_kib=3500 delta_kib=2300.0", text)
            self.assertIn("pid=14 start=140 baseline_kib=2200.0 peak_kib=2600 delta_kib=400.0", text)
            self.assertIn("ProcessId : 12", text)
            ps_cmd = run_mock.call_args[0][0][-1]
            self.assertIn("ProcessId=10 or ProcessId=12 or ProcessId=14", ps_cmd)
            self.assertNotIn("msedgewebview2.exe", ps_cmd)

            with mock.patch.object(
                bench_mixed.subprocess,
                "run",
                side_effect=subprocess.TimeoutExpired("powershell", 10),
            ):
                _write_windows_webview_debug(debug_path, 10, web_samples, root / "missing.json")
            fallback_text = debug_path.read_text(encoding="utf-8")
            self.assertIn("pid=12 start=120 baseline_kib=n/a peak_kib=3500", fallback_text)
            self.assertIn("powershell failed:", fallback_text)

    def test_selects_extra_webview_pids_with_detached_parent_and_children(self):
        detached_browser = (20, 9999, "msedgewebview2.exe", 200, 1500)
        detached_renderer = (21, 20, "msedgewebview2.exe", 210, 2500)
        backend, webview = select_windows_processes(
            10,
            (self.desktop, self.shell, self.unrelated, detached_browser, detached_renderer),
            extra_webview_pids={20},
        )
        self.assertEqual(backend, {(10, 100): (0, 512, "tauminus-desktop.exe")})
        self.assertEqual(
            webview,
            {
                (20, 200): (0, 1500, "msedgewebview2.exe"),
                (21, 210): (0, 2500, "msedgewebview2.exe"),
            },
        )

    def test_rejects_unreadable_child_under_extra_webview_pids(self):
        detached_browser = (20, 9999, "msedgewebview2.exe", 200, 1500)
        unreadable_child = (21, 20, "msedgewebview2.exe", None, None)
        with self.assertRaisesRegex(RuntimeError, "cannot read owned WebView2 process 21 memory"):
            select_windows_processes(
                10,
                (self.desktop, detached_browser, unreadable_child),
                extra_webview_pids={20},
            )

    def test_select_windows_processes_rejects_unreadable_detached_browser_from_readable_renderer(self):
        detached_browser = (20, 9999, "msedgewebview2.exe", None, None)
        detached_renderer = (21, 20, "msedgewebview2.exe", 210, 2500)
        with self.assertRaisesRegex(RuntimeError, "cannot read owned WebView2 process 20 memory"):
            select_windows_processes(
                10,
                (self.desktop, detached_browser, detached_renderer),
                extra_webview_pids={21},
            )

    def test_sample_processes_attributes_unreadable_detached_browser_from_readable_renderer(self):
        detached_browser = (20, 9999, "msedgewebview2.exe", None, None)
        detached_renderer = (21, 20, "msedgewebview2.exe", 210, 2500)
        measured_pids = {10}

        def fake_entries(root_pid, user_data_dir=None, user_data_pids=None):
            if user_data_pids is not None:
                user_data_pids.add(21)
            return [self.desktop, detached_browser, detached_renderer]

        with (
            mock.patch.object(bench_mixed.sys, "platform", "win32"),
            mock.patch.object(bench_mixed, "windows_process_entries", side_effect=fake_entries),
        ):
            with self.assertRaisesRegex(RuntimeError, "cannot read owned WebView2 process 20 memory"):
                sample_processes(
                    10,
                    collected_pids=measured_pids,
                    win_user_data_dir=Path("C:/webview2"),
                )
        self.assertEqual(measured_pids, {10, 20, 21})

    def test_write_windows_webview_debug_includes_error_and_fallback_cim_filter_when_empty(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            debug_path = root / "win-webview-debug.txt"
            with mock.patch.object(
                bench_mixed.subprocess,
                "run",
                return_value=subprocess.CompletedProcess(["powershell"], 0, stdout="", stderr=""),
            ) as run_mock:
                _write_windows_webview_debug(
                    debug_path,
                    10,
                    [],
                    root / "missing.json",
                    last_sample_error="no live WebView2 process under the desktop",
                )
            text = debug_path.read_text(encoding="utf-8")
            self.assertIn("last_sample_error=no live WebView2 process under the desktop", text)
            self.assertIn("(no WebView2 samples recorded)", text)
            ps_cmd = run_mock.call_args[0][0][-1]
            self.assertIn("ProcessId=10 or Name='msedgewebview2.exe'", ps_cmd)


class NetworkAuditTest(unittest.TestCase):
    def test_macos_network_log_accepts_loopback_app_and_external_runner(self):
        log = "\n".join((
            "12:00:00.100 (lo0, proc tauminus-desktop:100, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50000 > 127.0.0.1.2222: Flags [S], seq 1, win 65535, length 0",
            "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, in) IP6 (flowlabel 0x00000, hlim 64, next-header TCP (6) payload length: 44)",
            "    ::1.50001 > ::1.8080: Flags [S], seq 1, win 65535, length 0",
            "12:00:00.300 (en0, proc Runner.Worker:200, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    10.0.0.2.50002 > 140.82.114.4.443: Flags [P.], seq 1:20, ack 1, win 65535, length 19",
        ))
        check_macos_network_log(log)

    def test_macos_network_log_rejects_empty_or_missing_metadata(self):
        no_pktap = "\n".join((
            "12:00:00.100 IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50000 > 127.0.0.1.2222: Flags [S], seq 1, win 65535, length 0",
        ))
        for log in ("", no_pktap):
            with self.subTest(log=log):
                with self.assertRaisesRegex(RuntimeError, "pktap"):
                    check_macos_network_log(log)

    def test_macos_network_log_rejects_non_loopback_packets_for_audited_procs(self):
        for proc in ("tauminus-deskto", "com.apple.WebKi", "paced_sftp"):
            with self.subTest(proc=proc):
                log = "\n".join((
                    f"12:00:00.100 (en0, proc {proc}:100, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
                    "    10.0.0.2.50000 > 93.184.216.34.443: Flags [S], seq 1, win 65535, length 0",
                ))
                with self.assertRaisesRegex(RuntimeError, "non-loopback"):
                    check_macos_network_log(log)
        with self.assertRaisesRegex(RuntimeError, "non-loopback"):
            check_macos_network_log(
                "\n".join((
                    "12:00:00.100 (lo0, proc tauminus-deskto:100) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
                    "    127.0.0.1.50000 > 1.1.1.1.443: Flags [S], seq 1, win 65535, length 0",
                ))
            )

    def test_windows_firewall_log_accepts_loopback_and_ignores_unmeasured_drop(self):
        loopback_log = "\n".join((
            "#Version: 1.5",
            "#Software: Microsoft Windows Firewall",
            "#Fields: date time action protocol src-ip dst-ip src-port dst-port size tcpflags tcpsyn tcpack tcpwin icmptype icmpcode info path pid",
            "2026-12-08 12:00:00 DROP TCP 198.51.100.2 10.0.0.2 12345 445 52 S 0 0 8192 - - - RECEIVE 4",
            "2026-12-08 12:00:01 ALLOW TCP 10.0.0.2 168.63.129.16 50000 443 52 S 0 0 8192 - - - SEND 4076",
            "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 2222 52 S 0 0 8192 - - - SEND 7720",
            "2026-12-08 12:00:03 ALLOW TCP ::1 ::1 50002 2222 52 S 0 0 8192 - - - SEND 7720",
            "2026-12-08 12:00:04 DROP TCP 10.0.0.2 93.184.216.34 50003 443 52 S 0 0 8192 - - - SEND 9999",
        ))
        check_windows_firewall_log(loopback_log, measured_pids={7720})
        ipv4_sftp_log = "\n".join((
            "#Version: 1.5",
            "#Software: Microsoft Windows Firewall",
            "#Fields: date time action protocol src-ip dst-ip src-port dst-port size tcpflags tcpsyn tcpack tcpwin icmptype icmpcode info path pid",
            "2026-12-08 12:00:00 DROP TCP 198.51.100.2 10.0.0.2 12345 445 52 S 0 0 8192 - - - RECEIVE 4",
            "2026-12-08 12:00:01 ALLOW TCP 10.0.0.2 168.63.129.16 50000 443 52 S 0 0 8192 - - - SEND 4076",
            "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 2222 52 S 0 0 8192 - - - SEND 7720",
            "2026-12-08 12:00:03 ALLOW TCP 127.0.0.1 127.0.0.1 2222 50001 52 A 0 1 8192 - - - RECEIVE 7720",
            "2026-12-08 12:00:04 DROP TCP 10.0.0.2 93.184.216.34 50003 443 52 S 0 0 8192 - - - SEND 9999",
        ))
        check_windows_firewall_log(ipv4_sftp_log, measured_pids={7720}, sftp_port=2222)

    def test_windows_firewall_log_rejects_blocked_packet_from_measured_pid(self):
        for extra in (
            "2026-12-08 12:00:04 DROP UDP 10.0.0.2 1.1.1.1 50003 53 60 - - - - - - - SEND 7720",
            "2026-12-08 12:00:04 DROP TCP 10.0.0.2 93.184.216.34 50004 443 52 S 0 0 8192 - - - SEND 7720",
        ):
            with self.subTest(extra=extra):
                log = "\n".join((
                    "#Software: Microsoft Windows Firewall",
                    "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 2222 52 S 0 0 8192 - - - SEND 7720",
                    extra,
                ))
                with self.assertRaisesRegex(RuntimeError, "blocked Windows packet"):
                    check_windows_firewall_log(log, measured_pids={7720}, sftp_port=2222)

    def test_windows_firewall_log_rejects_missing_header_and_allowed_non_loopback_for_measured_pids(self):
        with self.assertRaisesRegex(RuntimeError, "header"):
            check_windows_firewall_log(
                "2026-12-08 12:00:00 ALLOW TCP 127.0.0.1 127.0.0.1 1 2 0 - - - - - - - SEND 7720",
                measured_pids={7720},
            )
        for pid in (7720, 100):
            with self.subTest(pid=pid):
                log = "\n".join((
                    "#Software: Microsoft Windows Firewall",
                    f"2026-12-08 12:00:00 ALLOW TCP 10.0.0.2 150.171.22.17 50000 443 52 S 0 0 8192 - - - SEND {pid}",
                ))
                with self.assertRaisesRegex(RuntimeError, "allowed outbound non-loopback"):
                    check_windows_firewall_log(log, measured_pids={7720, 100})

    def test_macos_network_log_rejects_runner_only_capture(self):
        log = "\n".join((
            "12:00:00.100 (en0, proc Runner.Worker:200, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    10.0.0.2.50002 > 140.82.114.4.443: Flags [P.], seq 1:20, ack 1, win 65535, length 19",
            "12:00:00.200 (en0, proc nsurlsessiond:201, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    10.0.0.2.50003 > 17.253.144.10.443: Flags [S], seq 1, win 65535, length 0",
        ))
        with self.assertRaisesRegex(RuntimeError, "no audited workload packets"):
            check_macos_network_log(log, measured_pids={100, 101}, sftp_port=2222)

    def test_macos_network_log_requires_sftp_port_when_specified(self):
        log = "\n".join((
            "12:00:00.100 (lo0, proc tauminus-deskto:100, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50000 > 127.0.0.1.9999: Flags [S], seq 1, win 65535, length 0",
        ))
        with self.assertRaisesRegex(RuntimeError, "outside fixture SFTP endpoint 2222"):
            check_macos_network_log(log, measured_pids={100}, sftp_port=2222)

    def test_sftp_ipv4_endpoint_requires_exact_ipv4_loopback_and_port(self):
        self.assertTrue(_is_sftp_ipv4_endpoint("127.0.0.1.62433", 62433))
        self.assertTrue(_is_sftp_ipv4_endpoint("127.0.0.1:62433:", 62433))
        self.assertFalse(_is_sftp_ipv4_endpoint("[::1]:62433", 62433))
        self.assertFalse(_is_sftp_ipv4_endpoint("::1.62433", 62433))
        self.assertFalse(_is_sftp_ipv4_endpoint("127.0.0.2.62433", 62433))
        self.assertFalse(_is_sftp_ipv4_endpoint("127.0.0.1.8080", 62433))

    def test_macos_network_log_rejects_unrelated_loopback_listener_alongside_sftp(self):
        sftp_flow = "\n".join((
            "12:00:00.100 (lo0, proc tauminus-deskto:100, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50000 > 127.0.0.1.62433: Flags [S], seq 1, win 65535, length 0",
        ))
        for extra in (
            "\n".join((
                "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
                "    127.0.0.1.50001 > 127.0.0.1.8080: Flags [S], seq 1, win 65535, length 0",
            )),
            "\n".join((
                "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
                "    127.0.0.1.50001 > 127.0.0.1.8080: Flags [P.], length 20: 127.0.0.1.62433",
            )),
            "\n".join((
                "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP6 (flowlabel 0x00000, hlim 64, next-header TCP (6) payload length: 44)",
                "    ::1.50001 > ::1.80: Flags [S], seq 1, win 65535, length 0",
            )),
        ):
            with self.subTest(extra=extra):
                log = "\n".join((sftp_flow, extra))
                with self.assertRaisesRegex(RuntimeError, "outside fixture SFTP endpoint 62433"):
                    check_macos_network_log(log, measured_pids={100, 101}, sftp_port=62433)

    def test_macos_network_log_rejects_ipv6_udp_and_missing_proto_on_sftp_port_alongside_sftp(self):
        sftp_flow = "\n".join((
            "12:00:00.100 (lo0, proc tauminus-deskto:100, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50000 > 127.0.0.1.62433: Flags [S], seq 1, win 65535, length 0",
        ))
        for extra in (
            "\n".join((
                "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP6 (flowlabel 0x00000, hlim 64, next-header TCP (6) payload length: 44)",
                "    ::1.50001 > ::1.62433: Flags [S], seq 1, win 65535, length 0",
            )),
            "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP6 (flowlabel 0x00000, hlim 64, next-header TCP (6) payload length: 44) [::1]:50001 > [::1]:62433: Flags [S]",
            "\n".join((
                "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [none], proto UDP (17), length 44)",
                "    127.0.0.1.50001 > 127.0.0.1.62433: UDP, length 16",
            )),
            "\n".join((
                "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [none], proto UDP (17), length 64)",
                "    127.0.0.1.50001 > 127.0.0.1.62433: UDP, length 36, Flags [S] tcp 127.0.0.1.62433",
            )),
            "\n".join((
                "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [none], proto UDP (17), length 64)",
                "    127.0.0.1.50001 > 127.0.0.1.62433: UDP, length 36",
                "    Flags [S] tcp 127.0.0.1.62433",
            )),
            "\n".join((
                "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], length 64)",
                "    127.0.0.1.50001 > 127.0.0.1.62433: Flags [S], seq 1, win 65535, length 0",
            )),
            "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP 127.0.0.1.50001 > 127.0.0.1.62433: Flags [S]",
        ):
            with self.subTest(extra=extra):
                log = "\n".join((sftp_flow, extra))
                with self.assertRaisesRegex(RuntimeError, "outside fixture SFTP endpoint 62433"):
                    check_macos_network_log(log, measured_pids={100, 101}, sftp_port=62433)

    def test_macos_network_log_accepts_genuine_ipv4_tcp_sftp_flow(self):
        log = "\n".join((
            "12:00:00.100 (lo0, proc tauminus-deskto:100, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50000 > 127.0.0.1.62433: Flags [S], cksum 0xfe30 (incorrect -> 0xf24b), seq 1, win 65535, length 0",
            "12:00:00.150 (lo0, proc paced_sftp:102, svc BE, in) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.62433 > 127.0.0.1.50000: Flags [S.], seq 10, ack 2, win 65535, length 0",
        ))
        check_macos_network_log(log, measured_pids={100, 102}, sftp_port=62433)

    def test_macos_network_log_rejects_non_lo0_external_ipv4_and_ipv6_alongside_tcp_flow(self):
        sftp_flow = "\n".join((
            "12:00:00.100 (lo0, proc tauminus-deskto:100, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50000 > 127.0.0.1.62433: Flags [S], seq 1, win 65535, length 0",
        ))
        non_lo0 = "\n".join((
            "12:00:00.200 (en0, proc com.apple.WebKi:101, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50001 > 127.0.0.1.62433: Flags [S], seq 1, win 65535, length 0",
        ))
        external_ipv4 = "\n".join((
            "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50001 > 93.184.216.34.62433: Flags [S], seq 1, win 65535, length 0",
        ))
        external_ipv6_bracketed = "\n".join((
            "12:00:00.200 (lo0, proc com.apple.WebKi:101, svc BE, out) IP6 (flowlabel 0x00000, hlim 64, next-header TCP (6) payload length: 44)",
            "    [2001:db8::1]:50001 > [2001:db8::2]:62433: Flags [S], seq 1, win 65535, length 0",
        ))
        for extra in (non_lo0, external_ipv4, external_ipv6_bracketed):
            with self.subTest(extra=extra):
                log = "\n".join((sftp_flow, extra))
                with self.assertRaisesRegex(RuntimeError, "non-loopback"):
                    check_macos_network_log(log, measured_pids={100, 101}, sftp_port=62433)

    def test_macos_network_log_rejects_workload_child_by_name_or_measured_pid(self):
        xtask_log = "\n".join((
            "12:00:00.100 (en0, proc xtask:300, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    10.0.0.2.50000 > 93.184.216.34.443: Flags [S], seq 1, win 65535, length 0",
        ))
        with self.assertRaisesRegex(RuntimeError, "non-loopback"):
            check_macos_network_log(xtask_log)

        pid_log = "\n".join((
            "12:00:00.100 (en0, proc curl:400, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    10.0.0.2.50000 > 1.1.1.1.443: Flags [S], seq 1, win 65535, length 0",
        ))
        with self.assertRaisesRegex(RuntimeError, "non-loopback"):
            check_macos_network_log(pid_log, measured_pids={100, 400})

    def test_macos_network_log_accepts_loopback_with_sftp_port_and_ignores_sharingd(self):
        log = "\n".join((
            "12:00:00.050 (awdl0, proc sharingd:88, svc BE, out) IP6 (flowlabel 0x00000, hlim 64, next-header UDP (17) payload length: 32)",
            "    fe80::1.5353 > ff02::fb.5353: UDP, length 24",
            "12:00:00.100 (lo0, proc tauminus-deskto:100, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.50000 > 127.0.0.1.62433: Flags [S], seq 1, win 65535, length 0",
            "12:00:00.200 (lo0, proc paced_sftp:102, svc BE, in) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)",
            "    127.0.0.1.62433 > 127.0.0.1.50000: Flags [S.], seq 10, ack 2, win 65535, length 0",
        ))
        check_macos_network_log(log, measured_pids={100, 102}, sftp_port=62433)

    def test_windows_firewall_log_rejects_header_only_and_runner_only(self):
        header_only = "\n".join((
            "#Version: 1.5",
            "#Software: Microsoft Windows Firewall",
            "#Fields: date time action protocol src-ip dst-ip src-port dst-port size tcpflags tcpsyn tcpack tcpwin icmptype icmpcode info path pid",
        ))
        with self.assertRaisesRegex(RuntimeError, "no allowed workload packets"):
            check_windows_firewall_log(header_only, measured_pids={7720}, sftp_port=2222)

        runner_only = "\n".join((
            header_only,
            "2026-12-08 12:00:01 ALLOW TCP 10.0.0.2 168.63.129.16 50000 443 52 S 0 0 8192 - - - SEND 4076",
        ))
        with self.assertRaisesRegex(RuntimeError, "no allowed workload packets"):
            check_windows_firewall_log(runner_only, measured_pids={7720}, sftp_port=2222)

    def test_windows_firewall_log_rejects_external_receive_and_missing_sftp_port(self):
        ext_receive = "\n".join((
            "#Software: Microsoft Windows Firewall",
            "2026-12-08 12:00:02 ALLOW TCP 198.51.100.9 10.0.0.2 443 50001 52 S 0 0 8192 - - - RECEIVE 7720",
        ))
        with self.assertRaisesRegex(RuntimeError, "non-loopback"):
            check_windows_firewall_log(ext_receive, measured_pids={7720})

        no_port = "\n".join((
            "#Software: Microsoft Windows Firewall",
            "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 9999 52 S 0 0 8192 - - - SEND 7720",
        ))
        with self.assertRaisesRegex(RuntimeError, "outside fixture SFTP endpoint 2222"):
            check_windows_firewall_log(no_port, measured_pids={7720}, sftp_port=2222)

    def test_windows_firewall_log_rejects_unrelated_loopback_listener_alongside_sftp(self):
        for extra in (
            "2026-12-08 12:00:03 ALLOW TCP ::1 ::1 50002 80 52 S 0 0 8192 - - - SEND 7721",
            "2026-12-08 12:00:03 ALLOW TCP 127.0.0.1 127.0.0.1 50002 8080 52 S 0 0 8192 - - - SEND 7721",
        ):
            with self.subTest(extra=extra):
                log = "\n".join((
                    "#Software: Microsoft Windows Firewall",
                    "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 62433 52 S 0 0 8192 - - - SEND 7720",
                    extra,
                ))
                with self.assertRaisesRegex(RuntimeError, "outside fixture SFTP endpoint 62433"):
                    check_windows_firewall_log(log, measured_pids={7720, 7721}, sftp_port=62433)

    def test_windows_firewall_log_rejects_ipv6_and_udp_on_sftp_port_alongside_sftp(self):
        for extra in (
            "2026-12-08 12:00:03 ALLOW TCP ::1 ::1 50002 62433 52 S 0 0 8192 - - - SEND 7721",
            "2026-12-08 12:00:03 ALLOW UDP 127.0.0.1 127.0.0.1 50002 62433 52 - - - - - - - SEND 7721",
        ):
            with self.subTest(extra=extra):
                log = "\n".join((
                    "#Software: Microsoft Windows Firewall",
                    "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 62433 52 S 0 0 8192 - - - SEND 7720",
                    extra,
                ))
                with self.assertRaisesRegex(RuntimeError, "outside fixture SFTP endpoint 62433"):
                    check_windows_firewall_log(log, measured_pids={7720, 7721}, sftp_port=62433)

    def test_windows_firewall_log_accepts_loopback_with_sftp_port(self):
        log = "\n".join((
            "#Software: Microsoft Windows Firewall",
            "2026-12-08 12:00:01 ALLOW TCP 10.0.0.2 168.63.129.16 50000 443 52 S 0 0 8192 - - - SEND 4076",
            "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 62433 52 S 0 0 8192 - - - SEND 7720",
        ))
        check_windows_firewall_log(log, measured_pids={7720}, sftp_port=62433)

    def test_windows_firewall_log_rejects_unknown_path_for_measured_pid(self):
        log = "\n".join((
            "#Software: Microsoft Windows Firewall",
            "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 2222 52 S 0 0 8192 - - - FWD 7720",
        ))
        with self.assertRaisesRegex(RuntimeError, "allowed non-loopback Windows packet"):
            check_windows_firewall_log(log, measured_pids={7720})

    def test_cli_verify_extracts_measured_pids_and_sftp_port_from_mixed_json(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            mac_log = root / "mac.log"
            win_log = root / "win.log"
            mixed_json = root / "mixed.json"
            mac_log.write_text(
                "12:00:00.100 (lo0, proc custom-child:7720, svc BE, out) IP (tos 0x0, ttl 64, id 0, offset 0, flags [DF], proto TCP (6), length 64)\n"
                "    127.0.0.1.50001 > 127.0.0.1.62433: Flags [S], seq 1, win 65535, length 0\n",
                encoding="utf-8",
            )
            win_log.write_text(
                "#Software: Microsoft Windows Firewall\n"
                "2026-12-08 12:00:02 ALLOW TCP 127.0.0.1 127.0.0.1 50001 62433 52 S 0 0 8192 - - - SEND 7720\n",
                encoding="utf-8",
            )
            mixed_json.write_text(
                json.dumps({"measuredPids": [7720], "sftpPort": 62433, "downloadVerified": True}),
                encoding="utf-8",
            )
            with mock.patch.object(
                sys, "argv", ["bench_mixed.py", "--verify-macos-network", str(mac_log), "--mixed-json", str(mixed_json)],
            ):
                self.assertEqual(bench_mixed.main(), 0)
            with mock.patch.object(
                sys, "argv", ["bench_mixed.py", "--verify-windows-firewall", str(win_log), "--mixed-json", str(mixed_json)],
            ):
                self.assertEqual(bench_mixed.main(), 0)

            mixed_json.write_text(
                json.dumps({"measuredPids": [7720], "downloadVerified": True}),
                encoding="utf-8",
            )
            with mock.patch.object(
                sys, "argv", ["bench_mixed.py", "--verify-macos-network", str(mac_log), "--mixed-json", str(mixed_json)],
            ):
                self.assertEqual(bench_mixed.main(), 1)


if __name__ == "__main__":
    unittest.main()
