// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! macOS: the PTY's foreground process group, identified with libproc and
//! sysctl. The leader counts only when it is on this terminal, in front of it
//! and in the shell's session, and is still the same process, running the same
//! program, after it was read.

use std::os::unix::fs::MetadataExt;
use std::path::Path;

// nix has no libproc or KERN_PROCARGS2 wrapper; its re-exported libc does.
use nix::libc;
use tauminus_app::ports::Foreground;

/// What libproc reports about a process that ties it to this terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Member {
    pid: u32,
    group: u32,
    /// The controlling terminal's device and its foreground group.
    tty: u32,
    foreground: u32,
    /// Start time in seconds and microseconds: with the pid, the process's identity.
    started: (u64, u64),
    /// The program's short and long names, which an exec replaces while the
    /// pid and start time stay.
    program: ([libc::c_char; 16], [libc::c_char; 32]),
}

/// `leader` is the PTY's foreground group, `tty` the PTY's own device path.
/// A group that cannot be verified as this terminal's is something running,
/// never an agent.
pub(crate) fn in_front(leader: Option<i32>, shell: Option<i32>, tty: Option<&Path>) -> Foreground {
    let Some(pid) = leader.filter(|&pid| pid > 0 && Some(pid) != shell) else {
        return Foreground::Idle;
    };
    let Some(tty) = tty
        .and_then(|path| std::fs::metadata(path).ok())
        .and_then(|meta| u32::try_from(meta.rdev()).ok())
    else {
        return Foreground::Running;
    };
    on_terminal(pid, shell, tty)
}

/// The same for the shell `shell` alone, whose terminal another process holds.
pub(crate) fn of_shell(shell: i32) -> Foreground {
    let Some(it) = member(shell) else {
        return Foreground::Idle;
    };
    match i32::try_from(it.foreground) {
        Ok(pid) if pid > 0 && pid != shell => on_terminal(pid, Some(shell), it.tty),
        _ => Foreground::Idle,
    }
}

fn on_terminal(pid: i32, shell: Option<i32>, tty: u32) -> Foreground {
    let Some(before) = member(pid) else {
        return Foreground::Running;
    };
    let session = session(pid);
    if !before.leads(pid, tty) || session.is_none() || session != shell.and_then(self::session) {
        return Foreground::Running;
    }
    let Some(exe) = executable(pid) else {
        return Foreground::Running;
    };
    let found =
        super::classify_executable(Path::new(&exe), || arguments(pid).map(std::io::Cursor::new));
    // The pid may have been reused, or the process may have run another
    // program, while its path and arguments were read.
    if member(pid) == Some(before) {
        found
    } else {
        Foreground::Running
    }
}

impl Member {
    fn leads(&self, pid: i32, tty: u32) -> bool {
        u32::try_from(pid)
            .is_ok_and(|pid| self.pid == pid && self.group == pid && self.foreground == pid)
            && self.tty == tty
    }
}

#[expect(
    unsafe_code,
    reason = "libproc has no safe wrapper in nix; the call fills one owned, correctly sized struct"
)]
fn member(pid: i32) -> Option<Member> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: `info` is writable for `size` bytes, the size of the struct
    // PROC_PIDTBSDINFO fills.
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    // SAFETY: proc_pidinfo wrote the whole struct, which was zeroed before.
    let info = unsafe { info.assume_init() };
    Some(Member {
        pid: info.pbi_pid,
        group: info.pbi_pgid,
        tty: info.e_tdev,
        foreground: info.e_tpgid,
        started: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        program: (info.pbi_comm, info.pbi_name),
    })
}

#[expect(
    unsafe_code,
    reason = "getsid takes a plain pid and returns a plain pid"
)]
fn session(pid: i32) -> Option<i32> {
    // SAFETY: no pointers; an unknown or inaccessible pid returns -1.
    let sid = unsafe { libc::getsid(pid) };
    (sid > 0).then_some(sid)
}

#[expect(
    unsafe_code,
    reason = "libproc has no safe wrapper in nix; the call writes into an owned buffer of the given size"
)]
fn executable(pid: i32) -> Option<String> {
    let mut path = vec![0u8; usize::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).ok()?];
    let size = u32::try_from(path.len()).ok()?;
    // SAFETY: `path` is writable for `size` bytes.
    let len = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), size) };
    path.truncate(usize::try_from(len).ok().filter(|&len| len > 0)?);
    String::from_utf8(path).ok()
}

/// The process's arguments, NUL-terminated from `argv[0]`, as Linux's `cmdline` has them.
#[expect(
    unsafe_code,
    reason = "sysctl has no safe wrapper in nix; each call writes into an owned value of the given size"
)]
fn arguments(pid: i32) -> Option<Vec<u8>> {
    let mut most: libc::c_int = 0;
    let mut size = size_of::<libc::c_int>();
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    // SAFETY: `most` is writable for `size` bytes; no new value is set.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut most).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    let mut buffer = vec![0u8; usize::try_from(most).ok().filter(|&n| n > 0)?];
    let mut size = buffer.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    // SAFETY: `buffer` is writable for `size` bytes; no new value is set.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    argv(&buffer).map(<[u8]>::to_vec)
}

