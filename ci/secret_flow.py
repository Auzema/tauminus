# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Verify the named secret-flow receivers actually passed in the Linux CI run."""

import argparse
from pathlib import Path
import xml.etree.ElementTree as ET


# Full libtest names, including the integration tests with no module prefix.
NATIVE = (
    "no_secret_reaches_a_file_or_a_log",
    "ipc_tests::clipboard::saved_credentials_stay_private_when_clipboard_access_changes",
    "ipc_tests::clipboard::private_display_rejects_a_clipboard_marker_on_stderr",
    "tests::a_guard_panic_keeps_its_payload_out_of_the_process_output",
    "ipc_tests::the_process_check_detects_a_fixture_marker_on_stderr",
    "update::tests::loopback::raw_manifest_stays_out_of_desktop_logs",
    "update::tests::signed::rejected_release_source_returns_only_the_public_error",
    "update::tests::signed::failed_bundle_requests_return_only_the_public_error_to_the_webview",
    "update::tests::signed::a_refused_bundle_connection_stays_offline_and_can_be_retried",
    "update::tests::signed::later_persists_staged_update_and_applies_on_offline_relaunch",
    "update::tests::signed::explicit_retry_disarms_postponed_flag_and_halts_if_disarm_fails",
    "update::tests::signed::a_delayed_recovery_read_preserves_the_replacement_bundle",
    "ipc_tests::the_reply_check_detects_an_escaped_marker_in_a_returned_host_label",
    "ipc_tests::identity_delete::identity_delete_checks_effective_assignments_and_requires_the_current_labels",
    "ipc_tests::identity_export::exporting_a_personal_key_requires_fresh_authentication_and_a_new_native_file",
    "the_helper_never_writes_the_command_outside_the_desktop_link",
    "ipc_tests::recording_playback::recording_read_streams_only_output_and_sends_no_chunks_when_locked",
    "ipc_tests::recording_playback::snippet::saved_snippet_output_reaches_the_recording_export",
    "ipc_tests::password_fill::a_saved_password_reaches_only_the_terminal_writer_once_after_unlock",
    "ipc_tests::broadcast::broadcast_writers_receive_public_input_and_only_the_focused_writer_gets_sign_in",
    "ipc_tests::local_transfer::local_project_transfer_reports_progress_and_preserves_both_copies",
    "ipc_tests::local_transfer::transfer_upload_replies_exclude_vault_secrets",
    "ipc_tests::agent_upload_ipc_picks_natively_and_keeps_the_source_path_private",
    "ipc_tests::forwards_status_returns_the_failed_rule_to_the_webview",
    "ipc_tests::triggers_fire_on_lines_and_notify_only_from_the_backend_s_own_text",
    "ipc_tests::transfer_recovery::offline_recovery_reports_the_startup_generation_and_preserves_newer_bytes",
    "sftp_round_trip_reports_public_progress_across_reconnect",
    "ipc_tests::imported_identity_exposes_only_public_metadata_over_ipc",
    "ipc_tests::identity_install::confirmed_install_writes_only_the_selected_public_key",
    "ipc_tests::history_ipc_hides_a_token_in_search_output_and_recent_commands",
    "ipc_tests::diff_note_delivery::only_the_selected_agent_pane_receives_the_prepared_line_note",
    "ipc_tests::status_subscriptions::status_subscription_limit_is_per_host_and_releases_one_slot",
    "ipc_tests::status_subscriptions::status_subscription_limit_keeps_all_agents_list_receivers",
    "ipc_tests::sync_status_hides_the_token_of_a_saved_git_remote",
    "ipc_tests::git_sync::saved_git_sync_delivers_success_and_publishes_the_encrypted_snippet",
    "ipc_tests::s3_sync::saved_s3_sync_delivers_status_and_the_encrypted_snippet",
    "ipc_tests::a_startup_snippet_synced_from_another_device_waits_for_review",
    "ipc_tests::a_shared_identity_syncs_and_its_change_waits_for_review",
    "ipc_tests::shared_settings_syncs_through_the_vault_and_holds_clipboard_access_for_review",
    "ipc_tests::project_move_relative_resolves_anchor_after_a_concurrent_sync",
    "ipc_tests::project_order_syncs_to_disk_after_a_host_policy_revision_advances",
    "ipc_tests::inspector_reads::only_public_file_contents_reach_the_inspector",
    "ipc_tests::fs_commands_list_read_write_and_confine_paths_over_raw_ipc",
    "ipc_tests::inspector_write_saves_in_the_scope_it_read_and_refuses_a_stale_one",
    "ipc_tests::host_login_says_who_a_host_signs_in_as_before_it_is_saved",
    "ipc_tests::saved_host_status::saved_host_views_hide_stale_paths_and_install_tokens",
    "ipc_tests::session_discovery::saved_session_rescan_and_attach_publish_only_public_session_state",
    "ipc_tests::workbench::workbench_restores_only_public_project_and_workspace_state",
    "ipc_tests::git_ipc_round_trips_unborn_index_diffs_and_commit",
    "ipc_tests::git_diff_notes_commands_save_format_and_remove_project_notes",
    "ipc_tests::git_diff_notes_commands_consume_the_revisions_in_the_prepared_paste",
    "ipc_tests::recent_projects_round_trip_through_state_db",
    "ipc_tests::hosts_commands_run_against_the_managed_state",
    "ipc_tests::chosen_ssh_alias_reaches_the_saved_book_without_the_vault_credentials",
    "ipc_tests::the_open_tree_branches_load_back_from_state_db",
    "ipc_tests::the_inspector_loads_back_from_state_db_clamped_beside_the_sidebar",
    "ipc_tests::settings_commands_run_against_the_managed_state",
    "ipc_tests::settings_removes_only_a_registered_hook_through_the_actual_local_adapter",
    "ipc_tests::pending_saved_host_commands_share_admission_and_settle_without_a_prompt",
    "git::tests::a_token_in_the_address_is_hidden_in_errors",
    "state::tests::plaintext_state_schema_has_only_reviewed_fields",
    "settings::tests::plaintext_settings_shape_has_only_reviewed_fields",
    "engine::identity_tests::an_unshared_identity_stays_out_of_every_published_document",
    "engine::tests::device_layout_seen_marks_agent_mode_and_sessions_stay_out_of_sync",
    "engine::tests::agent_mode_host_keys_never_enter_any_sync_document_and_are_stripped_on_receive",
    "agent_fill::an_agent_pane_receives_only_user_input_after_launch_and_reattach",
    "host_access::tmux_scan::tests::a_real_tmux_server_with_a_forwarded_socket_gives_an_agent_none",
    "tmux::herdr::tests::a_verified_terminal_attaches_after_the_three_steps_and_shows_its_screen",
    "ipc_tests::herdr_attach::selected_herdr_terminal_delivers_its_key_and_screen_to_the_webview",
    "connection::exec_capture_tests::an_agent_pty_never_requests_forwarding_on_a_capable_connection",
    "vault::tests::a_locked_vault_gives_nothing_out",
    "guard_events::tests::locked_writes_reopen_with_the_vault_in_session_order",
    "recording::tests::a_recording_is_the_output_as_asciicast_until_stopped",
    "recording::tests::a_locked_vault_records_once_its_key_exists_but_plays_back_only_open",
    "recordings::tests::a_recording_is_listed_while_written_and_reads_back_sealed",
    "reconnect_output_requires_the_receiver_and_checks_both_streams",
    "key_generation_failure_keeps_the_passphrase_out_of_its_diagnostic",
    "ipc_tests::status_subscriptions::trailing_link_agent_and_sync_callbacks_are_checked_through_shutdown",
)
DIAGNOSTICS = "keeps saved identity and host details out of displayed and copied diagnostics"
DIAGNOSTICS_FILE = "src/features/settings-dialog/AboutDiagnostics.test.tsx"
EPIC = (
    "the project keeps its tmux session through a guard review, "
    "commit, transfer, preview and postponed update"
)
EPIC_FILE = "demo-epic.spec.ts"


