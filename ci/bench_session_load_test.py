# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

from contextlib import nullcontext
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from bench_session_load import check, cpu_percent, idle_window, main


RSS = "backend RSS < 128 MiB"
CPU = "idle CPU < 1% of one core over 60 s"


class LoadBudgetTest(unittest.TestCase):
    def setUp(self):
        self.report = {
            "attached": 64, "detached": 500, "hosts": 20, "journal_readers": 20,
            "backend_idle_peak_rss_kib": 128 * 1024, "webview_idle_peak_rss_kib": 1,
            "idle_seconds": 60, "idle_cpu_pct": 1,
            "status_ms": [1] * 37 + [99, 100, 101],
            "cap_reason": "at most 64 agent sessions can be attached at once: detach one first",
            "terminal_cap_reason": "cannot open more than 64 sessions",
        }
        self.report["one_tab_baseline"] = {
            "backend_idle_peak_rss_kib": 90_000, "webview_idle_peak_rss_kib": 100_000,
            "idle_seconds": 60, "idle_cpu_pct": 0.5,
        }

    def test_strict_budgets_and_nearest_rank(self):
        self.assertEqual(check(self.report), [])
        self.assertEqual(self.report["status_p95_ms"], 99)
        self.assertEqual(self.report["expected_misses"], {RSS: "#223", CPU: "#223"})
        for key, value, failure in (
            ("status_ms", [1] * 37 + [100] * 3, "event to Agents list p95 < 100 ms"),
            ("attached", 63, "fixture population"), ("detached", 499, "fixture population"),
            ("hosts", 19, "fixture population"), ("journal_readers", 19, "fixture population"),
            ("cap_reason", "", "65th stream refused"), ("terminal_cap_reason", "", "65th stream refused"),
        ):
            with self.subTest(key=key):
                self.assertEqual(check({**self.report, key: value}), [failure])
        for samples in ([1] * 39, [1] * 39 + [0], [1] * 39 + [float("nan")]):
            with self.assertRaises(ValueError):
                check({**self.report, "status_ms": samples})

    def run_measured(self, measured):
        def measure(_binary, _out, _scratch, report):
            report.update(measured)

        with (
            tempfile.TemporaryDirectory() as tmp,
            patch("sys.argv", ["bench", "desktop", tmp]),
            patch("bench_session_load.measure", side_effect=measure),
            patch("builtins.print") as output,
        ):
            code = main()
            saved = json.loads((Path(tmp) / "session-load.json").read_text())
        warnings = [call.args[0] for call in output.call_args_list if call.args[0].startswith("::warning::")]
        return code, saved, warnings

    def test_warns_in_actions_and_writes_the_misses_on_success(self):
        code, saved, warnings = self.run_measured(self.report)
        self.assertEqual(code, 0)
        self.assertEqual(saved["failed"], [])
        self.assertEqual(saved["expected_misses"], {RSS: "#223", CPU: "#223"})
        self.assertEqual(len(warnings), 2)
        for budget in (RSS, CPU):
            self.assertTrue(any(budget in warning and "#223" in warning for warning in warnings))

    def test_recovery_requires_removing_each_exemption(self):
        for field, below, recovered, still_missing in (
            ("backend_idle_peak_rss_kib", 128 * 1024 - 1, RSS, CPU),
            ("idle_cpu_pct", 0.99, CPU, RSS),
        ):
            with self.subTest(budget=recovered):
                report = {**self.report, field: below}
                self.assertEqual(check(report), [f"{recovered} now passes. Remove its #223 exemption."])
                self.assertEqual(report["expected_misses"], {still_missing: "#223"})
        with patch.dict("bench_session_load.EXPECTED_MISS", {CPU: "#223"}, clear=True):
            self.assertEqual(check(self.report), [RSS])

    def test_invalid_measurements_keep_a_readable_failure_report(self):
        for invalid in (None, float("inf")):
            with self.subTest(invalid=invalid):
                code, saved, warnings = self.run_measured({**self.report, "idle_seconds": invalid})
                self.assertEqual(code, 1)
                self.assertTrue(saved["failed"])
                self.assertEqual(saved["one_tab_baseline"], self.report["one_tab_baseline"])
                self.assertIsNone(saved["idle_seconds"])
                self.assertEqual(warnings, [])

    def test_invalid_idle_samples_are_fatal_in_either_window(self):
        for phase in ("one_tab_baseline", "loaded"):
            for field, value in (
                ("idle_seconds", 59.999), ("idle_seconds", float("inf")),
                ("idle_cpu_pct", -1), ("idle_cpu_pct", float("nan")),
                ("backend_idle_peak_rss_kib", 0), ("webview_idle_peak_rss_kib", 0),
            ):
                with self.subTest(phase=phase, field=field, value=value), self.assertRaises(ValueError):
                    report = {**self.report, "one_tab_baseline": self.report["one_tab_baseline"].copy()}
                    sample = report if phase == "loaded" else report[phase]
                    sample[field] = value
                    check(report)

    def test_timeout_keeps_the_completed_one_tab_sample(self):
        baseline = {"idle_seconds": 60.2, "backend_idle_peak_rss_kib": 180_000}

        process = SimpleNamespace(pid=12)
        user = SimpleNamespace(pw_name="tester")
        pwd = SimpleNamespace(getpwuid=lambda uid: user)

        def reach_phase(path, proc, seconds):
            if path.name == "sshd.pid":
                path.write_text(str(proc.pid))
            elif path.name == "idle":
                self.assertTrue((path.parent / "baseline-sampled").exists())
                (path.parent / "native.json").write_text(json.dumps({"error": "fixture stopped"}))
                raise RuntimeError("idle missing")

        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            with (
                patch("sys.argv", ["bench", "desktop", tmp]),
                patch.dict("sys.modules", {"pwd": pwd}),
                patch("os.getuid", return_value=1000, create=True),
                patch("bench_session_load.sshd_fixture", return_value=(home / "config", home)),
                patch("bench_session_load.running", side_effect=lambda *a, **kw: nullcontext(process)),
                patch("bench_session_load.wait_for", side_effect=reach_phase),
                patch("bench_session_load.idle_window", return_value=baseline) as sample,
                patch("builtins.print"),
            ):
                self.assertEqual(main(), 1)
                sample.assert_called_once_with(process.pid)
            report = json.loads((home / "session-load.json").read_text())

        self.assertEqual(report["one_tab_baseline"], baseline)
        self.assertEqual(report["failed"], ["idle missing"])
        self.assertEqual(report["native"], {"error": "fixture stopped"})
        self.assertNotIn("backend_idle_peak_rss_kib", report)

    def test_partial_native_json_preserves_the_desktop_failure(self):
        def stopped(_binary, _out, scratch, report):
            report.update(self.report)
            (scratch / "native.json").write_text("{")
            raise RuntimeError("desktop exited 1")

        with (
            tempfile.TemporaryDirectory() as tmp,
            patch("sys.argv", ["bench", "desktop", tmp]),
            patch("bench_session_load.measure", side_effect=stopped),
            patch("builtins.print"),
        ):
            self.assertEqual(main(), 1)
            saved = json.loads((Path(tmp) / "session-load.json").read_text())
        self.assertEqual(saved["failed"], ["desktop exited 1"])
        self.assertIn("could not read native.json", saved["native"]["error"])
        self.assertNotIn("expected_misses", saved)

    def test_idle_window_reports_cpu_by_webkit_process_name(self):
        web = (101, 800)
        second_web = (102, 801)
        network = (103, 802)
        samples = [
            ({(100, 799): (20, 10, "tauminus")},
             {web: (5, 20, "WebKitWebProces"), second_web: (9, 12, "WebKitWebProces"),
              network: (3, 5, "WebKitNetworkPr")}),
            ({(100, 799): (38, 10, "tauminus")},
             {web: (35, 20, "WebKitWebProces"), second_web: (39, 12, "WebKitWebProces"),
              network: (18, 5, "WebKitNetworkPr")}),
        ]
        with (
            patch("bench_session_load.process_sample", side_effect=samples),
            patch("bench_session_load.time.monotonic", side_effect=[0, 59, 60, 60]),
            patch("bench_session_load.time.sleep"),
            patch("bench_session_load.os.sysconf", create=True, return_value=100),
            patch.object(Path, "read_text", return_value=""),
        ):
            result = idle_window(100)
        self.assertEqual(result["webview_cpu_pct_by_comm"],
                         {"WebKitWebProces": 1.0, "WebKitNetworkPr": 0.25})
        self.assertEqual(result["webview_cpu_pct"], 1.25)
        self.assertEqual(result["idle_cpu_pct"], 1.55)

    def test_one_core_and_pid_reuse(self):
        self.assertEqual(cpu_percent({(1, 8): (5, 1)}, {(1, 8): (65, 1)}, 60, 100), 1)
        with self.assertRaises(RuntimeError):
            cpu_percent({(1, 8): (5, 1)}, {(1, 9): (65, 1)}, 60, 100)


if __name__ == "__main__":
    unittest.main()
