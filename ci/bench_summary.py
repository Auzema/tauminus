# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Summarizes one benchmark run for docs/benchmarks.md and the job summary.

Inputs, in the run's output directory:
  report.json   written by the app's benchmark page (src/bench/run.ts)
  samples.csv   epoch_ms,app_kib,web_kib, one row a second, from the CI script
  launched_ms   epoch ms just before the app was started

Writes summary.json and summary.md next to them and prints the Markdown.
"""

import argparse
import csv
import json
import math
import platform
import sys
from pathlib import Path


def mib(kib):
    return round(kib / 1024)


def ms(value):
    return "n/a" if value is None else round(value)


BLANK = "blank page for 10 s"
IDLE = "full shell idle for 10 s"
TEXT = "text 500 MiB in one pane"
SPINNER = "text 500 MiB with busy spinner"
ROUNDS = [f"yes for 60 s in three panes, round {i}" for i in (1, 2, 3)]
SCENARIOS = [BLANK, IDLE, TEXT, SPINNER, *ROUNDS]


def main(directory, system=None, *, require_animated_spinner=False):
    out = Path(directory)
    report = json.loads((out / "report.json").read_text())
    if "error" in report:
        failure = f"Benchmark stopped: {report['error']}"
        (out / "summary.json").write_text(json.dumps({"failures": [failure]}), encoding="utf-8")
        (out / "summary.md").write_text(failure + "\n", encoding="utf-8")
        print(failure)
        return 1
    launched = int((out / "launched_ms").read_text().strip())
    system = system or platform.system()
    samples = []
    with open(out / "samples.csv", newline="") as file:
        for row in csv.reader(file):
            if len(row) == 3 and row[0].isdigit():
                samples.append((int(row[0]), int(row[1]), int(row[2])))

    def total(sample):
        return sample[1] + sample[2]

    def last_before(at):
        earlier = [s for s in samples if s[0] <= at]
        return earlier[-1] if earlier else None

    def between(start, end):
        return [s for s in samples if start <= s[0] <= end]

    summary = {
        "userAgent": report["userAgent"],
        "coldStartMs": round(report["firstOutputAt"] - launched),
        "grid": report["grid"],
        "platform": system,
        "spinnerMode": report.get("spinnerMode"),
        "reducedMotionRequested": report.get("reducedMotionRequested"),
        "scenarios": [],
        "failures": [],
    }
    idle = last_before(report["idleUntil"])
    if idle:
        summary["idle"] = {"appMiB": mib(idle[1]), "webMiB": mib(idle[2]), "totalMiB": mib(total(idle))}
    failures = summary["failures"]
    spinner = report.get("spinnerMode")
    if (require_animated_spinner or "spinnerMode" in report) and spinner != "animated":
        failures.append(f"{SPINNER}: measured {spinner or 'presentation unrecorded'}, requires an animated spinner")
    names = [s["name"] for s in report["scenarios"]]
    if names != SCENARIOS:
        failures.append(f"Scenario order or coverage: expected {SCENARIOS}, measured {names}")
    previous_round = None
    for scenario in report["scenarios"]:
        before = last_before(scenario["startedAt"])
        during = between(scenario["startedAt"], scenario["endedAt"])
        after = last_before(scenario["endedAt"] + 25_000)
        settle = between(scenario["endedAt"] + 5_000, scenario["endedAt"] + 25_000)
        entry = {
            "name": scenario["name"],
            "completed": scenario["completed"],
            "seconds": round((scenario["endedAt"] - scenario["startedAt"]) / 1000, 1),
            "droppedPercent": round(scenario["droppedShare"] * 100, 1),
            "fps": round(scenario["frames"] / max(0.001, (scenario["endedAt"] - scenario["startedAt"]) / 1000), 1),
            "maxGapMs": round(scenario["maxGapMs"]),
            "latencyMs": scenario["latencyMs"],
        }
        if before and after and during:
            entry["webMiB"] = {
                "before": mib(before[2]),
                "peak": mib(max(s[2] for s in during)),
                "after": mib(after[2]),
            }
            entry["appMiB"] = {"before": mib(before[1]), "after": mib(after[1])}
        if settle:
            # How far the webview's memory moved once the run was over.
            entry["webSettleBandMiB"] = mib(max(s[2] for s in settle) - min(s[2] for s in settle))
        name = scenario["name"]
        if not scenario["completed"]:
            failures.append(f"{name}: workload did not complete")
        dropped = scenario["droppedShare"]
        if scenario["frames"] <= 0 or not math.isfinite(dropped) or not 0 <= dropped < 0.05:
            failures.append(f"{name}: {dropped * 100:.4f}% dropped over {scenario['frames']} frames, budget <5%")
        if name == IDLE and system in ("Linux", "Windows") and dropped != 0:
            failures.append(f"{name}: {dropped * 100:.4f}% dropped, idle budget 0% on {system}")
        if name not in (BLANK, IDLE):
            p99 = scenario["latencyMs"].get("p99")
            if not scenario["latencyMs"]["n"] or p99 is None or not math.isfinite(p99) or not 0 <= p99 < 50:
                failures.append(f"{name}: input latency p99 {p99} ms, budget <50 ms")
        if name in ROUNDS:
            # A post-round sample must land in this round's own settling period.
            # Compare the two measured working sets before rounding for the table.
            if not settle or settle[-1][2] <= 0:
                failures.append(f"{name}: missing post-round webview RSS")
                previous_round = None
            else:
                current = settle[-1][2]
                if previous_round is not None:
                    delta = (current - previous_round) / 1024
                    entry["webDeltaMiB"] = round(delta, 2)
                    if abs(delta) > 50:
                        failures.append(f"{name}: webview RSS changed by {delta:+.4f} MiB from the prior round, budget <=50 MiB")
                previous_round = current
        summary["scenarios"].append(entry)
    if report.get("textSeconds") is not None:
        summary["textMiBPerSecond"] = round(500 / report["textSeconds"], 1)

    (out / "summary.json").write_text(json.dumps(summary, indent=2))
    lines = [
        f"### {summary['userAgent']}",
        "",
        f"- Cold start, exec to first shell output: {summary['coldStartMs']} ms",
        f"- Pane grid: {summary['grid']['cols']} x {summary['grid']['rows']}",
    ]
    if "idle" in summary:
        idle = summary["idle"]
        lines.append(
            f"- Idle, one local tab: app {idle['appMiB']} MiB, webview {idle['webMiB']} MiB, total {idle['totalMiB']} MiB RSS"
        )
    lines += [
        "",
        "| Scenario | Done | Time | Frames per s | Dropped frames | Latency p50 / p95 / p99 / max | Webview RSS before / peak / after | Band after |",
        "|---|---|---|---|---|---|---|---|",
    ]
    for entry in summary["scenarios"]:
        latency = entry["latencyMs"]
        web = entry.get("webMiB")
        memory = f"{web['before']} / {web['peak']} / {web['after']} MiB" if web else "n/a"
        name = entry["name"]
        if name == SPINNER:
            mode = summary["spinnerMode"] or "presentation unrecorded"
            requested = summary["reducedMotionRequested"]
            if requested is not None:
                mode += ", reduced motion requested" if requested else ", reduced motion not requested"
            name = f"{name} ({mode})"
        lines.append(
            f"| {name} | {'yes' if entry['completed'] else 'no'} | {entry['seconds']} s | {entry['fps']} "
            f"| {entry['droppedPercent']}% | {ms(latency['p50'])} / {ms(latency['p95'])} / {ms(latency.get('p99'))} / {ms(latency['max'])} ms (n={latency['n']}) "
            f"| {memory} | {entry.get('webSettleBandMiB', 'n/a')} MiB |"
        )
    if failures:
        lines += ["", "### Missed budgets", "", *[f"- {failure}" for failure in failures]]
    text = "\n".join(lines) + "\n"
    (out / "summary.md").write_text(text)
    print(text)
    return 1 if failures else 0


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--require-animated-spinner", action="store_true",
                        help="require recorded evidence of the animated workload on a native run")
    args = parser.parse_args()
    sys.exit(main(args.directory, require_animated_spinner=args.require_animated_spinner))
