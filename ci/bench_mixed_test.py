# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import copy
import json
from pathlib import Path
import tempfile
import unittest

from bench_mixed import check, configure_desktop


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


if __name__ == "__main__":
    unittest.main()
