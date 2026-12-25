// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Codex's adapter evidence (#1061). Sanitized paths: `me` is any user.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
/// npm's launcher: `codex.js` starts the native binary below.
const CODEX_JS: &str =
    r#""C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.js""#;
const CODEX: &str = r"C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\node_modules\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe";

const fn launcher(parent: usize) -> Proc {
    other(parent, NODE, CODEX_JS)
}

const fn native(parent: usize, arguments: &'static str) -> Proc {
    other(parent, CODEX, arguments)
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
    product: AgentProduct::Codex,
    presence: Some(Presence {
        one_shot: OneShot {
            // `-p` is its profile, not a print mode.
            source: "`codex --help` on 0.179.0",
            flags: &["-h", "--help", "-V", "--version"],
            commands: &[
                "exec",
                "e",
                "review",
                "login",
                "logout",
                "mcp",
                "mcp-server",
                "plugin",
                "app-server",
                "remote-control",
                "app",
                "completion",
                "update",
                "doctor",
                "sandbox",
                "debug",
                "queue",
                "archive",
                "delete",
                "migrate-rollouts",
                "migrate-nfs-db",
                "unarchive",
                "exec-server",
                "features",
                "help",
                "apply",
                "a",
                "cloud",
            ],
            values: &[],
            takes_value: &[
                "-c",
                "--config",
                "--enable",
                "--disable",
                "--remote",
                "--remote-auth-token-env",
                "--env",
                "-i",
                "--image",
                "-m",
                "--model",
                "--local-provider",
                "-p",
                "--profile",
                "-s",
                "--sandbox",
                "-C",
                "--cd",
                "--add-dir",
                "-a",
                "--ask-for-approval",
            ],
            switches: "",
            prompt: Prompt::Interactive,
        },
        // The native binary has no version resource: only its catalog path
        // names it.
        signer: None,
        process: None,
        node: NodeRole::Launcher,
        launchers: &[],
        retitles: false,
        cases: &[
            // PowerShell runs npm's `codex.ps1` in-process: Node is its child.
            case(
                Check::InteractiveEntry,
                &[launcher(0), native(1, "")],
                Expect::Run(2),
            ),
            case(
                Check::InteractiveEntry,
                &[launcher(0), native(1, "-p work --model gpt-5")],
                Expect::Run(2),
            ),
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "codex.cmd""#),
                    launcher(1),
                    native(2, ""),
                ],
                Expect::Run(3),
            ),
            // Before the launcher starts the native binary, nothing is a run.
            case(Check::WrapperChild, &[launcher(0)], Expect::Other),
            Case {
                check: Check::MissingVersion,
                fixture: Fixture::NotApplicable(
                    "codex.exe carries no version resource at all: only its catalog path names it, which SameName checks",
                ),
            },
            case(
                Check::SameName,
                &[other(0, r"C:\Tools\codex\codex.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(0, NODE, r"C:\Users\me\app\server.js")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[launcher(0), native(1, "--version")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[launcher(0), native(1, "--help")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[launcher(0), native(1, "app-server")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[launcher(0), native(1, "exec --json fix the build")],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[launcher(0), native(1, ""), other(0, PING, "-t 127.0.0.1")],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    launcher(0),
                    native(1, ""),
                    other(2, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(2),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"codex C:\Users\me\notes\codex.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[launcher(0), native(1, "")],
                Expect::RunThenIdle(2),
            ),
        ],
    }),
    results: &[
        Outcome {
            os: Platform::Windows,
            os_version: "11 Pro 10.0.26300",
            version: "0.179.0",
            inventory: Verdict::Native("found by the app's host scan (#1099)"),
            presence: Verdict::Native(
                "found in real PowerShell panes on ConPTY through codex.cmd; never for --help, --version or app-server; exit seen on Ctrl+C (#1114)",
            ),
            activity: Verdict::Blocked(
                "no status report from start to Ctrl+C with no prompt sent (0.179.0, and 0.154.0 on \
             Linux); measured through prompts on 0.180.0, below (#1049)",
            ),
        },
        Outcome {
            os: Platform::Windows,
            os_version: "11 Pro 10.0.26300",
            version: "0.180.0",
            inventory: Verdict::Blocked("not run again on 0.180.0; 0.179.0 passed"),
            presence: Verdict::Blocked("not run again on 0.180.0; 0.179.0 passed"),
            activity: Verdict::Blocked(
                "OSC 7501 of the root record reports idle, working, done and the release natively, \
             and an interrupted turn as working then idle; a permission request needs the \
             Windows sandbox set up and no error was produced, so not every state has passed; \
             an update offer's child record (startup/update, on 0.179.0) sets nothing (#1049)",
            ),
        },
    ],
};
