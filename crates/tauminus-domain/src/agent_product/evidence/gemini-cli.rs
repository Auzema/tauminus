// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Gemini CLI's adapter evidence (#1066). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 0.74.1 from PowerShell on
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
    product: AgentProduct::GeminiCli,
    presence: Some(Presence {
        one_shot: OneShot {
            // A positional query and `-i` stay interactive.
            source: "`gemini --help` on 0.74.1",
            flags: &[
                "-h",
                "--help",
                "-v",
                "--version",
                "-p",
                "--prompt",
                "-l",
                "--list-extensions",
                "--list-models",
                "--list-sessions",
                "--delete-session",
                "--acp",
                "--experimental-acp",
            ],
            commands: &[
                "mcp",
                "extensions",
                "extension",
                "skills",
                "skill",
                "hooks",
                "hook",
                "gemma",
                "models",
            ],
            values: &[],
            takes_value: &["-i", "--prompt-interactive"],
            switches: "",
            prompt: Prompt::Interactive,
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
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js",
                )],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(
                    0,
                    NODE,
                    r#"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js -m gemini-2.5-pro "explain this repo""#,
                )],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "gemini.cmd""#),
                    other(
                        1,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js",
                    ),
                ],
                Expect::Run(2),
            ),
            // Its script outside an npm install.
            case(
                Check::MissingVersion,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\src\gemini-cli\bundle\gemini.js",
                )],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Tools\gemini.exe", "")],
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
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js --help",
                )],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js --version",
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r#"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js -p "summarize""#,
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js mcp list",
                )],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js --acp",
                )],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js",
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js",
                    ),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            // It restarts Node below itself with more memory: still its run.
            case(
                Check::Helper,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js",
                    ),
                    other(
                        1,
                        NODE,
                        r"--max-old-space-size=16290 C:\Users\me\AppData\Roaming\npm\node_modules\@google\gemini-cli\bundle\gemini.js",
                    ),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"gemini C:\Users\me\notes\gemini.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@google/gemini-cli/bundle/gemini.js",
                )],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "0.74.1",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 484 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1066)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
