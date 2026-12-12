// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Credential-free registrations can have identical contents after PID reuse.
//! Use the kernel's process birth stamp and reject a record older than its owner.

use std::time::{Duration, SystemTime};

pub(super) struct Process {
    pub(super) birth: u128,
    pub(super) latest_start: SystemTime,
}

#[cfg(all(test, target_os = "linux"))]
tokio::task_local! {
    pub(super) static TEST_WALL_TIME: SystemTime;
}

#[cfg(all(test, target_os = "linux"))]
tokio::task_local! {
    pub(super) static TEST_START_TICKS: (u32, u64);
}

pub(super) fn wall_time() -> SystemTime {
    #[cfg(all(test, target_os = "linux"))]
    if let Ok(now) = TEST_WALL_TIME.try_with(|now| *now) {
        return now;
    }
    SystemTime::now()
}

#[cfg(target_os = "linux")]
pub(super) async fn read(pid: u32) -> Option<Process> {
    use nix::time::{ClockId, clock_gettime};
    use nix::unistd::{SysconfVar, sysconf};
    let stat = tokio::fs::read(format!("/proc/{pid}/stat")).await.ok()?;
    // The comm field can contain spaces, parentheses, and non-UTF-8 bytes.
    let end_name = stat.iter().rposition(|b| *b == b')')?;
    let ticks = std::str::from_utf8(&stat[end_name + 1..])
        .ok()?
        .split_ascii_whitespace()
        .nth(22 - 3)?
        .parse::<u64>()
        .ok()?;
    #[cfg(test)]
    let ticks = TEST_START_TICKS
        .try_with(
            |&(owner, replacement)| {
                if owner == pid { replacement } else { ticks }
            },
        )
        .unwrap_or(ticks);
    let hz = u64::try_from(sysconf(SysconfVar::CLK_TCK).ok()??).ok()?;
    if hz == 0 {
        return None;
    }
    // /proc reports completed ticks. A registration in the same tick is
    // ambiguous; use its upper bound to rule out an older record.
    let upper = ticks.checked_add(1)?;
    let from_boot = Duration::new(
        upper / hz,
        ((upper % hz) * 1_000_000_000 / hz).try_into().ok()?,
    );
    let boot = clock_gettime(ClockId::CLOCK_BOOTTIME).ok()?;
    let uptime = Duration::new(
        boot.tv_sec().try_into().ok()?,
        boot.tv_nsec().try_into().ok()?,
    );
    let latest_start = wall_time().checked_sub(uptime.checked_sub(from_boot)?)?;
    Some(Process {
        birth: u128::from(ticks),
        latest_start,
    })
}

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "proc_pidinfo fills the caller's proc_bsdinfo for an exact PID"
)]
#[expect(
    clippy::unused_async,
    reason = "callers await one signature; the Linux version reads /proc asynchronously"
)]
pub(super) async fn read(pid: u32) -> Option<Process> {
    use nix::libc;
    use std::mem::{MaybeUninit, size_of};
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let len = size_of::<libc::proc_bsdinfo>().try_into().ok()?;
    // SAFETY: the buffer has the advertised size and alignment.
    if unsafe {
        libc::proc_pidinfo(
            pid.try_into().ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            len,
        )
    } != len
    {
        return None;
    }
    // SAFETY: libproc returned the full length, so it initialized the
    // entire structure.
    let info = unsafe { info.assume_init() };
    if info.pbi_pid != pid || info.pbi_start_tvusec >= 1_000_000 {
        return None;
    }
    let age = Duration::new(
        info.pbi_start_tvsec,
        (info.pbi_start_tvusec * 1000).try_into().ok()?,
    );
    Some(Process {
        birth: age.as_micros(),
        latest_start: SystemTime::UNIX_EPOCH.checked_add(age)?,
    })
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "GetProcessTimes reads timestamps from an owned process handle"
)]
#[expect(
    clippy::unused_async,
    reason = "callers await one signature; the Linux version reads /proc asynchronously"
)]
pub(super) async fn read(pid: u32) -> Option<Process> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: OpenProcess takes plain values and returns a handle or null.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: OpenProcess succeeded, so `raw` is a handle this function owns.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the handle is live, and all four FILETIME outputs are live,
    // writable and non-overlapping for the duration of the call.
    if unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    } == 0
    {
        return None;
    }
    let birth = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    let unix = birth.checked_sub(116_444_736_000_000_000)?;
    let age = Duration::new(
        unix / 10_000_000,
        ((unix % 10_000_000) * 100).try_into().ok()?,
    );
    Some(Process {
        birth: birth.into(),
        latest_start: SystemTime::UNIX_EPOCH.checked_add(age)?,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(super) async fn read(_: u32) -> Option<Process> {
    None
}
