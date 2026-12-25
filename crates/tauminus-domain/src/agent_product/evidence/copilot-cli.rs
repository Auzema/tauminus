// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// GitHub Copilot CLI's adapter evidence (#1068). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 1.0.129 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const COPILOT: &str = r"C:\Users\me\AppData\Roaming\npm\node_modules\@github\copilot\node_modules\@github\copilot-win32-x64\copilot.exe";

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
    product: AgentProduct::CopilotCli,
    presence: Some(Presence {
        one_shot: OneShot {
            // `-i` and `--connect` stay interactive.
            source: "`copilot --help` on 1.0.129",
            flags: &["-h", "--help", "-v", "--version", "-p", "--prompt", "--acp"],
            commands: &[
                "app",
                "login",
                "help",
                "init",
                "config",
                "update",
                "version",
                "workflow",
                "sessions",
                "memories",
                "plugin",
                "mcp",
                "skill",
                "instruction",
                "lsp",
                "sandbox",
                "completion",
            ],
            values: &[],
            takes_value: &["-i", "--interactive"],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        process: None,
        node: NodeRole::Launcher,
        launchers: &[],
        retitles: false,
        cases: &[
            case(
                Check::InteractiveEntry,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, ""),
                ],
                Expect::Run(2),
            ),
            case(
                Check::InteractiveEntry,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, "--model gpt-5"),
                ],
                Expect::Run(2),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "copilot.cmd""#),
                    other(
                        1,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(2, COPILOT, ""),
                ],
                Expect::Run(3),
            ),
            // Before the loader starts the binary, nothing is a run.
            case(
                Check::WrapperChild,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                )],
                Expect::Other,
            ),
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\copilot\copilot.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\bin\copilot.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(0, NODE, r"C:\Users\me\app\server.js")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, "--help"),
                ],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, "--version"),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, r#"-p "summarize""#),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, "login"),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, "--acp"),
                ],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, ""),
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, ""),
                    other(2, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(2),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"copilot C:\Users\me\notes\copilot.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@github/copilot/npm-loader.js",
                    ),
                    other(1, COPILOT, ""),
                ],
                Expect::RunThenIdle(2),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "1.0.129",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 604 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1068)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
