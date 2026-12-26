// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Windows system calls behind [`super::probe`]: Toolhelp for the
//! process list, a limited-rights handle per inspected process, and a
//! thread-pool wait for a verified agent's exit.
//!
//! Every process is opened with `PROCESS_QUERY_LIMITED_INFORMATION` only,
//! which an ordinary user holds for their own processes and which reads
//! nothing the process could change. The exit wait adds `SYNCHRONIZE`.
//! A version resource is read only from an image on a fixed local drive, so
//! no read reaches a network share.
//!
//! The observer binds a run on the mode switches a CLI writes, so it needs
//! `ConPTY` to pass them through to the session's output. Build 26300 of
//! Windows 11 does, as the observer lab measured there with the host built into
//! Windows (#1050); an older build is reported unsupported, and its panes keep
//! the legacy foreground path until it is measured, also with the shipped
//! console host (#1175).

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, PoisonError};

use tauminus_app::ports::{
    ExitCallback, ExitWatch, ExitWatchError, ObserverCapability, ProcessIdentity, ReadFailure,
    Unavailable, UnsupportedReason,
};
use tauminus_domain::agent_product::{AgentProduct, evidence};
use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, STILL_ACTIVE, UNICODE_STRING,
};
use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess, PROCESS_ACCESS_RIGHTS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
    RegisterWaitForSingleObject, UnregisterWaitEx, WT_EXECUTEONLYONCE,
};

use super::probe::{Inspected, Listed, Refused, System};

/// Images whose version resource was read, so a read does not open the
/// same file again. Bounded: cleared when full.
const SIGNED_CACHE: usize = 64;

/// The longest image path and command line read, in UTF-16 units: the
/// system's own limit for a command line.
const MAX_TEXT: usize = 32_768;

/// `DRIVE_FIXED` from `GetDriveTypeW`.
const DRIVE_FIXED: u32 = 3;

/// `STATUS_INFO_LENGTH_MISMATCH`: the buffer was too small.
const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32.cast_signed();

/// `ProcessConsoleHostProcess`: the id of the process that hosts a
/// process's console, with flags in its two low bits.
const CONSOLE_HOST: i32 = 49;

/// Set in that value when the process is a client of a console.
const CONSOLE_CLIENT: usize = 1;

/// The first Windows build whose `ConPTY` was seen passing a CLI's mode
/// switches through.
const PASSTHROUGH_BUILD: u32 = 26_300;

/// This system's build number, as the kernel reports it whatever the
/// application's manifest says.
#[expect(
    unsafe_code,
    reason = "RtlGetVersion fills a version structure owned by this frame"
)]
fn windows_build() -> Option<u32> {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(size_of::<OSVERSIONINFOW>()).ok()?,
        ..OSVERSIONINFOW::default()
    };
    // SAFETY: `info` is a live OSVERSIONINFOW whose size field is set.
    let status = unsafe { RtlGetVersion(&raw mut info) };
    (status >= 0).then_some(info.dwBuildNumber)
}

/// The local machine, read through Win32.
#[derive(Default)]
pub(crate) struct Win32 {
    signed: Mutex<HashMap<String, Option<AgentProduct>>>,
}

impl System for Win32 {
    fn capability(&self) -> ObserverCapability {
        match windows_build() {
            Some(build) if build >= PASSTHROUGH_BUILD => ObserverCapability::Supported,
            _ => ObserverCapability::Unsupported(UnsupportedReason::Platform),
        }
    }

    fn processes(&self) -> Option<Vec<Listed>> {
        super::processes().map(|list| {
            list.into_iter()
                .map(|(pid, parent, name)| Listed { pid, parent, name })
                .collect()
        })
    }

    fn inspect(&self, pid: u32, command_line: bool) -> Result<Inspected, Refused> {
        let process = Process::open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let created = process.created()?;
        if !process.running()? {
            return Err(Refused::Gone);
        }
        let image = process.image()?;
        let command_line = if command_line {
            Some(process.command_line()?)
        } else {
            None
        };
        Ok(Inspected {
            created,
            image,
            command_line,
            console: process.console(),
        })
    }

