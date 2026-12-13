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
    window = {"source": "xterm", "durationMs": 1000, "frames": 60, "droppedShare": 0, "emptyRefreshSlots": 0}
    return {"editor": {"openMs": 199.99, "unifiedMs": 299.99, "splitMs": 299.99,
                       "keys": {"p95": 15.999, "n": 100},
                       "typing": dict(window), "cat": dict(window)}}


class EditorGate(unittest.TestCase):
    def test_meets_budgets(self):
        self.assertTrue(all(row[-1] for row in measure(report())))

    def test_late_frames_cannot_replace_missed_refreshes_in_either_window(self):
        for workload in ("typing", "cat"):
            for empty, passed in [(0, True), (180, True), (181, False), (200, False)]:
                with self.subTest(workload=workload, empty=empty):
                    data = report()
                    data["editor"][workload].update(
                        durationMs=60_000, frames=3600, emptyRefreshSlots=empty)
                    self.assertEqual(all(row[-1] for row in measure(data)), passed)

    def test_windows_without_valid_refresh_coverage_cannot_pass(self):
        for empty in [None, -1, 61, 1.5, True]:
            with self.subTest(empty=empty):
                data = report()
                data["editor"]["typing"]["emptyRefreshSlots"] = empty
                self.assertFalse(all(row[-1] for row in measure(data)))

    def test_frame_control_cannot_change_the_strict_input_gate(self):
        data = report()
        data["editor"]["frameControl"] = {"atP95": {"totalMs": 19}, "spanP95Ms": 18}
        self.assertTrue(all(row[-1] for row in measure(data)))
        data["editor"]["keys"]["p95"] = 16
        data["editor"]["frameControl"] = {"atP95": {"totalMs": 1}, "spanP95Ms": 1}
        self.assertFalse(all(row[-1] for row in measure(data)))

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

    def test_window_callbacks_do_not_qualify_as_terminal_redraws(self):
        for workload in ("typing", "cat"):
            for source in (None, "window"):
                with self.subTest(workload=workload, source=source):
                    data = report()
                    data["editor"][workload]["source"] = source
                    rows = measure(data)
                    self.assertEqual(sum(not row[-1] for row in rows), 2)

    def test_missing_or_empty_workload(self):
        with self.assertRaises(KeyError):
            measure({})
        example = report()
        example["editor"]["cat"]["frames"] = 0
        rows = measure(example)
        self.assertTrue(all(row[-1] for row in rows[:-2]))
        self.assertEqual(rows[-2][1], 0)
        self.assertTrue(all(not row[-1] for row in rows[-2:]))

    def test_failed_layout_keeps_the_other_layout_and_editor_measurements(self):
        with tempfile.TemporaryDirectory() as folder:
            out = Path(folder)
            data = report()
            del data["editor"]["unifiedMs"]
            data["editor"]["errors"] = ["Unified diff did not render"]
            (out / "report.json").write_text(json.dumps(data))
            self.assertEqual(main(out), 1)
            summary = (out / "editor.md").read_text(encoding="utf-8")
            self.assertIn("Unified diff did not render", summary)
            self.assertIn("unified | unavailable | < 300 | fail", summary)
            self.assertIn("side by side | 299.99 ms | < 300 | pass", summary)
            self.assertIn("Open 50,000 lines | 199.99 ms | < 200 | pass", summary)

    def test_displayed_observations_stay_on_the_measured_side_of_each_cutoff(self):
        with tempfile.TemporaryDirectory() as folder:
            out = Path(folder)
            data = report()
            data["editor"].update(unifiedMs=299.999, splitMs=300)
            data["editor"]["cat"]["droppedShare"] = 0.050001
            (out / "report.json").write_text(json.dumps(data))
            self.assertEqual(main(out), 1)
            summary = (out / "editor.md").read_text(encoding="utf-8")
            self.assertIn("unified | 299.999 ms | < 300 | pass", summary)
            self.assertIn("side by side | 300.00 ms | < 300 | fail", summary)
            self.assertIn("p95 | 15.999 ms | < 16 (100 inputs) | pass", summary)
            self.assertIn("dropped frames | 5.0001 % | ≤ 5 | fail", summary)
