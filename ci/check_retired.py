# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

"""Check the paths, identifiers and pane frame retired by the workspace rebuild (plan §3.11)."""

import os
from pathlib import Path
import re
import subprocess
import sys


# Several §3.11 paths (including styles and the layout specs) were
# rewritten in place. Only entries whose removal has landed belong here.
REMOVED = {
    "crates/tauminus-ai",
    "crates/tauminus-app/src/ai.rs",
    "crates/tauminus-app/src/ai",
    "crates/tauminus-domain/src/ai.rs",
    "crates/tauminus-domain/src/ai",
    "crates/tauminus-store/src/ai.rs",
    "apps/desktop/src-tauri/src/ai.rs",
    "apps/desktop/src-tauri/src/edit.rs",
    "apps/desktop/src/features/ai/AiDialog.tsx",
    "apps/desktop/src/ipc/ai.ts",
    "apps/desktop/src/ipc/fake-ai.ts",
    "apps/desktop/e2e/ai.spec.ts",
    "apps/desktop/src/app/App.tsx",
    "apps/desktop/src/app/icons.tsx",
    "apps/desktop/src/app/LegacyDialogs.tsx",
    "apps/desktop/src/app/legacy-bridge.ts",
    "apps/desktop/src/app/shell.ts",
    "apps/desktop/src/app/shell.test.tsx",
    "apps/desktop/src/features/workspace/saved.ts",
    "apps/desktop/src/features/workspace/saved.test.ts",
    "apps/desktop/src/features/workspace/WorkspacesDialog.tsx",
    "apps/desktop/e2e/workspaces.spec.ts",
    "apps/desktop/src/features/hosts/Sidebar.tsx",
    "apps/desktop/src/features/workspace/TabBar.tsx",
    "apps/desktop/e2e/activity.spec.ts",
    "apps/desktop/src/app/CommandPalette.tsx",
    "apps/desktop/src/features/terminal/ConnectFailure.tsx",
    "apps/desktop/src/features/ssh/ConnectDialog.tsx",
    "apps/desktop/src/features/hosts/HostEditor.tsx",
    "apps/desktop/src/features/hosts/HostEditor.test.tsx",
    "apps/desktop/src-tauri/src/tmux.rs",
    "apps/desktop/e2e/tmux.spec.ts",
    "apps/desktop/src/features/terminal/GuardDialog.tsx",
    "apps/desktop/src/features/files/FilesView.tsx",
    "apps/desktop/src/features/files/FilesView.test.tsx",
    "apps/desktop/src/features/forwards/ForwardsDialog.tsx",
    "apps/desktop/src/features/vault/VaultDialog.tsx",
    "apps/desktop/src/features/snippets/SnippetsDialog.tsx",
    "apps/desktop/src/features/snippets/SnippetHosts.tsx",
    "apps/desktop/src/features/history/HistoryDialog.tsx",
    "apps/desktop/src/features/recording/RecordingsDialog.tsx",
    "apps/desktop/src/features/serial/SerialDialog.tsx",
    "apps/desktop/src/features/sync/SyncDialog.tsx",
    "apps/desktop/src/features/sync/SyncDialog.test.tsx",
    "apps/desktop/src/features/triggers/TriggersDialog.tsx",
    "apps/desktop/src/features/triggers/CapturesDialog.tsx",
    # The tmux and Herdr session runtimes (#1079, ADR 0052).
    "apps/desktop/src-tauri/src/ipc_tests/herdr_attach.rs",
    "ci/bench_session_load.py",
    "ci/bench_session_load_test.py",
    "ci/host-link-snapshot.sh",
    "crates/tauminus-app/src/agents/run_requests.rs",
    "crates/tauminus-app/src/host_access/herdr_cli",
    "crates/tauminus-app/src/host_access/herdr_cli.rs",
    "crates/tauminus-app/src/host_access/herdr_scan",
    "crates/tauminus-app/src/host_access/herdr_scan.rs",
    "crates/tauminus-app/src/host_access/journal_scan",
    "crates/tauminus-app/src/host_access/journal_scan.rs",
    "crates/tauminus-app/src/host_access/run_channel.rs",
    "crates/tauminus-app/src/host_access/tmux_scan.rs",
    "crates/tauminus-app/src/host_install/commands.rs",
    "crates/tauminus-app/src/host_install/log.rs",
    "crates/tauminus-app/src/host_install/machine.rs",
    "crates/tauminus-app/src/host_install/record.rs",
    "crates/tauminus-app/src/host_install/run.rs",
    "crates/tauminus-app/src/host_settings.rs",
    "crates/tauminus-app/src/inventory",
    "crates/tauminus-app/src/inventory.rs",
    "crates/tauminus-app/src/projects/worktrees/remote.rs",
    "crates/tauminus-app/src/recording/timeline.rs",
    "crates/tauminus-app/src/tmux",
    "crates/tauminus-app/src/tmux.rs",
    "crates/tauminus-domain/src/pane_paste.rs",
    "crates/tauminus-domain/src/placement.rs",
    "crates/tauminus-domain/src/tmux_control.rs",
    "crates/tauminus-domain/src/tmux_session.rs",
    "crates/tauminus-guard/tests/demo_m5/run_workers.rs",
    "crates/tauminus-pty/src/local_host/streaming.rs",
    "crates/tauminus-runtime/src/tmux",
    "crates/tauminus-runtime/src/tmux.rs",
    "crates/tauminus-runtime/tests/script.rs",
    "crates/tauminus-runtime/tests/topology.rs",
    "crates/tauminus-ssh/src/connection/exec_capture_tests/herdr.rs",
    "crates/tauminus-ssh/tests/openssh/demo_m4.rs",
    "crates/tauminus-store/src/install_runs.rs",
    "crates/tauminus-store/src/sessions.rs",
    "fuzz/corpus/tmux_listing",
    "fuzz/fuzz_targets/tmux_listing.rs",
    "apps/desktop/e2e/demo-m4.spec.ts",
    "apps/desktop/e2e/sessions-scan.spec.ts",
    "apps/desktop/src-tauri/src/agents/session_load.rs",
    "apps/desktop/src-tauri/src/inventory",
    "apps/desktop/src-tauri/src/inventory.rs",
    "apps/desktop/src-tauri/src/runtime_install.rs",
    "apps/desktop/src-tauri/src/runtime_sessions",
    "apps/desktop/src-tauri/src/runtime_sessions.rs",
    "apps/desktop/src/app/runtime-tabs.ts",
    "apps/desktop/src/features/hosts/AssignSessionDialog.tsx",
    "apps/desktop/src/features/hosts/HerdrAttachDialog.tsx",
    "apps/desktop/src/features/hosts/inventory-store.ts",
    "apps/desktop/src/features/hosts/session-rows.ts",
    "apps/desktop/src/features/settings-dialog/AgentRuntimeSetting.tsx",
    "apps/desktop/src/features/settings-dialog/InstallDialog.tsx",
    "apps/desktop/src/features/settings-dialog/logTail.ts",
    "apps/desktop/src/features/terminal/HerdrWaiting.tsx",
    "apps/desktop/src/features/terminal/screen-compare.ts",
    "apps/desktop/src/features/workspace/WindowBar.tsx",
    "apps/desktop/src/features/workspace/runtime-layout.ts",
    "apps/desktop/src/ipc/fake-install.ts",
    "apps/desktop/src/ipc/fake-inventory.ts",
    "apps/desktop/src/ipc/fake-runtime.ts",
    "apps/desktop/src/ipc/inventory.ts",
    "apps/desktop/src/ipc/runtime-install.ts",
    # What still read or named their old data (#1159).
    "apps/desktop/src-tauri/src/migration_notice",
    "apps/desktop/src-tauri/src/migration_notice.rs",
    "apps/desktop/src/app/MigrationBanner.tsx",
    "apps/desktop/src/app/migration-notice-store.ts",
    "apps/desktop/src/features/complete/specs/tmux.json",
    "apps/desktop/src/ipc/fake-migration-notice.ts",
    "apps/desktop/src/ipc/migration-notice.ts",
}

