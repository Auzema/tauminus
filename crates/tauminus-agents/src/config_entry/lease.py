# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import errno
import fcntl
import os
import stat
import subprocess
import sys
import tempfile

if sys.platform == 'darwin':
    # XNU F_SETLEASE defaults to one expected open for a write lease.
    set_lease = 106
elif sys.platform.startswith('linux') and hasattr(fcntl, 'F_SETLEASE'):
    set_lease = fcntl.F_SETLEASE
else:
    sys.exit(9)


def acquire_exclusive(original):
    try:
        fcntl.fcntl(original, set_lease, fcntl.F_WRLCK)
    except OSError as error:
        sys.exit(8 if error.errno in (errno.EAGAIN, errno.EBUSY) else 9)


def access_controls(file):
    fd = file.fileno()
    info = os.fstat(fd)
    if sys.platform == "darwin":
        import ctypes
        lib = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
        lib.acl_get_fd_np.argtypes = (ctypes.c_int, ctypes.c_int)
        lib.acl_get_fd_np.restype = ctypes.c_void_p
        lib.acl_size.argtypes = (ctypes.c_void_p,)
        lib.acl_size.restype = ctypes.c_ssize_t
        lib.acl_copy_ext.argtypes = (ctypes.c_void_p, ctypes.c_void_p, ctypes.c_ssize_t)
        lib.acl_copy_ext.restype = ctypes.c_ssize_t
        lib.acl_free.argtypes = (ctypes.c_void_p,)
        acl = lib.acl_get_fd_np(fd, 0x100)  # ACL_TYPE_EXTENDED
        if acl:
            try:
                size = lib.acl_size(acl)
                if size < 0:
                    sys.exit(9)
                buffer = ctypes.create_string_buffer(size)
                count = lib.acl_copy_ext(buffer, acl, size)
                if count < 0:
                    sys.exit(9)
                policy = buffer.raw
            finally:
                lib.acl_free(acl)
        elif ctypes.get_errno() in (errno.ENOENT, errno.ENOTSUP):
            policy = None
        else:
            sys.exit(9)
    else:
        # POSIX ACL mask bits overlap the group mode bits. Compare the actual
        # entries and security labels, even when st_mode is unchanged.
        policy = {
            name: os.getxattr(fd, name)
            for name in os.listxattr(fd)
            if name == "system.posix_acl_access" or name.startswith("security.")
        }
    return (stat.S_IMODE(info.st_mode), info.st_uid, info.st_gid,
            getattr(info, "st_flags", 0), policy)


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
