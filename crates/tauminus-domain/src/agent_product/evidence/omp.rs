// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Oh My Pi's adapter evidence (#1064). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 19.8.9 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const OMP: &str = r"C:\Users\me\AppData\Local\omp\omp.exe";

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
    product: AgentProduct::OhMyPi,
    presence: Some(Presence {
        one_shot: OneShot {
            // Its help names no version flag. `shell`, `git`, `play`, `predict` and
            // `gallery` are interactive but not the agent's session. `join`
            // with a link opens the same full screen session (run on 19.8.14
            // on Linux).
            source: "`omp --help` and `omp -h` on 19.8.9",
            flags: &["-h", "--help", "-p", "--print", "--export", "--alias"],
            commands: &[
                "acp",
                "agents",
                "anonymize",
                "auth",
                "auth-broker",
                "auth-gateway",
                "bash",
                "bench",
                "browser-relay",
                "cleanse",
                "clip",
                "collab",
                "commit",
                "completions",
                "compress",
                "config",
                "debug",
                "dry-balance",
                "find",
                "gallery",
                "gc",
                "git",
                "grep",
                "grievances",
                "if-bench",
                "images",
                "install",
                "login",
                "models",
                "mv",
                "play",
                "plugin",
                "predict",
                "ps",
                "read",
                "render",
                "render-system",
                "say",
                "search",
                "secrets",
                "session",
                "setup",
                "sh",
                "share",
                "shell",
                "size-bench",
                "skill",
                "spot",
                "ssh",
                "stats",
                "stream",
                "tiny-models",
                "token",
                "toks",
                "ttsr",
                "update",
                "usage",
                "wm-bench",
                "worktree",
                "zsh",
            ],
            values: &[("--mode", &["json", "rpc", "acp"])],
            takes_value: &[],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        // Its settings and sign-in store (seen with 19.8.14 on Linux).
        process: Some(ProcessEvidence::OpenFile {
            image: "omp",
            file: ".omp/agent/agent.db",
        }),
        node: NodeRole::Agent,
        launchers: &[],
        retitles: false,
        cases: &[
            case(
                Check::InteractiveEntry,
                &[other(0, OMP, "")],
                Expect::Run(1),
            ),
            case(
                Check::InteractiveEntry,
                &[other(0, OMP, "--model sonnet")],
                Expect::Run(1),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[other(0, CMD, r#"/d /s /c "omp""#), other(1, OMP, "")],
                Expect::Run(2),
            ),
            // The npm package runs in Node itself.
            case(
                Check::WrapperChild,
                &[other(
                    0,
                    NODE,
                    r"C:\Users\me\AppData\Roaming\npm/node_modules/@oh-my-pi/pi-coding-agent/dist/cli.js",
                )],
                Expect::Run(1),
            ),
            case(
                Check::MissingVersion,
                &[other(0, r"C:\Tools\omp\omp.exe", "")],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Users\me\bin\omp.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(0, NODE, r"C:\Users\me\app\server.js")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[other(0, OMP, "--help")],
                Expect::Other,
            ),
            case(Check::HelpVersion, &[other(0, OMP, "-h")], Expect::Other),
            case(
                Check::LongOneShot,
                &[other(0, OMP, r#"-p "summarize""#)],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, OMP, "--mode=acp")],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[other(0, OMP, "commit")],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[other(0, OMP, ""), other(0, PING, "-t 127.0.0.1")],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    other(0, OMP, ""),
                    other(1, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(1),
            ),
            // Its own supervised worker below it is part of the run.
            case(
                Check::Helper,
                &[
                    other(0, OMP, ""),
                    other(
                        1,
                        OMP,
                        r"__omp_supervised C:\Users\me\AppData\Local\omp\omp.exe",
                    ),
                    other(2, OMP, "__omp_worker_daemon"),
                ],
                Expect::Run(1),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"omp C:\Users\me\notes\omp.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[other(0, OMP, "")],
                Expect::RunThenIdle(1),
            ),
        ],
    }),
    results: &[
        Outcome {
            os: Platform::Windows,
            os_version: "11 Pro 10.0.26300",
            version: "19.8.9",
            inventory: Verdict::Native("found by the app's host scan (#1099)"),
            presence: Verdict::Native(
                "found in real PowerShell panes on ConPTY in 372 ms, and after a delayed start; never for --help; exit seen on Ctrl+C and Ctrl+C twice (#1064)",
            ),
            activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
        },
        Outcome {
            os: Platform::Linux,
            os_version: "Ubuntu 24.04 on WSL2",
            version: "19.8.14",
            inventory: Verdict::Unsupported("found by name only: a plain binary in ~/.local/bin"),
            presence: Verdict::Native(
                "found in 20 of 20 starts in real bash panes, 10 of them delayed; typed starts p50 876 ms; never for --help or --version; exit seen each time (#1130)",
            ),
            activity: Verdict::Blocked(
                "reports idle by OSC 7501 with no prompt sent; the other states need one, which needs an account (#1130)",
            ),
        },
    ],
};
