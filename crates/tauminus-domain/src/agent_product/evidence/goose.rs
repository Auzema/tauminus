// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Goose's adapter evidence (#1071). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 1.64.0 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const GOOSE: &str = r"C:\Users\me\AppData\Local\Microsoft\WinGet\Packages\AgenticAIFoundation.gooseCLI_Microsoft.Winget.Source_8wekyb3d8bbwe\goose-package\goose.exe";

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
    product: AgentProduct::Goose,
    presence: Some(Presence {
        one_shot: OneShot {
            // `session` (`s`) opens the session; so does no command. `term`
            // prints its shell setup or session info, or runs one prompt
            // (`goose term --help` on 1.64.0).
            source: "`goose --help` on 1.64.0",
            flags: &["-h", "--help", "-V", "--version"],
            commands: &[
                "configure",
                "term",
                "info",
                "doctor",
                "mcp",
                "acp",
                "serve",
                "run",
                "recipe",
                "skills",
                "plugin",
                "schedule",
                "sched",
                "gateway",
                "gw",
                "update",
                "local-models",
                "lm",
                "completion",
                "help",
            ],
            values: &[],
            prompt: Prompt::Interactive,
        },
        signer: None,
        node: NodeRole::None,
        launchers: &[],
        retitles: false,
        cases: &[
            case(
                Check::InteractiveEntry,
                &[other(0, GOOSE, "")],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(0, GOOSE, "session --resume")],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[other(0, CMD, r#"/d /s /c "goose""#), other(1, GOOSE, "")],
                Expect::Run(2),
            ),
            // It carries no version resource: only its folder names it.
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\goose\goose.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\go\bin\goose.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(
                    0,
                    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                    r"-File C:\Users\me\goose.ps1",
                )],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, GOOSE, "--help")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, GOOSE, "--version")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, GOOSE, r#"run -t "fix the build""#)],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, GOOSE, "mcp developer")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, GOOSE, "serve")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, GOOSE, r#"term run "list files""#)],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[other(0, GOOSE, ""), other(0, PING, "-t 127.0.0.1")],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    other(0, GOOSE, ""),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"goose C:\Users\me\notes\goose.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(0, GOOSE, "")],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "1.64.0",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 380 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1071)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
