# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import ctypes
import errno
import os
import stat
import sys

platform, action = sys.argv[1:3]
path = bytes.fromhex(sys.argv[3])

def allowed_errno(code, names):
    return code is not None and any(code == getattr(errno, name, None) for name in names)

def lookup_acl(fd, parent):
    if platform == "linux":
        attr = b"system.posix_acl_default" if parent else b"system.posix_acl_access"
        try:
            os.getxattr(fd, attr)
        except OSError as error:
            if allowed_errno(error.errno, ("ENODATA", "ENOTSUP", "EOPNOTSUPP", "ENOSYS")):
                return "OK_ABSENT"
            return "ERR_LOOKUP"
        return "ERR_HAS_ACL"

    lib = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    pointer = ctypes.c_void_p
    out = ctypes.POINTER(pointer)
    lib.acl_get_fd_np.argtypes = (ctypes.c_int, ctypes.c_int)
    lib.acl_get_fd_np.restype = pointer
    lib.acl_free.argtypes = (pointer,)
    lib.acl_get_entry.argtypes = (pointer, ctypes.c_int, out)
    lib.acl_get_flagset_np.argtypes = (pointer, out)
    lib.acl_get_flag_np.argtypes = (pointer, ctypes.c_uint)
    ctypes.set_errno(0)
    acl = lib.acl_get_fd_np(fd, 0x100)  # ACL_TYPE_EXTENDED
    if not acl:
        if allowed_errno(ctypes.get_errno(), ("ENOENT", "ENOTSUP", "EOPNOTSUPP", "ENOSYS")):
            return "OK_ABSENT"
        return "ERR_LOOKUP"
    try:
        entry, flags = pointer(), pointer()
        entry_id = 0  # ACL_FIRST_ENTRY
        while True:
            ctypes.set_errno(0)
            if lib.acl_get_entry(acl, entry_id, ctypes.byref(entry)) != 0:
                return "OK_ABSENT" if ctypes.get_errno() == errno.EINVAL else "ERR_LOOKUP"
            if not entry:
                return "ERR_LOOKUP"
            if not parent:
                return "ERR_HAS_ACL"
            if lib.acl_get_flagset_np(entry, ctypes.byref(flags)) != 0 or not flags:
                return "ERR_LOOKUP"
            inherits = lib.acl_get_flag_np(flags, 1 << 5)  # ACL_ENTRY_FILE_INHERIT
            if inherits < 0:
                return "ERR_LOOKUP"
            if inherits:
                return "ERR_HAS_ACL"
            entry_id = -1  # ACL_NEXT_ENTRY
    finally:
        lib.acl_free(acl)

def probe():
    parent = action == "parent"
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK
    if parent:
        flags |= os.O_DIRECTORY
    fd = os.open(path, flags)
    try:
        info = os.fstat(fd)
        if parent:
            if not stat.S_ISDIR(info.st_mode):
                return "ERR_MISMATCH"
        else:
            nonce = bytes.fromhex(sys.argv[4])
            if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o777 != 0o600 or info.st_size != len(nonce):
                return "ERR_MISMATCH"
            data = b""
            while len(data) <= len(nonce):
                part = os.read(fd, len(nonce) + 1 - len(data))
                if not part:
                    break
                data += part
            if data != nonce:
                return "ERR_MISMATCH"
        return lookup_acl(fd, parent)
    finally:
        os.close(fd)

try:
    verdict = probe()
except OSError:
    verdict = "ERR_LOOKUP"
print("__TAUMINUS_PROBE_BEGIN__", verdict, "__TAUMINUS_PROBE_END__", sep="\n")
