// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Crush's adapter evidence (#1076). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 1.1.0 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const CRUSH: &str = r"C:\Users\me\AppData\Roaming\npm\node_modules\@charmland\crush\bin\crush.exe";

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
    product: AgentProduct::Crush,
    presence: Some(Presence {
        one_shot: OneShot {
            // `--prompt` replaces a built-in prompt; it still opens the session.
            source: "`crush --help` on 1.1.0",
            flags: &["-h", "--help", "-v", "--version"],
            commands: &[
                "completion",
                "dirs",
                "help",
                "login",
                "logout",
                "logs",
                "models",
                "plugin",
                "projects",
                "run",
                "server",
                "session",
                "stats",
                "update-providers",
                "usage",
            ],
            values: &[],
            takes_value: &["--prompt"],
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, ""),
                ],
                Expect::Run(2),
            ),
            case(
                Check::InteractiveEntry,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, "--continue"),
                ],
                Expect::Run(2),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "crush.cmd""#),
                    other(
                        1,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(2, CRUSH, ""),
                ],
                Expect::Run(3),
            ),
            // Before its script starts the binary, nothing is a run.
            case(
                Check::WrapperChild,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                )],
                Expect::Other,
            ),
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\crush\crush.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\go\bin\crush.exe", "")],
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, "--help"),
                ],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, "--version"),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, r#"run "fix the build""#),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, "server"),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, "logs"),
                ],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, ""),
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, ""),
                    other(2, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(2),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"crush C:\Users\me\notes\crush.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@charmland/crush/run-crush.js",
                    ),
                    other(1, CRUSH, ""),
                ],
                Expect::RunThenIdle(2),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "1.1.0",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 626 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1076)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
