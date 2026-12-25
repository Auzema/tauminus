// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Kilo CLI's adapter evidence (#1075). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 7.10.0 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const KILO: &str = r"C:\Users\me\AppData\Roaming\npm\node_modules\@kilocode\cli\node_modules\@kilocode\cli-windows-x64\bin\kilo.exe";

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
    product: AgentProduct::Kilo,
    presence: Some(Presence {
        one_shot: OneShot {
            // `--prompt` and `--mini` still open the session, and `attach`
            // opens it on a running kilo server (run on 7.11.3 on Linux).
            source: "`kilo --help` on 7.10.0",
            flags: &["-h", "--help", "-v", "--version"],
            commands: &[
                "completion",
                "acp",
                "mcp",
                "run",
                "debug",
                "auth",
                "providers",
                "agent",
                "upgrade",
                "uninstall",
                "serve",
                "models",
                "stats",
                "export",
                "import",
                "github",
                "session",
                "plugin",
                "plug",
                "db",
                "account",
                "console",
                "roll-call",
                "profile",
                "auto",
                "daemon",
                "config",
                "worktree",
                "help",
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, ""),
                ],
                Expect::Run(2),
            ),
            case(
                Check::InteractiveEntry,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, r#"--prompt "fix the build""#),
                ],
                Expect::Run(2),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "kilo.cmd""#),
                    other(
                        1,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(2, KILO, ""),
                ],
                Expect::Run(3),
            ),
            // Before its script starts the binary, nothing is a run.
            case(
                Check::WrapperChild,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                )],
                Expect::Other,
            ),
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\kilo\kilo.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\bin\kilo.exe", "")],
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, "--help"),
                ],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, "--version"),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, r#"run "fix the build""#),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, "serve"),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, "auth login"),
                ],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, ""),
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
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, ""),
                    other(2, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(2),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"kilo C:\Users\me\notes\kilo.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[
                    other(
                        0,
                        NODE,
                        r"C:\Users\me\AppData\Roaming\npm/node_modules/@kilocode/cli/bin/kilo",
                    ),
                    other(1, KILO, ""),
                ],
                Expect::RunThenIdle(2),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "7.10.0",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 607 ms, and after a delayed start; never for --help; exit seen on Ctrl+C twice (#1075)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
