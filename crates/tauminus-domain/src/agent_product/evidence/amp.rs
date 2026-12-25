// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Amp's adapter evidence (#1073). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 0.0.1797955246-g1cf822 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const AMP: &str = r"C:\Users\me\.amp\bin\amp.exe";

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
    product: AgentProduct::Amp,
    presence: Some(Presence {
        one_shot: OneShot {
            // `-m` is its mode. `last` and `threads continue` reopen a thread;
            // execute mode when stdout is redirected is not visible here.
            source: "`amp --help` and `amp -h` on 0.0.1797955246-g1cf822",
            flags: &[
                "-h",
                "--help",
                "-V",
                "--version",
                "-v",
                "-x",
                "--execute",
                "-ox",
                "--orb-execute",
                "--no-tui",
            ],
            commands: &[
                "version",
                "logout",
                "account",
                "login",
                "orb",
                "portal",
                "net",
                "profile",
                "runner",
                "clone",
                "git-setup",
                "files",
                "top",
                "report-bug",
                "report",
                "diagnostics",
                "tools",
                "tool",
                "plugins",
                "plugin",
                "skill",
                "skills",
                "permissions",
                "permission",
                "mcp",
                "config",
                "domains",
                "projects",
                "spaces",
                "space",
                "boxes",
                "oauth-clients",
                "secrets",
                "usage",
                "models",
                "update",
                "up",
                "completions",
            ],
            values: &[],
            takes_value: &[],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        process: None,
        node: NodeRole::None,
        launchers: &[],
        retitles: false,
        cases: &[
            case(
                Check::InteractiveEntry,
                &[other(0, AMP, "")],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(0, AMP, "--mode smart")],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[other(0, CMD, r#"/d /s /c "amp""#), other(1, AMP, "")],
                Expect::Run(2),
            ),
            // Its version resource is Bun's: only its folder names it.
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\amp\amp.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\.cargo\bin\amp.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(
                    0,
                    r"C:\Users\me\.bun\bin\bun.exe",
                    r"C:\Users\me\app\server.ts",
                )],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, AMP, "--help")],
                Expect::Other,
            ),
            case(Check::HelpVersion, &[other(0, AMP, "-V")], Expect::Other),
            case(
                Check::LongOneShot,
                &[other(0, AMP, r#"-x "fix the build""#)],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, AMP, "--no-tui")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, AMP, "mcp list")],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[other(0, AMP, ""), other(0, PING, "-t 127.0.0.1")],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    other(0, AMP, ""),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"amp C:\Users\me\notes\amp.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(0, AMP, "")],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "0.0.1797955246-g1cf822",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY in 373 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1073)",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
