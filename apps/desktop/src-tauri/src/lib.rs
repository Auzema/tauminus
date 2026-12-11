// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Composition root: builds the adapters, hands them to the use cases, and
//! exposes the use cases to the webview as IPC commands.

mod agent_tokens;
mod agents;
#[cfg(feature = "bench-terminal-trace")]
mod bench_echo;
mod clipboard;
mod cloud;
mod commands;
mod config_import;
mod device_view;
mod diff_notes;
mod drops;
mod files;
mod fill;
mod forwards;
mod fs;
mod git;
mod guard;
mod history;
mod hook_entries;
mod host_links;
mod host_opens;
mod hosts;
mod import;
mod inspector;
mod inventory;
mod ipc;
mod ipc_bounds;
mod layout;
mod lifecycle;
mod links;
mod migration_notice;
mod mosh;
mod notices;
mod preflight;
mod preview;
mod projects;
mod recents;
mod recordings;
mod runtime_install;
mod runtime_sessions;
mod secrets;
mod serial;
mod settings;
mod snippets;
mod ssh;
mod sync;
mod telnet;
mod triggers;
mod update;
mod vault;
mod workspaces;
mod zmodem;

use std::sync::Arc;

use tauminus_app::vault::Vault;
use tauminus_app::{
    HostBook, LocalShells, SessionConfig, SessionManager, SnippetBook, SshSessions, TriggerBook,
};
use tauminus_domain::{HostPath, OsFamily};
use tauminus_pty::{LocalHost, LocalProjectFs, NativePtyLauncher, NativeShellFinder};
use tauminus_ssh::{AgentSource, HostKeyStore, OpenSshConfig, RusshConnector, SshHostFs};
use tauminus_store::vault::VaultFile;
use tauminus_store::{
    FileHistoryBackend, FileVaultBackend, JsonHostStore, JsonProjectStore, JsonSnippetStore,
    JsonTriggerStore, OsKeychain,
};
use tauri::Manager;
use tauri::webview::PageLoadEvent;
use tracing_subscriber::{
    EnvFilter, filter::Targets, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

// Both the IPC handler and the TypeScript exporter use this list.
macro_rules! registered_commands {
    ($registry:ident) => {
        $registry![
            commands::session_open,
            commands::local_shells,
            device_view::device_view_list,
            device_view::device_view_capture,
            preflight::preflight_run,
            preflight::inventory_get,
            inventory::inventory_scan::<tauri::Wry>,
            inventory::inventory_herdr_spaces,
            inventory::inventory_sessions_get,
            inventory::inventory_set_mapping,
            preflight::host_default_shell_set,
            runtime_install::host_dependencies_get,
            runtime_install::host_dependencies_check,
            runtime_install::runtime_update_plan,
            runtime_install::runtime_install_plan,
            runtime_install::runtime_install::<tauri::Wry>,
            runtime_install::runtime_install_status,
            runtime_install::runtime_install_postpone,
            runtime_install::runtime_install_cancel,
            runtime_install::runtime_install_dismiss,
            runtime_install::runtime_install_recheck,
            commands::session_write,
            commands::session_write_reply,
            fill::session_fill_offer,
            fill::session_fill_password,
            migration_notice::migration_notice_get,
            migration_notice::migration_notice_dismiss,
            runtime_sessions::runtime_attach::<tauri::Wry>,
            runtime_sessions::runtime_create::<tauri::Wry>,
            runtime_sessions::runtime_pane_attach,
            runtime_sessions::runtime_window_new,
            runtime_sessions::runtime_windows,
            runtime_sessions::runtime_window_resolve,
            runtime_sessions::runtime_detach,
            runtime_sessions::runtime_rename::<tauri::Wry>,
            runtime_sessions::runtime_screen_check::<tauri::Wry>,
            runtime_sessions::runtime_herdr_screen::<tauri::Wry>,
            runtime_sessions::runtime_end::<tauri::Wry>,
            runtime_sessions::runtime_herdr_start::<tauri::Wry>,
            zmodem::zmodem_listen,
            zmodem::zmodem_receive,
            zmodem::zmodem_choose::<tauri::Wry>,
            zmodem::zmodem_cancel,
            zmodem::zmodem_reveal,
            commands::session_write_bytes,
            commands::session_resize,
            commands::session_acknowledge,
            commands::session_close,
            commands::session_foreground,
            ssh::ssh_prompt_reply,
            host_opens::host_open_begin,
            host_opens::host_open_cancel,
            hosts::hosts_list,
            host_links::link_status::<tauri::Wry>,
            host_links::link_status_release,
            host_links::link_reconnect,
            host_links::link_cancel,
            host_links::link_disable,
            host_links::link_wake,
            hosts::host_save,
            hosts::host_edit_forward,
            hosts::host_set_favourite,
            hosts::host_set_highlight_sets,
            hosts::host_set_startup_snippet,
            hosts::host_test,
            hosts::host_login,
            hosts::host_duplicate,
            hosts::host_move,
            hosts::host_delete,
            hosts::group_save,
            hosts::group_delete,
            hosts::ssh_config_aliases,
            snippets::snippets_list,
            snippets::snippet_save,
            snippets::snippet_delete,
            snippets::snippet_command,
            snippets::host_startup,
            triggers::trigger_sets_list,
            triggers::trigger_set_save,
            triggers::trigger_set_delete,
            projects::projects_list,
            projects::local_terminal_project_ids,
            projects::project_add,
            projects::project_rename,
            projects::project_set_path,
            projects::project_remove,
            projects::project_move,
            projects::project_move_relative,
            projects::project_check,
            projects::project_task_worktrees,
            projects::project_create_worktree,
            projects::project_worktree_setup,
            projects::project_create_worktree_with_setup,
            projects::project_orchestrated_create_worktree,
            projects::project_remove_worktree,
            projects::project_task_status,
            projects::project_task_port_in_use,
            projects::project_task_diff,
            projects::project_task_committed_diff,
            projects::project_task_committed_file,
            projects::project_task_branch_action,
            projects::project_task_conflict_resolution::<tauri::Wry>,
            projects::project_task_pull_request_text,
            projects::project_forge,
            projects::forge_avatar,
            projects::project_browse,
            projects::project_check_path,
            projects::project_connect,
            agents::agent_capabilities,
            hook_entries::agent_hook_entries,
            hook_entries::agent_hook_remove,
            agents::agent_start::<tauri::Wry>,
            agents::agent_orchestration_active,
            agents::agent_orchestration_grant,
            agents::agent_orchestration_revoke,
            agents::agent_orchestration_end_run,
            agents::agent_orchestration_spawn_worker,
            agents::agent_host_mode,
            agents::agent_set_host_mode,
            agents::agent_set_session_mode,
            agents::plain::agent_open_plain::<tauri::Wry>,
            agents::chat::agent_chat_state,
            agents::chat::agent_chat_open,
            agents::chat::agent_chat_send,
            agents::chat::agent_chat_close,
            agents::chat::agent_chat_resume_raw,
            agents::agent_list,
            agents::agent_cancel,
            agents::agent_answer,
            agents::agent_resume,
            agents::agent_gate_input,
            agents::agent_write_input,
            agents::agent_gate_user_send,
            agents::agent_write_user_send,
            agents::agent_input_changed,
            agents::agent_seen,
            notices::agents::agent_notice_pane,
            notices::agents::agent_notice_mute,
            guard::guard_helper_status,
            guard::guard_helper_login,
            guard::guard_helper_install,
            guard::guard_reply,
            guard::guard_approvals,
            workspaces::workspace_load,
            workspaces::workspace_named_list,
            workspaces::workspace_named_save,
            workspaces::workspace_named_load,
            workspaces::workspace_named_delete,
            workspaces::workspace_save,
            workspaces::workspace_import_legacy,
            workspaces::workspace_on_close,
            workspaces::workspace_closed,
            layout::layout_open_branches,
            layout::layout_save_open_branches,
            layout::layout_sidebar,
            layout::layout_save_sidebar,
            layout::layout_inspector,
            layout::layout_pane_ratios,
            layout::layout_save_pane_ratios,
            layout::layout_save_inspector,
            recents::recent_projects,
            recents::recent_project_note,
            recents::recent_project_forget,
            triggers::trigger_defaults_save,
            triggers::trigger_pattern_check,
            triggers::trigger_prepare,
            triggers::trigger_scan,
            triggers::trigger_fire,
            notices::trigger_notify,
            telnet::telnet_connect,
            mosh::mosh_connect,
            recordings::recording_start,
            recordings::recording_stop,
            recordings::recordings_active,
            recordings::recordings_list,
            recordings::recording_import::<tauri::Wry>,
            recordings::recording_read,
            recordings::recording_checkpoints,
            recordings::recording_save_checkpoints,
            recordings::recording_bookmarks,
            recordings::recording_save_bookmarks,
            recordings::recording_delete,
            recordings::recordings_delete_scope,
            serial::serial_ports,
            serial::serial_open,
            config_import::ssh_config_preview,
            config_import::hosts_import_ssh_config_chosen::<tauri::Wry>,
            import::hosts_import_from::<tauri::Wry>,
            import::csv_preview::csv_preview::<tauri::Wry>,
            import::csv_preview::moba_preview::<tauri::Wry>,
            import::csv_preview::putty_preview,
            import::csv_preview::csv_remap,
            import::csv_preview::csv_import_chosen,
            import::csv_preview::csv_discard,
            cloud::cloud_preview,
            cloud::cloud_import,
            cloud::machines::cloud_machine_providers,
            cloud::machines::cloud_machine_scopes,
            cloud::machines::cloud_machine_list,
            cloud::machines::cloud_machine_forget,
            cloud::machines::cloud_machine_create::<tauri::Wry>,
            cloud::machines::cloud_machine_terminate::<tauri::Wry>,
            cloud::machines::cloud_machine_ssh::<tauri::Wry>,
            cloud::managed::managed_machine_settings,
            cloud::managed::managed_machine_set_endpoint,
            cloud::managed::managed_machine_list,
            cloud::managed::managed_machine_previous_leases,
            cloud::managed::managed_machine_create::<tauri::Wry>,
            cloud::managed::managed_machine_ssh,
            cloud::managed::managed_machine_remove::<tauri::Wry>,
            cloud::azure::azure_machine_scopes,
            cloud::azure::azure_machine_list,
            cloud::azure::azure_machine_create::<tauri::Wry>,
            cloud::azure::azure_machine_ssh,
            cloud::azure::azure_machine_cleanup_page,
            update::update_version::<tauri::Wry>,
            update::update_check::<tauri::Wry>,
            update::update_install,
            update::update_postpone,
            update::update_restart::<tauri::Wry>,
            ssh::host_connect::<tauri::Wry>,
            forwards::forward_start,
            forwards::forward_stop,
            forwards::forward_apply,
            forwards::forward_check,
            forwards::forward_duplicate,
            forwards::forwards_status::<tauri::Wry>,
            preview::preview_available,
            preview::preview_open,
            preview::preview_navigate,
            preview::preview_reload,
            preview::preview_pick_element,
            preview::preview_place,
            preview::preview_close,
            files::sftp_open,
            files::sftp_close,
            files::sftp_list,
            files::sftp_change,
            files::local::local_change,
            files::local::transfer_pick::<tauri::Wry>,
            files::grants::transfer_authorize::<tauri::Wry>,
            files::grants::transfer_receipt,
            files::local::transfer_local,
            files::local_list,
            files::transfer_existing_entries,
            files::local_entry,
            files::local_home,
            files::transfer_download,
            files::transfer_upload,
            files::transfer_copy,
            files::transfer_sftp_file,
            files::transfer_resolve,
            files::transfers_status,
            files::recovery::transfer_recovery,
            files::transfer_cancel,
            files::transfer_cancel_group,
            files::transfer_pause,
            files::transfer_resume,
            files::transfer_retry,
            files::transfers_clear_history,
            files::transfers_ack,
            drops::file_drops,
            hosts::guard_check,
            links::open_link,
            clipboard::clipboard_read_text,
            clipboard::clipboard_write_text,
            clipboard::clipboard_osc52_write,
            clipboard::clipboard_osc52_read,
            clipboard::clipboard_allow_session,
            clipboard::clipboard_allow_host,
            vault::vault_status,
            vault::vault_create,
            vault::vault_unlock,
            vault::vault_unlock_keychain,
            vault::vault_lock,
            vault::vault_touch,
            vault::vault_set_idle,
            vault::vault_change_password,
            vault::vault_set_keychain,
            vault::vault_set_presence,
            vault::known_hosts_list,
            vault::known_host_remove,
            vault::identities_list,
            vault::identity_save,
            vault::identity_delete::<tauri::Wry>,
            ssh::identity_install,
            agent_tokens::agent_token_review,
            agent_tokens::agent_token_copy,
            agent_tokens::agent_token_cancel,
            history::history_record,
            history::history_recent_commands,
            history::history_search,
            history::history_output,
            history::history_clear,
            history::history_clear_session,
            history::history_storage,
            sync::sync_status,
            sync::sync_listen,
            sync::sync_create,
            sync::sync_join,
            sync::sync_now,
            sync::sync_preferences,
            sync::sync_resolve,
            sync::sync_leave,
            sync::sync_reviews,
            sync::sync_review_accept,
            sync::sync_choose_folder::<tauri::Wry>,
            settings::settings_list,
            settings::settings_overrides,
            settings::settings_set,
            settings::settings_set_if,
            settings::settings_reset,
            settings::settings_override,
            settings::settings_clear_override,
            settings::settings_reset_group,
            settings::settings_import_legacy,
            settings::settings_settled,
            inspector::inspector_context,
            inspector::ports::inspector_scan_ports,
            inspector::inspector_mutate::<tauri::Wry>,
            inspector::inspector_write::<tauri::Wry>,
            inspector::inspector_read::<tauri::Wry>,
            inspector::inspector_read_range::<tauri::Wry>,
            inspector::inspector_search_range::<tauri::Wry>,
            inspector::inspector_download::<tauri::Wry>,
            inspector::agent_upload_file::<tauri::Wry>,
            inspector::pager::inspector_prepare_pager::<tauri::Wry>,
            inspector::inspector_git_status,
            inspector::inspector_git_diff,
            inspector::inspector_branches_get,
            inspector::inspector_branches_set,
            inspector::inspector_reveal,
            inspector::inspector_link_target,
            fs::fs_list,
            fs::fs_stat,
            fs::fs_read,
            fs::fs_read_range,
            fs::fs_write,
            fs::fs_create,
            fs::fs_rename,
            fs::fs_copy,
            git::git_status,
            git::git_diff,
            diff_notes::git_diff_notes_list,
            diff_notes::git_diff_notes_save,
            diff_notes::git_diff_notes_delete,
            diff_notes::git_diff_notes_prepare_send,
            diff_notes::git_diff_notes_set_pending,
            diff_notes::git_diff_notes_consume,
            git::git_stage,
            git::git_unstage,
            git::git_select_commit_tree,
            git::git_commit,
            git::git_commit_tree_changes,
            git::git_push,
            git::git_rollback,
            git::git_head_message,
            git::git_ignored,
            git::git_pull_request_text,
            lifecycle::app_lifecycle_status::<tauri::Wry>,
            lifecycle::app_lifecycle_watch,
            lifecycle::app_window_minimize::<tauri::Wry>,
            lifecycle::app_window_toggle_maximize::<tauri::Wry>,
            lifecycle::app_window_close_request::<tauri::Wry>,
            lifecycle::app_window_restore::<tauri::Wry>,
            lifecycle::app_quit_request::<tauri::Wry>,
            lifecycle::app_quit_confirm::<tauri::Wry>,
        ]
    };
}

/// Collect the registered commands and their types for the TypeScript bindings.
pub fn specta_builder<R: tauri::Runtime>() -> tauri_specta::Builder<R> {
    use tauri_specta::collect_commands;
    tauri_specta::Builder::<R>::new().commands(registered_commands!(collect_commands))
}

/// Build the runtime dispatcher without materializing Specta's export-only type graph.
fn invoke_handler<R: tauri::Runtime>()
-> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    macro_rules! runtime_commands {
        // Tauri infers the runtime. Only Specta needs the explicit generic arguments.
        ($($root:ident $(:: $($segment:ident)? $(<$($generic:path),*>)?)*),* $(,)?) => {
            tauri::generate_handler![$($root $($(::$segment)?)*),*]
        };
    }
    registered_commands!(runtime_commands)
}

