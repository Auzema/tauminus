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
                'const d = __TAURI_INVOKE("agent_open_plain", { label: "ai_preview" });\n',
                encoding="utf-8",
            )
            self.assertEqual(list(findings(root)), [
                "apps/desktop/src/ipc/bindings.ts:1: retired identifier ai_preview",
                "apps/desktop/src/ipc/bindings.ts:2: retired identifier ai_another",
                "apps/desktop/src/ipc/bindings.ts:3: retired identifier tmux_pane_attach",
            ])

    def test_runtime_commands_and_types_and_the_words_tmux_and_herdr(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            files = {
                "apps/desktop/src/ipc/bindings.ts": (
                    '__TAURI_INVOKE("runtime_attach");', "runtime_attach",
                ),
                "apps/desktop/src-tauri/src/agents.rs": ("fn agent_start() {}", "agent_start"),
                "apps/desktop/src/features/workspace/Grid.tsx": ("<WindowBar />", "WindowBar"),
                "crates/tauminus-app/src/lib.rs": ("pub struct TmuxAgentRuntime;", "TmuxAgentRuntime"),
                "crates/tauminus-domain/src/runtime.rs": (
                    'text.starts_with("herdr:")', "herdr",
                ),
                "crates/tauminus-agents/rules/claude-code.toml": ("# in tmux", "tmux"),
                "apps/desktop/scripts/fig-to-json.mjs": ('  "tmux",', "tmux"),
                # Its wire format has the word.
                "crates/tauminus-domain/src/trzsz.rs": ("pub tmux_control: bool,", None),
            }
            expected = []
            for name, (source, identifier) in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(source, encoding="utf-8")
                if identifier:
                    expected.append(f"{name}:1: retired identifier {identifier}")
            for retired in ("crates/tauminus-app/src/tmux", "fuzz/corpus/tmux_listing"):
                (root / retired).mkdir(parents=True)
                expected.append(f"{retired}: retired path is present")
            self.assertCountEqual(findings(root), expected)

    def test_retired_app_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            app = root / "apps/desktop/src/app"
            app.mkdir(parents=True)
            (app / "workbench.ts").touch()
            design = root / "apps/desktop/src/design"
            design.mkdir()
            (design / "icons.tsx").touch()
            self.assertEqual(list(findings(root)), [])
            retired = ("shell.ts", "legacy-bridge.ts", "LegacyDialogs.tsx", "icons.tsx")
            for name in retired:
                (app / name).touch()
            self.assertCountEqual(findings(root), [
                f"apps/desktop/src/app/{name}: retired path is present" for name in retired
            ])

    def test_retired_actions_settings_and_reconnect_loop(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            files = {
                "apps/desktop/src/app/commands.ts": (
                    'const entries = ["ssh.connect", "theme.cycle", "ai.settings", "ai.preview"];',
                    ["ssh.connect", "theme.cycle", "ai.settings", "ai.preview"],
                ),
                "apps/desktop/src/app/palette-commands.ts": (
                    'for (const kind of ["ask", "explain"]) registry.register({ id: `ai.${kind}` });\n'
                    'const keep = [`view.${kind}`, `ai.json`, "ai.${kind}"];',
                    ["ai.${kind}"],
                ),
                "apps/desktop/src/features/terminal/controller.ts": (
                    "const MAX_RECONNECTS = 25;", ["MAX_RECONNECTS"],
                ),
                "crates/tauminus-domain/src/hosts.rs": (
                    "    pub(crate) ai_output: Option<bool>,", ["ai_output"],
                ),
                "crates/tauminus-domain/src/ssh.rs": (
                    "pub struct TmuxSession(String);", ["Tmux"],
                ),
                "apps/desktop/src-tauri/src/ai_preferences.rs": (
                    'std::fs::write(dir.join("ai.json"), b"{}");', ["ai.json"],
                ),
                "apps/desktop/src-tauri/src/lib.rs": (
                    'fs::remove_file(\n  config_dir.join("ai.json"),\n);', [],
                ),
                # Current checks and migrations can still read the old names.
                "apps/desktop/src/app/commands.test.tsx": (
                    'expect(actions.get("theme.cycle")).toBeUndefined();', [],
                ),
                "crates/tauminus-store/src/interchange.rs": (
                    'let old = "ai_output";', [],
                ),
            }
            expected = []
            for name, (body, symbols) in files.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(body, encoding="utf-8")
                expected.extend(f"{name}:1: retired identifier {s}" for s in symbols)
            serial = "apps/desktop/src/features/serial/SerialDialog.tsx"
            (root / serial).parent.mkdir(parents=True)
            (root / serial).touch()
            expected.append(f"{serial}: retired path is present")
            self.assertCountEqual(findings(root), expected)

    def test_multiline_action_template_reports_its_opening_line(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            name = "apps/desktop/src/app/palette-commands.ts"
            commands = root / name
            commands.parent.mkdir(parents=True)
            commands.write_text(
                'registry.register({\n'
                '  id: `ai.${\n'
                '    kind === "ask" ? "ask" : "explain"\n'
                '  }`,\n'
                '});\n'
                'const keep = `view.${\n  kind\n}`;\n',
                encoding="utf-8",
            )
            self.assertEqual(list(findings(root)), [
                name + ':2: retired identifier ai.${ kind === "ask" ? "ask" : "explain" }',
            ])

    def test_guarded_pane_frame(self):
        # The original guarded branch from 0ac58f0, with both focused and unfocused widths.
        branch = 'guarded\n    ? `ring-inset ring-prod ${focused ? "ring-2" : "ring-1"}`\n    : ""'
        pane = '<section data-pane-id={paneId} data-guarded={guarded}\n'
        original = pane + '  className={`relative ${' + branch + '}`} />'
        moved = '<section className={guarded && "ring-2 ring-prod"} data-guarded={guarded} data-pane-id={id} />'
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "--quiet", str(root)], check=True)
            workspace = root / "apps/desktop/src/features/workspace"
            workspace.mkdir(parents=True)
            current = workspace / "PaneTree.tsx"
            current.write_text(original, encoding="utf-8")
            (workspace / "TerminalPane.tsx").write_text(moved, encoding="utf-8")
            handler = '  onPointerDown={() => workspace.focusPane(paneId)} active={width > 2}\n'
            with_handler = workspace / "PaneWithHandler.tsx"
            with_handler.write_text(original.replace(pane, pane + handler), encoding="utf-8")
            self.assertCountEqual(findings(root), [
                "apps/desktop/src/features/workspace/PaneTree.tsx:3: retired guarded pane frame",
                "apps/desktop/src/features/workspace/TerminalPane.tsx:1: retired guarded pane frame",
                "apps/desktop/src/features/workspace/PaneWithHandler.tsx:4: retired guarded pane frame",
            ])
            (workspace / "TerminalPane.tsx").unlink()
            with_handler.unlink()
            controls = [
                pane + '  className={cx("flex bg-terminal", split && !focused && "pane-dim")} />',
                original.replace("ring-prod", "focus-visible:ring-prod"),
                original.replace("guarded\n", "!guarded\n"),
                pane + '  className={guarded && "ring-inset ring-prod focus-visible:ring-2"} />',
                pane + '  className={styles} title={guarded ? "ring-2 ring-prod" : ""} />',
                '<button data-guarded={guarded} className={guarded && "ring-2 ring-prod"} />',
                pane + '  className="relative">{guarded && <span className="h-0.5 bg-prod" />}</section>',
                pane + '  className="relative"><button className={guarded && "ring-2 ring-prod"} /></section>',
                pane + '  renderIcon={() => <i className={guarded && "ring-2 ring-prod"} />} />',
            ]
            for source in controls:
                with self.subTest(source=source):
                    current.write_text(source, encoding="utf-8")
                    self.assertEqual(list(findings(root)), [])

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
            (app / "styles.css").touch()
            (app / "settings.ts").write_text('const previous = "ai.json";\n', encoding="utf-8")
            self.assertEqual(list(findings(root)), [])


if __name__ == "__main__":
    unittest.main()
