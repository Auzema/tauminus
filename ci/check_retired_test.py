# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

import subprocess
import tempfile
import unittest
from pathlib import Path

from check_retired import findings


class DeletionMapTest(unittest.TestCase):
    def test_retired_identifiers_in_frontend_backend_and_end_to_end_tests(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            files = {
                "apps/desktop/src/features/snippets/grid.tsx": (
                    "export function SnippetHosts() { return null; }", "SnippetHosts",
                ),
                "apps/desktop/src/ipc/fake.ts": ('invoke("ai_preview")', "ai_preview"),
                "apps/desktop/e2e/demo.spec.ts": ('invoke("sftp_edit")', "sftp_edit"),
                "apps/desktop/src-tauri/src/lib.rs": ("fn ai_ask() {}", "ai_ask"),
            }
            expected = []
            for name, (source, identifier) in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(source, encoding="utf-8")
                expected.append(f"{name}:1: retired identifier {identifier}")
            self.assertCountEqual(findings(root), expected)

    def test_removed_command_families_in_generated_bindings(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            bindings = root / "apps/desktop/src/ipc/bindings.ts"
            bindings.parent.mkdir(parents=True)
            bindings.write_text(
                'const a = __TAURI_INVOKE("ai_preview");\n'
                'const b = __TAURI_INVOKE<Record<string, number>>("ai_another");\n'
                'const c = __TAURI_INVOKE("tmux_pane_attach");\n'
                'const d = __TAURI_INVOKE("agent_start", { label: "ai_preview" });\n',
                encoding="utf-8",
            )
            self.assertEqual(list(findings(root)), [
                "apps/desktop/src/ipc/bindings.ts:1: retired identifier ai_preview",
                "apps/desktop/src/ipc/bindings.ts:2: retired identifier ai_another",
                "apps/desktop/src/ipc/bindings.ts:3: retired identifier tmux_pane_attach",
            ])

    def test_legacy_shell_and_bridge_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            app = root / "apps/desktop/src/app"
            app.mkdir(parents=True)
            (app / "workbench.ts").touch()
            self.assertEqual(list(findings(root)), [])
            retired = ("shell.ts", "legacy-bridge.ts", "LegacyDialogs.tsx")
            for name in retired:
                (app / name).touch()
            self.assertCountEqual(findings(root), [
                f"apps/desktop/src/app/{name}: retired path is present" for name in retired
            ])

    def test_retired_paths_and_commands_in_the_working_tree(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            ipc = root / "apps/desktop/src/ipc"
            ipc.mkdir(parents=True)
            (ipc / "ai.ts").touch()
            bindings = ipc / "bindings.ts"
            bindings.write_text('export const command = "sftp_edit";\n', encoding="utf-8")
            self.assertCountEqual(findings(root), [
                "apps/desktop/src/ipc/ai.ts: retired path is present",
                "apps/desktop/src/ipc/bindings.ts:1: retired identifier sftp_edit",
            ])
            (ipc / "ai.ts").unlink()
            # Rewritten files, current commands and reader migrations can stay.
            bindings.write_text('export const command = "new_sftp_edit";\n', encoding="utf-8")
            app = root / "apps/desktop/src/app"
            app.mkdir()
            (app / "icons.tsx").touch()
            (app / "settings.ts").write_text('const previous = "ai.json";\n', encoding="utf-8")
            self.assertEqual(list(findings(root)), [])


if __name__ == "__main__":
    unittest.main()