/// Wraps a Tauri/Specta invoke handler with universal pre-dispatch payload
/// bounds so every IPC call is checked before command argument deserialization.
pub(crate) fn bounded_invoke_handler<R: tauri::Runtime>(
    inner: impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static,
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool + Send + Sync + 'static {
    move |invoke| {
        if let Err(error) =
            ipc_bounds::check_invoke_body(invoke.message.command(), invoke.message.payload())
        {
            invoke.resolver.reject(error);
            return true;
        }
        #[cfg(feature = "bench-terminal-trace")]
        bench_echo::calibrate(&invoke.message);
        inner(invoke)
    }
}

/// Where the app keeps its files and finds the user's.
#[derive(Clone)]
pub(crate) struct Paths {
    pub(crate) config_dir: std::path::PathBuf,
    /// Data that belongs to this machine and run, such as the preview
    /// webviews' engine files.
    pub(crate) local_data_dir: std::path::PathBuf,
    /// Files the app can fetch again, such as GitHub owner avatars.
    pub(crate) cache_dir: std::path::PathBuf,
    pub(crate) home: Option<std::path::PathBuf>,
    /// The user's downloads folder: files a host sends go to `Tauminus`
    /// in it.
    pub(crate) downloads: Option<std::path::PathBuf>,
}

/// The saved hosts, in `hosts.json`. A damaged file is kept as it is and
/// reported.
fn manage_hosts<R: tauri::Runtime>(app: &tauri::App<R>, config_dir: &std::path::Path) {
    let store = Arc::new(JsonHostStore::new(config_dir.join("hosts.json")));
    let book = tauri::async_runtime::block_on(HostBook::open(Arc::clone(&store) as Arc<_>));
    // What a file of version 16 or older held in the dropped tmux settings.
    let pending = migration_notice::Pending::new(Arc::clone(&store));
    pending.set(store.take_tmux_report());
    app.manage(pending);
    app.manage(match book {
        Ok(book) => hosts::Hosts::Ready(Arc::new(book)),
        Err(e) => {
            // Keep the file as it is; saving now would destroy it.
            tracing::error!(error = %e, "saved hosts unavailable");
            hosts::Hosts::Unavailable(e.to_string())
        }
    });
    // The ~/.ssh/config reading Add host shows, which an import saves from.
    app.manage(config_import::ConfigImport::default());
    app.manage(import::csv_preview::CsvImport::default());
}

