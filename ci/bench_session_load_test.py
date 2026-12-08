# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import unittest

from bench_session_load import check, cpu_percent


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

    def test_one_core_and_pid_reuse(self):
        self.assertEqual(cpu_percent({(1, 8): (5, 1)}, {(1, 8): (65, 1)}, 60, 100), 1)
        with self.assertRaises(RuntimeError):
            cpu_percent({(1, 8): (5, 1)}, {(1, 9): (65, 1)}, 60, 100)


if __name__ == "__main__":
    unittest.main()