/// `KERN_PROCARGS2` holds `argc`, the executable path, NUL padding up to the
/// next 8-byte boundary from the path's start, then the arguments. Returns
/// exactly the `argc` arguments, each NUL-terminated, or `None` for a buffer
/// that does not have that shape.
///
/// The arguments are found by position, not by skipping NULs: an empty
/// `argv[0]` is a NUL too, and the kernel still counts `argc` strings, so
/// skipping would move every argument along and take the first environment
/// string as the last argument.
fn argv(procargs: &[u8]) -> Option<&[u8]> {
    let (argc, rest) = procargs.split_first_chunk::<4>()?;
    let argc = usize::try_from(i32::from_ne_bytes(*argc))
        .ok()
        .filter(|&n| n > 0)?;
    let path_end = rest.iter().position(|&b| b == 0)?;
    let start = (path_end + 1).next_multiple_of(8);
    if !rest.get(path_end..start)?.iter().all(|&b| b == 0) {
        return None;
    }
    let rest = &rest[start..];
    let mut end = 0;
    for _ in 0..argc {
        end += rest.get(end..)?.iter().position(|&b| b == 0)? + 1;
    }
    Some(&rest[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn procargs(argc: i32, tail: &[u8]) -> Vec<u8> {
        let mut out = argc.to_ne_bytes().to_vec();
        out.extend_from_slice(tail);
        out
    }

    /// The kernel's layout: the path, NULs up to 8 bytes past a multiple of
    /// 8 from the path's start, then `argc` strings.
    fn real(argc: i32, path: &str, tail: &[u8]) -> Vec<u8> {
        let mut out = path.as_bytes().to_vec();
        out.resize((path.len() + 1).next_multiple_of(8), 0);
        out.extend_from_slice(tail);
        procargs(argc, &out)
    }

    const CODEX: &[u8] = b"/opt/lib/node_modules/@openai/codex/bin/codex.js";

    fn script_of(buffer: &[u8]) -> Foreground {
        let args = argv(buffer).map(<[u8]>::to_vec);
        crate::foreground::classify("node", || args.map(std::io::Cursor::new))
    }

    #[test]
    fn arguments_start_at_the_aligned_offset_after_the_path() {
        for path in [
            "/usr/bin/node",
            "/opt/homebrew/bin/node",
            "/x/bin/node1234",
            "/x/node",
        ] {
            let tail = [b"node\0".as_slice(), CODEX, b"\0"].concat();
            let buffer = real(2, path, &tail);
            assert_eq!(argv(&buffer), Some(tail.as_slice()), "{path}");
            assert_eq!(
                script_of(&buffer),
                Foreground::Agent(tauminus_app::ports::ForegroundAgent::Codex)
            );
        }
    }

    #[test]
    fn arguments_stop_at_argc_before_any_environment() {
        let buffer = real(1, "/usr/bin/node", b"node\0PATH=/x/bin/codex\0");
        assert_eq!(argv(&buffer), Some(&b"node\0"[..]));
    }

    /// Real tails from `exec("/bin/cat", ["", ...])`. The kernel counts `argc`
    /// strings after skipping NULs, so it adds one string past the arguments:
    /// an empty one, or the first environment string.
    #[test]
    fn an_empty_first_argument_keeps_every_argument_in_place() {
        let tail = [b"/dev/stdin\0".as_slice(), CODEX, b"\0\0"].concat();
        let buffer = real(3, "/bin/cat", &[b"\0".as_slice(), &tail].concat());
        assert_eq!(
            argv(&buffer),
            Some(
                [b"\0/dev/stdin\0".as_slice(), CODEX, b"\0"]
                    .concat()
                    .as_slice()
            )
        );
        assert_eq!(script_of(&buffer), Foreground::Running);

        let env = [b"X=".as_slice(), CODEX].concat();
        let buffer = real(
            2,
            "/bin/cat",
            &[b"\0/tmp/x.js\0".as_slice(), &env, b"\0"].concat(),
        );
        assert_eq!(argv(&buffer), Some(&b"\0/tmp/x.js\0"[..]));
        assert_eq!(script_of(&buffer), Foreground::Running);
    }

    #[test]
    fn malformed_argument_buffers_are_unknown() {
        assert_eq!(argv(b""), None);
        assert_eq!(argv(&procargs(1, b"")), None);
        assert_eq!(argv(&real(0, "/bin/x", b"x\0")), None);
        assert_eq!(argv(&procargs(1, b"/bin/x-without-end")), None);
        // Short of the aligned offset, or short of `argc` strings.
        assert_eq!(argv(&procargs(1, b"/bin/x\0")), None);
        assert_eq!(argv(&real(2, "/bin/x", b"x\0y")), None);
        // Something other than padding between the path and the arguments.
        assert_eq!(argv(&procargs(1, b"/bin/cat\0junk\0\0\0cat\0")), None);
    }

    #[test]
    fn a_member_leads_only_its_own_group_on_this_terminal() {
        let member = Member {
            pid: 40,
            group: 40,
            tty: 7,
            foreground: 40,
            started: (1, 2),
            program: ([0; 16], [0; 32]),
        };
        assert!(member.leads(40, 7));
        assert!(
            !Member {
                foreground: 41,
                ..member
            }
            .leads(40, 7)
        );
        assert!(!member.leads(40, 8));
        assert!(!member.leads(41, 7));
        assert!(
            !Member {
                group: 39,
                ..member
            }
            .leads(40, 7)
        );
        assert!(!member.leads(-40, 7));
    }

    #[test]
    fn no_foreground_group_or_the_shell_itself_is_idle() {
        assert_eq!(in_front(None, Some(10), None), Foreground::Idle);
        assert_eq!(in_front(Some(10), Some(10), None), Foreground::Idle);
        assert_eq!(in_front(Some(0), Some(10), None), Foreground::Idle);
    }

    #[test]
    fn an_unverifiable_group_is_running_not_an_agent() {
        // Our own process is not on a terminal we were given.
        let me = i32::try_from(std::process::id()).unwrap();
        assert_eq!(in_front(Some(me), Some(1), None), Foreground::Running);
        assert_eq!(
            in_front(Some(me), Some(1), Some(Path::new("/dev/null"))),
            Foreground::Running
        );
    }
}