def missing_native(lines):
    results = {f"test {case}": [] for case in NATIVE}
    for line in lines:
        name, _, outcome = line.rstrip("\r\n").rpartition(" ... ")
        if name in results and outcome.partition(",")[0] != "ignored":
            results[name].append(outcome)
    return [case for case in NATIVE if results[f"test {case}"] != ["ok"]]


def missing_browser(browser, name=DIAGNOSTICS, filename=DIAGNOSTICS_FILE):
    cases = [
        case for case in browser.iter("testcase")
        if case.get("name") == name and case.get("classname") == filename
    ]
    if len(cases) != 1:
        return [name]
    # Playwright can report an expected failure with only a testcase annotation.
    for marker in ("failure", "error", "skipped", "properties/property[@name='fail']"):
        if cases[0].find(marker) is not None:
            return [name]
    return []


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("receiver", choices=("native", "browser", "epic"))
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    if args.receiver == "native":
        with args.report.open(encoding="utf-8") as stream:
            missing = missing_native(stream)
    elif args.receiver == "epic":
        missing = missing_browser(ET.parse(args.report), EPIC, EPIC_FILE)
    else:
        missing = missing_browser(ET.parse(args.report))
    if missing:
        raise SystemExit("Missing passing receiver checks:\n" + "\n".join(missing))
    print(f"Verified the {args.receiver} secret-flow receiver checks.")
