// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The identity of an agent session and of the persistent sessions that saved
//! workspaces still name (ADR 0044, ADR 0052).
//!
//! A persistent session is named by [`SessionKey`]: the host, the runtime
//! instance and the id the runtime gave the session. The session's name, its
//! windows and the agent CLI's conversation id ([`AgentRef`]) are not part of
//! it, so renaming creates no copy and a conversation id never identifies a
//! terminal. [`SessionId`](crate::SessionId) stays the id of a live stream.
//!
//! Tauminus makes keys for plain agents only. A stored tmux or Herdr instance is
//! read and written back, never made.

use std::fmt;

use thiserror::Error;

use crate::project::HostRef;

/// Longest instance text, runtime id and agent reference, in bytes.
const MAX_INSTANCE: usize = 128;
const MAX_RUNTIME_ID: usize = 64;
/// Longest agent conversation id.
pub const MAX_AGENT_REF: usize = 256;
/// Longest Herdr core id.
const MAX_CORE_ID: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RuntimeError {
    #[error("a runtime instance reads tmux:<pid>:<start time> or herdr:<core id>, not {0:?}")]
    Instance(String),
    #[error("a runtime session id is 1 to {MAX_RUNTIME_ID} characters with no space or control")]
    RuntimeId,
    #[error("an agent reference is 1 to {MAX_AGENT_REF} characters with no control character")]
    AgentRef,
}

/// One start of a runtime on a host (ADR 0044). A runtime that keeps its
/// sessions across a restart keeps its instance.
///
/// tmux: `tmux:<server pid>:<server start time>`. Herdr: `herdr:<core id>`.
/// Opaque to the UI, which compares two for equality and prints them only in
/// Session info.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuntimeInstance(String);

impl RuntimeInstance {
    /// An open plain agent's process-local identity. Stored runtime sessions
    /// cannot parse this value: a plain PTY cannot be restored or reattached.
    #[must_use]
    pub fn plain_agent(token: &crate::agent_launch::LaunchToken) -> Self {
        Self(format!("plain:{}", token.as_str()))
    }

    /// Reads a stored instance. O(n).
    ///
    /// # Errors
    /// [`RuntimeError::Instance`] when the text is neither form.
    pub fn parse(text: &str) -> Result<Self, RuntimeError> {
        let bad = || RuntimeError::Instance(text.chars().take(MAX_INSTANCE).collect());
        let stored = if let Some(rest) = text.strip_prefix("tmux:") {
            let (pid, start) = rest.split_once(':').ok_or_else(bad)?;
            let pid = pid.parse::<u32>().map_err(|_| bad())?;
            let start = start.parse::<u64>().map_err(|_| bad())?;
            // Digits only: `+1` and leading zeros would be two spellings.
            text == format!("tmux:{pid}:{start}")
        } else {
            text.strip_prefix("herdr:").is_some_and(|id| {
                !id.is_empty()
                    && id.len() <= MAX_CORE_ID
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
        };
        if stored {
            Ok(Self(text.to_owned()))
        } else {
            Err(bad())
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RuntimeInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The id a runtime gave a session: tmux `$3`, Herdr `t7`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuntimeId(String);

impl RuntimeId {
    /// O(n).
    ///
    /// # Errors
    /// [`RuntimeError::RuntimeId`] for an empty or long id, or one with a
    /// space or control character.
    pub fn parse(text: &str) -> Result<Self, RuntimeError> {
        let valid = !text.is_empty()
            && text.len() <= MAX_RUNTIME_ID
            && !text.chars().any(|c| c.is_control() || c.is_whitespace());
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(RuntimeError::RuntimeId)
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RuntimeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The identity of a persistent session: host, runtime instance and the id
/// the runtime gave it (1-R13). Equality is equality of the three. The
/// session's name, its windows and its [`AgentRef`] are not in it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionKey {
    pub host: HostRef,
    pub instance: RuntimeInstance,
    pub runtime_id: RuntimeId,
}

impl SessionKey {
    #[must_use]
    pub fn new(host: HostRef, instance: RuntimeInstance, runtime_id: RuntimeId) -> Self {
        Self {
            host,
            instance,
            runtime_id,
        }
    }
}

/// The agent CLI's own conversation id (`claude --resume`, `codex resume`).
/// Stored apart from the session, used only to resume that conversation, and
/// never part of a [`SessionKey`] (1-R15).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentRef(String);

impl AgentRef {
    /// O(n).
    ///
    /// # Errors
    /// [`RuntimeError::AgentRef`] for an empty or long id, or one with a
    /// control character.
    pub fn parse(text: &str) -> Result<Self, RuntimeError> {
        let valid =
            !text.is_empty() && text.len() <= MAX_AGENT_REF && !text.chars().any(char::is_control);
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(RuntimeError::AgentRef)
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests;
