# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import errno
import fcntl
import os
import stat
import subprocess
import sys
import tempfile

# Only Linux grants an unprivileged process an exclusive write lease. XNU
# answers F_SETLEASE with EPERM unless the caller holds Apple's private
# com.apple.private.vfs.file-leases entitlement, which no host tool on macOS
# has, so a Mac refuses here like any other host without lease support.
if not (sys.platform.startswith('linux') and hasattr(fcntl, 'F_SETLEASE')):
    sys.exit(9)


def acquire_exclusive(original):
    try:
        fcntl.fcntl(original, fcntl.F_SETLEASE, fcntl.F_WRLCK)
    except OSError as error:
        sys.exit(8 if error.errno in (errno.EAGAIN, errno.EBUSY) else 9)


def access_controls(file):
    fd = file.fileno()
    info = os.fstat(fd)
    # POSIX ACL mask bits overlap the group mode bits. Compare the actual
    # entries and security labels, even when st_mode is unchanged.
    policy = {
        name: os.getxattr(fd, name)
        for name in os.listxattr(fd)
        if name == "system.posix_acl_access" or name.startswith("security.")
    }
    return stat.S_IMODE(info.st_mode), info.st_uid, info.st_gid, policy


if len(sys.argv) == 2:
    target = sys.argv[1]
    # Exercise the same filesystem and inode used by Remove, before Add writes.
    try:
        with tempfile.TemporaryDirectory(dir=os.path.dirname(target)) as work:
            probe = os.path.join(work, "probe")
            if os.path.lexists(target):
                os.link(target, probe, follow_symlinks=False)
            else:
                with open(probe, "xb"):
                    pass
            copy = os.path.join(work, "copy")
            subprocess.run(["cp", "-p", probe, copy], check=True)
            with open(probe, "r+b") as original, open(copy, "rb") as replacement:
                acquire_exclusive(original)
                if access_controls(original) != access_controls(replacement):
                    sys.exit(9)
                # Remove uses the host utility to link a path without
                # following a symlink that replaced it during preparation.
                subprocess.run(["ln", "-P", probe, os.path.join(work, "linked")], check=True)
    except (OSError, subprocess.CalledProcessError):
        sys.exit(9)
    sys.exit(0)

held, base, staged, target = sys.argv[1:]
with open(held, "r+b") as original, open(base, "rb") as snapshot:
    # Even a read-only descriptor can change mode. Require every other
    # descriptor to close before comparing permissions and publishing.
    acquire_exclusive(original)
    while True:
        chunk = original.read(65536)
        if chunk != snapshot.read(65536):
            sys.exit(6)
        if not chunk:
            break
    # Never publish permissions or ownership copied before a user's change.
    # Recheck after the byte comparison, on the captured inode and the actual
    # replacement, even when the edit left all file bytes untouched.
    with open(staged, "rb") as replacement:
        if access_controls(original) != access_controls(replacement):
            sys.exit(6)
    try:
        os.link(staged, target)
    except FileExistsError:
        sys.exit(6)