# Historical settings and database migrations still read old documents.
# Check the API identifiers, leaving those stored wire formats readable.
IDENTIFIERS = re.compile(
    r"\b(AiSettingsStore|AiTransport|AiKey|SnippetHosts|session_probe|ssh_open|"
    r"sftp_edit|edit_done|edits_status|tmux_open|tmux_pane_attach|"
    r"tmux_new_window|tmux_detach)\b"
)
# The app names neither program (#1159). trzsz has tmux in its wire format, and the
# guard helper and supervised Codex tests still run in it.
NAMES = re.compile(r"tmux|herdr", re.IGNORECASE)
NAMES_ALLOWED = (
    "crates/tauminus-agents/tests/supervised_codex",
    "crates/tauminus-domain/src/trzsz",
    "crates/tauminus-guard/",
    "crates/tauminus-ssh/tests/trzsz_sshd.rs",
)
# The commands and types of the tmux and Herdr runtimes (#1079).
RUNTIMES = re.compile(
    r"\b("
    r"agent_orchestration_active|agent_orchestration_end_run|agent_orchestration_grant|"
    r"agent_orchestration_revoke|agent_orchestration_spawn_worker|agent_resume|agent_start|"
    r"inventory_herdr_spaces|inventory_scan|inventory_sessions_get|inventory_set_mapping|"
    r"project_orchestrated_create_worktree|runtime_attach|runtime_create|runtime_detach|"
    r"runtime_end|runtime_herdr_screen|runtime_herdr_start|runtime_install|"
    r"runtime_install_cancel|runtime_install_dismiss|runtime_install_plan|"
    r"runtime_install_postpone|runtime_install_recheck|runtime_install_status|"
    r"runtime_pane_attach|runtime_rename|runtime_screen_check|runtime_update_plan|"
    r"runtime_window_new|runtime_window_resolve|runtime_windows|AgentTmux|AgentTmuxStart|"
    r"HerdrOriginView|HerdrScan|HerdrScreenView|HerdrSession|HerdrTerminal|HostRuntimeView|"
    r"InstallPlanView|InstallRuns|InstallRuntime|InventoryState|PaneDirectoryView|"
    r"RuntimeAttachedView|RuntimeCreateRequest|SessionInventoryView|StateInstallRuns|"
    r"StateSessions|TmuxAgentRuntime|TmuxPackage|TmuxScanner|TmuxSessionScan|TmuxSessions|"
    r"TmuxVersion|WindowPageView|WorkerSpawnView|HerdrAttachDialog|HerdrWaiting|WindowBar|"
    r"AgentRuntimeSetting|InstallDialog|AssignSessionDialog"
    r")\b"
)
# Action, reconnect and settings checks from pho-veteran/tauminus@3c3bff72.
# These names are still valid in migrations or unrelated modules.
FILE_IDENTIFIERS = {
    Path("crates/tauminus-domain/src/hosts.rs"): re.compile(
        r"^\s*(?:pub(?:\([^)]*\))?\s+)?(ai_output)\s*:"
    ),
    Path("apps/desktop/src/features/terminal/controller.ts"): re.compile(
        r"\bconst\s+(RECONNECT_DELAYS|MAX_RECONNECTS|STABLE_MS|RECONNECTS_PER_HOST|"
        r"LOSS_WINDOW_MS|MAX_LOSSES|AWAY_MS|REFUSAL_MS|WAKE_MS)\b"
    ),
}
OLD_ACTIONS = re.compile(r"""["'`](ai\.(?!json["\x27\x60])[\w.-]+|ssh\.connect|theme\.cycle)["'`]""")
AI_ACTION_TEMPLATES = re.compile(r"`(ai\.[\w.-]*\$\{[^`]*)`")
# The one-time removal of the old settings file is still required.
REMOVE_AI_FILE = re.compile(
    r'\bremove_file\(\s*\w+\.join\(\s*"ai\.json"\s*,?\s*\)\s*,?\s*\)'
)
GENERATED_BINDINGS = Path("apps/desktop/src/ipc/bindings.ts")
AI_INVOKE = re.compile(r'\b__TAURI_INVOKE(?:<[^(\n]+>)?\(\s*"(ai_\w+)"')
OLD_AI_NAMES = re.compile(r"\bai_(?:settings_get|settings_set|key_set|key_clear|ask|preview|explain)\b")
GUARDED_CLASSES = re.compile(
    r"""\bclassName\s*=\s*\{(?:[^=<>]*?[{(,])?\s*guarded\s*(?:\?|&&)\s*"""
    r"""(?P<quote>['"`])(?P<classes>.*?)(?P=quote)""",
    re.DOTALL,
)
JSX_TAG_START = re.compile(r"<[A-Za-z][\w.:-]*(?=[\s/>])")
JSX_TAG_TOKEN = re.compile(
    r"""//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`"""
    r"|[{}<>]|(?P<attribute>(?<![\w:-])(?:className|data-pane-id|data-guarded|data-broadcast)(?![\w:-]))",
    re.DOTALL,
)


