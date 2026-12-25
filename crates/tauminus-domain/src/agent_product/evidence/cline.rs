// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Cline's adapter evidence (#1074). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 3.0.77 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const CLINE: &str = r"C:\Users\me\AppData\Roaming\npm\node_modules\cline\node_modules\@cline\cli-windows-x64\bin\cline.exe";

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
    product: AgentProduct::Cline,
    presence: Some(Presence {
        one_shot: OneShot {
            // `-p` is plan mode and `-v` verbose. A positional prompt runs in
            // yolo mode without the TUI, which only `-i` (`--tui`) opens
            // (`cline --help` on 3.0.77). Only a first argument is read as
            // the prompt: after flags, some of which take values, a prompt
            // cannot be told from a value, and reads as interactive.
            source: "`cline --help` on 3.0.77",
            flags: &[
                "-h",
                "--help",
                "-V",
                "--version",
                "--update",
                "--kanban",
                "--acp",
            ],
            commands: &[
                "auth", "config", "plugin", "skill", "connect", "mcp", "doctor", "history", "h",
                "hook", "schedule", "hub", "update", "version", "kanban",
            ],
            values: &[],
            takes_value: &[],
            switches: "",
            prompt: Prompt::OneShotUnless(&["-i", "--tui"]),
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, ""),
                ],
                Expect::Run(2),
            ),
            case(
                Check::InteractiveEntry,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, "--tui"),
                ],
                Expect::Run(2),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "cline.cmd""#),
                    other(
                        1,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(2, CLINE, ""),
                ],
                Expect::Run(3),
            ),
            // Before its script starts the binary, nothing is a run.
            case(
                Check::WrapperChild,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                )],
                Expect::Other,
            ),
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\cline\cline.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\bin\cline.exe", "")],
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, "--help"),
                ],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, "--version"),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, "auth"),
                ],
                Expect::Other,
            ),
            // A positional prompt runs once without the TUI; with `-i` it
            // opens the session.
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, r#""summarize the diff""#),
                ],
                Expect::Other,
            ),
            case(
                Check::InteractiveEntry,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, r#"-i "summarize the diff""#),
                ],
                Expect::Run(2),
            ),
            case(
                Check::InteractiveEntry,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, r#""summarize the diff" --tui"#),
                ],
                Expect::Run(2),
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, "mcp list"),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, "--acp"),
                ],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, ""),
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, ""),
                    other(2, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(2),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"cline C:\Users\me\notes\cline.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/cline/bin/cline",
                    ),
                    other(1, CLINE, ""),
                ],
                Expect::RunThenIdle(2),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "3.0.77",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 622 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1074)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
