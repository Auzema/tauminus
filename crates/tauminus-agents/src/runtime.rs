// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a launch of an agent CLI chooses for itself: its token and the
//! conversation it opens (spec 9.1, ADR 0037).

use std::fmt::Write as _;

use tauminus_app::ports::AgentRuntimeError;
use tauminus_domain::AgentRef;
use tauminus_domain::agent_launch::{AgentCli, LaunchToken};

use crate::launch::is_conversation_uuid;

fn system_random_bytes() -> Result<[u8; 16], AgentRuntimeError> {
    let mut bytes = [0; 16];
    rand::TryRng::try_fill_bytes(&mut rand::rngs::SysRng, &mut bytes)
        .map_err(|error| AgentRuntimeError::Failed(error.to_string()))?;
    Ok(bytes)
}

fn random_bytes() -> Option<[u8; 16]> {
    system_random_bytes().ok()
}

/// A fresh identity for a plain PTY launch.
///
/// # Errors
/// Returns a runtime error when the OS random source is unavailable.
pub fn plain_launch_token() -> Result<LaunchToken, AgentRuntimeError> {
    system_random_bytes().map(LaunchToken::from_bytes)
}

/// A version 4 UUID from 16 random bytes: what Claude Code takes as a
/// conversation id.
fn new_conversation(entropy: Option<[u8; 16]>) -> Result<AgentRef, AgentRuntimeError> {
    let mut bytes =
        entropy.ok_or_else(|| AgentRuntimeError::Failed("no source of random numbers".into()))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    let id = format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    AgentRef::parse(&id)
        .ok()
        .filter(|id| is_conversation_uuid(id.as_str()))
        .ok_or_else(|| AgentRuntimeError::Failed("the conversation id is malformed".into()))
}

/// A reference identified by this launch. Only a new conversation takes
/// `--session-id`; a resume already names its own conversation in argv.
#[derive(Debug, Clone)]
pub enum LaunchConversation {
    New(AgentRef),
    Existing(AgentRef),
    Unknown,
}

impl LaunchConversation {
    /// The UUID the launcher gives a new Claude Code conversation.
    #[must_use]
    pub fn new_id(&self) -> Option<String> {
        match self {
            Self::New(id) => Some(id.as_str().to_owned()),
            Self::Existing(_) | Self::Unknown => None,
        }
    }

    /// The reference the agent record retains after launch.
    #[must_use]
    pub fn reference(self) -> Option<AgentRef> {
        match self {
            Self::New(id) | Self::Existing(id) => Some(id),
            Self::Unknown => None,
        }
    }
}

/// The conversation selected for a foreground launch.
///
/// # Errors
/// If a new Claude conversation requires entropy and the host cannot provide it.
pub fn plain_conversation(
    cli: AgentCli,
    args: &[String],
) -> Result<LaunchConversation, AgentRuntimeError> {
    select_conversation(cli, args, random_bytes)
}

fn select_conversation(
    cli: AgentCli,
    args: &[String],
    entropy: impl FnOnce() -> Option<[u8; 16]>,
) -> Result<LaunchConversation, AgentRuntimeError> {
    let exact = match args {
        [flag, id]
            if (cli == AgentCli::ClaudeCode && matches!(flag.as_str(), "--resume" | "-r"))
                || (cli == AgentCli::Codex && flag == "resume") =>
        {
            Some(id.as_str())
        }
        [flag] if cli == AgentCli::ClaudeCode => flag.strip_prefix("--resume="),
        _ => None,
    };
    // Both CLIs can select by name. A name can be reassigned, so remember
    // only a concrete thread id from user-supplied arguments.
    if let Some(id) = exact.filter(|id| is_conversation_uuid(id)) {
        return Ok(LaunchConversation::Existing(
            AgentRef::parse(id).map_err(|error| AgentRuntimeError::Failed(error.to_string()))?,
        ));
    }
    // A selector may open an existing conversation by name, latest, or an interactive picker.
    // Without its exact id there is nothing to record. Ignore words after the option delimiter.
    if cli != AgentCli::ClaudeCode
        || args.iter().take_while(|arg| *arg != "--").any(|arg| {
            let flag = arg.split('=').next().unwrap_or(arg);
            matches!(
                flag,
                "--resume"
                    | "--continue"
                    | "--from-pr"
                    | "--fork-session"
                    | "--no-session-persistence"
                    | "--remote"
                    | "--teleport"
            ) || (flag.starts_with('-') && !flag.starts_with("--") && flag.contains(['r', 'c']))
        })
    {
        return Ok(LaunchConversation::Unknown);
    }
    new_conversation(entropy()).map(LaunchConversation::New)
}

#[cfg(test)]
mod tests;
