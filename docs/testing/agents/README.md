# Agent CLI results

Each catalog product (#1056) has one evidence file here, named by its stable
id: `claude-code.toml`, `hermes.toml`. A run records one system and one CLI
version, with three outcomes kept apart:

- **Inventory**: the host check finds the install and ties it to the product
  by evidence beyond its command name, with no wrong version or source. A
  version or source it cannot read stays unknown, and the detail says so.
- **Manual presence**: an agent started by hand in a plain pane gets one
  correctly bound live row, which clears when it exits.
- **Activity**: Working, needs-input, idle, error and the other states, from a
  source the product's checks have proven.

Outcomes are `pass` (seen on a real install), `fixture` (covered only by
fixtures), `fail`, `blocked` or `unsupported`, each with its reason. Blocked
and unsupported never count as passing, and an activity source that has not
passed the shared checks leaves activity Unknown.

To add a run, edit only that product's file, then run

```
TAUMINUS_UPDATE_EVIDENCE=1 cargo test -p tauminus-agents --test evidence
```

which rewrites the table below. Without the variable the test fails when the
table and the files disagree.

<!-- results:begin (generated from the .toml files) -->
| Product | OS | Version | Source | Inventory | Manual presence | Activity |
|---|---|---|---|---|---|---|
| [Claude Code](claude-code.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 2.1.355 (Claude Code) | native installer, ~\\.local\\bin\\claude.exe | pass: confirmed by its version resource (Claude Code 2.1.355); source unknown, as ~\\.local\\bin is a shared folder | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | unsupported: no status report from start to Ctrl+C on Windows or Linux, only the query OSC 7501 ; ?, which the app does not answer; screen rules are not taken for observed runs (#1049); shown as Unknown |
| [Codex](codex.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | codex-cli 0.179.0 | npm @openai/codex | pass: confirmed by its npm entry point; version 0.179.0 and source npm from package.json; .cmd and .ps1 shims are one install | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | unsupported: no status report from start to Ctrl+C on Windows or Linux, only titles and colour queries; screen rules are not taken for observed runs (#1049); shown as Unknown |
| [Hermes Agent](hermes.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | Hermes Agent v1.0.8 (2026.9.24) | install.ps1 from hermesagent.com, %LOCALAPPDATA%\\hermes | pass: confirmed by its own folder (bin\\hermes.exe); version and source unknown: the launcher has no version resource | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Pi](pi.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 1.11.0 | npm @earendil-works/pi-coding-agent | pass: confirmed by its npm entry point; version 1.11.0 and source npm | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Oh My Pi](omp.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | omp/19.8.9 | install.ps1 from omp.sh, %LOCALAPPDATA%\\omp\\omp.exe | pass: confirmed by its own folder; version and source unknown: its version resource names omp, not Oh My Pi | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [OpenCode](opencode.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | opencode v2.6.7 | npm @opencode/cli | pass: confirmed by its npm entry point (bin\\opencode.exe); version 2.6.7 and source npm | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Gemini CLI](gemini-cli.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 0.74.1 | npm @google/gemini-cli | pass: confirmed by its npm entry point; version 0.74.1 and source npm | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Cursor CLI](cursor.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 2026.12.15-99da7c2 | install.ps1 from cursor.com, %LOCALAPPDATA%\\cursor-agent | pass: Cursor CLI, one install with cursor-agent and agent (.cmd and .ps1 each) by the launchers in its installer's own folder; source vendor installer; version unknown: the launchers pick a release at run time, which the check does not follow | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [GitHub Copilot CLI](copilot-cli.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | GitHub Copilot CLI 1.0.129 | npm @github/copilot | pass: confirmed by its npm entry point; version 1.0.129 and source npm | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Qwen Code](qwen-code.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 0.31.0 | npm @qwen-code/qwen-code | pass: confirmed by its npm entry point; version 0.31.0 and source npm | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Kiro CLI](kiro-cli.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | kiro-cli 3.13.0 | MSI from cli.kiro.dev, %LOCALAPPDATA%\\Kiro-Cli | pass: confirmed by its version resource (Kiro CLI 3.13.0); source unknown, as the MSI is not a WinGet package | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Goose](goose.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 1.64.0 | WinGet AgenticAIFoundation.gooseCLI | pass: confirmed by its WinGet package folder, source WinGet; version unknown, as the folder names none. The release's download_cli.ps1 link returned 404 | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Aider](aider.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | aider 0.86.2 | aider-install (uv tool), ~\\.local\\bin\\aider.exe | pass: Aider, through the uv tool environment uv's trampoline names (uv\\tools\\aider-chat); source PyPI aider-chat; version unknown | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Amp](amp.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 0.0.1797955246-g1cf822 | install.ps1 from ampcode.com, ~\\.amp\\bin\\amp.exe | pass: confirmed by its own folder; version and source unknown: the binary's version resource is Bun's | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Cline](cline.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 3.0.77 | npm cline | pass: confirmed by its npm entry point; version 3.0.77 and source npm | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Kilo CLI](kilo.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 7.10.0 | npm @kilocode/cli | pass: confirmed by its npm entry point for both kilo and kilocode; version 7.10.0 and source npm | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Crush](crush.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | crush version v1.1.0 | npm @charmland/crush | pass: confirmed by its npm entry point; version 1.1.0 and source npm | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
| [Auggie](auggie.toml) | Windows 11 Pro 10.0.26300 (2026-12-23) | 1.3.1 | npm @augmentcode/auggie | pass: confirmed by its npm entry point; version 1.3.1 and source npm. Its vendor does not support Windows, and the row says so | blocked: needs the passive observer (#1046) and its catalog wiring (#1050), not merged | blocked: no activity source has passed the shared checks yet (#1047, #1050); shown as Unknown |
<!-- results:end -->