    fn signed_product(&self, image: &str) -> Option<AgentProduct> {
        let mut cache = self.signed.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&known) = cache.get(image) {
            return known;
        }
        // Nothing read is not remembered: an update may be replacing the file.
        let (name, company) = on_fixed_drive(image)
            .then(|| version_strings(image))
            .flatten()?;
        // The version resources the observed products' slots name.
        let product = evidence::observed()
            .find(|(_, presence)| {
                presence
                    .signer
                    .is_some_and(|s| s.product_name == name && s.company == company)
            })
            .map(|(id, _)| id);
        if cache.len() >= SIGNED_CACHE {
            cache.clear();
        }
        cache.insert(image.to_owned(), product);
        product
    }

    fn watch(
        &self,
        process: ProcessIdentity,
        exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError> {
        let refused = |reason| match reason {
            Refused::Gone => ExitWatchError::Gone,
            Refused::Denied => ExitWatchError::Unavailable(Unavailable::AccessDenied),
            Refused::Failed => ExitWatchError::Failed(ReadFailure::Identity),
        };
        let handle = Process::open(
            process.pid(),
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
        )
        .map_err(refused)?;
        if handle.created().map_err(refused)? != process.started()
            || !handle.running().map_err(refused)?
        {
            return Err(ExitWatchError::Gone);
        }
        Waiter::register(handle, exited)
            .map(|waiter| Box::new(waiter) as Box<dyn ExitWatch>)
            .ok_or(ExitWatchError::Failed(ReadFailure::Identity))
    }
}

/// An open process handle, closed on drop.
struct Process(HANDLE);

#[expect(
    unsafe_code,
    reason = "a process handle is a kernel object reference, valid on any thread"
)]
// SAFETY: a process handle may be used and closed from any thread.
unsafe impl Send for Process {}

impl Process {
    #[expect(
        unsafe_code,
        reason = "OpenProcess takes plain values and returns a handle this value owns"
    )]
    fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Result<Self, Refused> {
        // SAFETY: plain arguments; the returned handle is owned by `Self`.
        let handle = unsafe { OpenProcess(access, 0, pid) };
        if handle.is_null() {
            return Err(last_refusal());
        }
        Ok(Self(handle))
    }

    #[expect(
        unsafe_code,
        reason = "GetProcessTimes writes four FILETIMEs owned by this frame"
    )]
    fn created(&self) -> Result<u64, Refused> {
        let mut times = [FILETIME::default(); 4];
        let [created, exited, kernel, user] = &mut times;
        // SAFETY: the handle is open and each pointer is a live FILETIME.
        let ok = unsafe {
            GetProcessTimes(
                self.0,
                &raw mut *created,
                &raw mut *exited,
                &raw mut *kernel,
                &raw mut *user,
            )
        };
        if ok == 0 {
            return Err(last_refusal());
        }
        Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    #[expect(
        unsafe_code,
        reason = "GetExitCodeProcess writes one u32 owned by this frame"
    )]
    fn running(&self) -> Result<bool, Refused> {
        let mut code = 0_u32;
        // SAFETY: the handle is open and `code` is a live u32.
        if unsafe { GetExitCodeProcess(self.0, &raw mut code) } == 0 {
            return Err(last_refusal());
        }
        Ok(code == STILL_ACTIVE.cast_unsigned())
    }

    #[expect(
        unsafe_code,
        reason = "QueryFullProcessImageNameW fills a buffer of the size it is given"
    )]
    fn image(&self) -> Result<String, Refused> {
        let mut buffer = vec![0_u16; MAX_TEXT];
        let mut len = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        // SAFETY: the handle is open; `len` is the buffer's length in units.
        let ok =
            unsafe { QueryFullProcessImageNameW(self.0, 0, buffer.as_mut_ptr(), &raw mut len) };
        if ok == 0 {
            return Err(last_refusal());
        }
        buffer.truncate(len as usize);
        Ok(String::from_utf16_lossy(&buffer))
    }

    /// The command line, read with `ProcessCommandLineInformation`, which
    /// limited rights allow.
    #[expect(
        unsafe_code,
        reason = "NtQueryInformationProcess fills an aligned buffer with a UNICODE_STRING that points into it"
    )]
    fn command_line(&self) -> Result<String, Refused> {
        use windows_sys::Wdk::System::Threading::{
            NtQueryInformationProcess, ProcessCommandLineInformation,
        };
        // u64 units keep the UNICODE_STRING at the start aligned.
        let mut size = 4096_usize;
        loop {
            let mut buffer = vec![0_u64; size.div_ceil(8)];
            let bytes = u32::try_from(buffer.len() * 8).unwrap_or(u32::MAX);
            let mut needed = 0_u32;
            // SAFETY: the handle is open and `buffer` holds `bytes` writable bytes.
            let status = unsafe {
                NtQueryInformationProcess(
                    self.0,
                    ProcessCommandLineInformation,
                    buffer.as_mut_ptr().cast::<c_void>(),
                    bytes,
                    &raw mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH
                && (needed as usize) > size
                && (needed as usize) <= MAX_TEXT * 2 + 64
            {
                size = needed as usize;
                continue;
            }
            if status < 0 {
                return Err(Refused::Failed);
            }
            // SAFETY: on success the buffer starts with a UNICODE_STRING.
            let text = unsafe { &*buffer.as_ptr().cast::<UNICODE_STRING>() };
            let units = usize::from(text.Length) / 2;
            if text.Buffer.is_null() || units == 0 {
                return Ok(String::new());
            }
            let start = buffer.as_ptr().cast::<u8>() as usize;
            let end = start + buffer.len() * 8;
            let at = text.Buffer as usize;
            // The text must lie inside the buffer the call filled.
            if at < start || at + units * 2 > end {
                return Err(Refused::Failed);
            }
            // SAFETY: checked above to lie inside `buffer`, which lives here.
            let slice = unsafe { std::slice::from_raw_parts(text.Buffer, units) };
            return Ok(String::from_utf16_lossy(slice));
        }
    }

    /// The process that hosts this one's console. `None` when it has none
    /// or the query failed.
    #[expect(
        unsafe_code,
        reason = "NtQueryInformationProcess writes one usize owned by this frame"
    )]
    fn console(&self) -> Option<u32> {
        use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
        let mut host = 0_usize;
        // SAFETY: the handle is open and `host` is a live value of the size given.
        let status = unsafe {
            NtQueryInformationProcess(
                self.0,
                CONSOLE_HOST,
                (&raw mut host).cast::<c_void>(),
                u32::try_from(size_of::<usize>()).ok()?,
                std::ptr::null_mut(),
            )
        };
        (status >= 0 && host & CONSOLE_CLIENT != 0)
            .then(|| u32::try_from(host & !3).ok())
            .flatten()
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Process {
    #[expect(unsafe_code, reason = "closes the handle this value owns, once")]
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcess and is closed only here.
        unsafe { CloseHandle(self.0) };
    }
}

