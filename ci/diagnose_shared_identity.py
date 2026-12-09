# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Capture one Linux shared-identity fixture child in a private directory.

Pass the desktop libtest executable printed by
`cargo test --locked -p tauminus-desktop --lib --no-run`. This diagnostic runs
the inner fixture once. Continue to use the ordinary parent for secret-flow CI.
The private directory contains the child's stdout, stderr and result.json.
A negative returncode identifies the terminating Linux signal. With GDB on
PATH, debugger.log also records native frames at signal stops. Keep these
unredacted files on the diagnostic machine.
"""

import argparse
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile


CASE = "ipc_tests::a_shared_identity_syncs_and_its_change_waits_for_review"


def capture(executable, arguments, directory, env, debugger):
    if debugger is None:
        with (directory / "stdout").open("wb") as out, (directory / "stderr").open("wb") as err:
            with subprocess.Popen(
                [executable, *arguments], cwd=directory, env=env, stdout=out, stderr=err
            ) as child:
                return child.pid, child.wait()

    # GDB writes its own messages separately from both inferior streams.
    # Continue after each stop so a handled signal is never mistaken for the
    # process's eventual termination. Only GDB's inferior exit variables count.
    commands = directory / "capture.gdb"
    commands.write_text(
        "set pagination off\n"
        "set disable-randomization off\n"
        "set print frame-arguments none\n"
        "set print thread-events off\n"
        "handle SIGTERM stop print pass\n"
        f"starti {shlex.join(arguments)} >stdout 2>stderr\n"
        'python open("pid", "w").write(str(gdb.selected_inferior().pid))\n'
        "continue\n"
        "while $_isvoid($_exitcode) && $_isvoid($_exitsignal)\n"
        "  thread apply all backtrace\n"
        "  continue\n"
        "end\n"
        "if $_isvoid($_exitsignal)\n"
        '  python open("returncode", "w").write(str(int(gdb.parse_and_eval("$_exitcode"))))\n'
        "else\n"
        '  python open("returncode", "w").write(str(-int(gdb.parse_and_eval("$_exitsignal"))))\n'
        "end\n",
        encoding="utf-8",
    )
    with (directory / "debugger.log").open("wb") as log:
        subprocess.run(
            [debugger, "-nx", "-batch", "-iex", "set auto-load off", "-x", commands, executable],
            cwd=directory, env=env, stdout=log, stderr=subprocess.STDOUT, check=True,
        )
    return int((directory / "pid").read_text()), int((directory / "returncode").read_text())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--no-gdb", action="store_true", help="use an ordinary process wait")
    args = parser.parse_args()
    if not sys.platform.startswith("linux"):
        parser.error("this fixture has a checked child on Linux")
    executable = args.binary.resolve(strict=True)
    directory = Path(tempfile.mkdtemp(prefix="tauminus-shared-identity-"))
    print(f"Private diagnostic files: {directory}", flush=True)
    env = os.environ.copy()
    for name in (
        "HOME", "TMPDIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
        "XDG_STATE_HOME", "XDG_RUNTIME_DIR",
    ):
        path = directory / name.lower()
        path.mkdir(mode=0o700)
        env[name] = str(path)
    env.update(TAUMINUS_TEST_SECRET_FLOW_CHILD=CASE, SHELL="/bin/sh", DEBUGINFOD_URLS="")
    debugger = None if args.no_gdb else shutil.which("gdb")
    try:
        pid, status = capture(
            executable, ["--exact", CASE, "--nocapture", "--color", "never"], directory, env, debugger
        )
    except (OSError, subprocess.CalledProcessError, ValueError) as error:
        print(f"Could not obtain the child exit status: {error}", file=sys.stderr)
        return 2
    with (directory / "stdout").open("rb") as stream:
        passed = any(line.startswith(b"test result: ok. 1 passed; 0 failed;") for line in stream)
    result = {
        "test": CASE, "binary": str(executable), "pid": pid, "returncode": status,
        "passing_footer": passed, "debugger": debugger,
    }
    (directory / "result.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    if status != 0:
        return 128 - status if status < 0 else status
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
