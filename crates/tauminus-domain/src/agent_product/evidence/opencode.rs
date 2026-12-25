// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// OpenCode's adapter evidence (#1065). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 2.6.7 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const OPENCODE: &str =
    r"C:\Users\me\AppData\Roaming\npm\node_modules\@opencode\cli\bin\opencode.exe";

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
    product: AgentProduct::OpenCode,
    presence: Some(Presence {
        one_shot: OneShot {
            // A first argument may be a project folder. `mini` opens a session.
            source: "`opencode --help` on 2.6.7",
            flags: &["-h", "--help", "-v", "--version", "--completions"],
            commands: &[
                "upgrade",
                "update",
                "uninstall",
                "acp",
                "api",
                "debug",
                "auth",
                "mcp",
                "plugin",
                "models",
                "stats",
                "session",
                "service",
                "reload",
                "machine",
                "pair",
                "serve",
                "run",
            ],
            values: &[],
            takes_value: &[
                "--server",
                "-s",
                "--session",
                "-p",
                "--prompt",
                "--log-level",
            ],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        process: None,
        node: NodeRole::Launcher,
        launchers: &[],
        retitles: false,
        cases: &[
            // npm's `opencode.ps1` runs the binary itself.
            case(
                Check::InteractiveEntry,
                &[other(0, OPENCODE, "")],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(0, OPENCODE, r"C:\Users\me\src\app")],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "opencode.cmd""#),
                    other(1, OPENCODE, ""),
                ],
                Expect::Run(2),
            ),
            // The `opencode-ai` package's script starts its binary.
            case(
                Check::WrapperChild,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/opencode-ai/bin/opencode",
                    ),
                    other(
                        1,
                        r"C:\Users\me\AppData\Roaming\npm\node_modules\opencode-ai\bin\opencode.exe",
                        "",
                    ),
                ],
                Expect::Run(2),
            ),
            // Before the script starts it, nothing is a run.
            case(
                Check::WrapperChild,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/opencode-ai/bin/opencode",
                )],
                Expect::Other,
            ),
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\opencode\opencode.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\bin\opencode.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(0, NODE, r"C:\Users\me\app\server.js")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, OPENCODE, "--help")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, OPENCODE, "--version")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, OPENCODE, "serve --port 4096")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, OPENCODE, r#"run "fix the build""#)],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, OPENCODE, "auth login")],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[other(0, OPENCODE, ""), other(0, PING, "-t 127.0.0.1")],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    other(0, OPENCODE, ""),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            // The server it starts for itself is part of the run.
            case(
                Check::Helper,
                &[
                    other(0, OPENCODE, ""),
                    other(1, OPENCODE, "serve --service"),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(
                    0,
                    FINDSTR,
                    r"opencode C:\Users\me\notes\opencode.log",
                )],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(0, OPENCODE, "")],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "2.6.7",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 485 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1065)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