/// The snippet and highlight libraries, each kept as it is and reported
/// when its file cannot be read.
fn manage_libraries<R: tauri::Runtime>(app: &tauri::App<R>, config_dir: &std::path::Path) {
    let library = tauri::async_runtime::block_on(async {
        let store = JsonSnippetStore::for_config(config_dir).await?;
        SnippetBook::open(Arc::new(store)).await
    });
    app.manage(match library {
        Ok(book) => snippets::Snippets::Ready(Arc::new(book)),
        Err(e) => {
            // Keep the file as it is; saving now would destroy it.
            tracing::error!(error = %e, "saved snippets unavailable");
            snippets::Snippets::Unavailable(e.to_string())
        }
    });
    let store = Arc::new(JsonTriggerStore::new(config_dir.join("triggers.json")));
    let library = tauri::async_runtime::block_on(TriggerBook::open(store));
    app.manage(match library {
        Ok(book) => triggers::Triggers::Ready(Arc::new(book)),
        Err(e) => {
            // Keep the file as it is; saving now would destroy it.
            tracing::error!(error = %e, "saved highlight sets unavailable");
            triggers::Triggers::Unavailable(e.to_string())
        }
    });
}

/// Opens `state.db` once and manages it, then builds the settings book over
/// it and `settings.json`. A file that cannot be read is kept as it is and
/// reported. The book still opens when only `state.db` fails: shared settings
/// work and device settings read their defaults (ADR 0042).
fn manage_settings<R: tauri::Runtime>(app: &tauri::App<R>, config_dir: &std::path::Path) {
    let (store, notice) = match tauminus_store::state::SqliteStateStore::open(config_dir) {
        Ok(opened) => (
            Ok(Arc::new(opened.store) as Arc<dyn tauminus_app::state::StateStore>),
            opened.notice,
        ),
        Err(error) => {
            tracing::error!(%error, "state.db unavailable");
            (Err(error.to_string()), None)
        }
    };
    let shared = Arc::new(tauminus_store::JsonSettingsStore::new(
        config_dir.join("settings.json"),
    ));
    let registry = tauminus_domain::settings::Registry::builtin();
    let device = store.clone();
    app.manage(settings::StateDb { store, notice });
    let opened = tauri::async_runtime::block_on(async {
        match device {
            Ok(state) => tauminus_app::settings::SettingsBook::open(registry, shared, state).await,
            Err(why) => {
                tauminus_app::settings::SettingsBook::open_without_device(registry, shared, why)
                    .await
            }
        }
    });
    app.manage(match opened {
        Ok(book) => {
            let book = Arc::new(book);
            if let hosts::Hosts::Ready(hosts) = &*app.state::<hosts::Hosts>() {
                // The next connect of a host reads the Connections settings here.
                hosts.set_link_settings(Arc::clone(&book) as _);
            }
            settings::Settings::Ready(book)
        }
        Err(error) => {
            // Keep the file as it is; saving now could destroy it.
            tracing::error!(%error, "settings unavailable");
            settings::Settings::Unavailable(error.to_string())
        }
    });
}

/// Never fetches: the switch when the settings could not be read.
struct AvatarsOff;

impl tauminus_app::avatars::AvatarSwitch for AvatarsOff {
    fn enabled(&self) -> bool {
        false
    }
}

/// GitHub owner avatars for the project tree, cached in `avatars` under the
/// app cache directory. Show repository avatars turns the fetches on and
/// off; without the settings nothing is fetched.
fn manage_avatars<R: tauri::Runtime>(app: &tauri::App<R>, cache_dir: &std::path::Path) {
    use tauminus_app::avatars::{AvatarSwitch, Avatars};
    let switch: Arc<dyn AvatarSwitch> = match &*app.state::<settings::Settings>() {
        settings::Settings::Ready(book) => Arc::clone(book) as Arc<dyn AvatarSwitch>,
        settings::Settings::Unavailable(_) => Arc::new(AvatarsOff),
    };
    app.manage(Arc::new(Avatars::new(
        Arc::new(tauminus_forge::GithubAvatars::new()),
        Arc::new(tauminus_forge::DiskAvatarCache::new(
            cache_dir.join("avatars"),
        )),
        Arc::new(tauminus_app::ports::SystemClock),
        switch,
    )));
}

/// The current workspace in `state.db`. It reads the saved hosts to tell
/// a pane whose host is gone; without them no pane is marked so.
fn manage_workspaces<R: tauri::Runtime>(app: &tauri::App<R>) {
    let store = app.state::<settings::StateDb>().store.clone();
    let hosts = match &*app.state::<hosts::Hosts>() {
        hosts::Hosts::Ready(book) => Some(Arc::clone(book)),
        hosts::Hosts::Unavailable(_) => None,
    };
    app.manage(match store {
        Ok(state) => workspaces::WorkspacesState::Ready(tauminus_app::workspaces::Workspaces::new(
            state,
            Arc::new(tauminus_store::JsonPaneTrees),
            hosts,
        )),
        Err(why) => workspaces::WorkspacesState::Unavailable(why),
    });
    app.manage(workspaces::CloseGate::default());
}

/// The projects used last on this device, in `state.db`.
fn manage_recents<R: tauri::Runtime>(app: &tauri::App<R>) {
    let store = app.state::<settings::StateDb>().store.clone();
    app.manage(match store {
        Ok(state) => recents::RecentsState::Ready(tauminus_app::recents::Recents::new(state)),
        Err(why) => recents::RecentsState::Unavailable(why),
    });
}

/// The device layout in `state.db`: the open branches of the sidebar tree
/// and the sidebar's form and width.
fn manage_layouts<R: tauri::Runtime>(app: &tauri::App<R>) {
    let store = app.state::<settings::StateDb>().store.clone();
    app.manage(match store {
        Ok(state) => layout::LayoutsState::Ready(tauminus_app::layout::DeviceLayouts::new(
            state,
            Arc::new(tauminus_store::JsonLayouts),
        )),
        Err(why) => layout::LayoutsState::Unavailable(why),
    });
}

/// The projects, in `projects.json`. They need the saved hosts to tell a
/// project whose host is gone, so a damaged `hosts.json` leaves them
/// unavailable too. A damaged `projects.json` is kept as it is.
struct LocalOnlyHostFs(Arc<dyn tauminus_app::ports::ProjectFs>);

impl tauminus_app::ports::HostFs for LocalOnlyHostFs {
    fn open<'a>(
        &'a self,
        host: &'a tauminus_domain::HostRef,
    ) -> tauminus_app::ports::BoxFuture<
        'a,
        Result<Arc<dyn tauminus_app::ports::ProjectFs>, tauminus_app::ports::FsError>,
    > {
        let local = Arc::clone(&self.0);
        Box::pin(async move {
            match host {
                tauminus_domain::HostRef::Local => Ok(local),
                tauminus_domain::HostRef::Saved(id) => {
                    Err(tauminus_app::ports::FsError::Disconnected(id.to_string()))
                }
            }
        })
    }
}

/// The state of every command that needs the saved hosts, when they could not
/// be read: this computer only, and the reason for the rest.
fn manage_projects_unavailable<R: tauri::Runtime>(app: &tauri::App<R>, reason: &str) {
    app.manage(inspector::GitState(None));
    app.manage(projects::ProjectLogins(None));
    app.manage(preflight::PreflightState(None, None));
    app.manage(runtime_install::InstallState(None));
    app.manage(hook_entries::Hooks(None));
    app.manage(guard::GuardState(None));
    app.manage(inventory::InventoryState {
        discoveries: std::sync::Mutex::default(),
        inventory: None,
        assignments: None,
        access: None,
    });
    app.manage(agent_tokens::AgentTokensState(None));
    app.manage(projects::ProjectsState::Unavailable(format!(
        "the saved hosts could not be read: {reason}"
    )));
    app.manage(Arc::new(
        tauminus_app::ProjectFiles::new(
            Arc::new(LocalOnlyHostFs(Arc::new(LocalProjectFs::new()))),
            Arc::new(fs::CharsetFileCodec),
            tauminus_pty::create_download_stage,
        )
        .with_local_replacement()
        .with_new_local_file(tauminus_pty::publish_new_local_file),
    ));
    app.manage(Arc::new(tauminus_app::GitChanges::new(Arc::new(
        LocalHost::new(),
    ))));
}

