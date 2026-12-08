# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

from contextlib import nullcontext
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from bench_session_load import check, cpu_percent, main


class LoadBudgetTest(unittest.TestCase):
    def setUp(self):
        self.report = {
            "attached": 64, "detached": 500, "hosts": 20, "journal_readers": 20,
            "backend_idle_peak_rss_kib": 128 * 1024 - 1, "webview_idle_peak_rss_kib": 1,
            "idle_seconds": 60, "idle_cpu_pct": 0.99,
            "status_ms": [1] * 37 + [99, 100, 101],
            "cap_reason": "at most 64 agent sessions can be attached at once: detach one first",
            "terminal_cap_reason": "cannot open more than 64 sessions",
        }

    def test_strict_budgets_and_nearest_rank(self):
        self.assertEqual(check(self.report), [])
        self.assertEqual(self.report["status_p95_ms"], 99)
        for key, limit in (
            ("backend_idle_peak_rss_kib", 128 * 1024), ("idle_cpu_pct", 1),
            ("idle_seconds", 59.999), ("status_ms", [1] * 37 + [100] * 3),
            ("journal_readers", 19), ("webview_idle_peak_rss_kib", 0),
        ):
            with self.subTest(key=key):
                self.assertEqual(len(check({**self.report, key: limit})), 1)
        with self.assertRaises(ValueError):
            check({**self.report, "status_ms": [1] * 39})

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

    def test_one_core_and_pid_reuse(self):
        self.assertEqual(cpu_percent({(1, 8): (5, 1)}, {(1, 8): (65, 1)}, 60, 100), 1)
        with self.assertRaises(RuntimeError):
            cpu_percent({(1, 8): (5, 1)}, {(1, 9): (65, 1)}, 60, 100)


if __name__ == "__main__":
    unittest.main()
