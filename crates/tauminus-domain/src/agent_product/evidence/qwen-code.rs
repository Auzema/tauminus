// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Qwen Code's adapter evidence (#1069). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 0.31.0 from PowerShell on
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
    product: AgentProduct::QwenCode,
    presence: Some(Presence {
        one_shot: OneShot {
            // "Positional prompt. Defaults to one-shot; use -i/--prompt-interactive
            // for interactive."
            source: "`qwen --help` on 0.31.0",
            flags: &[
                "-h",
                "--help",
                "-v",
                "--version",
                "-p",
                "--prompt",
                "-l",
                "--list-extensions",
                "--acp",
            ],
            commands: &[
                "agents",
                "autofix-pr",
                "auth",
                "batch",
                "board",
                "channel",
                "extensions",
                "hooks",
                "mcp",
                "memory",
                "review",
                "sandbox",
                "serve",
                "daemon",
                "sessions",
                "update",
            ],
            values: &[],
            takes_value: &["-i", "--prompt-interactive"],
            switches: "",
            prompt: Prompt::OneShotUnless(&["-i", "--prompt-interactive"]),
        },
        signer: None,
        process: None,
        node: NodeRole::Agent,
        launchers: &[],
        retitles: false,
        cases: &[
            case(
                Check::InteractiveEntry,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js",
                )],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(
                    0,
                    NODE,
                    r#"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js -i "explain this repo""#,
                )],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "qwen.cmd""#),
                    other(
                        1,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js",
                    ),
                ],
                Expect::Run(2),
            ),
            // Its script outside an npm install.
            case(
                Check::MissingVersion,
                &[other(0, NODE, r"C:\Users\me\src\qwen-code\cli-entry.js")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Tools\qwen.exe", "")],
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
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js --help",
                )],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js --version",
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r#"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js "summarize the diff""#,
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js serve",
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r#"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js -p "summarize""#,
                )],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js",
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js",
                    ),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            // Its entry script runs its CLI below itself: still its run.
            case(
                Check::Helper,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js",
                    ),
                    other(
                        1,
                        NODE,
                        r"--expose-gc C:\Users\me\AppData\Roaming\npm\node_modules\@qwen-code\qwen-code\cli.js",
                    ),
                    other(
                        2,
                        NODE,
                        r"--expose-gc C:\Users\me\AppData\Roaming\npm\node_modules\@qwen-code\qwen-code\cli.js",
                    ),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"qwen C:\Users\me\notes\qwen.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@qwen-code/qwen-code/cli-entry.js",
                )],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "0.31.0",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 499 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1069)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
