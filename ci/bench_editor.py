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

    def metric(label, value, unit, limit, check):
        valid = type(value) in (int, float) and math.isfinite(value) and value >= 0
        passed = valid and check(value)
        observed = "unavailable"
        if valid:
            formatted = f"{value:.2f}"
            if check(float(formatted)) != passed:
                formatted = str(value)
            observed = f"{formatted} {unit}"
        rows.append((label, value if valid else None, observed, limit, passed))

    for field, label, limit in [
        ("openMs", "Open 50,000 lines", 200),
        ("unifiedMs", "Open 5,000 changed lines, unified", 300),
        ("splitMs", "Open 5,000 changed lines, side by side", 300),
    ]:
        metric(label, editor.get(field), "ms", f"< {limit}", lambda value: value < limit)
    keys = editor.get("keys") or {}
    metric("Key to rendered text, p95", keys.get("p95"), "ms", "< 16 (100 inputs)",
           lambda value: value < 16 and keys.get("n") == 100)
    for name, label in [("typing", "Typing"), ("cat", "100 MiB of terminal output")]:
        window = editor.get(name) or {}
        duration, frames = window.get("durationMs"), window.get("frames")
        valid = (window.get("source") == "xterm" and type(frames) is int and frames >= 0
                 and type(duration) in (int, float)
                 and math.isfinite(duration) and duration > 0)
        share = window.get("droppedShare")
        slots = math.floor(duration * 60 / 1000) if valid else 0
        empty = window.get("emptyRefreshSlots")
        coverage = (slots > 0 and type(empty) is int and max(0, slots - frames) <= empty <= slots
                    and type(share) in (int, float) and 0 <= share <= 1)
        metric(f"{label}, frame rate", frames * 1000 / duration if valid else None,
               "fps", "≥ 57", lambda value: value >= 57)
        metric(f"{label}, dropped frames",
               max(share, empty / slots) * 100 if coverage else None,
               "%", "≤ 5", lambda value: value <= 5)
    return rows


def main(directory):
    directory.mkdir(parents=True, exist_ok=True)
    try:
        data = json.loads((directory / "report.json").read_text(encoding="utf-8"))
        rows = measure(data)
        errors = data["editor"].get("errors", [])
    except (OSError, ValueError, KeyError, TypeError) as error:
        lines = ["### Editor budgets", "", f"Missing or invalid native editor measurements: {error}"]
        passed = False
    else:
        lines = ["### Editor budgets", "", "| Workload | Observed | Budget | Result |",
                 "|---|---:|---:|---|"]
        for label, _, observed, limit, ok in rows:
            lines.append(f"| {label} | {observed} | {limit} | {'pass' if ok else 'fail'} |")
        if errors:
            lines.extend(["", *[f"- {message}" for message in errors]])
        passed = all(row[-1] for row in rows) and not errors
    report = "\n".join(lines) + "\n"
    (directory / "editor.md").write_text(report, encoding="utf-8")
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as stream:
            stream.write(report)
    # Windows pipes may use a legacy code page. The two Markdown files keep UTF-8.
    encoding = sys.stdout.encoding or "utf-8"
    print(report.encode(encoding, errors="backslashreplace").decode(encoding))
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1])))
