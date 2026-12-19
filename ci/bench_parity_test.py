# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import unittest
from decimal import Decimal

from bench_parity import PINS, PLATFORMS, compare, unique_keys, workloads

BASE = "a" * 40
HEAD = "b" * 40


def fixture():
    platforms = {}
    for platform in PLATFORMS:
        batches = platforms[platform] = {}
        for name, metrics in workloads(platform).items():
            pins = dict.fromkeys(PINS, "fixed")
            pins.update(refresh="60", geometry="1440x900", theme="light")
            pins["cacheProtocol"] = name if name in ("cold", "warm") else "fixed"
            values = {k: 60 if rule[0] == "fps" else 0 if rule[0] == "%" else 1
                      for k, rule in metrics.items()}
            if name == "mixed":
                values.update(idleWeb=100_000_000, peakWeb=100_000_000)
            if "inputP99" in values:
                values.update(inputP50=Decimal("0.25"), inputP95=Decimal("0.5"), inputMax=60)
            pairs = []
            for i in range(10):
                pair = [dict(sha=sha, pins=pins, valid=True, checksPassed=True,
                             evidence=f"{sha}/{platform}/{name}/{i}", values=values.copy())
                        for sha in (BASE, HEAD)]
                pairs.append(pair[::-1] if i % 2 else pair)
            batches[name] = dict(pins=pins, pairs=pairs)
    return dict(baseline=BASE, candidate=HEAD, platforms=platforms)


