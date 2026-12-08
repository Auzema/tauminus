# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Prepare and publish a directory copy on the current SSH account's filesystem."""
import ctypes
import errno
import os
import secrets
import signal
import stat
import sys
from contextlib import ExitStack

DIRECTORY = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC

def identity(st):
    return "%x:%x" % (st.st_dev, st.st_ino)

def open_directory(stack, name, parent=None):
    fd = os.open(name, DIRECTORY, dir_fd=parent)
    stack.callback(os.close, fd)
    return fd

def protected(fd):
    # A read-only mount cannot be changed by its directory owner (including
    # when that owner is unmapped in a container's user namespace).
    if os.fstatvfs(fd).f_flag & os.ST_RDONLY:
        return True
    info = os.fstat(fd)
    if info.st_uid not in (0, os.geteuid()):
        return False
    if info.st_mode & 0o022 and not info.st_mode & stat.S_ISVTX:
        return False
    if sys.platform == "darwin":
        # Darwin ACLs can grant writes outside the POSIX mode. Only stage
        # below directories with no extended entries.
        lib = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
        lib.acl_get_fd_np.restype = ctypes.c_void_p
        acl = lib.acl_get_fd_np(fd, 0x100)
        if not acl:
            return ctypes.get_errno() in (errno.ENOENT, errno.ENOTSUP)
        try:
            entry = ctypes.c_void_p()
            return (lib.acl_get_entry(ctypes.c_void_p(acl), 0, ctypes.byref(entry)) != 0
                    and ctypes.get_errno() == errno.EINVAL)
        finally:
            lib.acl_free(ctypes.c_void_p(acl))
    return True

def protected_base(stack, base):
    current = open_directory(stack, "/")
    for part in base.split(b"/"):
        if not part:
            continue
        if part in (b".", b"..") or not protected(current):
            raise PermissionError("unsafe stage ancestor")
        current = open_directory(stack, part, current)
    if not protected(current):
        raise PermissionError("unsafe stage parent")
    return current

def stage_candidates(parent):
    path = parent
    while True:
        yield path
        if path == b"/":
            break
        path = os.path.dirname(path)
    yield os.path.realpath(os.fsencode(os.path.expanduser("~")))
    yield os.path.realpath(b"/tmp")

def publisher():
    libc = ctypes.CDLL(None, use_errno=True)
    if sys.platform.startswith("linux"):
        return libc.renameat2, 1  # RENAME_NOREPLACE
    if sys.platform == "darwin":
        return libc.renameatx_np, 4  # RENAME_EXCL
    raise NotImplementedError()

def prepare(parent, name, target):
    try:
        os.stat(name, dir_fd=target, follow_symlinks=False)
    except FileNotFoundError:
        pass
    else:
        return "EXISTS"
    parent_info = os.fstat(target)
    wrapper = b".tauminus-copy-" + secrets.token_hex(20).encode()
    full = None
    denied = None
    for base in stage_candidates(parent):
        with ExitStack() as stack:
            try:
                fd = protected_base(stack, base)
                if os.fstat(fd).st_dev != parent_info.st_dev:
                    continue
                os.mkdir(wrapper, 0o700, dir_fd=fd)
            except OSError as error:
                if error.errno in (errno.ENOSPC, errno.EDQUOT):
                    full = error
                elif error.errno in (errno.EACCES, errno.EPERM, errno.EROFS):
                    denied = error
                continue
            try:
                holder = open_directory(stack, wrapper, fd)
                if not protected(holder) or os.fstat(holder).st_uid != os.geteuid():
                    raise PermissionError("unprotected stage")
                seal = os.open(b"seal", os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600, dir_fd=holder)
                os.close(seal)
                os.mkdir(b"contents", 0o700, dir_fd=holder)
                info = os.stat(b"contents", dir_fd=holder, follow_symlinks=False)
                work = os.path.join(base, wrapper, b"contents")
                return "READY %s %s" % (work.hex(), ",".join(
                    [identity(parent_info), identity(os.fstat(holder)), identity(info)]))
            except Exception:
                try:
                    os.unlink(b"seal", dir_fd=holder)
                except (FileNotFoundError, UnboundLocalError):
                    pass
                os.rmdir(wrapper, dir_fd=fd)
                raise
    if full is not None:
        raise full
    if denied is not None:
        raise denied
    return "NO_STAGE"

# Make the final namespace change while the staged directory is owner-writable.
# Linux checks write access on a directory moved between two parent directories.
def publish(stack, target, name, work, receipt, mode, modified, native):
    parent_id, holder_id, dir_id = receipt.split(",")
    if identity(os.fstat(target)) != parent_id:
        return "CHANGED"
    base, wrapper = os.path.split(os.path.dirname(work))
    fd = protected_base(stack, base)
    permissions = int(mode) & 0o777
    mtime = None if modified == b"-" else int(modified) * 10**9
    def complete():
        try:
            info = os.stat(name, dir_fd=target, follow_symlinks=False)
        except FileNotFoundError:
            return False
        return (stat.S_ISDIR(info.st_mode) and identity(info) == dir_id and
                stat.S_IMODE(info.st_mode) == permissions and
                (mtime is None or info.st_mtime_ns == mtime))
    try:
        holder = open_directory(stack, wrapper, fd)
    except FileNotFoundError:
        return "OK" if complete() else "CHANGED"
    if identity(os.fstat(holder)) != holder_id or not protected(holder):
        return "CHANGED"
    marker = wrapper + b"-seal"
    try:
        contents = open_directory(stack, b"contents", holder)
    except FileNotFoundError:
        try:
            contents = open_directory(stack, name, target)
        except PermissionError:
            if not complete():
                raise
            contents = None
        if contents is not None and not same_seal(holder, contents, marker) and complete():
            contents = None
    else:
        if identity(os.fstat(contents)) != dir_id:
            return "CHANGED"
        # Pin proof of the original directory across the exclusive rename. The
        # target is still private while this temporary link is inside it.
        try:
            os.link(b"seal", marker, src_dir_fd=holder, dst_dir_fd=contents, follow_symlinks=False)
        except FileExistsError:
            pass
        if not same_seal(holder, contents, marker):
            return "CHANGED"
        rename, flags = native
        if rename(holder, b"contents", target, name, flags):
            error = ctypes.get_errno()
            if error in (errno.EEXIST, errno.ENOTEMPTY):
                return "EXISTS"
            raise OSError(error, "unable to publish directory")
    if contents is not None:
        if identity(os.fstat(contents)) != dir_id or not same_seal(holder, contents, marker):
            return "CHANGED"
        # These operations all use the original descriptor. The tiny final
        # section completes on a normal SSH hangup and never follows the public name.
        os.unlink(marker, dir_fd=contents)
        if mtime is not None:
            os.utime(contents, ns=(os.fstat(contents).st_atime_ns, mtime))
        os.fchmod(contents, permissions)
    try:
        os.unlink(b"seal", dir_fd=holder)
    except FileNotFoundError:
        pass
    os.rmdir(wrapper, dir_fd=fd)
    return "OK"

