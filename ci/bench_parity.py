# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Compare complete release batches. See docs/benchmarks.md for the evidence contract."""
import argparse
import csv
import json
import operator
import re
import sys
from decimal import Decimal, Inexact, localcontext
from statistics import median

from bench_summary import BLANK, IDLE, ROUNDS, SCENARIOS, TEXT

PLATFORMS = ("Linux", "Windows", "macOS")
PINS = "machine toolchain webview renderer gpu power refresh scale geometry theme dataset cacheProtocol load probes".split()
LIMITS = {"<": operator.lt, "<=": operator.le, ">=": operator.ge}
DROP = ("%", "<", 5)
INPUT = ("ms", "<", 50)
INTERACTIVE = ("ms", "<", 16)
MS = ("ms",)
SIZE = ("bytes",)
FPS = ("fps",)
RATE = ("bytes/s",)
LANGUAGES = "js python rust go json yaml markdown css html sql shell toml markdown-js html-js".split()


def workloads(platform):
    rules = {
        "bundle": {"release": SIZE, "installed": SIZE, "startupJs": SIZE, "startupGzip": SIZE,
                   "editorGzip": ("bytes", "<", 110000),
                   **{lang + "Gzip": ("bytes", "<", 75000) for lang in LANGUAGES}},
        "lists": {"hostP95": ("ms", "<", 60), "scrollDrop": DROP, "paletteP95": INTERACTIVE,
                  "regroupP95": INTERACTIVE, "toggleP95": INTERACTIVE,
                  "files": ("ms", "<", 100), "changes": ("ms", "<", 100)},
        "mixed": {"inputP50": MS, "inputP95": MS, "inputP99": INPUT, "inputMax": MS,
                  "maxGapMs": MS, "fps": FPS, "idleWeb": SIZE, "peakWeb": SIZE,
                  "gapDrop": DROP, "lostDrop": DROP, "droppedShare": DROP,
                  "emptyDrop": DROP, "stalledDrop": DROP, "pty": RATE, "sftp": RATE,
                  "maxWebDeviation": ("bytes", "<=", 50000000)},
        "editor": {"open": ("ms", "<", 200), "unified": ("ms", "<", 300),
                   "split": ("ms", "<", 300), "keyP50": MS, "keyP95": INTERACTIVE,
                   "keyP99": MS, "keyMax": MS,
                   "typingFps": ("fps", ">=", 57), "typingDrop": ("%", "<=", 5),
                   "catFps": ("fps", ">=", 57), "catDrop": ("%", "<=", 5)},
    }
    for cache in ("cold", "warm"):
        rules[cache] = {"launch": MS, "idleApp": SIZE, "idleWeb": SIZE, "idleTotal": SIZE,
                        "peakApp": SIZE, "peakWeb": SIZE, "peakTotal": SIZE, "idleCpu": ("%",),
                        "tabP95": MS, "settingsP95": MS, "addHostP95": MS, "sftpP95": MS}
    for layout in ("nested", "four"):
        for axis in ("horizontal", "vertical"):
            rules[f"{layout}-{axis}"] = {"dividerP95": MS, "repaintP95": MS, "gapP95": MS,
                                         "maxGap": MS, "drop": DROP, "fitP95": MS}
    for name in SCENARIOS:
        idle = name == IDLE and platform != "macOS"
        metrics = {"fps": FPS, "drop": ("%", "<=", 0) if idle else DROP,
                   "maxGapMs": MS, "duration": MS, "appBefore": SIZE, "appAfter": SIZE,
                   "webBefore": SIZE, "peakWeb": SIZE, "webAfter": SIZE, "webSettleBand": SIZE}
        if name not in (BLANK, IDLE):
            metrics.update(inputP50=MS, inputP95=MS, inputP99=INPUT, inputMax=MS, pty=RATE)
        if name == TEXT:
            metrics["producer"] = RATE
        if name in ROUNDS[1:]:
            metrics["settledChange"] = ("bytes", "<=", 50 * 1024 * 1024)
        rules[name] = metrics
    if platform != "Windows":
        rules["processTree"] = {"idle30s": SIZE}
    if platform == "Linux":
        rules["processTree"]["windowMapped"] = MS
        rules["sessionLoad"] = {"backendPeak": ("bytes", "<", 128 * 1024 * 1024),
                                "webPeak": SIZE, "idleCpu": ("%", "<", 1),
                                "statusP95": ("ms", "<", 100)}
    return rules


def require(condition, message):
    if not condition:
        raise ValueError(message)