fn last_refusal() -> Refused {
    #[expect(unsafe_code, reason = "GetLastError reads this thread's last error")]
    // SAFETY: no arguments.
    let error = unsafe { GetLastError() };
    match error {
        ERROR_ACCESS_DENIED => Refused::Denied,
        ERROR_INVALID_PARAMETER => Refused::Gone,
        _ => Refused::Failed,
    }
}

/// A registered thread-pool wait for one process's exit.
///
/// The callback sits in an `AtomicPtr` the pool's callback swaps out, so it
/// runs at most once and never takes a lock. Dropping the waiter calls
/// `UnregisterWaitEx` with `INVALID_HANDLE_VALUE`, which returns only once
/// no callback can run, then frees the callback if it never ran, and only
/// then closes the process handle.
struct Waiter {
    wait: HANDLE,
    slot: *mut AtomicPtr<ExitCallback>,
    #[expect(
        dead_code,
        reason = "held so the process handle closes only after the wait is unregistered"
    )]
    process: Process,
}

#[expect(
    unsafe_code,
    reason = "the wait handle and the slot are used from the dropping thread only after the pool has finished with them"
)]
// SAFETY: the pool reaches `slot` only through the registered wait, which
// `Drop` unregisters, waiting for a running callback, before freeing it.
unsafe impl Send for Waiter {}

impl ExitWatch for Waiter {}

impl Waiter {
    #[expect(
        unsafe_code,
        reason = "RegisterWaitForSingleObject gets a context pointer that outlives the wait"
    )]
    fn register(process: Process, exited: ExitCallback) -> Option<Self> {
        let callback = Box::into_raw(Box::new(exited));
        let slot = Box::into_raw(Box::new(AtomicPtr::new(callback)));
        let mut wait: HANDLE = std::ptr::null_mut();
        // SAFETY: the process handle is open with SYNCHRONIZE; `slot` lives
        // until the wait is unregistered in `Drop`.
        let ok = unsafe {
            RegisterWaitForSingleObject(
                &raw mut wait,
                process.raw(),
                Some(fired),
                slot.cast::<c_void>(),
                INFINITE,
                WT_EXECUTEONLYONCE,
            )
        };
        if ok == 0 {
            // SAFETY: never registered, so nothing else holds these.
            unsafe { free(slot) };
            return None;
        }
        Some(Self {
            wait,
            slot,
            process,
        })
    }
}

