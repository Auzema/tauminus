// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Identify the SDK that could still append a submitted user frame after the app exits.
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Serialize, Deserialize)]
pub(in super::super) struct Writer {
    pid: u32,
    start: u64,
    observer: Observer,
}

#[derive(Clone, Serialize, Deserialize)]
struct Observer {
    machine: [u8; 32],
    boot: String,
    pid_namespace: [u64; 2],
    time_namespace: [u64; 2],
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Observer, Writer, io};
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::os::unix::fs::MetadataExt as _;

    #[derive(PartialEq, Eq, Debug)]
    enum Visibility {
        Same,
        PreviousBoot,
        Unknown,
    }

    impl Observer {
        fn read() -> io::Result<Self> {
            let machine = fs::read_to_string("/etc/machine-id")?.trim().to_owned();
            let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?
                .trim()
                .to_owned();
            if machine.len() != 32
                || !machine.bytes().all(|b| b.is_ascii_hexdigit())
                || machine.bytes().all(|b| b == b'0')
                || !tauminus_agents::launch::is_conversation_uuid(&boot)
            {
                return Err(io::Error::other("Invalid machine or boot identity"));
            }
            // A procfs mounted for a different PID namespace cannot establish absence.
            let me = std::process::id().to_string();
            let status = fs::read_to_string("/proc/self/status")?;
            let mut ids = status
                .lines()
                .find_map(|line| line.strip_prefix("NSpid:"))
                .ok_or_else(|| io::Error::other("Missing PID namespace identity"))?
                .split_ascii_whitespace();
            if ids.next() != Some(me.as_str()) || ids.next().is_some() {
                return Err(io::Error::other("PID namespace differs from procfs"));
            }
            let namespace = |name: &str| -> io::Result<[u64; 2]> {
                let meta = fs::metadata(format!("/proc/self/ns/{name}"))?;
                Ok([meta.dev(), meta.ino()])
            };
            let mut host = Sha256::new();
            host.update(b"tauminus:note-writer:local-host:v1\0");
            host.update(machine.as_bytes());
            Ok(Self {
                machine: host.finalize().into(),
                boot,
                pid_namespace: namespace("pid")?,
                time_namespace: namespace("time")?,
            })
        }
        fn sees(&self, old: &Self) -> Visibility {
            if self.machine != old.machine {
                return Visibility::Unknown;
            }
            if self.boot != old.boot {
                return Visibility::PreviousBoot;
            }
            if self.pid_namespace != old.pid_namespace || self.time_namespace != old.time_namespace
            {
                return Visibility::Unknown;
            }
            Visibility::Same
        }
    }

    fn start(pid: u32) -> io::Result<u64> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.split_ascii_whitespace().nth(19))
            .and_then(|ticks| ticks.parse().ok())
            .ok_or_else(|| io::Error::other("Invalid SDK start time"))
    }

    impl Writer {
        pub(in super::super) fn capture(pid: u32) -> io::Result<Self> {
            if pid == 0 || i32::try_from(pid).is_err() {
                return Err(io::Error::other("Invalid SDK PID"));
            }
            Ok(Self {
                pid,
                start: start(pid)?,
                observer: Observer::read()?,
            })
        }

        pub(in super::super) fn gone(&self) -> bool {
            let Ok(pid) = i32::try_from(self.pid) else {
                return false;
            };
            if pid <= 0 {
                return false;
            }
            let Ok(now) = Observer::read() else {
                return false;
            };
            match now.sees(&self.observer) {
                Visibility::PreviousBoot => true,
                Visibility::Unknown => false,
                Visibility::Same => match start(self.pid) {
                    Ok(start) => start != self.start,
                    // A hidden or unreadable /proc entry does not prove exit. ESRCH from
                    // the kernel, in the original namespace, establishes that no such PID exists.
                    Err(_) => matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH)),
                },
            }
        }
    }

    #[cfg(test)]
    #[test]
    fn a_reaped_sdk_writer_cannot_append_an_absent_row() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let identity = Writer::capture(child.id()).unwrap();
        assert!(!identity.gone());
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert!(identity.gone());
    }

    #[cfg(test)]
    #[test]
    fn sdk_writer_requires_the_same_observer_or_a_new_boot_of_the_same_machine() {
        let old = Writer::capture(std::process::id()).unwrap();
        assert!(!old.gone());
        let mut changed = Writer::capture(std::process::id()).unwrap();
        changed.start += 1;
        assert!(changed.gone(), "a reused PID has a different start time");
        let mut now = Observer::read().unwrap();
        now.pid_namespace[1] += 1;
        assert_eq!(now.sees(&old.observer), Visibility::Unknown);
        now = Observer::read().unwrap();
        now.time_namespace[1] += 1;
        assert_eq!(now.sees(&old.observer), Visibility::Unknown);
        now.boot = "different-kernel".into();
        assert_eq!(now.sees(&old.observer), Visibility::PreviousBoot);
        now.machine[0] ^= 1;
        assert_eq!(now.sees(&old.observer), Visibility::Unknown);
    }
}

#[cfg(not(target_os = "linux"))]
impl Writer {
    pub(super) fn capture(_: u32) -> io::Result<Self> {
        Err(io::Error::other(
            "SDK note delivery needs Linux process identity",
        ))
    }
    #[expect(
        clippy::unused_self,
        reason = "a saved writer cannot be verified on this platform"
    )]
    pub(super) fn gone(&self) -> bool {
        false
    }
}
