// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Connect to the control socket pinned by the original Linux launch wrapper.

use std::sync::Arc;
use std::time::Duration;

use super::{HostId, OpenClass, SshConnection, SshHosts, open_owned};
use crate::agents::run_requests::RunCapture;
use crate::ports::{ProjectReadHandle, TerminalEvent, TerminalInput, TerminalStream};
use crate::tmux::TmuxError;
use tauminus_domain::LaunchPane;
use tauminus_domain::agent_orchestration::request::{
    RUN_CHANNEL_HELLO, RUN_RECEIVER_READY, RUN_SOCKET_FD,
};

pub(super) struct RunChannel {
    stream: Option<TerminalStream>,
    process: Box<dyn ProjectReadHandle>,
    pid: u32,
}

impl Drop for RunChannel {
    fn drop(&mut self) {
        if let Some(stream) = &self.stream {
            stream.terminator.terminate();
        }
    }
}

fn live_leader(stat: &[u8], pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(text) = std::str::from_utf8(stat) else {
        return false;
    };
    let Some((id, tail)) = text.split_once(" (") else {
        return false;
    };
    let Some((_, fields)) = tail.rsplit_once(") ") else {
        return false;
    };
    let mut words = fields.split_ascii_whitespace();
    if id.parse::<u32>() != Ok(pid) {
        return false;
    }
    if !matches!(words.next(), Some("R" | "S" | "D" | "T" | "t" | "I")) {
        return false;
    }
    words.nth(2).and_then(|sid| sid.parse::<u32>().ok()) == Some(pid)
}

impl RunChannel {
    pub(super) async fn check_process(&self) -> Result<(), TmuxError> {
        let stat = self
            .process
            .read_at(0, 1024)
            .await
            .map_err(|_| TmuxError::Unconfirmed)?;
        live_leader(&stat, self.pid)
            .then_some(())
            .ok_or(TmuxError::Unconfirmed)
    }

    pub(super) fn take(mut self) -> Result<TerminalStream, TmuxError> {
        self.stream.take().ok_or(TmuxError::Unconfirmed)
    }
}

/// A token lookup can recover a session for display. Only the admitted
/// create reply identifies a pane to which the desktop may send its ticket.
fn original_run_pane(
    receipt: Option<LaunchPane>,
    observed: Option<LaunchPane>,
) -> Result<LaunchPane, TmuxError> {
    receipt
        .filter(|pane| Some(*pane) == observed)
        .ok_or(TmuxError::Unconfirmed)
}

impl SshHosts {
    pub(super) async fn run_channel(
        &self,
        host: &HostId,
        connection: &Arc<dyn SshConnection>,
        receipt: Option<LaunchPane>,
        observed: Option<LaunchPane>,
        capture: &RunCapture,
    ) -> Result<RunChannel, TmuxError> {
        let pane = original_run_pane(receipt, observed)?;
        let channels = self.exec_channels(host, connection);
        let open = async {
            let files = open_owned(
                &channels.opens,
                OpenClass::Regular,
                Arc::clone(connection),
                |conn, _waiting| conn.open_project_fs(),
                |fs| fs,
                |late| async move { drop(late) },
            )
            .await
            .map_err(|_| TmuxError::Unconfirmed)?;
            let dir = format!("/proc/{}", pane.pid);
            let process = files
                .open_read(&format!("{dir}/stat"))
                .await
                .map_err(|_| TmuxError::Unconfirmed)?;
            let mut run = RunChannel {
                stream: None,
                process,
                pid: pane.pid,
            };
            let comm = files
                .open_read(&format!("{dir}/comm"))
                .await
                .map_err(|_| TmuxError::Unconfirmed)?;
            let expected = format!("{RUN_RECEIVER_READY}\n");
            loop {
                run.check_process().await?;
                if comm
                    .read_at(0, 32)
                    .await
                    .map_err(|_| TmuxError::Unconfirmed)?
                    == expected.as_bytes()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let socket = format!("{dir}/fd/{RUN_SOCKET_FD}");
            run.stream = Some(
                open_owned(
                    &channels.opens,
                    OpenClass::Regular,
                    Arc::clone(connection),
                    move |conn, _waiting| {
                        Box::pin(async move { conn.open_streamlocal(&socket).await })
                    },
                    |stream| stream,
                    |late| async move {
                        late.terminator.terminate();
                    },
                )
                .await
                .map_err(|_| TmuxError::Unconfirmed)?,
            );
            run.check_process().await?;
            if comm
                .read_at(0, 32)
                .await
                .map_err(|_| TmuxError::Unconfirmed)?
                != expected.as_bytes()
            {
                return Err(TmuxError::Unconfirmed);
            }
            let stream = run.stream.as_mut().ok_or(TmuxError::Unconfirmed)?;
            stream
                .input
                .send(TerminalInput::Data(capture.ticket().to_vec()))
                .await
                .map_err(|_| TmuxError::Unconfirmed)?;
            let mut received = 0;
            while received < RUN_CHANNEL_HELLO.len() {
                let Some(TerminalEvent::Output(bytes)) = stream.events.recv().await else {
                    return Err(TmuxError::Unconfirmed);
                };
                if bytes.is_empty() || !RUN_CHANNEL_HELLO[received..].starts_with(&bytes) {
                    return Err(TmuxError::Unconfirmed);
                }
                received += bytes.len();
            }
            run.check_process().await?;
            Ok(run)
        };
        tokio::time::timeout(Duration::from_secs(15), open)
            .await
            .map_err(|_| TmuxError::Unconfirmed)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_channel_requires_the_pane_in_the_original_create_reply() {
        use tauminus_domain::PaneId;

        let original = LaunchPane {
            id: PaneId(7),
            pid: 41,
        };
        let other_pid = LaunchPane {
            pid: 42,
            ..original
        };
        let other_pane = LaunchPane {
            id: PaneId(8),
            ..original
        };
        assert_eq!(
            original_run_pane(Some(original), Some(original)).unwrap(),
            original
        );
        for (receipt, observed) in [
            (None, Some(original)),
            (Some(original), None),
            (Some(original), Some(other_pid)),
            (Some(original), Some(other_pane)),
        ] {
            assert!(matches!(
                original_run_pane(receipt, observed),
                Err(TmuxError::Unconfirmed)
            ));
        }
    }

    #[test]
    fn reads_the_live_session_leader_even_with_punctuation_in_comm() {
        assert!(live_leader(b"42 (agent) (x) S 9 42 42 0 0\n", 42));
        for line in [
            b"42 (x) Z 9 42 42 0".as_slice(),
            b"42 (x) S 9 42 41 0",
            b"43 (x) S 9 42 42 0",
            b"42 (x) S 9",
            b"invalid",
        ] {
            assert!(!live_leader(line, 42));
        }
    }
}
