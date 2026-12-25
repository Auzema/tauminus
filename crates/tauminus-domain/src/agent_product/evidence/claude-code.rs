// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Claude Code's adapter evidence (#1061). Sanitized paths: `me` is any user.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
/// The native installer's copy: no catalog path, so its signature decides.
const CLAUDE: &str = r"C:\Users\me\.local\bin\claude.exe";
const CLAUDE_JS: &str =
    r#""C:\Users\me\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js""#;

const fn run(parent: usize, arguments: &'static str) -> Proc {
    Proc {
        parent,
        image: CLAUDE,
        arguments,
        signed: true,
    }
}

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
    product: AgentProduct::ClaudeCode,
    presence: Some(Presence {
        one_shot: OneShot {
            source: "`claude --help` on 2.1.355",
            flags: &[
                "-p",
                "--print",
                "-v",
                "--version",
                "-h",
                "--help",
                "--bg",
                "--background",
            ],
            commands: &[
                "accept-program",
                "auth",
                "auto-mode",
                "doctor",
                "gateway",
                "import",
                "install",
                "logs",
                "mcp",
                "plugin",
                "plugins",
                "purge",
                "respawn",
                "rm",
                "setup-token",
                "stop",
                "kill",
                "ultrareview",
                "update",
                "upgrade",
            ],
            values: &[],
            takes_value: &[
                "--add-dir",
                "--agent",
                "--agents",
                "--allowedTools",
                "--allowed-tools",
                "--append-system-prompt",
                "--append-system-prompt-file",
                "--autocompact",
                "--betas",
                "--cloud",
                "-d",
                "--debug",
                "--debug-file",
                "--disallowedTools",
                "--disallowed-tools",
                "--effort",
                "--environment",
                "--fallback-model",
                "--file",
                "--from-pr",
                "--input-format",
                "--json-schema",
                "--max-budget-usd",
                "--mcp-config",
                "--model",
                "-n",
                "--name",
                "--output-format",
                "--permission-mode",
                "--permission-prompts",
                "--plugin-dir",
                "--plugin-url",
                "--prompt-suggestions",
                "--remote-control",
                "--remote-control-session-name-prefix",
                "-r",
                "--resume",
                "--session-id",
                "--setting-sources",
                "--settings",
                "--system-prompt",
                "--system-prompt-file",
                "--system-prompt-snapshot",
                "--teleport",
                "--tools",
                "-w",
                "--worktree",
            ],
            switches: "cpvh",
            prompt: Prompt::Interactive,
        },
        signer: Some(Signer {
            image: "claude.exe",
            product_name: "Claude Code",
            company: "Anthropic PBC",
        }),
        // The npm package before 2.1.113 runs in Node itself.
        process: None,
        node: NodeRole::Agent,
        launchers: &[],
        retitles: false,
        cases: &[
            case(Check::InteractiveEntry, &[run(0, "")], Expect::Run(1)),
            case(
                Check::InteractiveEntry,
                &[run(0, "--continue --model sonnet")],
                Expect::Run(1),
            ),
            case(
                Check::WrapperChild,
                &[other(0, CMD, r#"/d /s /c "claude""#), run(1, "")],
                Expect::Run(2),
            ),
            case(
                Check::WrapperChild,
                &[other(0, NODE, CLAUDE_JS)],
                Expect::Run(1),
            ),
            case(
                Check::MissingVersion,
                &[other(0, CLAUDE, "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Tools\claude\claude.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(0, NODE, r"C:\Users\me\scripts\claude.js")],
                Expect::Other,
            ),
            case(Check::HelpVersion, &[run(0, "--version")], Expect::Other),
            case(Check::HelpVersion, &[run(0, "--help")], Expect::Other),
            case(
                Check::HelpVersion,
                &[other(
                    0,
                    NODE,
                    r#""C:\Users\me\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js" -v"#,
                )],
                Expect::Other,
            ),
            case(Check::LongOneShot, &[run(0, "mcp serve")], Expect::Other),
            case(
                Check::LongOneShot,
                &[run(0, "-p --output-format stream-json")],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[run(0, ""), other(0, PING, "-t 127.0.0.1")],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    run(0, ""),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"claude C:\Users\me\notes\claude.log")],
                Expect::Other,
            ),
            case(Check::VerifiedExit, &[run(0, "")], Expect::RunThenIdle(1)),
        ],
    }),
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "2.1.355",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Native(
            "found in real PowerShell panes on ConPTY: at the prompt, through cmd and after a delayed start; never for --help, --version or mcp serve; exit seen on Ctrl+C (#1114)",
        ),
        activity: Verdict::Unsupported(
            "Unknown: no status report from start to Ctrl+C on Windows or Linux, nor through \
             an answer, a refused permission request and an interrupted task on Windows; only \
             the query OSC 7501 ; ?, which the app does not answer, and spinner titles; screen \
             rules are not taken for observed runs (#1049)",
        ),
    }],
};