fn manage_projects<R: tauri::Runtime>(
    app: &tauri::App<R>,
    config_dir: &std::path::Path,
    home: Option<&std::path::Path>,
    connections: Arc<tauminus_app::Connections>,
    vault: Arc<Vault>,
) -> Option<Arc<tauminus_app::SshHosts>> {
    let hosts = match &*app.state::<hosts::Hosts>() {
        hosts::Hosts::Ready(book) => Arc::clone(book),
        hosts::Hosts::Unavailable(reason) => {
            manage_projects_unavailable(app, reason);
            return None;
        }
    };
    let family = if cfg!(windows) {
        OsFamily::Windows
    } else {
        OsFamily::Posix
    };
    let home = home
        .and_then(std::path::Path::to_str)
        .and_then(|text| HostPath::parse(family, text).ok());
    // This computer through the local adapter, a saved host through the
    // shared SSH connection (SFTP for the folder, an exec channel for git).
    let store = Arc::new(JsonProjectStore::new(config_dir.join("projects.json")));
    // The review list guards every saved host used.
    let logins = Arc::new(projects::GatedLogins {
        logins: tauminus_app::BookLogins {
            book: Arc::clone(&hosts),
            vault: Arc::clone(&vault),
            local_user: ssh::local_user()
                .ok()
                .and_then(|name| tauminus_domain::UserName::parse(&name).ok()),
            // Asked before the identity's credentials are read.
            gate: Some(Arc::new(app.state::<sync::Gate>().inner().clone())),
        },
        gate: app.state::<sync::Gate>().inner().clone(),
    });
    let host_fs = Arc::new(SshHostFs::new(
        Arc::new(LocalProjectFs::new()),
        Arc::clone(&logins) as Arc<dyn tauminus_app::LoginSource>,
        Arc::clone(&connections),
    ));
    app.manage(Arc::clone(&host_fs));
    app.manage(Arc::new(
        tauminus_app::ProjectFiles::new(
            Arc::clone(&host_fs) as Arc<dyn tauminus_app::ports::HostFs>,
            Arc::new(fs::CharsetFileCodec),
            tauminus_pty::create_download_stage,
        )
        .with_local_replacement()
        .with_new_local_file(tauminus_pty::publish_new_local_file),
    ));
    let saved = Arc::new(tauminus_app::SshHosts::new(logins, connections));
    app.manage(Arc::clone(&saved));
    app.manage(projects::ProjectLogins(Some(Arc::clone(&saved))));
    let access = Arc::new(tauminus_app::Routed {
        local: Arc::new(LocalHost::new()),
        saved: Arc::clone(&saved),
    });
    let git = Arc::new(tauminus_app::GitChanges::new(
        Arc::clone(&access) as Arc<dyn tauminus_app::ports::HostExec>
    ));
    app.manage(inspector::GitState(Some(Arc::new(
        tauminus_app::project_git::ProjectGit::new(
            Arc::clone(&access) as Arc<dyn tauminus_app::ports::HostExec>,
            Arc::clone(app.state::<Arc<tauminus_app::ProjectFiles>>().inner()),
        ),
    ))));
    app.manage(hook_entries::Hooks(Some(
        tauminus_agents::config_entry::ConfigEntries::new(
            Arc::new(runtime_install::Leases {
                saved: Arc::clone(&saved),
                local: Arc::clone(&access.local) as Arc<dyn tauminus_app::ports::HostExec>,
            }),
            config_dir.join("agent-hook-receipts"),
        ),
    )));
    manage_host_discovery(app, &access, &saved, &store, &hosts);
    manage_guard(
        app,
        &saved,
        &hosts,
        tauminus_store::SealedGuardAudit::new(
            Arc::clone(&vault),
            Arc::new(tauminus_store::FileGuardEventStore::new(
                config_dir.join("guard-events"),
            )),
        ),
    );
    manage_agent_tokens(
        app,
        vault,
        Arc::clone(&access) as Arc<dyn tauminus_app::ports::HostExec>,
        Arc::clone(&hosts),
    );
    let opened = tauri::async_runtime::block_on(tauminus_app::Projects::open(
        store,
        Arc::clone(&access) as Arc<dyn tauminus_app::ports::HostFolders>,
        access as Arc<dyn tauminus_app::ports::HostExec>,
        hosts,
        home,
    ));
    app.manage(project_state(opened, &git));
    app.manage(git);
    Some(saved)
}

/// Agent tokens go to a host only through the reviewed copy and the system
/// dialog (spec 27-R9). A consent a test managed before `install` stands.
fn manage_agent_tokens<R: tauri::Runtime>(
    app: &tauri::App<R>,
    vault: Arc<Vault>,
    exec: Arc<dyn tauminus_app::ports::HostExec>,
    hosts: Arc<HostBook>,
) {
    app.manage::<agent_tokens::CopyConsentState>(Arc::new(agent_tokens::CopyDialog(
        app.handle().clone(),
    )));
    let consent = Arc::clone(app.state::<agent_tokens::CopyConsentState>().inner());
    app.manage(agent_tokens::AgentTokensState(Some(Arc::new(
        tauminus_app::agent_tokens::AgentTokens::new(
            vault,
            exec,
            hosts,
            consent,
            Arc::new(rand::random),
        ),
    ))));
}

fn project_state(
    opened: Result<tauminus_app::Projects, tauminus_app::ports::StoreError>,
    git: &Arc<tauminus_app::GitChanges>,
) -> projects::ProjectsState {
    match opened {
        Ok(projects) => {
            let projects = Arc::new(projects);
            projects
                .attach_scope_fence(Arc::clone(git) as Arc<dyn tauminus_app::ProjectScopeFence>);
            let current = Arc::downgrade(&projects);
            git.attach_scope_lookup(Arc::new(move |id| {
                let project = current.upgrade()?.find(id).ok()?;
                Some(tauminus_app::ProjectScope {
                    host: project.host,
                    root: project.path,
                })
            }));
            projects::ProjectsState::Ready(projects)
        }
        Err(e) => {
            // Keep the file as it is; saving now would destroy it.
            tracing::error!(error = %e, "saved projects unavailable");
            projects::ProjectsState::Unavailable(e.to_string())
        }
    }
}

/// The guard broker and the helper install of the saved hosts. They need the
/// state database for the install record and the device id, so a build whose
/// state database did not open has none and says so. Nothing here starts a
/// broker or writes to a host: the install is a click, and the broker starts
/// when the launch plan asks for it (`M6-06`).
fn manage_guard<R: tauri::Runtime>(
    app: &tauri::App<R>,
    saved: &Arc<tauminus_app::SshHosts>,
    hosts: &Arc<HostBook>,
    audit: tauminus_store::SealedGuardAudit,
) {
    // A test's saved hosts, when it manages them, carry the guard too: the
    // helper status, the install and the broker read them as the agents do.
    #[cfg(test)]
    let test_hosts = app
        .try_state::<TestHosts>()
        .map(|hosts| Arc::clone(&hosts.0));
    #[cfg(test)]
    let saved = test_hosts.as_ref().unwrap_or(saved);
    let state = app.state::<settings::StateDb>().store.clone().ok();
    let parts = state.and_then(|state| {
        let device = tauri::async_runtime::block_on(guard::device_id(&state))?;
        let helpers = tauminus_app::guard_broker::HelperInstaller::new(
            tauminus_app::guard_broker::InstallerDeps {
                new_nonce: rand::random,
                version: tauminus_domain::agent_journal::HELPER_VERSION.to_owned(),
                links: Arc::clone(saved) as Arc<dyn tauminus_app::guard_broker::InstallLinks>,
                source: Arc::new(guard::BundledHelpers::new(
                    app.path()
                        .resource_dir()
                        .ok()
                        .map(|dir| dir.join(guard::BUNDLE_DIR)),
                )),
                locator: Arc::clone(saved) as Arc<dyn tauminus_app::ports::HelperLocator>,
                records: Arc::new(tauminus_store::guard_records::StateGuardRecords::new(
                    Arc::clone(&state),
                )),
                guard: Arc::new(runtime_install::Guard {
                    book: Arc::clone(hosts),
                }),
                clock: Arc::new(tauminus_app::ports::SystemClock),
                bindings: Arc::clone(saved) as Arc<dyn tauminus_app::preflight::HostBindings>,
            },
        );
        let helpers = Arc::new(helpers);
        let broker = tauminus_app::guard_broker::GuardBroker::new(
            tauminus_app::guard_broker::GuardDeps {
                transport: Arc::new(tauminus_app::SshBroker::new(Arc::clone(saved), &device)),
                policy: Arc::new(guard::BookPolicy(Arc::clone(hosts))),
                audit: Arc::new(tauminus_app::recording::timeline::RecordedGuard::new(
                    Arc::new(audit),
                    app.state::<Arc<tauminus_app::recording::Recordings>>()
                        .inner(),
                )),
                helper: Arc::clone(&helpers) as Arc<dyn tauminus_app::guard_broker::ExpectedHelper>,
                jitter: Arc::new(guard::jitter),
                stable: tauminus_app::guard_broker::STABLE_RUN,
            },
            guard::run_seed(),
        );
        #[cfg(test)]
        let broker = app
            .try_state::<Arc<tauminus_app::guard_broker::GuardBroker>>()
            .map_or(broker, |fixture| Arc::clone(fixture.inner()));
        // A policy edit, from any source, reaches every broker that runs: each
        // reads its host's policy again and writes the snapshot when the
        // revision is higher, which ends the calls it holds.
        let mut changes = hosts.changes();
        let watched = Arc::downgrade(&broker);
        tauri::async_runtime::spawn(async move {
            while changes.changed().await.is_ok() {
                let Some(broker) = watched.upgrade() else {
                    break;
                };
                broker.policy_changed_all();
            }
        });
        Some(Arc::new(guard::Guard::new(broker, helpers)))
    });
    app.manage(guard::GuardState(parts));
}

