// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Pi's adapter evidence (#1063). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 1.11.0 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";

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
    product: AgentProduct::Pi,
    presence: Some(Presence {
        one_shot: OneShot {
            // A positional message seeds the interactive session.
            source: "`pi --help` on 1.11.0",
            flags: &[
                "-h",
                "--help",
                "-v",
                "--version",
                "-p",
                "--print",
                "--export",
                "--list-models",
            ],
            commands: &[
                "install",
                "remove",
                "uninstall",
                "update",
                "list",
                "config",
                "auth",
                "mcp",
            ],
            values: &[("--mode", &["json", "rpc"])],
            takes_value: &[],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        process: None,
        node: NodeRole::Agent,
        launchers: &[],
        retitles: true,
        cases: &[
            case(
                Check::InteractiveEntry,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js",
                )],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(
                    0,
                    NODE,
                    r#"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js --model sonnet:high "List all .ts files""#,
                )],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "pi.cmd""#),
                    other(
                        1,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js",
                    ),
                ],
                Expect::Run(2),
            ),
            // Its script outside an npm install.
            case(
                Check::MissingVersion,
                &[other(0, NODE, r"C:\Users\me\src\pi\dist\cli.js")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Tools\pi.exe", "")],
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
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js --help",
                )],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js --version",
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r#"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js -p "summarize""#,
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js --mode rpc",
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js install npm:pi-tools",
                )],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js",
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
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js",
                    ),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"pi C:\Users\me\notes\pi.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js",
                )],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "1.11.0",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 507 ms, and after a delayed start; never for --help; exit seen on Ctrl+C twice (#1063)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