impl Drop for Waiter {
    #[expect(
        unsafe_code,
        reason = "unregisters the wait, then frees what only the wait could reach"
    )]
    fn drop(&mut self) {
        // SAFETY: `wait` came from RegisterWaitForSingleObject. With
        // INVALID_HANDLE_VALUE this returns once no callback can run.
        unsafe { UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE) };
        // SAFETY: the pool no longer touches `slot`.
        unsafe { free(self.slot) };
        // `process` drops after this body, so its handle closes last.
    }
}

/// The pool's callback: runs the observer's callback once.
#[expect(
    unsafe_code,
    reason = "a thread-pool callback receives the context pointer registered with it"
)]
unsafe extern "system" fn fired(context: *mut c_void, _timed_out: u8) {
    // SAFETY: `context` is the slot, alive until the wait is unregistered.
    let slot = unsafe { &*context.cast::<AtomicPtr<ExitCallback>>() };
    let callback = slot.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !callback.is_null() {
        // SAFETY: swapped out once, so this is its only owner.
        let callback = unsafe { Box::from_raw(callback) };
        callback();
    }
}

/// Frees a slot and its callback if it never ran.
///
/// # Safety
/// `slot` came from `Box::into_raw` and nothing else can reach it.
#[expect(unsafe_code, reason = "reclaims the boxes made in `register`")]
unsafe fn free(slot: *mut AtomicPtr<ExitCallback>) {
    // SAFETY: the caller guarantees sole ownership.
    let slot = unsafe { Box::from_raw(slot) };
    let callback = slot.swap(std::ptr::null_mut(), Ordering::AcqRel);
    if !callback.is_null() {
        // SAFETY: as above.
        drop(unsafe { Box::from_raw(callback) });
    }
}

/// Whether `path` is on a fixed local drive (`C:\...`), never a share.
#[expect(unsafe_code, reason = "GetDriveTypeW reads a NUL-terminated root path")]
fn on_fixed_drive(path: &str) -> bool {
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let bytes = path.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || &bytes[1..3] != b":\\" {
        return false;
    }
    let root: Vec<u16> = path[..3].encode_utf16().chain([0]).collect();
    // SAFETY: `root` is NUL-terminated and lives for the call.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
}

/// The `ProductName` and `CompanyName` of `path`'s version resource, in its
/// first language.
#[expect(
    unsafe_code,
    reason = "the version APIs fill a buffer and return pointers into it"
)]
fn version_strings(path: &str) -> Option<(String, String)> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let mut ignored = 0_u32;
    // SAFETY: `wide` is NUL-terminated.
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &raw mut ignored) };
    if size == 0 || size > 1 << 20 {
        return None;
    }
    let mut data = vec![0_u8; size as usize];
    // SAFETY: `data` holds `size` writable bytes.
    if unsafe { GetFileVersionInfoW(wide.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    // `len` counts bytes for the translation table and characters for text.
    let query = |key: &str, in_bytes: bool| -> Option<&[u16]> {
        let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
        let mut value: *mut c_void = std::ptr::null_mut();
        let mut len = 0_u32;
        // SAFETY: `data` is the block GetFileVersionInfoW filled; the result
        // points into it and `len` counts its units.
        let ok = unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                key.as_ptr(),
                &raw mut value,
                &raw mut len,
            )
        };
        if ok == 0 || value.is_null() {
            return None;
        }
        let start = data.as_ptr() as usize;
        let at = value as usize;
        let units = if in_bytes {
            len as usize / 2
        } else {
            len as usize
        };
        (at >= start && at + units * 2 <= start + data.len())
            // SAFETY: checked to lie inside `data`.
            .then(|| unsafe { std::slice::from_raw_parts(value.cast::<u16>(), units) })
    };
    let translation = query("\\VarFileInfo\\Translation", true)?;
    let (&language, &codepage) = (translation.first()?, translation.get(1)?);
    let text = |name: &str| {
        let units = query(
            &format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\{name}"),
            false,
        )?;
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        Some(String::from_utf16_lossy(&units[..end]))
    };
    Some((text("ProductName")?, text("CompanyName")?))
}

#[cfg(test)]
mod tests;