fn manage_host_discovery<R: tauri::Runtime>(
    app: &tauri::App<R>,
    access: &Arc<tauminus_app::Routed<LocalHost, tauminus_app::SshHosts>>,
    saved: &Arc<tauminus_app::SshHosts>,
    store: &Arc<JsonProjectStore>,
    hosts: &Arc<HostBook>,
) {
    let state_db = app.state::<settings::StateDb>();
    let state_store = state_db.store.as_ref().ok();
    let preflight = state_store.map(|state| {
        (
            Arc::new(tauminus_app::preflight::Preflight::new(
                Arc::clone(access) as Arc<dyn tauminus_app::ports::HostExec>,
                Arc::new(tauminus_store::preflight::StateInventory::new(Arc::clone(
                    state,
                ))),
                Arc::clone(saved) as Arc<dyn tauminus_app::preflight::HostBindings>,
            )),
            Arc::clone(access) as Arc<dyn tauminus_app::ports::HostFolders>,
        )
    });
    // The install use case shares the inventory and reaches a host only through a live link.
    let installs = preflight
        .as_ref()
        .zip(state_store)
        .map(|((preflight, _), state)| {
            let installs = Arc::new(
                tauminus_app::host_install::HostInstalls::new(
                    Arc::new(runtime_install::Leases {
                        saved: Arc::clone(saved),
                        local: Arc::clone(&access.local) as Arc<dyn tauminus_app::ports::HostExec>,
                    }),
                    Arc::new(runtime_install::Guard {
                        book: Arc::clone(hosts),
                    }),
                    Arc::clone(preflight),
                    Arc::new(tauminus_app::ports::SystemClock),
                    // Each run is written to state.db before its first command (ADR 0043).
                    Arc::new(tauminus_store::install_runs::StateInstallRuns::new(
                        Arc::clone(state),
                    )),
                )
                .with_session_scanner(Arc::new(tauminus_runtime::TmuxScanner)),
            );
            // A successful check of a host's runtimes ends the unknown state of an interrupted run.
            installs.observe_checks();
            // A run a stop left open is read back before any plan: its host stays locked.
            tauri::async_runtime::block_on(installs.recover());
            installs
        });
    app.manage(runtime_install::InstallState(installs));
    app.manage(preflight::PreflightState(
        preflight,
        Some(Arc::clone(saved)),
    ));
    let assignments = state_store.map(|state| {
        Arc::new(tauminus_app::inventory::SessionAssignments::new(
            Arc::clone(store) as Arc<dyn tauminus_app::ports::ProjectStore>,
            Arc::clone(state),
        ))
    });
    #[cfg(test)]
    let saved = app
        .try_state::<TestHosts>()
        .map_or(saved, |test| &test.inner().0);
    let inventory = state_store
        .zip(assignments.as_ref())
        .map(|(state, assignments)| {
            Arc::new(tauminus_app::inventory::Inventory::new(
                Arc::new(tauminus_runtime::TmuxScanner),
                Arc::new(tauminus_store::sessions::StateSessions::new(Arc::clone(
                    state,
                ))),
                Arc::clone(saved) as Arc<dyn tauminus_app::preflight::HostBindings>,
                Arc::clone(assignments) as Arc<dyn tauminus_app::inventory::PlacementSource>,
            ))
        });
    app.manage(inventory::InventoryState {
        discoveries: std::sync::Mutex::default(),
        inventory,
        assignments,
        access: Some(Arc::clone(saved)),
    });
}

/// The saved hosts of a test: the production adapter over a fake connection.
/// When one is managed, the agents are composed over it as they are over the
/// real saved hosts.
#[cfg(test)]
pub(crate) struct TestHosts(pub(crate) Arc<tauminus_app::SshHosts>);

/// The sources the tests put in place of the build's own, when they manage
/// them: a process check, a locator of the guard helper and a journal stream.
/// The retry of a journal reader is short in a test.
#[cfg(test)]
fn test_sources<R: tauri::Runtime>(
    app: &tauri::App<R>,
    mut sources: agents::Sources,
) -> agents::Sources {
    sources.journal_retry = std::time::Duration::from_millis(20);
    if let Some(check) = app.try_state::<Arc<dyn tauminus_app::ports::ProcessCheck>>() {
        sources.process = Some(Arc::clone(&check));
        sources.process_every = std::time::Duration::from_millis(10);
    }
    if let Some(helper) = app.try_state::<Arc<dyn tauminus_app::ports::HelperLocator>>() {
        sources.helper = Arc::clone(&helper);
    }
    if let Some(journal) = app.try_state::<Arc<dyn tauminus_app::ports::AgentEventSource>>() {
        sources.journal = Some(Arc::clone(&journal));
    }
    sources
}

/// The agent sessions of every host. An agent starts in a new tmux session on
/// a saved host through its link, planned from the host check's inventory.
/// Without the saved hosts or the host checks, a start says why it cannot.
fn manage_agents<R: tauri::Runtime>(
    app: &tauri::App<R>,
    sessions: &Arc<SessionManager>,
    saved: Option<&Arc<tauminus_app::SshHosts>>,
) {
    let preflight = app
        .state::<preflight::PreflightState>()
        .0
        .as_ref()
        .map(|(preflight, _)| Arc::clone(preflight));
    // The saved hosts decide, at each start, whether the host takes an agent:
    // the guard is read for the start itself and fences it (ADR 0006).
    if let (Some(saved), hosts::Hosts::Ready(book)) = (saved, &*app.state::<hosts::Hosts>()) {
        saved.set_agent_admission(Arc::clone(book) as Arc<dyn tauminus_app::ports::AgentAdmission>);
    }
    #[cfg(test)]
    let test_hosts = app
        .try_state::<TestHosts>()
        .map(|hosts| Arc::clone(&hosts.0));
    #[cfg(test)]
    let saved = test_hosts.as_ref().or(saved);
    // What reads a host's panes and its hook journal besides an attached pane's
    // screen, all over the saved hosts' own links, which never log in or prompt:
    // the process check; the locator of a guard helper that is already on the
    // host and verified (it plans the hook of a launch and decides whether a
    // journal is read); and the journal stream of that helper. Installing the
    // helper is a user action of its own (ADR 0045) and is not here. Without the
    // saved hosts no helper is known: no hook is planned, no journal is read, and
    // the rows say there is no helper on the host.
    let watched = tauminus_agents::journal::Watched::default();
    let helper = saved.map_or_else(
        || Arc::new(agents::NoHelperKnown) as Arc<dyn tauminus_app::ports::HelperLocator>,
        |saved| Arc::clone(saved) as Arc<dyn tauminus_app::ports::HelperLocator>,
    );
    #[cfg(unix)]
    let helper: Arc<dyn tauminus_app::ports::HelperLocator> = Arc::new(agents::AgentHelpers {
        saved: helper,
        resources: app.path().resource_dir().ok(),
    });
    let sources = agents::Sources {
        process: saved.map(|saved| Arc::clone(saved) as Arc<dyn tauminus_app::ports::ProcessCheck>),
        process_every: agents::PROCESS_EVERY,
        helper,
        journal: saved
            .map(|saved| Arc::clone(saved) as Arc<dyn tauminus_app::ports::AgentEventSource>),
        journal_retry: agents::JOURNAL_RETRY,
        watched: watched.clone(),
    };
    #[cfg(test)]
    let sources = test_sources(app, sources);
    let helper = Arc::clone(&sources.helper);
    let runtime: Arc<dyn tauminus_app::ports::AgentRuntime> = match (saved, preflight) {
        (Some(saved), Some(preflight)) => {
            let inventory: Arc<dyn tauminus_app::ports::AgentInventory> =
                Arc::new(agents::PreflightInventory(preflight));
            app.manage(Arc::clone(&inventory));
            Arc::new(
                tauminus_agents::TmuxAgentRuntime::new(
                    inventory,
                    Arc::clone(saved) as Arc<dyn tauminus_app::ports::AgentTmux>,
                )
                .with_journal(Arc::clone(&helper), watched.clone()),
            )
        }
        _ => Arc::new(agents::Offline(
            "the saved hosts or their checks could not be read".into(),
        )),
    };
    #[cfg(test)]
    let runtime = match (
        app.try_state::<Arc<dyn tauminus_app::ports::AgentTmux>>(),
        app.try_state::<Arc<dyn tauminus_app::ports::AgentInventory>>(),
    ) {
        (Some(tmux), Some(inventory)) => Arc::new(
            tauminus_agents::TmuxAgentRuntime::new(Arc::clone(&inventory), Arc::clone(&tmux))
                .with_journal(Arc::clone(&helper), watched.clone()),
        ) as Arc<dyn tauminus_app::ports::AgentRuntime>,
        _ => runtime,
    };
    // A guarded host asks the guard broker before it starts, and one whose guard
    // state cannot be read starts nothing.
    let launch = launch_guard(app);
    let runtime: Arc<dyn tauminus_app::ports::AgentRuntime> = match &*app.state::<hosts::Hosts>() {
        hosts::Hosts::Ready(book) => {
            let gate = agents::GuardedHostGate::new(
                runtime,
                Arc::clone(book) as Arc<dyn agents::HostGuards>,
            );
            Arc::new(match &launch {
                Some(launch) => gate.with_launch(Arc::clone(launch)),
                None => gate,
            })
        }
        hosts::Hosts::Unavailable(_) => runtime,
    };
    // What an agent pane shows becomes its status: the screen rules, over the
    // built-in rule sets.
    let screens = Arc::new(tauminus_agents::AgentScreens::new(
        tauminus_agents::rules::RuleBook::built_in(),
        tauri::async_runtime::handle().inner().clone(),
    ));
    let agent_sessions = Arc::new(
        tauminus_app::agents::AgentSessions::new(runtime, Arc::clone(sessions), agents::now)
            .with_recordings(
                app.state::<Arc<tauminus_app::recording::Recordings>>()
                    .inner(),
            ),
    );
    let attached_agents = Arc::downgrade(&agent_sessions);
    app.state::<Arc<tauminus_app::recording::Recordings>>()
        .bind_guard_stream(move |host, launch| {
            attached_agents.upgrade()?.recording_stream(host, launch)
        });
    if let Some(guard) = &app.state::<guard::GuardState>().0 {
        tauri::async_runtime::spawn(guard.broker.follow_permissions(&agent_sessions));
    }
    // The broker of a host stops with the last session that used it.
    if let Some(launch) = &launch {
        tauri::async_runtime::spawn(
            Arc::clone(launch).follow(agent_sessions.subscribe(), Arc::downgrade(&agent_sessions)),
        );
    }
    // Watch host edits so tagging a host guarded (e.g. `prod`) while a
    // full-access session runs immediately marks it and unregisters its guard
    // token.
    if let hosts::Hosts::Ready(book) = &*app.state::<hosts::Hosts>() {
        let mut changes = book.changes();
        let book = Arc::clone(book);
        let watched_sessions = Arc::downgrade(&agent_sessions);
        let broker = app
            .state::<guard::GuardState>()
            .0
            .as_ref()
            .map(|guard| Arc::clone(&guard.broker));
        tauri::async_runtime::spawn(async move {
            while changes.changed().await.is_ok() {
                let Some(sessions) = watched_sessions.upgrade() else {
                    break;
                };
                let saved_hosts: std::collections::HashSet<tauminus_domain::HostId> = sessions
                    .rows()
                    .into_iter()
                    .filter_map(|row| match row.key.host {
                        tauminus_domain::HostRef::Saved(id) => Some(id),
                        tauminus_domain::HostRef::Local => None,
                    })
                    .collect();
                if saved_hosts.is_empty() {
                    continue;
                }
                let guarded_ids: Vec<tauminus_domain::HostId> = {
                    let reading = book.reading().await;
                    saved_hosts
                        .into_iter()
                        .filter(|id| reading.guarded(id).unwrap_or(true))
                        .collect()
                };
                for id in guarded_ids {
                    let tokens =
                        sessions.host_became_guarded(&tauminus_domain::HostRef::Saved(id.clone()));
                    if let Some(broker) = &broker {
                        for token in tokens {
                            broker.unregister(&id, token.as_str());
                        }
                    }
                }
            }
        });
    }
    if app
        .try_state::<Arc<dyn agents::chat::ChatTrust>>()
        .is_none()
    {
        app.manage(
            Arc::new(agents::chat::NativeChatTrust(app.handle().clone()))
                as Arc<dyn agents::chat::ChatTrust>,
        );
    }
    let consent: Arc<dyn agents::AgentConsent> =
        Arc::new(agents::DialogAgentConsent(app.handle().clone()));
    #[cfg(test)]
    let consent = app
        .try_state::<Arc<dyn agents::AgentConsent>>()
        .map_or(consent, |injected| Arc::clone(&injected));
    let state_store = app
        .state::<settings::StateDb>()
        .store
        .as_ref()
        .ok()
        .cloned();
    app.manage(
        agents::AgentsState::new(agent_sessions, screens, sources, launch)
            .with_consent(consent)
            .with_state_store(state_store),
    );
}

