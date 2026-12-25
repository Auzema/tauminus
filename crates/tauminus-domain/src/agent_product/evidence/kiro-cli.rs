// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Kiro CLI's adapter evidence (#1070). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 3.13.0 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const KIRO: &str = r"C:\Users\me\AppData\Local\Kiro-Cli\kiro-cli.exe";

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
    product: AgentProduct::KiroCli,
    presence: Some(Presence {
        one_shot: OneShot {
            // `-v` is verbose. `chat` and its resume flags open the session.
            // `crew` launches Kiro Crew, another program, installing it
            // first if it is missing (`kiro-cli crew --help` on 3.13.0).
            source: "`kiro-cli --help` on 3.13.0",
            flags: &["-h", "--help", "-V", "--version"],
            commands: &[
                "agent",
                "login",
                "logout",
                "whoami",
                "profile",
                "settings",
                "diagnostic",
                "crew",
                "issue",
                "mcp",
                "powers",
                "update",
                "help",
            ],
            values: &[],
            takes_value: &[],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        // Its store (seen with 3.14.0 on Linux).
        process: Some(ProcessEvidence::OpenFile {
            image: "kiro-cli",
            file: "kiro-cli/data.sqlite3",
        }),
        node: NodeRole::None,
        launchers: &[],
        retitles: false,
        cases: &[
            case(
                Check::InteractiveEntry,
                &[other(0, KIRO, "")],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(0, KIRO, "chat --resume")],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[other(0, CMD, r#"/d /s /c "kiro-cli""#), other(1, KIRO, "")],
                Expect::Run(2),
            ),
            // Its version resource is not checked: only its folder.
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\kiro\kiro-cli.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\bin\kiro-cli.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(
                    0,
                    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                    r"-File C:\Users\me\kiro.ps1",
                )],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, KIRO, "--help")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, KIRO, "--version")],
                Expect::Other,
            ),
            case(Check::LongOneShot, &[other(0, KIRO, "crew")], Expect::Other),
            case(
                Check::LongOneShot,
                &[other(0, KIRO, "mcp list")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, KIRO, "login")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, KIRO, "whoami")],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[other(0, KIRO, ""), other(0, PING, "-t 127.0.0.1")],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    other(0, KIRO, ""),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"kiro-cli C:\Users\me\notes\kiro.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(0, KIRO, "")],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[
        Outcome {
            os: Platform::Windows,
            os_version: "11 Pro 10.0.26300",
            version: "3.13.0",
            inventory: Verdict::Native("found by the app's host scan (#1099)"),
            presence: Verdict::Native(
                "found in real PowerShell panes on ConPTY in 388 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1070)",
            ),
            activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
        },
        Outcome {
            os: Platform::Linux,
            os_version: "Ubuntu 24.04 on WSL2",
            version: "3.14.0",
            inventory: Verdict::Unsupported("found by name only: a plain binary in ~/.local/bin"),
            presence: Verdict::Blocked(
                "named in 20 of 20 starts, but its sign-in question gives the badge only; a row needs an account (#1130)",
            ),
            activity: Verdict::Blocked(
                "no status report with no prompt sent; prompts need an account (#1130)",
            ),
        },
    ],
};