class Parity(unittest.TestCase):
    def setUp(self):
        self.data = fixture()
        self.pairs = self.data["platforms"]["Windows"]["mixed"]["pairs"]

    def failures(self):
        return [row for row in compare(self.data, BASE, HEAD) if row["verdict"] == "fail"]

    def test_ties_and_improvements(self):
        for i, pair in enumerate(self.pairs):
            pair[1 - i % 2]["values"].update(fps=61, inputP99=Decimal("0.75"))
        self.assertEqual(self.failures(), [])

    def test_one_regression_cannot_be_offset(self):
        for i, pair in enumerate(self.pairs):
            pair[1 - i % 2]["values"].update(fps=61, inputP95=Decimal("0.50000000000000000000000000001"))
        failure, = self.failures()
        self.assertEqual(failure["metric"], "inputP95")
        self.assertEqual(failure["delta"], Decimal("1e-29"))

    def test_wrong_revisions(self):
        with self.assertRaisesRegex(ValueError, "unexpected build"):
            list(compare(self.data, HEAD, BASE))

    def test_changed_machine_or_cache(self):
        pins = self.data["platforms"]["Windows"]["warm"]["pins"]
        pins["cacheProtocol"] = "cold"
        with self.assertRaisesRegex(ValueError, "cache protocol"):
            self.failures()
        pins.update(cacheProtocol="warm", machine="different")
        with self.assertRaisesRegex(ValueError, "machine changed"):
            self.failures()

    def test_effective_drop_can_regress_when_individual_medians_tie(self):
        for i, pair in enumerate(self.pairs[:6]):
            values = pair[1 - i % 2]["values"]
            values["gapDrop" if i % 2 else "stalledDrop"] = values["droppedShare"] = 1
        failure, = self.failures()
        self.assertEqual(failure["metric"], "droppedShare")
        values["droppedShare"] = 0
        with self.assertRaisesRegex(ValueError, "effective dropped share"):
            self.failures()

    def test_mixed_rss_cannot_understate_peak_deviation(self):
        values = self.pairs[0][1]["values"]
        values.update(idleWeb=100_000_000, peakWeb=200_000_000, maxWebDeviation=1)
        with self.assertRaisesRegex(ValueError, "inconsistent RSS"):
            self.failures()
        values.update(peakWeb=80_000_000, maxWebDeviation=20_000_000)
        self.failures()  # Busy memory can stay below idle.

    def test_mixed_rss_deviation_requires_a_positive_sample(self):
        values = self.pairs[0][1]["values"]
        values.update(idleWeb=10_000_000, peakWeb=10_000_000)
        for deviation in (10_000_000, 20_000_000):
            values.update(maxWebDeviation=deviation)
            with self.assertRaisesRegex(ValueError, "inconsistent RSS"):
                self.failures()
        values.update(peakWeb=30_000_000, maxWebDeviation=20_000_000)
        self.failures()  # The peak itself accounts for the deviation.

    def test_process_tree_requires_memory(self):
        self.data["platforms"]["Linux"]["processTree"]["pairs"][0][0]["values"]["idle30s"] = 0
        with self.assertRaisesRegex(ValueError, "invalid idle30s"):
            self.failures()

    def test_native_metrics_required(self):
        batch = self.data["platforms"]["Linux"]["full shell idle for 10 s"]
        values = batch["pairs"][0][0]["values"]
        for key in ("maxGapMs", "appBefore", "appAfter", "webBefore", "webAfter", "webSettleBand"):
            saved = values.pop(key)
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "metric mismatch"):
                self.failures()
            values[key] = saved

    def test_even_median_preserves_precision(self):
        for i, pair in enumerate(self.pairs[:5]):
            pair[1 - i % 2]["values"]["pty"] = Decimal("0.99999999999999999")
        failure, = self.failures()
        self.assertEqual(failure["delta"], Decimal("-5e-18"))

    def test_budget_outliers_even_when_medians_match(self):
        self.pairs[0][0]["values"]["inputP99"] = 50
        self.pairs[1][0]["values"]["maxWebDeviation"] = 50000001
        self.assertEqual([r["budgetFailures"] for r in self.failures()], ["baseline-1", "candidate-2"])

    def test_partial_platform_and_workload(self):
        platforms = self.data["platforms"]
        del platforms["Linux"]["editor"]
        with self.assertRaisesRegex(ValueError, "workload mismatch"):
            self.failures()
        del platforms["Linux"]
        with self.assertRaisesRegex(ValueError, "expected Linux"):
            self.failures()

    def test_per_platform_budgets(self):
        for platform in PLATFORMS:
            batches = self.data["platforms"][platform]
            for pair in batches["full shell idle for 10 s"]["pairs"]:
                for run in pair:
                    run["values"]["drop"] = 1
        self.assertEqual([row["platform"] for row in self.failures()], ["Linux", "Windows"])

    def test_producer_is_independent_of_parsed_throughput(self):
        batch = self.data["platforms"]["Windows"]["text 500 MiB in one pane"]
        for index, pair in enumerate(batch["pairs"]):
            pair[1 - index % 2]["values"].update(pty=2, producer=Decimal("0.9"))
        failure, = self.failures()
        self.assertEqual(failure["metric"], "producer")

    def test_bad_measurements_and_pins(self):
        for key, value in (("idleWeb", 0), ("inputP99", 0)):
            with self.subTest(key=key), self.assertRaises(ValueError):
                data = fixture()
                data["platforms"]["Windows"]["mixed"]["pairs"][0][0]["values"][key] = value
                list(compare(data, BASE, HEAD))
        for key in ("toolchain", "power", "refresh", "theme", "geometry"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                data = fixture()
                data["platforms"]["Windows"]["mixed"]["pins"][key] = "different"
                list(compare(data, BASE, HEAD))

    def test_missing_pair(self):
        self.pairs.pop()
        with self.assertRaisesRegex(ValueError, "ten pairs"):
            self.failures()

    def test_extra_or_missing_metric(self):
        del self.pairs[0][0]["values"]["fps"]
        with self.assertRaisesRegex(ValueError, "metric mismatch"):
            self.failures()

    def test_bundle_sizes_are_positive_whole_bytes(self):
        values = self.data["platforms"]["Windows"]["bundle"]["pairs"][0][1]["values"]
        for key, value in (("startupJs", 0), ("release", 0), ("startupGzip", Decimal("0.5"))):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "invalid " + key):
                values[key] = value
                self.failures()
            values[key] = 1

    def test_bad_samples(self):
        for value in (False, -1, None, "1", Decimal("NaN"), Decimal("Infinity")):
            self.pairs[0][0]["values"]["fps"] = value
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "invalid fps"):
                self.failures()

    def test_evidence(self):
        for field, value in (("valid", False), ("checksPassed", False), ("pins", {}),
                             ("sha", HEAD), ("evidence", self.pairs[0][1]["evidence"])):
            run = self.pairs[0][0]
            original = run[field]
            run[field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.failures()
            run[field] = original

    def test_duplicate_keys(self):
        with self.assertRaises(ValueError):
            unique_keys([("latency", 9), ("latency", 2)])


if __name__ == "__main__":
    unittest.main()
