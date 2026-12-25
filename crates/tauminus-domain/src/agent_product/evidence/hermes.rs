// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Hermes Agent's adapter evidence (#1062). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 1.0.8 (2026.9.24, stable) from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const HERMES: &str = r"C:\Users\me\AppData\Local\hermes\bin\hermes.exe";
const PYTHON: &str =
    r"C:\Users\me\AppData\Local\hermes\tools\python-3.14.9+20261021-win32-x64\python.exe";

const fn other(parent: usize, image: &'static str, arguments: &'static str) -> Proc {
    Proc {
        parent,
        image,
        arguments,
        signed: false,
    }
}

const fn case(check: Check, processes: &'static [Proc], expect: Expect) -> Case {
    Case {
        check,
        fixture: Fixture::Tree { processes, expect },
    }
}

pub(super) static EVIDENCE: Evidence = Evidence {
    product: AgentProduct::HermesAgent,
    presence: Some(Presence {
        one_shot: OneShot {
            // `-p` is its profile. `chat -q` on a terminal seeds the interactive
            // session; only `--oneshot`, `-z` and `-Q` answer and exit.
            source: "`hermes --help` and `hermes chat --help` on 1.0.8",
            flags: &[
                "-h",
                "--help",
                "--version",
                "-V",
                "-z",
                "--oneshot",
                "-Q",
                "--quiet",
                // Its launcher's own: another module, as `hermes-agent` runs.
                "--run-module",
            ],
            commands: &[
                "model",
                "moa",
                "fallback",
                "worktree",
                "browser",
                "secrets",
                "egress",
                "migrate",
                "codex-runtime",
                "gateway",
                "proxy",
                "lsp",
                "setup",
                "whatsapp",
                "whatsapp-cloud",
                "slack",
                "send",
                "logout",
                "auth",
                "status",
                "pause",
                "resume",
                "cron",
                "webhook",
                "peer",
                "portal",
                "kanban",
                "project",
                "hooks",
                "doctor",
                "verify",
                "security",
                "approvals",
                "dump",
                "debug",
                "backup",
                "checkpoints",
                "import",
                "cloud",
                "config",
                "skin",
                "pairing",
                "skills",
                "bundles",
                "machines",
                "plugins",
                "curator",
                "pets",
                "clipboard",
                "journey",
                "learning",
                "memory-graph",
                "memory",
                "tools",
                "computer-use",
                "mcp",
                "connectors",
                "connector-transfer",
                "sessions",
                "insights",
                "usage",
                "monitoring",
                "vault",
                "update",
                "uninstall",
                "acp",
                "profile",
                "completion",
                "dashboard",
                "serve",
                "webapp",
                "desktop",
                "gui",
                "logs",
                "prompt-size",
            ],
            values: &[],
            takes_value: &[
                "-p",
                "--profile",
                "--usage-file",
                "--cpu-profile",
                "-m",
                "--model",
                "--provider",
                "--reasoning",
                "-t",
                "--toolsets",
                "-r",
                "--resume",
                "--in",
                "-c",
                "--continue",
                "-s",
                "--skills",
            ],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        // `~/.local/bin/hermes` execs the installer's Python with its launcher
        // inline; `hermes-acp`'s ends in another import (seen with 1.1.1 on
        // Linux).
        process: Some(ProcessEvidence::PythonInline {
            interpreter: ".hermes/tools/{release}/bin/{release}",
            line: "from hermes_cli.main import main",
        }),
        node: NodeRole::None,
        launchers: &[],
        retitles: false,
        cases: &[
            // The installer's launcher stays the parent of its Python: the run.
            case(
                Check::InteractiveEntry,
                &[other(0, HERMES, "")],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(0, HERMES, r#"chat -q "fix the build""#)],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[other(0, CMD, r#"/d /s /c "hermes""#), other(1, HERMES, "")],
                Expect::Run(2),
            ),
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\hermes\hermes.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\scoop\shims\hermes.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(0, PYTHON, "-m http.server")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, HERMES, "--help")],
                Expect::Other,
            ),
            case(Check::HelpVersion, &[other(0, HERMES, "-V")], Expect::Other),
            case(
                Check::LongOneShot,
                &[other(0, HERMES, "gateway")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, HERMES, r#"chat -q "status" --oneshot"#)],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, HERMES, "cron list")],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[other(0, HERMES, ""), other(0, PING, "-t 127.0.0.1")],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    other(0, HERMES, ""),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            // Its own Python below the launcher is part of the run.
            case(
                Check::Helper,
                &[
                    other(0, HERMES, ""),
                    other(
                        1,
                        PYTHON,
                        r#"-I "C:\Users\me\AppData\Local\hermes\bin\hermes.exe""#,
                    ),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"hermes C:\Users\me\notes\hermes.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(0, HERMES, "")],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[
        Outcome {
            os: Platform::Windows,
            os_version: "11 Pro 10.0.26300",
            version: "1.0.8 (2026.9.24, stable)",
            inventory: Verdict::Native("found by the app's host scan (#1099)"),
            presence: Verdict::Native(
                "found in real PowerShell panes on ConPTY in 491 ms, and after a delayed start; never for --help; exit seen on Ctrl+C and Ctrl+C twice (#1062)",
            ),
            activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
        },
        Outcome {
            os: Platform::Linux,
            os_version: "Ubuntu 24.04 on WSL2",
            version: "1.1.1",
            inventory: Verdict::Unsupported(
                "found by name only: ~/.local/bin/hermes is a shell script",
            ),
            presence: Verdict::Native(
                "found in 20 of 20 starts in real bash panes, 10 of them delayed; typed starts p50 4857 ms; never for --help or --version; exit seen each time (#1130)",
            ),
            activity: Verdict::Blocked(
                "no status report with no prompt sent; prompts need an account (#1130)",
            ),
        },
    ],
};
