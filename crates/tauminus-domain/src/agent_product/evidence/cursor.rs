// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Cursor CLI's adapter evidence (#1067). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 2026.12.15-99da7c2 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const CURSOR_NODE: &str =
    r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\node.exe";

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
    product: AgentProduct::CursorCli,
    presence: Some(Presence {
        one_shot: OneShot {
            // `agent`, `ls` and `resume` reopen a chat.
            source: "`cursor-agent --help` on 2026.12.15-99da7c2",
            flags: &[
                "-h",
                "--help",
                "-v",
                "--version",
                "-p",
                "--print",
                "--list-models",
            ],
            commands: &[
                "login",
                "logout",
                "mcp",
                "plugin",
                "worker",
                "status",
                "whoami",
                "models",
                "team",
                "bedrock",
                "about",
                "update",
                "create-chat",
                "generate-rule",
                "rule",
                "help",
            ],
            values: &[],
            takes_value: &[],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        process: None,
        node: NodeRole::Agent,
        launchers: &[],
        retitles: false,
        cases: &[
            // Its launcher runs the release with the node.exe shipped beside it.
            case(
                Check::InteractiveEntry,
                &[other(
                    0,
                    CURSOR_NODE,
                    r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js",
                )],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(
                    0,
                    CURSOR_NODE,
                    r#"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js --model sonnet-4 "fix the build""#,
                )],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "cursor-agent.cmd""#),
                    other(
                        1,
                        CURSOR_NODE,
                        r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js",
                    ),
                ],
                Expect::Run(2),
            ),
            // Another script with the release's Node.
            case(
                Check::MissingVersion,
                &[other(0, CURSOR_NODE, r"C:\Users\me\src\cursor\index.js")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Tools\cursor-agent.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(0, NODE, r"C:\Users\me\app\server.js")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(
                    0,
                    CURSOR_NODE,
                    r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js --help",
                )],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(
                    0,
                    CURSOR_NODE,
                    r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js --version",
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    CURSOR_NODE,
                    r#"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js -p "summarize""#,
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    CURSOR_NODE,
                    r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js login",
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    CURSOR_NODE,
                    r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js mcp list",
                )],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(
                        0,
                        CURSOR_NODE,
                        r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js",
                    ),
                    other(0, PING, "-t 127.0.0.1"),
                ],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    other(
                        0,
                        CURSOR_NODE,
                        r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js",
                    ),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(
                    0,
                    FINDSTR,
                    r"cursor-agent C:\Users\me\notes\cursor.log",
                )],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(
                    0,
                    CURSOR_NODE,
                    r"C:\Users\me\AppData\Local\cursor-agent\versions\2026.12.15-99da7c2\index.js",
                )],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "2026.12.15-99da7c2",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 588 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1067)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
