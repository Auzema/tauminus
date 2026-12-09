use crate::{Child, ChildKiller, ExitStatus};
use anyhow::Context as _;
use std::io::{Error as IoError, Result as IoResult};
use std::os::windows::io::{AsRawHandle, RawHandle};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use winapi::shared::minwindef::DWORD;
use winapi::shared::winerror::WAIT_TIMEOUT;
use winapi::um::processthreadsapi::*;
use winapi::um::synchapi::WaitForSingleObject;
use winapi::um::winbase::{INFINITE, WAIT_OBJECT_0};

pub mod conpty;
mod procthreadattr;
mod psuedocon;

use filedescriptor::OwnedHandle;

#[derive(Debug)]
pub struct WinChild {
    proc: Arc<OwnedHandle>,
}

impl WinChild {
    fn wait_for(&self, timeout: DWORD) -> IoResult<Option<ExitStatus>> {
        let proc = self.proc.as_raw_handle() as _;
        match unsafe { WaitForSingleObject(proc, timeout) } {
            WAIT_TIMEOUT => return Ok(None),
            WAIT_OBJECT_0 => {}
            _ => return Err(IoError::last_os_error()),
        }
        let mut status: DWORD = 0;
        if unsafe { GetExitCodeProcess(proc, &mut status) } != 0 {
            Ok(Some(ExitStatus::with_exit_code(status)))
        } else {
            Err(IoError::last_os_error())
        }
    }
}

fn terminate(proc: &OwnedHandle) -> IoResult<()> {
    if unsafe { TerminateProcess(proc.as_raw_handle() as _, 1) } == 0 {
        Err(IoError::last_os_error())
    } else {
        Ok(())
    }
}

impl ChildKiller for WinChild {
    fn kill(&mut self) -> IoResult<()> {
        terminate(&self.proc)
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(WinChildKiller {
            proc: Arc::clone(&self.proc),
        })
    }
}

#[derive(Debug, Clone)]
pub struct WinChildKiller {
    proc: Arc<OwnedHandle>,
}

impl ChildKiller for WinChildKiller {
    fn kill(&mut self) -> IoResult<()> {
        terminate(&self.proc)
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(self.clone())
    }
}

impl Child for WinChild {
    fn try_wait(&mut self) -> IoResult<Option<ExitStatus>> {
        self.wait_for(0)
    }

    fn wait(&mut self) -> IoResult<ExitStatus> {
        self.wait_for(INFINITE)?
            .ok_or_else(|| IoError::other("process wait timed out"))
    }

    fn process_id(&self) -> Option<u32> {
        let res = unsafe { GetProcessId(self.proc.as_raw_handle() as _) };
        if res == 0 {
            None
        } else {
            Some(res)
        }
    }

    fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        Some(self.proc.as_raw_handle())
    }
}

impl std::future::Future for WinChild {
    type Output = anyhow::Result<ExitStatus>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<anyhow::Result<ExitStatus>> {
        match self.try_wait() {
            Ok(Some(status)) => Poll::Ready(Ok(status)),
            Err(err) => Poll::Ready(Err(err).context("Failed to retrieve process exit status")),
            Ok(None) => {
                let proc = Arc::clone(&self.proc);
                let waker = cx.waker().clone();
                std::thread::Builder::new().spawn(move || {
                    unsafe {
                        WaitForSingleObject(proc.as_raw_handle() as _, INFINITE);
                    }
                    waker.wake();
                })?;

                Poll::Pending
            }
        }
    }
}
