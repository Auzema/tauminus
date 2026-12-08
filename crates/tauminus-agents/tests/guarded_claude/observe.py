#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Observe one invocation by the real CLI. Each hook process writes its own file."""

import json
from pathlib import Path
import sys
import tempfile

if "--probe" in sys.argv:
    sys.exit(0)
payload = json.load(sys.stdin)
directory = Path(__file__).parent
with tempfile.NamedTemporaryFile(mode="w", dir=directory, prefix="observed-", delete=False) as out:
    json.dump(payload, out)
print("Tauminus declined the fixture shell call", file=sys.stderr)
sys.exit(2)
