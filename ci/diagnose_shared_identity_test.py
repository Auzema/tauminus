# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest

from diagnose_shared_identity import CASE, capture


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux child supervisor")
class ChildCapture(unittest.TestCase):
    def test_cli_routes_exact_child_and_records_footer_separately_from_exit(self):
        for footer, code, expected in [(True, 0, 0), (True, 101, 101), (False, 0, 1)]:
            with self.subTest(footer=footer, code=code), tempfile.TemporaryDirectory() as root:
                executable = Path(root) / "fixture"
                executable.write_text(
                    f"#!{sys.executable}\n"
                    "import os, sys\n"
                    f"assert sys.argv[1:] == ['--exact', {CASE!r}, '--nocapture', '--color', 'never']\n"
                    f"assert os.environ['TAUMINUS_TEST_SECRET_FLOW_CHILD'] == {CASE!r}\n"
                    "assert os.path.samefile(os.environ['TMPDIR'], 'tmpdir')\n"
                    "print(os.getpid(), file=sys.stderr)\n"
                    + ("print('test result: ok. 1 passed; 0 failed;')\n" if footer else "")
                    + f"sys.exit({code})\n",
                    encoding="utf-8",
                )
                executable.chmod(0o700)
                run = subprocess.run(
                    [sys.executable, Path(__file__).with_name("diagnose_shared_identity.py"),
                     "--no-gdb", executable],
                    env={**os.environ, "TMPDIR": root}, capture_output=True,
                )
                self.assertEqual(run.returncode, expected, run.stderr)
                (directory,) = Path(root).glob("tauminus-shared-identity-*")
                self.assertEqual(directory.stat().st_mode & 0o777, 0o700)
                result = json.loads((directory / "result.json").read_text())
                self.assertEqual(result["returncode"], code)
                self.assertEqual(result["passing_footer"], footer)
                self.assertEqual(result["pid"], int((directory / "stderr").read_bytes()))

    def check_exits(self, debugger):
        for action, expected in [
            ("sys.exit(0)", 0),
            ("sys.exit(101)", 101),
            ("os.kill(os.getpid(), signal.SIGTERM)", -signal.SIGTERM),
            ("signal.signal(signal.SIGTERM, signal.SIG_IGN); "
             "os.kill(os.getpid(), signal.SIGTERM); sys.exit(17)", 17),
        ]:
            with self.subTest(action=action), tempfile.TemporaryDirectory() as tmp:
                directory = Path(tmp)
                out = b"test result: ok. 1 passed; 0 failed;\n\xff"
                err = b"child stderr\x00\n"
                code = (
                    "import os, signal, sys; "
                    "open('fixture.pid','w').write(str(os.getpid())); "
                    f"os.write(1, {out!r}); os.write(2, {err!r}); {action}"
                )
                pid, status = capture(sys.executable, ["-c", code], directory, os.environ, debugger)
                self.assertEqual(pid, int((directory / "fixture.pid").read_text()))
                self.assertEqual(status, expected)
                self.assertEqual((directory / "stdout").read_bytes(), out)
                self.assertEqual((directory / "stderr").read_bytes(), err)
                if debugger and expected == -signal.SIGTERM:
                    trace = (directory / "debugger.log").read_bytes()
                    self.assertIn(b"SIGTERM", trace)
                    self.assertRegex(trace, rb"(?m)^#0\s")

    def test_child_wait_status_and_raw_streams(self):
        self.check_exits(None)

    @unittest.skipUnless(shutil.which("gdb"), "GDB unavailable")
    def test_debugged_child_wait_status_streams_and_native_frames(self):
        self.check_exits(shutil.which("gdb"))


if __name__ == "__main__":
    unittest.main()
