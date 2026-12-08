# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import contextlib
import io
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from bench_summary import SCENARIOS, main


class BudgetGate(unittest.TestCase):
    def setUp(self):
        cleanup = tempfile.TemporaryDirectory()
        self.addCleanup(cleanup.cleanup)
        self.out = Path(cleanup.name)
        (self.out / "launched_ms").write_text("0")
        self.scenarios = []
        self.samples = []
        for i, name in enumerate(SCENARIOS):
            start = 100_000 * (i + 1)
            self.scenarios.append({
                "name": name, "startedAt": start, "endedAt": start + 10_000,
                "frames": 600, "droppedShare": 0, "maxGapMs": 17, "completed": True,
                "latencyMs": {"n": 20, "p50": 10, "p95": 12, "p99": 25, "max": 30},
            })
            self.samples.extend([[start, 1024, 100_000], [start + 30_000, 1024, 100_000]])

    def run_gate(self, system="Linux", **report_fields):
        (self.out / "report.json").write_text(json.dumps({
            "userAgent": "bench-fixture", "firstOutputAt": 10, "idleUntil": 100_000,
            "grid": {"cols": 80, "rows": 24}, "scenarios": self.scenarios,
            **report_fields,
        }))
        (self.out / "samples.csv").write_text("".join(
            f"{at},{app},{web}\n" for at, app, web in self.samples
        ))
        with contextlib.redirect_stdout(io.StringIO()):
            code = main(self.out, system)
        return code, (self.out / "summary.md").read_text()

    def test_fatal_setup_report_fails_even_without_measurements(self):
        (self.out / "report.json").write_text(json.dumps({"error": "The benchmark needs four ready terminals"}))
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(main(self.out), 1)
        self.assertIn("four ready terminals", (self.out / "summary.md").read_text())
        self.assertIn("failures", json.loads((self.out / "summary.json").read_text()))

    def test_editor_failure_preserves_all_terminal_scenarios(self):
        code, _ = self.run_gate(editor={"error": "Editor pane hidden"})
        self.assertEqual(code, 0)
        scenarios = json.loads((self.out / "summary.json").read_text())["scenarios"]
        self.assertEqual([scenario["name"] for scenario in scenarios], list(SCENARIOS))
        self.assertTrue(all(scenario["completed"] for scenario in scenarios))

    def test_native_gate_requires_spinner_evidence_and_archived_reports_remain_readable(self):
        for mode, expected in [(None, 1), ("static (reduced motion)", 1), ("animated", 0)]:
            with self.subTest(mode=mode):
                fields = {} if mode is None else {"spinnerMode": mode}
                archival_status, _ = self.run_gate(**fields)
                if mode is None:
                    self.assertEqual(archival_status, 0)
                run = subprocess.run(
                    [sys.executable, str(Path(__file__).with_name("bench_summary.py")),
                     str(self.out), "--require-animated-spinner"],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(run.returncode, expected)
                data = json.loads((self.out / "summary.json").read_text())
                self.assertEqual(len(data["scenarios"]), len(SCENARIOS))
                if expected:
                    reason = next(f for f in data["failures"] if "requires an animated spinner" in f)
                    self.assertIn(reason, run.stdout)
                    self.assertIn(reason, (self.out / "summary.md").read_text())

    def test_thresholds_use_unrounded_values(self):
        self.scenarios[2]["droppedShare"] = 0.04999
        self.scenarios[3]["latencyMs"]["p99"] = 49.999
        self.samples[-1][2] += 50 * 1024
        self.assertEqual(self.run_gate()[0], 0)
        self.scenarios[2]["droppedShare"] = 0.05
        self.scenarios[3]["latencyMs"]["p99"] = 50
        self.samples[-1][2] += 1
        code, text = self.run_gate()
        self.assertEqual(code, 1)
        for item in ("text 500 MiB in one pane: 5.", "busy spinner: input latency p99 50", "round 3: webview RSS changed"):
            self.assertIn(item, text)

    def test_only_animated_presentation_satisfies_spinner_coverage(self):
        code, text = self.run_gate(spinnerMode="static (reduced motion)")
        self.assertEqual(code, 1)
        self.assertIn("requires an animated spinner", text)
        self.assertIn("busy spinner (static (reduced motion)) | yes", text)
        code, text = self.run_gate(spinnerMode="animated")
        self.assertEqual(code, 0)
        self.assertIn("busy spinner (animated) | yes", text)
        code, text = self.run_gate(spinnerMode="animated", reducedMotionRequested=True)
        self.assertEqual(code, 0)
        self.assertIn("busy spinner (animated, reduced motion requested)", text)
        code, text = self.run_gate(spinnerMode="animated", reducedMotionRequested=False)
        self.assertEqual(code, 0)
        self.assertIn("busy spinner (animated, reduced motion not requested)", text)
        code, text = self.run_gate()
        self.assertEqual(code, 0)
        self.assertIn("busy spinner (presentation unrecorded) | yes", text)

    def test_idle_measurement_is_platform_specific(self):
        self.scenarios[1]["droppedShare"] = 0.0001
        self.assertEqual(self.run_gate("Darwin")[0], 0)
        for system in ("Linux", "Windows"):
            self.assertIn("idle budget 0%", self.run_gate(system)[1])

    def test_missing_evidence_fails_even_with_a_report(self):
        self.scenarios[2]["latencyMs"].update(n=0, p99=None)
        self.scenarios[3]["completed"] = False
        del self.samples[-1]
        del self.scenarios[0]
        code, text = self.run_gate()
        self.assertEqual(code, 1)
        for item in ("Scenario order or coverage", "p99 None", "workload did not complete", "missing post-round"):
            self.assertIn(item, text)


if __name__ == "__main__":
    unittest.main()
