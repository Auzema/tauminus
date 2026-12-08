# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from bench_editor import main, measure


def report():
    window = {"durationMs": 1000, "frames": 60, "droppedShare": 0}
    return {"editor": {"openMs": 199.99, "unifiedMs": 299.99, "splitMs": 299.99,
                       "keys": {"p95": 15.999, "n": 100},
                       "typing": dict(window), "cat": dict(window)}}


class EditorGate(unittest.TestCase):
    def test_meets_budgets(self):
        self.assertTrue(all(row[-1] for row in measure(report())))

    def test_cost_and_coverage_limits(self):
        for key, field, value in [
            ("openMs", None, 200), ("unifiedMs", None, 300), ("splitMs", None, 300),
            ("keys", "p95", 16), ("keys", "n", 99),
            ("typing", "frames", 56), ("cat", "droppedShare", 0.05001),
        ]:
            with self.subTest(key=key, field=field):
                example = report()
                if field:
                    example["editor"][key][field] = value
                else:
                    example["editor"][key] = value
                self.assertFalse(all(row[-1] for row in measure(example)))

    def test_missing_report_fails_and_publishes_the_reason(self):
        with tempfile.TemporaryDirectory() as folder:
            out = Path(folder) / "bench"
            summary = Path(folder) / "summary.md"
            with patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}):
                self.assertEqual(main(out), 1)
            self.assertIn("Missing or invalid native editor measurements", summary.read_text())
            self.assertEqual(summary.read_bytes(), (out / "editor.md").read_bytes())

    def test_report_preserves_the_editor_failure_in_both_summaries(self):
        reason = "The editor's 100 MiB flood did not finish"
        with tempfile.TemporaryDirectory() as folder:
            out = Path(folder)
            (out / "report.json").write_text(json.dumps({"editor": {"error": reason}}))
            summary = out / "step-summary.md"
            with patch.dict(os.environ, {"GITHUB_STEP_SUMMARY": str(summary)}):
                self.assertEqual(main(out), 1)
            self.assertIn(reason, (out / "editor.md").read_text(encoding="utf-8"))
            self.assertEqual(summary.read_bytes(), (out / "editor.md").read_bytes())

    def test_missing_or_empty_workload(self):
        with self.assertRaises(KeyError):
            measure({})
        example = report()
        example["editor"]["cat"]["frames"] = 0
        with self.assertRaises(ValueError):
            measure(example)