/// What a launch on a guarded host asks of the guard broker. `None` for a build
/// without the guard (the state database did not open) or without saved links.
/// Each CLI's admission is decided only after the broker reports readiness.
fn launch_guard<R: tauri::Runtime>(
    app: &tauri::App<R>,
) -> Option<Arc<tauminus_app::guard_broker::LaunchGuard>> {
    let broker = Arc::clone(&app.state::<guard::GuardState>().0.as_ref()?.broker);
    let links = Arc::clone(&*app.try_state::<Arc<host_links::SavedLinks>>()?);
    Some(tauminus_app::guard_broker::LaunchGuard::new(
        broker,
        links,
        guard::hook_in_plan,
    ))
}

fn manage_clipboard_gate<R: tauri::Runtime>(app: &tauri::App<R>, sessions: Arc<SessionManager>) {
    let settings_book = match &*app.state::<settings::Settings>() {
        settings::Settings::Ready(book) => Some(Arc::clone(book)),
        settings::Settings::Unavailable(_) => None,
    };
    app.manage(Arc::new(tauminus_app::clipboard::ClipboardGate::new(
        sessions,
        settings_book,
    )));
}

/// Builds every adapter and use case and hands them to Tauri as state. The
/// app and the IPC tests share it, so a command never asks for state the
/// app does not manage.
pub(crate) fn install<R: tauri::Runtime>(app: &tauri::App<R>, paths: Paths) {
    app.manage(paths.clone());
    let Paths {
        config_dir,
        local_data_dir,
        cache_dir,
        home,
        downloads,
    } = paths;
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let transfers = Arc::new(zmodem::Transfers::default());
    sessions
        .set_transfer_host(Arc::clone(&transfers) as Arc<dyn tauminus_app::ports::TransferHost>);
    app.manage(transfers);
    app.manage(zmodem::Choosing::default());
    app.manage(cloud::Cloud::new(tauminus_cloud::Clis::new()));
    app.manage(cloud::managed::Managed::configured(
        config_dir.join("managed-worktree-machines"),
    ));
    app.manage(cloud::azure::Azure::new(
        &config_dir,
        tauminus_cloud::Clis::new(),
    ));
    let machines = cloud::machines::Machines::new(&config_dir, tauminus_cloud::Clis::new());
    machines.start_expiry();
    app.manage(machines);
    app.manage(zmodem::ReceiveRoot(
        downloads
            .or_else(|| home.as_ref().map(|home| home.join("Downloads")))
            .unwrap_or_else(|| config_dir.join("received"))
            .join("Tauminus"),
    ));
    app.manage(
        LocalShells::new(Arc::new(NativePtyLauncher), Arc::clone(&sessions))
            .with_finder(Arc::new(NativeShellFinder)),
    );
    app.manage(Arc::new(ssh::PromptBroker::default()));
    app.manage(clipboard::Clipboard::default());
    app.manage(notices::Notices::default());
    app.manage(notices::activity::Links::default());
    app.manage(notices::agents::AgentNotices::default());

    let connections =
        manage_connections(app, &config_dir, &local_data_dir, home.clone(), &sessions);
    let recording_sessions = Arc::clone(&sessions);
    app.manage(Arc::clone(&sessions));

    manage_hosts(app, &config_dir);
    manage_libraries(app, &config_dir);
    manage_settings(app, &config_dir);
    manage_clipboard_gate(app, Arc::clone(&sessions));
    manage_avatars(app, &cache_dir);
    if let Ok(book) = app.state::<settings::Settings>().book() {
        files::apply_settings(book, &app.state::<Arc<tauminus_app::Files>>());
    }
    manage_workspaces(app);
    manage_layouts(app);
    manage_recents(app);
    let vault = open_vault(app, &config_dir);
    manage_history(app, &vault, &config_dir);
    app.manage(Arc::new(tauminus_app::recording::Recordings::new(
        Arc::new(tauminus_store::FileRecordingStore::new(
            config_dir.join("recordings"),
        )),
        Arc::clone(&vault),
        recording_sessions,
    )));
    let trust = open_trust(&config_dir);
    let fill_snippets = match &*app.state::<snippets::Snippets>() {
        snippets::Snippets::Ready(book) => Some(Arc::clone(book)),
        snippets::Snippets::Unavailable(_) => None,
    };
    // Without the review list no saved host's password is typed.
    let fill = match (&*app.state::<hosts::Hosts>(), &trust) {
        (hosts::Hosts::Ready(book), Ok(trust)) => Some(Arc::new(
            tauminus_app::Fill::new(Arc::clone(&sessions), Arc::clone(book), Arc::clone(&vault))
                .with_trust(Arc::clone(trust), fill_snippets),
        )),
        _ => None,
    };
    app.manage(fill::FillState(fill));
    remove_retired_ai_settings(&config_dir);
    let saved_access = manage_sync(
        app,
        &vault,
        &config_dir,
        &trust,
        home.as_deref(),
        Arc::clone(&connections),
    );
    // The links come first: a launch on a guarded host keys its broker by the
    // incarnation of the host's link.
    host_links::manage(app, connections, Arc::clone(&vault), saved_access.clone());
    manage_agents(app, &sessions, saved_access.as_ref());
    app.manage(vault);
    let local = ssh::local_user().unwrap_or_default();
    app.manage(hosts::SshConfig(
        home.map(|home| OpenSshConfig::user(home, local)),
    ));
}

fn manage_connections<R: tauri::Runtime>(
    app: &tauri::App<R>,
    config_dir: &std::path::Path,
    local_data_dir: &std::path::Path,
    home: Option<std::path::PathBuf>,
    sessions: &Arc<SessionManager>,
) -> Arc<tauminus_app::Connections> {
    // Keys the user trusts here go to Tauminus's own file; the user's
    // OpenSSH files are read but never written.
    let remember_in = config_dir.join("known_hosts");
    let store = HostKeyStore::new(HostKeyStore::openssh_files(home.as_deref()), remember_in);
    app.manage(store.clone());
    let connector = RusshConnector::new(store, home.clone(), AgentSource::Environment);
    #[cfg(not(windows))]
    let connector = connector.with_security_key(Arc::new(tauminus_fido::HidSecurityKey::default()));
    let connector: Arc<dyn tauminus_app::ports::SshConnector> = Arc::new(connector);
    #[cfg(test)]
    let connector = app
        .try_state::<Arc<dyn tauminus_app::ports::SshConnector>>()
        .map_or(connector, |injected| Arc::clone(&injected));
    let connections = Arc::new(tauminus_app::Connections::new(Arc::clone(&connector)));
    app.manage(Arc::new(
        tauminus_app::Files::with_local_replacement_check(
            Arc::clone(&connections),
            tauminus_pty::local_replacement_supported,
            rand::random,
        )
        .with_recovery_directory(config_dir.join("transfers"))
        .with_native_transfer_paths(tauminus_pty::open_regular_transfer_file),
    ));
    app.manage(files::recovery::AtStartup::capture(
        config_dir.join("transfers"),
    ));
    app.manage(recordings::RecordingPicker(recordings::pick::<R>));
    app.manage::<inspector::AgentUploadPicker<R>>(Box::new(inspector::pick_upload_file::<R>));
    app.manage(files::grants::TransferGrants::default());
    app.manage(files::UploadState(config_dir.join("transfers")));
    app.manage(files::Home(home));
    drops::install(app);
    let forwards = Arc::new(tauminus_app::Forwards::new(
        Arc::clone(&connections),
        Arc::new(tauminus_ssh::OsPorts),
    ));
    manage_previews(app, &forwards, local_data_dir);
    app.manage(forwards);
    manage_terminals(app, connector, sessions);
    connections
}

/// The preview views of the main window. No preview survives a restart, so
/// what a crash left of them is removed first.
fn manage_previews<R: tauri::Runtime>(
    app: &tauri::App<R>,
    forwards: &Arc<tauminus_app::Forwards>,
    local_data_dir: &std::path::Path,
) {
    let root = local_data_dir.join("preview");
    preview::clear_previews(&root);
    app.manage(Arc::new(tauminus_app::Previews::new(
        Arc::clone(forwards),
        Arc::new(preview::TauriPreviewHost::new(app.handle().clone(), root)),
    )));
}