def same_seal(holder, contents, marker):
    try:
        anchor = os.stat(b"seal", dir_fd=holder, follow_symlinks=False)
        inside = os.stat(marker, dir_fd=contents, follow_symlinks=False)
    except FileNotFoundError:
        return False
    return stat.S_ISREG(anchor.st_mode) and os.path.samestat(anchor, inside)

def discard_empty(stack, work, receipt):
    _, holder_id, dir_id = receipt.split(",")
    base, wrapper = os.path.split(os.path.dirname(work))
    fd = protected_base(stack, base)
    try:
        holder = open_directory(stack, wrapper, fd)
    except FileNotFoundError:
        return "OK"
    if not protected(holder) or identity(os.fstat(holder)) != holder_id:
        return "CHANGED"
    try:
        contents = open_directory(stack, b"contents", holder)
    except FileNotFoundError:
        return "OK"  # Already published. Never remove the public destination.
    if identity(os.fstat(contents)) != dir_id:
        return "CHANGED"
    marker = wrapper + b"-seal"
    if same_seal(holder, contents, marker):
        os.unlink(marker, dir_fd=contents)
    try:
        os.rmdir(b"contents", dir_fd=holder)
    except OSError as error:
        if error.errno in (errno.ENOTEMPTY, errno.EEXIST):
            return "HAS_CONTENTS"
        raise
    os.unlink(b"seal", dir_fd=holder)
    os.rmdir(wrapper, dir_fd=fd)
    return "OK"

def run():
    action, path, *args = (bytes.fromhex(arg) for arg in sys.argv[1:])
    native = publisher()
    parent, name = os.path.split(path)
    if not os.path.isabs(path) or not name or name in (b".", b".."):
        return "CHANGED"
    with ExitStack() as stack:
        if action == b"discard":
            work, receipt = args
            return discard_empty(stack, work, receipt.decode("ascii"))
        target = open_directory(stack, parent)
        if action in (b"move-file", b"probe-file"):
            source, marker, nonce = args
            names = (source, marker) if action == b"move-file" else (marker,)
            if any(item in (b"", b".", b"..") or b"/" in item for item in names):
                return "CHANGED"
            if len(nonce) != 32:
                return "CHANGED"
            fd = os.open(marker, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=target)
            stack.callback(os.close, fd)
            if not stat.S_ISREG(os.fstat(fd).st_mode) or os.read(fd, len(nonce) + 1) != nonce:
                return "CHANGED"
            rename, flags = native
            if action == b"probe-file":
                # The SFTP nonce pins the namespace. Exercise this volume's
                # move with our own files, without opening the user's target.
                probe = b".tauminus-probe-" + secrets.token_hex(20).encode()
                os.mkdir(probe, 0o700, dir_fd=target)
                stack.callback(os.rmdir, probe, dir_fd=target)
                directory = open_directory(stack, probe, target)
                os.close(os.open(b"from", os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=directory))
                if rename(directory, b"from", directory, b"to", flags):
                    code = ctypes.get_errno()
                    os.unlink(b"from", dir_fd=directory)
                    raise OSError(code, "exclusive moves unavailable")
                os.unlink(b"to", dir_fd=directory)
                return "OK"
            if rename(target, source, target, name, flags):
                code = ctypes.get_errno()
                if code in (errno.EEXIST, errno.ENOTEMPTY):
                    return "EXISTS"
                if code == errno.ENOENT:
                    return "CHANGED"
                raise OSError(code, "unable to move file exclusively")
            return "OK"
        if action == b"prepare":
            return prepare(parent, name, target)
        work, receipt, mode, modified = args
        signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGHUP, signal.SIGTERM})
        return publish(stack, target, name, work, receipt.decode("ascii"), mode, modified, native)

try:
    result = run()
except (AttributeError, NotImplementedError):
    result = "UNSUPPORTED"
except OSError as error:
    if error.errno in (errno.ENOSYS, errno.ENOTSUP, errno.EINVAL):
        result = "UNSUPPORTED"
    elif error.errno in (errno.ENOSPC, errno.EDQUOT):
        result = "DISK_FULL"
    elif error.errno in (errno.EACCES, errno.EPERM, errno.EROFS):
        result = "DENIED"
    else:
        result = "IO %s" % error.errno
print("__TAUMINUS_DIR_BEGIN__")
print(result)
print("__TAUMINUS_DIR_END__")