def pane_attributes(source):
    # Only names at the opening tag's top level belong to this element.
    for tag in JSX_TAG_START.finditer(source):
        attributes = {}
        depth = 0
        for token in JSX_TAG_TOKEN.finditer(source, tag.end()):
            part = token[0]
            if part == "{":
                depth += 1
            elif part == "}":
                depth -= 1
            elif depth == 0:
                if part in ("<", ">"):
                    break
                if token.lastgroup == "attribute":
                    attributes[part] = token.start()
        if "className" in attributes and (
            "data-pane-id" in attributes or {"data-guarded", "data-broadcast"} <= attributes.keys()
        ):
            yield attributes["className"]


def guarded_pane_frames(path, source):
    for class_name in pane_attributes(source):
        match = GUARDED_CLASSES.match(source, class_name)
        if match:
            classes = re.findall(r"[\w:/.-]+", match["classes"])
            if "ring-prod" in classes and any(re.fullmatch(r"ring(?:-[1-9]\d*)?", item) for item in classes):
                offset = match.start("classes") + match["classes"].index("ring-prod")
                line = source.count("\n", 0, offset) + 1
                yield f"{path.as_posix()}:{line}: retired guarded pane frame"


def findings(root):
    for name in sorted(REMOVED):
        if os.path.lexists(root / name):
            yield f"{name}: retired path is present"

    listed = subprocess.check_output(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard",
         "--", "apps/desktop/src", "apps/desktop/src-tauri", "apps/desktop/e2e",
         "apps/desktop/scripts", "crates"],
        cwd=root,
    )
    for raw in listed.split(b"\0"):
        if not raw:
            continue
        path = Path(os.fsdecode(raw))
        if path.suffix not in {".rs", ".ts", ".tsx", ".json", ".js", ".mjs", ".css", ".toml", ".py", ".sh"}:
            continue
        file = root / path
        if not file.is_file() or file.is_symlink():
            continue
        local_patterns = []
        if path in FILE_IDENTIFIERS:
            local_patterns.append(FILE_IDENTIFIERS[path])
        desktop_code = (
            path.is_relative_to("apps/desktop/src")
            and ".test." not in path.name and ".spec." not in path.name
        )
        source = file.read_text(encoding="utf-8")
        if desktop_code:
            local_patterns.append(OLD_ACTIONS)
            for match in AI_ACTION_TEMPLATES.finditer(source):
                line_no = source.count("\n", 0, match.start()) + 1
                identifier = " ".join(match[1].split())
                yield f"{path.as_posix()}:{line_no}: retired identifier {identifier}"
        if desktop_code and path.suffix == ".tsx" and "ring-prod" in source:
            yield from guarded_pane_frames(path, source)
        if path.suffix == ".rs" and '"ai.json"' in source:
            # Preserve source lines when the removal call spans several lines.
            source = REMOVE_AI_FILE.sub(lambda m: m[0].replace('"ai.json"', '""'), source)
        named = not path.as_posix().startswith(NAMES_ALLOWED)
        for line_no, line in enumerate(source.splitlines(), 1):
            if path.suffix == ".rs" and '"ai.json"' in line:
                yield f"{path.as_posix()}:{line_no}: retired identifier ai.json"
            for pattern in local_patterns:
                for identifier in pattern.findall(line):
                    yield f"{path.as_posix()}:{line_no}: retired identifier {identifier}"
            match = IDENTIFIERS.search(line) or RUNTIMES.search(line) or (named and NAMES.search(line))
            if match:
                yield f"{path.as_posix()}:{line_no}: retired identifier {match[0]}"
            if path == GENERATED_BINDINGS:
                for command in AI_INVOKE.findall(line):
                    yield f"{path.as_posix()}:{line_no}: retired identifier {command}"
            else:
                for command in OLD_AI_NAMES.findall(line):
                    yield f"{path.as_posix()}:{line_no}: retired identifier {command}"


def main():
    hits = list(findings(Path(__file__).resolve().parents[1]))
    for hit in hits:
        print(hit)
    print(f"Deletion map: {len(hits)} retired paths or identifiers found.")
    return int(bool(hits))


if __name__ == "__main__":
    sys.exit(main())