/// The command history, sealed to the vault.
/// The vault, with the OS's presence check and the password managers'
/// CLIs.
fn open_vault<R: tauri::Runtime>(app: &tauri::App<R>, config_dir: &std::path::Path) -> Arc<Vault> {
    let backend = FileVaultBackend::new(
        VaultFile::new(config_dir.join("vault.json")),
        Arc::new(OsKeychain::new()),
    );
    let presence = Arc::new(tauminus_presence::OsPresence::new());
    // Windows Hello's prompt opens over the app's window.
    #[cfg(windows)]
    if let Some(hwnd) = app
        .get_webview_window("main")
        .and_then(|window| window.hwnd().ok())
    {
        presence.set_window(hwnd.0 as isize);
    }
    let idle = app
        .state::<settings::Settings>()
        .book()
        .map_or(tauminus_app::vault::DEFAULT_IDLE, vault::idle_duration);
    let vault = tauri::async_runtime::block_on(async {
        Vault::with_presence(Arc::new(backend), idle, presence)
    });
    // Secrets from password managers (ADR 0035): read through their own
    // CLIs, and a new reference only once the user allows it. A consent
    // managed already (by tests) stands.
    vault.set_secret_source(Arc::new(tauminus_secrets::ManagerClis::new()));
    app.manage::<secrets::Consent>(Arc::new(secrets::DialogConsent(app.handle().clone())));
    vault
}

fn manage_history<R: tauri::Runtime>(
    app: &tauri::App<R>,
    vault: &Arc<Vault>,
    config_dir: &std::path::Path,
) {
    let history = tauri::async_runtime::block_on(tauminus_app::history::History::new(
        Arc::new(FileHistoryBackend::new(config_dir)),
        Arc::clone(vault),
        app.state::<settings::Settings>()
            .book()
            .map(history::retention)
            .unwrap_or_default(),
    ));
    app.manage(history);
}

/// The sync review list every use of a saved host checks.
fn open_trust(config_dir: &std::path::Path) -> Result<Arc<tauminus_app::trust::Trust>, String> {
    let store = Arc::new(tauminus_store::JsonTrustStore::new(
        config_dir.join("sync-review.json"),
    ));
    tauri::async_runtime::block_on(tauminus_app::trust::Trust::open(store))
        .map(Arc::new)
        .map_err(|e| {
            tracing::error!(error = %e, "sync review list unavailable");
            e.to_string()
        })
}

/// Sync, and the review list every use of a saved host checks. Without
/// the review list no saved host is used; without the saved lists there is
/// nothing to sync.
fn manage_sync<R: tauri::Runtime>(
    app: &tauri::App<R>,
    vault: &Arc<Vault>,
    config_dir: &std::path::Path,
    trust: &Result<Arc<tauminus_app::trust::Trust>, String>,
    home: Option<&std::path::Path>,
    connections: Arc<tauminus_app::Connections>,
) -> Option<Arc<tauminus_app::SshHosts>> {
    let snippets = match &*app.state::<snippets::Snippets>() {
        snippets::Snippets::Ready(book) => Some(Arc::clone(book)),
        snippets::Snippets::Unavailable(_) => None,
    };
    app.manage(sync::Gate::new(
        trust.clone(),
        snippets.clone(),
        Arc::clone(vault),
    ));
    let saved = manage_projects(app, config_dir, home, connections, Arc::clone(vault));
    let projects = match &*app.state::<projects::ProjectsState>() {
        projects::ProjectsState::Ready(book) => Ok(Arc::clone(book)),
        projects::ProjectsState::Unavailable(reason) => Err(reason.clone()),
    };
    let service = match (&*app.state::<hosts::Hosts>(), &snippets, trust) {
        (hosts::Hosts::Ready(hosts), Some(snippets), Ok(trust)) => Ok(Arc::new(
            tauminus_app::SyncService::new(
                Arc::clone(vault),
                Arc::clone(hosts),
                Arc::clone(snippets),
                projects,
                Arc::clone(trust),
                Arc::new(tauminus_sync::connector::Connector::new(
                    config_dir.join("sync"),
                )),
                Arc::new(sync::SshKeys),
            )
            .with_settings(match &*app.state::<settings::Settings>() {
                settings::Settings::Ready(book) => Ok(Arc::clone(book)),
                settings::Settings::Unavailable(why) => Err(why.clone()),
            }),
        )),
        (hosts::Hosts::Unavailable(reason), _, _) => Err(reason.clone()),
        (_, None, _) => Err("the saved snippets could not be read".to_owned()),
        (_, _, Err(reason)) => Err(reason.clone()),
    };
    let state = sync::SyncState::new(service);
    sync::schedule(&state);
    app.manage(lifecycle::LifecycleState::default());
    app.manage(state);
    saved
}

/// The session kinds that reach other machines: serial ports, Telnet,
/// Mosh, tmux sessions, and SSH shells.
fn manage_terminals<R: tauri::Runtime>(
    app: &tauri::App<R>,
    connector: Arc<dyn tauminus_app::ports::SshConnector>,
    sessions: &Arc<SessionManager>,
) {
    app.manage(tauminus_app::SerialSessions::new(
        Arc::new(tauminus_serial::NativeSerialPorts::default()),
        Arc::clone(sessions),
    ));
    app.manage(tauminus_app::TelnetSessions::new(
        Arc::new(tauminus_telnet::TcpTelnetConnector::default()),
        Arc::clone(sessions),
    ));
    app.manage(tauminus_app::MoshSessions::new(
        Arc::clone(&connector),
        Arc::new(tauminus_mosh::NativeMoshClient::new(Arc::new(
            NativePtyLauncher,
        ))),
        Arc::clone(sessions),
    ));
    app.manage(Arc::new(tauminus_app::TmuxSessions::new(Arc::clone(
        sessions,
    ))));
    app.manage(SshSessions::new(connector, Arc::clone(sessions)));
    app.manage(host_opens::PendingOpens::default());
}

/// Deletes `ai.json`, the settings file of the retired AI assistant. A
/// file that is already gone is the normal case.
fn remove_retired_ai_settings(config_dir: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(config_dir.join("ai.json"))
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove the retired ai.json");
    }
}

fn init_logging() {
    let configured =
        EnvFilter::try_from_env("TAUMINUS_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    // Plugin records can include remote input at any level, including in parse errors.
    let ceiling = Targets::new()
        .with_default(tracing::Level::TRACE)
        .with_target(
            "tauri_plugin_updater",
            tracing_subscriber::filter::LevelFilter::OFF,
        );
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(configured)
        .with(ceiling)
        .init();
}

pub fn run() -> anyhow::Result<()> {
    init_logging();

    let app = ipc_bounds::configure(tauri::Builder::default());
    #[cfg(feature = "bench-terminal-trace")]
    let app = bench_echo::configure(app);
    #[cfg(all(target_os = "linux", feature = "bench-session-load"))]
    let app = agents::session_load::configure(app);
    let app = app
        // Called from Rust only (`notices`); the window has none of its
        // permissions.
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(update::Updates::default())
        .invoke_handler(bounded_invoke_handler(invoke_handler()))
        .setup(|app| {
            ipc_bounds::attach(app.handle());
            let paths = resolve_paths(app)?;
            let update_staging = paths.local_data_dir.join("updates");
            let updates = app.state::<update::Updates>();
            updates.set_staging_dir(update_staging.clone());
            let _ = update::apply_postponed_on_startup(app.handle(), &updates, &update_staging);
            install(app, paths);
            lifecycle::setup_tray(app);
            notices::agents::listen(app.handle())?;
            notices::agents::watch(app.handle().clone());
            notices::activity::transfers(app.handle().clone());
            let notifier = app.handle().clone();
            app.state::<notices::Notices>()
                .set_show(Box::new(move |title, body, sound| {
                    notices::activity::native(&notifier, &title, &body, sound)
                        .show()
                        .map(|_| ())
                        .map_err(|e| e.to_string())
                }));
            if let Some(window) = app.get_webview_window("main") {
                #[cfg(target_os = "linux")]
                lifecycle::install_resize_border(&window)?;
                let focused = window.is_focused().unwrap_or(true);
                app.state::<notices::Notices>().set_focused(focused);
                app.state::<notices::agents::AgentNotices>().focus(focused);
                let handle = app.handle().clone();
                let this = window.clone();
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        // Close hides to the tray by default, minimizes on Linux
                        // without a tray, or asks Quit when configured (spec 10-R11).
                        api.prevent_close();
                        lifecycle::handle_close_request(&handle, &this);
                    }
                    if let tauri::WindowEvent::Resized(_) = event
                        && let Ok(maximized) = this.is_maximized()
                    {
                        handle
                            .state::<lifecycle::LifecycleState>()
                            .send(lifecycle::LifecycleEvent::MaximizedChanged { maximized });
                    }
                    if let tauri::WindowEvent::Focused(focused) = event {
                        handle.state::<notices::Notices>().set_focused(*focused);
                        handle
                            .state::<notices::agents::AgentNotices>()
                            .focus(*focused);
                        handle
                            .state::<Arc<host_links::SavedLinks>>()
                            .focus(*focused);
                    }
                });
            }
            Ok(())
        })
        // A reload or navigation destroys every view, and nothing can attach
        // to the old sessions again. End them instead of leaking shells.
        .on_page_load(|webview, payload| {
            if ends_sessions(webview.label(), payload.event() == PageLoadEvent::Started) {
                // The main page's tabs are gone with it, and their previews.
                let previews = Arc::clone(&webview.state::<Arc<tauminus_app::Previews>>());
                // First, so an open that is still resolving registers nothing.
                previews.page_reloaded();
                webview
                    .state::<files::grants::TransferGrants>()
                    .page_reloaded();
                tauri::async_runtime::spawn(async move { previews.close_retired().await });
                webview
                    .state::<Arc<host_links::SavedLinks>>()
                    .clear_streams();
                webview.state::<agents::AgentsState>().clear_streams();
                host_opens::page_reloaded(webview);
            }
        });
    let context = tauri::generate_context!();
    #[cfg(feature = "bench-mixed-profile")]
    let context = {
        let mut context = context;
        apply_bench_browser_args(
            &mut context.config_mut().app.windows,
            std::env::var_os("TAUMINUS_BENCH_PROFILE").as_deref(),
            std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS")
                .ok()
                .as_deref(),
        );
        context
    };
    app.run(context)?;
    Ok(())
}

