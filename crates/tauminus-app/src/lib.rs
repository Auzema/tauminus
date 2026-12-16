// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Use cases for Tauminus and the ports that adapters implement.
//!
//! Adapters (PTY, SSH, storage) implement the traits in [`ports`]. The desktop
//! shell builds the use cases with concrete adapters and calls them from IPC
//! commands. Nothing in this crate knows about Tauri or a specific transport
//! library.

pub mod agent_tokens;
pub mod agents;
pub mod avatars;
pub mod clipboard;
pub mod cloud;
pub mod command_outputs;
mod connections;
pub mod copy;
pub mod diff_notes;
#[cfg(test)]
mod fakes;
mod files;
mod fill;
mod forwards;
mod git_changes;
pub mod guard_broker;
#[cfg(any(test, feature = "testing"))]
pub mod helper_host;
#[cfg(feature = "testing")]
pub use tmux::herdr::tests::two_terminal_herdr_fixture;
pub mod history;
mod host_access;
pub mod host_install;
pub mod host_links;
pub mod host_settings;
mod hosts;
pub mod inventory;
pub mod layout;
pub mod link_settings;
pub mod listeners;
mod local;
mod mosh;
pub mod notify;
pub mod ports;
pub mod preflight;
mod preview;
pub mod project_files;
pub mod project_git;
mod projects;
pub mod recents;
pub mod recording;
mod serial;
mod session;
pub mod settings;
mod snippets;
mod ssh;
pub mod state;
pub mod sync;
mod telnet;
mod tmux;
mod triggers;
pub mod trust;
pub mod vault;
pub mod workspaces;

pub use connections::{
    AuthorizedTarget, Connections, DialPermit, Draft, LiveKey, Login, LoginError, LoginGate,
    SavedLiveKey,
};
pub use files::{
    ConflictChoice, Direction, FileVersion, Files, FilesError, MAX_QUEUED, MAX_SESSIONS,
    TransferEffect, TransferState, TransferStatus, saved_replacement_account,
};
pub use fill::{Fill, FillError, Offer};
pub use forwards::{
    CheckError, Failure, Forwards, HostMark, Phase, PreviewSource, PreviewSourceError, RuleSource,
    RuleState, StartError, Ticket,
};
pub use git_changes::{
    CachedGitStatus, CommitResult, CommittedComparison, CommittedEntry, CommittedFile,
    CommittedPreview, GitChanges, GitError, MAX_COMMITTED_FILES, ProjectScopeFence, PushResult,
    ScopeFenceGuard,
};
pub use host_access::{BookLogins, HostLoginError, LoginSource, PlainStaging, Routed, SshHosts};
pub use hosts::{
    ConfigState, Duplicated, FileImportRow, ForwardEdit, HostBook, HostBookError, IMPORT_GROUP,
    ImportReport, Reading, config_states_in,
};
pub use local::{LocalShells, UnknownShell};
pub use mosh::{MoshOpenError, MoshSessions};
pub use preview::{
    Bounds, MAX_PREVIEWS, OpenPreview, PreviewError, PreviewEvent, PreviewEvents, PreviewHost,
    PreviewHostError, PreviewId, PreviewListener, PreviewOpened, PreviewStarter, PreviewStatus,
    Previews,
};
pub use project_files::{
    Baseline, CreateKind, Expected, FsEntry, MetadataReason, ProjectFiles, ProjectFilesError,
    ProjectListing, ProjectScope, RangeOutcome, ReadOutcome, SaveGate, WriteOptions, WriteOutcome,
};
pub use projects::{
    AddedProject, BROWSE_LIMIT, Browse, BrowsedFolder, ForgeLookup, GitInfo,
    OrchestratedTaskWorktree, OrchestrationCheckout, PathRefusal, ProjectEntry, ProjectMark,
    Projects, ProjectsError, TaskCheckout, TaskWorktree, TaskWorktreeError,
};
pub use serial::SerialSessions;
pub use session::{
    CHAT_TURN_LIMIT, ChatInput, DeviceAccess, DeviceAuthorizer, DeviceSession, DeviceSessionError,
    QUEUE_SETTLE, RECENT_OUTPUT, ScreenFrame, ScreenSnapshot, SessionConfig, SessionError,
    SessionLease, SessionManager, SessionSlot, SubmittedPrompt, TapKind, TapMaker,
};
pub use snippets::{Skipped, SnippetBook, SnippetBookError, startup_text};
pub use ssh::{SshOpenError, SshSessions};
pub use sync::{SyncRunError, SyncService, SyncServiceError, Syncer};
pub use telnet::TelnetSessions;
pub use tmux::herdr::{HerdrChange, HerdrError, HerdrScreen};
pub use tmux::{
    AttachRequest, Attached, AttachedHow, COMMAND_DEADLINE, Change, ControlId, CreateProgress,
    EndOutcome, HerdrOrigin, MAX_PAGE, Opened, PaneLaunch, ScreenProof, TabWindow, TmuxError,
    TmuxSessions, TopologyEvent, TopologySink, WindowPage,
};
pub use triggers::{Prepared, TriggerBook, TriggerBookError};
