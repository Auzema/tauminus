# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Change the real session's Undo state through OpenCode's loopback API."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from urllib.request import Request, urlopen

exe, session, action, message = sys.argv[1:]
assert action in ("revert", "unrevert")

with tempfile.TemporaryFile() as log:
    server = subprocess.Popen(
        [exe, "serve", "--hostname", "127.0.0.1", "--port", "0"],
        stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
    )
    try:
        deadline = time.monotonic() + 15
        while True:
            output = os.pread(log.fileno(), 8192, 0)
            ready = re.search(rb"opencode server listening on (http://127\.0\.0\.1:\d+)", output)
            if ready:
                break
            if server.poll() is not None or time.monotonic() >= deadline:
                raise RuntimeError(f"OpenCode server did not start: {output!r}")
            time.sleep(0.02)

        url = f"{ready[1].decode()}/session/{session}/{action}"
        body = json.dumps({"messageID": message}).encode() if action == "revert" else None
        req = Request(url, data=body, method="POST", headers={"Content-Type": "application/json"})
        with urlopen(req, timeout=15) as response:
            saved = json.load(response)
        assert saved["id"] == session and Path(saved["directory"]).samefile(".")
        if action == "revert":
            assert saved["revert"]["messageID"] == message
        else:
            assert not saved.get("revert")
    finally:
        server.kill()
        server.wait()