/// Resolves application directories, isolating benchmark runs when
/// `TAUMINUS_BENCH_PROFILE` is set under `bench-mixed-profile`.
fn resolve_paths<R: tauri::Runtime>(app: &tauri::App<R>) -> anyhow::Result<Paths> {
    #[cfg(feature = "bench-mixed-profile")]
    if let Some(root) = std::env::var_os("TAUMINUS_BENCH_PROFILE") {
        return bench_profile_paths(std::path::Path::new(&root));
    }

    Ok(Paths {
        config_dir: app.path().app_config_dir()?,
        local_data_dir: app.path().app_local_data_dir()?,
        cache_dir: app.path().app_cache_dir()?,
        home: app.path().home_dir().ok(),
        downloads: app.path().download_dir().ok(),
    })
}

#[cfg(feature = "bench-mixed-profile")]
fn bench_profile_paths(root: &std::path::Path) -> anyhow::Result<Paths> {
    let valid_name = root
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|name| name.starts_with("tauminus-mixed-"));
    if !root.is_absolute() || !valid_name {
        anyhow::bail!(
            "TAUMINUS_BENCH_PROFILE must be an absolute path whose final segment starts with tauminus-mixed-: {}",
            root.display()
        );
    }

    let home = root.join("home");
    Ok(Paths {
        config_dir: home.join("config").join("io.github.kkloudtarus.tauminus"),
        local_data_dir: home.join("data").join("io.github.kkloudtarus.tauminus"),
        cache_dir: home.join("cache").join("io.github.kkloudtarus.tauminus"),
        home: Some(home.clone()),
        downloads: Some(home.join("received")),
    })
}

#[cfg(feature = "bench-mixed-profile")]
fn bench_browser_args(profile: Option<&std::ffi::OsStr>, args: Option<&str>) -> Option<String> {
    let profile = profile?;
    if bench_profile_paths(std::path::Path::new(profile)).is_err() {
        return None;
    }
    let trimmed = args?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(feature = "bench-mixed-profile")]
fn apply_bench_browser_args(
    windows: &mut [tauri::utils::config::WindowConfig],
    profile: Option<&std::ffi::OsStr>,
    args: Option<&str>,
) {
    if let Some(args) = bench_browser_args(profile, args) {
        for window in windows {
            window.additional_browser_args = Some(args.clone());
        }
    }
}

/// Whether a page load ends every terminal session and prompt: only the
/// main webview starting a page. A child webview, such as a preview, loads
/// pages of its own all the time and must leave them alone.
pub(crate) fn ends_sessions(webview_label: &str, started: bool) -> bool {
    started && webview_label == "main"
}

#[cfg(test)]
mod ipc_tests;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use specta_typescript::Typescript;

    include!("command_names.rs");

    #[test]
    fn only_the_main_webview_starting_a_page_ends_sessions() {
        assert!(super::ends_sessions("main", true));
        assert!(!super::ends_sessions("main", false));
        for n in 1..=8 {
            // A preview loading or reloading keeps terminals and prompts.
            assert!(!super::ends_sessions(&format!("preview-{n}"), true));
        }
        assert!(!super::ends_sessions("other", true));
    }

    fn manifest_dir() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR"))
    }

    /// Regenerates the TypeScript bindings. CI runs the test suite and then
    /// fails if the committed file differs from the generated one.
    #[test]
    fn export_typescript_bindings() {
        let target = manifest_dir().join("../src/ipc/bindings.ts");
        // REUSE-IgnoreStart
        super::specta_builder::<tauri::Wry>()
            .export(
                Typescript::default().header(
                    "// SPDX-FileCopyrightText: 2026 Tauminus contributors\n\
                     // SPDX-License-Identifier: GPL-3.0-or-later\n\
                     // Generated by `cargo test -p tauminus-desktop`. Do not edit.\n",
                ),
                &target,
            )
            .expect("bindings export");
        // REUSE-IgnoreEnd
    }

    /// Specta must register the app manifest's commands. The shipped desktop
    /// bundle test verifies which of them the main webview needs.
    #[test]
    fn command_lists_agree() {
        let expected: BTreeSet<String> = COMMANDS.iter().map(ToString::to_string).collect();

        let rendered =
            std::env::temp_dir().join(format!("tauminus-bindings-{}.ts", std::process::id()));
        super::specta_builder::<tauri::Wry>()
            .export(Typescript::default(), &rendered)
            .expect("bindings render");
        let bindings = std::fs::read_to_string(&rendered).expect("rendered bindings");
        let _ = std::fs::remove_file(&rendered);
        // Commands returning `Result` render as `__TAURI_INVOKE("name"`, the
        // others as `__TAURI_INVOKE<T>("name"`.
        let registered: BTreeSet<String> = bindings
            .split("__TAURI_INVOKE")
            .skip(1)
            .filter_map(|rest| rest.split_once("(\"").map(|(_, name)| name))
            .filter_map(|rest| rest.split('"').next())
            .map(ToString::to_string)
            .collect();
        assert_eq!(registered, expected, "specta registry vs command_names.rs");

        let capability = std::fs::read_to_string(manifest_dir().join("capabilities/main.json"))
            .expect("capability file");
        // Plugins' permissions (`name:...`) give the webview commands this
        // list does not name: notifications are raised from Rust only.
        let parsed: serde_json::Value = serde_json::from_str(&capability).expect("capability JSON");
        let permissions = parsed["permissions"].as_array().expect("a permission list");
        for permission in permissions {
            let permission = permission.as_str().expect("permissions by name");
            let name = permission
                .strip_prefix("allow-")
                .expect("main permissions must name app commands")
                .replace('-', "_");
            assert!(
                registered.contains(&name),
                "capabilities/main.json grants unregistered command {name}"
            );
        }
    }

    #[cfg(feature = "bench-mixed-profile")]
    #[test]
    fn bench_profile_paths_accepts_scratch_root_and_rejects_unsafe_roots() {
        let root = std::env::temp_dir().join("tauminus-mixed-123");
        let paths = super::bench_profile_paths(&root).expect("valid scratch root");
        let home = root.join("home");
        assert_eq!(
            paths.config_dir,
            home.join("config").join("io.github.kkloudtarus.tauminus")
        );
        assert_eq!(
            paths.local_data_dir,
            home.join("data").join("io.github.kkloudtarus.tauminus")
        );
        assert_eq!(
            paths.cache_dir,
            home.join("cache").join("io.github.kkloudtarus.tauminus")
        );
        assert_eq!(paths.home, Some(home.clone()));
        assert_eq!(paths.downloads, Some(home.join("received")));

        assert!(super::bench_profile_paths(Path::new("tauminus-mixed-123")).is_err());
        assert!(
            super::bench_profile_paths(&std::env::temp_dir().join("ordinary-profile")).is_err()
        );
    }

    #[cfg(feature = "bench-mixed-profile")]
    #[test]
    fn bench_browser_args_requires_valid_profile_and_non_empty_args() {
        let valid_profile = std::env::temp_dir().join("tauminus-mixed-123");
        let invalid_profile = std::env::temp_dir().join("ordinary-profile");

        assert_eq!(
            super::bench_browser_args(None, Some("--remote-debugging-port=9222")),
            None
        );
        assert_eq!(
            super::bench_browser_args(
                Some(std::ffi::OsStr::new("tauminus-mixed-123")),
                Some("--remote-debugging-port=9222"),
            ),
            None
        );
        assert_eq!(
            super::bench_browser_args(
                Some(invalid_profile.as_os_str()),
                Some("--remote-debugging-port=9222"),
            ),
            None
        );
        assert_eq!(
            super::bench_browser_args(Some(valid_profile.as_os_str()), None),
            None
        );
        assert_eq!(
            super::bench_browser_args(Some(valid_profile.as_os_str()), Some("   \t ")),
            None
        );
        assert_eq!(
            super::bench_browser_args(
                Some(valid_profile.as_os_str()),
                Some("  --remote-debugging-port=9222  "),
            ),
            Some("--remote-debugging-port=9222".to_owned())
        );

        let mut windows = vec![tauri::utils::config::WindowConfig::default()];
        super::apply_bench_browser_args(
            &mut windows,
            Some(invalid_profile.as_os_str()),
            Some("--remote-debugging-port=9222"),
        );
        assert_eq!(windows[0].additional_browser_args, None);

        super::apply_bench_browser_args(
            &mut windows,
            Some(valid_profile.as_os_str()),
            Some("  --remote-debugging-port=9222  "),
        );
        assert_eq!(
            windows[0].additional_browser_args.as_deref(),
            Some("--remote-debugging-port=9222")
        );

        super::apply_bench_browser_args(&mut windows, Some(valid_profile.as_os_str()), Some("   "));
        assert_eq!(
            windows[0].additional_browser_args.as_deref(),
            Some("--remote-debugging-port=9222")
        );
    }
}
