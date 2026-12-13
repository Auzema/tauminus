// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Operations a run can request. The transport supplies the caller separately.

use crate::agent_launch::{AgentCli, AgentMode};

/// A single ASCII request packet, without its stream delimiter.
pub const MAX_RUN_REQUEST: usize = 96;

/// The control socket inode pinned by the launch wrapper before it execs the CLI.
pub const RUN_SOCKET_FD: i32 = 31;
/// The Linux process name set after the socket inode has been pinned.
pub const RUN_RECEIVER_READY: &str = "tauminus-ready";
/// The live receiver's acknowledgement on its dedicated SSH channel.
/// A v1 receiver would report partial completion as a refusal.
pub const RUN_CHANNEL_HELLO: &[u8] = b"tauminus-run-v2\n";

/// One fixed reply byte on both transport legs. Paths and host output stay private.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RunOutcome {
    Refused = b'0',
    Completed = b'1',
    SetupIncomplete = b'2',
    Unconfirmed = b'3',
    CheckoutIncomplete = b'4',
}

impl RunOutcome {
    #[must_use]
    pub fn parse(frame: &[u8]) -> Option<Self> {
        match frame {
            b"0" => Some(Self::Refused),
            b"1" => Some(Self::Completed),
            b"2" => Some(Self::SetupIncomplete),
            b"3" => Some(Self::Unconfirmed),
            b"4" => Some(Self::CheckoutIncomplete),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOperation {
    StartWorker {
        cli: AgentCli,
        requested_mode: Option<AgentMode>,
    },
    CreateWorktree {
        name: String,
        run_setup: bool,
    },
}

/// Task names are single Git branch and directory components.
#[must_use]
pub fn valid_task_name(name: &str) -> bool {
    name.len() <= 64
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl RunOperation {
    /// The wire grammar has no caller, host, project, path, or executable fields.
    #[must_use]
    pub fn parse(packet: &[u8]) -> Option<Self> {
        if packet.len() > MAX_RUN_REQUEST {
            return None;
        }
        let mut words = std::str::from_utf8(packet).ok()?.split(' ');
        let (operation, value) = (words.next()?, words.next()?);
        let choice = words.next();
        if words.next().is_some() {
            return None;
        }
        match operation {
            "worker" => {
                let cli = AgentCli::from_id(value)?;
                cli.command()?;
                let requested_mode = match choice {
                    Some(id) => Some(AgentMode::from_id(id)?),
                    None => None,
                };
                Some(Self::StartWorker {
                    cli,
                    requested_mode,
                })
            }
            "worktree" if valid_task_name(value) => Some(Self::CreateWorktree {
                name: value.to_owned(),
                run_setup: match choice {
                    Some("setup") => true,
                    Some("skip-setup") => false,
                    _ => return None,
                },
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requests_only_select_the_worker_or_task() {
        assert_eq!(
            RunOperation::parse(b"worker codex"),
            Some(RunOperation::StartWorker {
                cli: AgentCli::Codex,
                requested_mode: None
            })
        );
        assert_eq!(
            RunOperation::parse(b"worktree review-42 setup"),
            Some(RunOperation::CreateWorktree {
                name: "review-42".into(),
                run_setup: true
            })
        );
        for request in [
            "worker codex supervised other",
            "worker custom",
            "worker codex --args",
            "worker  codex",
            "worktree ../task skip-setup",
            "worktree x unknown",
            "worktree a setup\nworker codex",
            "register 123",
            "worker codex full-access ",
        ] {
            assert!(
                RunOperation::parse(request.as_bytes()).is_none(),
                "{request}"
            );
        }
    }
}
