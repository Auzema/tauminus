// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Copying an agent CLI token from the vault to a host (spec 27-R9). The
//! view reviews a copy and may cancel it; the copy itself waits for the
//! person's yes in a native dialog that names the host and warns about its
//! other accounts. No reply carries the token.

use std::sync::Arc;

use serde::Serialize;
use specta::Type;
use tauminus_app::agent_tokens::{
    AgentTokenError, AgentTokens, CopyConsent, CopyReview, OtherUsers,
};
use tauminus_app::ports::BoxFuture;
use tauminus_domain::agent_launch::AgentCli;
use tauminus_domain::{HostId, HostRef};
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};

/// The copy use case; `None` when the saved hosts could not be read.
pub(crate) struct AgentTokensState(pub(crate) Option<Arc<AgentTokens>>);

/// What asks the person before a copy. Tests manage their own before
/// `install`; the app's is the system dialog.
pub(crate) type CopyConsentState = Arc<dyn CopyConsent>;

/// The system's own dialog.
pub(crate) struct CopyDialog<R: tauri::Runtime>(pub(crate) tauri::AppHandle<R>);

impl<R: tauri::Runtime> CopyConsent for CopyDialog<R> {
    fn confirm(&self, question: String) -> BoxFuture<'_, bool> {
        let app = self.0.clone();
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || {
                use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
                app.dialog()
                    .message(question)
                    .title("Copy an agent token to a host")
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "Copy token".into(),
                        "Cancel".into(),
                    ))
                    .blocking_show()
            })
            .await
            .unwrap_or(false)
        })
    }
}

/// The host's other login accounts, as the confirmation shows them.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum OtherUsersView {
    /// `names` lists at most 20 of the `count` other accounts; `sessions`
    /// counts the other logins of the copy's own account.
    Known {
        count: u32,
        names: Vec<String>,
        sessions: u32,
    },
    /// The host did not say, or keeps accounts in a directory Tauminus cannot list.
    Unknown,
}

/// A reviewed copy. Names the vault record; never holds its secret.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentTokenReviewView {
    review: String,
    host: Option<String>,
    host_label: String,
    agent: String,
    agent_name: String,
    /// The vault record's name, never its id or secret.
    credential_record_name: String,
    destination: String,
    other_users: OtherUsersView,
    /// The confirmation warns: other accounts or sessions, or none known.
    shared: bool,
}

impl From<CopyReview> for AgentTokenReviewView {
    fn from(review: CopyReview) -> Self {
        let shared = review.others.shared();
        Self {
            host: match review.host {
                HostRef::Local => None,
                HostRef::Saved(id) => Some(id.as_str().to_owned()),
            },
            review: review.review,
            host_label: review.host_label,
            agent: review.cli.id().to_owned(),
            agent_name: review.cli.name().to_owned(),
            credential_record_name: review.record_name,
            destination: review.destination,
            other_users: match review.others {
                OtherUsers::Known {
                    count,
                    names,
                    sessions,
                } => OtherUsersView::Known {
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                    names,
                    sessions: u32::try_from(sessions).unwrap_or(u32::MAX),
                },
                OtherUsers::Unknown => OtherUsersView::Unknown,
            },
            shared,
        }
    }
}

fn error(error: &AgentTokenError) -> CommandError {
    let code = match error {
        AgentTokenError::Locked => ErrorCode::VaultLocked,
        AgentTokenError::Cancelled => ErrorCode::Cancelled,
        AgentTokenError::Expired | AgentTokenError::Changed => ErrorCode::Stale,
        AgentTokenError::Exists(_) => ErrorCode::AlreadyExists,
        AgentTokenError::Unreachable => ErrorCode::ConnectFailed,
        AgentTokenError::Busy => ErrorCode::Busy,
        AgentTokenError::Unsupported(_) | AgentTokenError::NoShell => ErrorCode::Unsupported,
        AgentTokenError::HostGone | AgentTokenError::Missing => ErrorCode::NotFound,
        AgentTokenError::Synced | AgentTokenError::NotToken | AgentTokenError::UnsafeFolder(_) => {
            ErrorCode::NotAllowed
        }
        AgentTokenError::Unavailable(_) => ErrorCode::SecretUnavailable,
        AgentTokenError::Failed(_) => ErrorCode::Internal,
        AgentTokenError::Unconfirmed(_) => ErrorCode::Unconfirmed,
    };
    CommandError::new(code, error.to_string())
}

fn tokens(state: &AgentTokensState) -> Result<&Arc<AgentTokens>, CommandError> {
    state.0.as_ref().ok_or_else(|| {
        CommandError::new(
            ErrorCode::StoreFailed,
            "the saved hosts could not be read, so no token can be copied",
        )
    })
}

fn target(host: Option<&str>, agent: &str) -> Result<(HostRef, AgentCli), CommandError> {
    let host = host.map_or(Ok(HostRef::Local), |id| {
        HostId::parse(id)
            .map(HostRef::Saved)
            .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e.to_string()))
    })?;
    let cli = AgentCli::from_id(agent).ok_or_else(|| {
        CommandError::new(ErrorCode::InvalidArgument, "no such agent CLI".to_owned())
    })?;
    Ok((host, cli))
}

/// What copying the vault record's token to `host` (`null` for This
/// computer) for `agent` would do. Writes nothing.
#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_token_review(
    state: State<'_, AgentTokensState>,
    host: Option<String>,
    agent: String,
    credential_record: String,
) -> Result<AgentTokenReviewView, CommandError> {
    let (host, cli) = target(host.as_deref(), &agent)?;
    tokens(&state)?
        .review(host, cli, &credential_record)
        .await
        .map(Into::into)
        .map_err(|e| error(&e))
}

/// Runs a reviewed copy once, after the person's yes in the system dialog.
#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_token_copy(
    state: State<'_, AgentTokensState>,
    review: String,
    host: Option<String>,
    agent: String,
) -> Result<(), CommandError> {
    let (host, cli) = target(host.as_deref(), &agent)?;
    tokens(&state)?
        .copy(&review, &host, cli)
        .await
        .map_err(|e| error(&e))
}

/// Drops a review, writing nothing. `false` when no such review waits.
#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_token_cancel(
    state: State<'_, AgentTokensState>,
    review: String,
) -> Result<bool, CommandError> {
    Ok(tokens(&state)?.cancel(&review))
}
