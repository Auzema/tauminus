# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Check the unrounded ADR 0041 measurements from the native webview."""
import json
import math
import os
import sys
from pathlib import Path


def measure(report):
    editor = report["editor"]
    if "error" in editor:
        raise ValueError(editor["error"])
    rows = []
    def metric(label, value, unit, limit, passed):
        if not isinstance(value, (int, float)) or not math.isfinite(value) or value < 0:
            raise ValueError(f"Missing or invalid measurement for {label}: {value!r}")
        rows.append((label, value, unit, limit, passed))

    for field, label, limit in [
        ("openMs", "Open 50,000 lines", 200),
        ("unifiedMs", "Open 5,000 changed lines, unified", 300),
        ("splitMs", "Open 5,000 changed lines, side by side", 300),
    ]:
        value = editor[field]
        metric(label, value, "ms", f"< {limit}", value < limit)
    keys = editor["keys"]
    metric("Key to rendered text, p95", keys["p95"], "ms", "< 16 (100 inputs)",
           keys["p95"] < 16 and keys["n"] == 100)
    for name, label in [("typing", "Typing"), ("cat", "100 MiB of terminal output")]:
        window = editor[name]
        if window["durationMs"] <= 0 or window["frames"] <= 0:
            raise ValueError(f"Empty frame window for {label}")
        fps = window["frames"] * 1000 / window["durationMs"]
        dropped = window["droppedShare"] * 100
        metric(f"{label}, frame rate", fps, "fps", "≥ 57", fps >= 57)
        metric(f"{label}, dropped frames", dropped, "%", "≤ 5", dropped <= 5)
    return rows


def main(directory):
    directory.mkdir(parents=True, exist_ok=True)
    try:
        rows = measure(json.loads((directory / "report.json").read_text(encoding="utf-8")))
    except (OSError, ValueError, KeyError, TypeError) as error:
        lines = ["### Editor budgets", "", f"Missing or invalid native editor measurements: {error}"]
        passed = False
    else:
        lines = ["### Editor budgets", "", "| Workload | Observed | Budget | Result |",
                 "|---|---:|---:|---|"]
        for label, value, unit, limit, ok in rows:
            lines.append(f"| {label} | {value:.2f} {unit} | {limit} | {'pass' if ok else 'fail'} |")
        passed = all(row[-1] for row in rows)
    report = "\n".join(lines) + "\n"
    (directory / "editor.md").write_text(report, encoding="utf-8")
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as stream:
            stream.write(report)
    print(report)
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1])))