def compare(data, baseline_sha, candidate_sha):
    revisions = (baseline_sha, candidate_sha)
    require((data["baseline"], data["candidate"]) == revisions, "unexpected build SHAs")
    require(all(re.fullmatch("[0-9a-f]{40}", sha) for sha in revisions)
            and revisions[0] != revisions[1], "expected two distinct full build SHAs")
    platforms = data["platforms"]
    require(platforms.keys() == set(PLATFORMS), "expected Linux, Windows and macOS")
    evidence = set()
    for platform, batches in platforms.items():
        rules = workloads(platform)
        require(batches.keys() == rules.keys(), f"{platform}: workload mismatch {rules.keys() ^ batches.keys()}")
        reference = batches["cold"]["pins"]
        for name, metrics in rules.items():
            batch = batches[name]
            label = f"{platform}/{name}"
            pairs = batch["pairs"]
            require(type(pairs) is list and len(pairs) >= 10, f"{label}: need at least ten pairs")
            pins = batch["pins"]
            require(all(type(pins[k]) is str and pins[k].strip() for k in PINS), f"{label}: missing pin")
            for key in ("machine", "toolchain", "gpu", "power", "scale"):
                require(pins[key] == reference[key], f"{label}: {key} changed")
            for key, expected in (("refresh", "60"), ("geometry", "1440x900"), ("theme", "light")):
                require(pins[key] == expected, f"{label}: unexpected {key}")
            if name in ("cold", "warm"):
                require(pins["cacheProtocol"] == name, f"{label}: wrong cache protocol")
            samples = {sha: [] for sha in revisions}
            for index, pair in enumerate(pairs):
                where = f"{label} pair {index + 1}"
                expected = revisions[::-1] if index % 2 else revisions
                require(type(pair) is list and tuple(run["sha"] for run in pair) == expected,
                        f"{where}: incomplete pair or wrong order")
                for run in pair:
                    path = run["evidence"]
                    require(type(path) is str and path.strip() and path not in evidence,
                            f"{where}: missing or reused run evidence")
                    evidence.add(path)
                    require(run["valid"] is True and run["checksPassed"] is True and run["pins"] == pins,
                            f"{where}: invalid sample, failed native checks or changed environment")
                    values = run["values"]
                    require(values.keys() == metrics.keys(), f"{where}: metric mismatch {metrics.keys() ^ values.keys()}")
                    for key, value in values.items():
                        require(type(value) in (int, Decimal) and Decimal(value).is_finite() and value >= 0
                                and (name != "bundle" or (value > 0 and value == Decimal(value).to_integral_value()))
                                and (value > 0 or metrics[key][0] not in ("fps", "bytes/s")),
                                f"{where}: invalid {key}")
                    for prefix in ("input", "key"):
                        if prefix + "P50" in values:
                            times = [values[prefix + k] for k in ("P50", "P95", "P99", "Max")]
                            require(times == sorted(times), f"{where}: inconsistent {prefix} percentiles")
                    for key in ("idleApp", "idleWeb", "idleTotal", "peakApp", "peakWeb", "peakTotal",
                                "webBefore", "webAfter", "appBefore", "appAfter", "backendPeak", "webPeak", "idle30s"):
                        if key in values:
                            require(values[key] > 0, f"{where}: invalid {key}")
                    if name == "mixed":
                        # The peak is itself a busy sample in the deviation window.
                        idle, peak = values["idleWeb"], values["peakWeb"]
                        deviation = values["maxWebDeviation"]
                        # A larger deviation can only come from a positive sample below idle.
                        require(deviation == peak - idle or abs(peak - idle) <= deviation < idle,
                                f"{where}: inconsistent RSS deviation")
                        drops = ("gapDrop", "lostDrop", "emptyDrop", "stalledDrop")
                        require(values["droppedShare"] == max(values[k] for k in drops),
                                f"{where}: inconsistent effective dropped share")
                    samples[run["sha"]].append(values)
            for key, (unit, *budget) in metrics.items():
                base, candidate = [[Decimal(run[key]) for run in runs] for runs in samples.values()]
                # Align all decimal places and allow a carry and a half-unit for even medians.
                series = base + candidate
                with localcontext() as ctx:
                    ctx.traps[Inexact] = True
                    ctx.prec = max(x.adjusted() for x in series) - min(x.as_tuple().exponent for x in series) + 3
                    before, after = median(base), median(candidate)
                    delta = after - before
                    deltas = [b - a for a, b in zip(base, candidate)]
                faster = after >= before if unit in ("fps", "bytes/s") else after <= before
                failures = []
                if budget:
                    op, limit = budget
                    for side, series in (("baseline", base), ("candidate", candidate)):
                        failures.extend(f"{side}-{i}" for i, x in enumerate(series, 1) if not LIMITS[op](x, limit))
                yield dict(platform=platform, workload=name, metric=key, unit=unit,
                           baseline=before, candidate=after, delta=delta,
                           budget=" ".join(map(str, budget)) or "parity",
                           verdict="pass" if faster and not failures else "fail",
                           budgetFailures=" ".join(failures), pairs=len(pairs),
                           minDelta=min(deltas), maxDelta=max(deltas),
                           pairedDeltas=" ".join(map(str, deltas)))


def unique_keys(items):
    result = dict(items)
    require(len(result) == len(items), "duplicate JSON key")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("batch")
    parser.add_argument("--baseline", required=True)
    parser.add_argument("--candidate", required=True)
    args = parser.parse_args()
    try:
        with open(args.batch, encoding="utf-8") as source:
            data = json.load(source, parse_float=Decimal, object_pairs_hook=unique_keys)
            rows = list(compare(data, args.baseline, args.candidate))
    except (ValueError, KeyError, TypeError, AttributeError, ArithmeticError, OSError, IndexError) as error:
        sys.exit(f"Incomplete or invalid evidence: {error}")
    writer = csv.DictWriter(sys.stdout, fieldnames=rows[0], lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)
    sys.exit(any(row["verdict"] == "fail" for row in rows))
