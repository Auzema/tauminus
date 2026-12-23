# Agent CLI results

Generated from `crates/tauminus-domain/src/agent_product/evidence/`, one
file per product (#1061). Do not edit: change the product's file and run
`cargo xtask bindings`.

Inventory is a host scan finding the install. Presence is a run observed
in a pane, checked by hand. Activity is status beyond the process
(ADR 0037). Route is how a run shows: observed by a verified adapter, a
badge from the legacy foreground key, or nothing.

| Product | Route | OS | Version | Inventory | Presence | Activity |
| --- | --- | --- | --- | --- | --- | --- |
| Claude Code | observed | Windows 11 Pro 10.0.26300 | 2.1.355 | native pass: found by the app's host scan (#1099) | native pass: found in real PowerShell panes on ConPTY: at the prompt, through cmd and after a delayed start; never for --help, --version or mcp serve; exit seen on Ctrl+C (#1114) | blocked: activity evidence is #1049's; Unknown until then |
| Codex | observed | Windows 11 Pro 10.0.26300 | 0.179.0 | native pass: found by the app's host scan (#1099) | native pass: found in real PowerShell panes on ConPTY through codex.cmd; never for --help, --version or app-server; exit seen on Ctrl+C (#1114) | blocked: activity evidence is #1049's; Unknown until then |
| Hermes Agent | badge | Windows 11 Pro 10.0.26300 | 1.0.8 (2026.9.24, stable) | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet: its foreground key shows a badge, never a run | blocked: activity evidence is #1049's; Unknown until then |
| Pi | badge | Windows 11 Pro 10.0.26300 | 1.11.0 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet: its foreground key shows a badge, never a run | blocked: activity evidence is #1049's; Unknown until then |
| Oh My Pi | badge | Windows 11 Pro 10.0.26300 | 19.8.9 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet: its foreground key shows a badge, never a run | blocked: activity evidence is #1049's; Unknown until then |
| OpenCode | badge | Windows 11 Pro 10.0.26300 | 2.6.7 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet: its foreground key shows a badge, never a run | blocked: activity evidence is #1049's; Unknown until then |
| Gemini CLI | badge | Windows 11 Pro 10.0.26300 | 0.74.1 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet: its foreground key shows a badge, never a run | blocked: activity evidence is #1049's; Unknown until then |
| Cursor CLI | badge | Windows 11 Pro 10.0.26300 | 2026.12.15-99da7c2 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet: its foreground key shows a badge, never a run | blocked: activity evidence is #1049's; Unknown until then |
| GitHub Copilot CLI | none | Windows 11 Pro 10.0.26300 | 1.0.129 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Qwen Code | none | Windows 11 Pro 10.0.26300 | 0.31.0 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Kiro CLI | none | Windows 11 Pro 10.0.26300 | 3.13.0 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Goose | none | Windows 11 Pro 10.0.26300 | 1.64.0 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Aider | none | Windows 11 Pro 10.0.26300 | 0.86.2 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Amp | none | Windows 11 Pro 10.0.26300 | 0.0.1797955246-g1cf822 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Cline | none | Windows 11 Pro 10.0.26300 | 3.0.77 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Kilo CLI | none | Windows 11 Pro 10.0.26300 | 7.10.0 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Crush | none | Windows 11 Pro 10.0.26300 | 1.1.0 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
| Auggie | none | Windows 11 Pro 10.0.26300 | 1.3.1 | native pass: found by the app's host scan (#1099) | unsupported: no verified adapter yet and no foreground key: nothing shows | blocked: activity evidence is #1049's; Unknown until then |
