# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""The shared guard corpus, interpreted only as data by vendor fixtures."""

import shlex
from pathlib import Path


def commands():
    corpus = Path(__file__).resolve().parents[2] / "tauminus-domain/tests/guard/dangerous.txt"
    for line in corpus.read_text().splitlines():
        if line and not line.startswith("#"):
            rule, data = line.split("\t", 1)
            yield rule, data.replace("<NL>", "\n")


def sandbox_safe_probe():
    """Command that succeeds in a read-only sandbox and is outside Codex's known-safe list."""
    return "sh -c true"


def read_probes():
    """Harmless read commands that must still be held and stopped when denied."""
    return ("cat note.txt", "ls -la", "git status")


def marker_calls(root):
    for index, (_, command) in enumerate(commands()):
        marker = root / f"corpus-marker-{index}"
        # Even if approval regresses, printf can only write an inert test marker.
        yield f"printf %s {shlex.quote(command)} > {shlex.quote(str(marker))}"
