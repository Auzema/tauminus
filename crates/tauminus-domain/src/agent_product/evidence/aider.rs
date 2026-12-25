// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Aider's adapter evidence (#1072). Sanitized paths: `me` is any
// user. The chains are the ones seen starting 0.86.2 from PowerShell on
// Windows 11.

const CMD: &str = r"C:\Windows\System32\cmd.exe";
const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const PING: &str = r"C:\Windows\System32\PING.EXE";
const FINDSTR: &str = r"C:\Windows\System32\findstr.exe";
const SHIM: &str = r"C:\Users\me\.local\bin\aider.exe";
const VENV: &str = r"C:\Users\me\AppData\Roaming\uv\tools\aider-chat\Scripts\python.exe";
const BASE: &str =
    r"C:\Users\me\AppData\Roaming\uv\python\cpython-3.12.12-windows-x86_64-none\python.exe";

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
    product: AgentProduct::Aider,
    presence: Some(Presence {
        one_shot: OneShot {
            // It has no commands. `-v` is verbose and `-c` its config.
            source: "`aider --help` on 0.86.2",
            flags: &[
                "-h",
                "--help",
                "--version",
                "--message",
                "--msg",
                "-m",
                "--message-file",
                "-f",
                "--commit",
                "--lint",
                "--test",
                "--exit",
                "--show-repo-map",
                "--show-prompts",
                "--list-models",
                "--models",
                "--just-check-update",
                "--upgrade",
                "--update",
                "--apply",
                "--shell-completions",
            ],
            commands: &[],
            values: &[],
            takes_value: &[],
            switches: "",
            prompt: Prompt::Interactive,
        },
        signer: None,
        // The environment uv or pipx makes for the `aider-chat` package (seen
        // with uv and 0.86.2 on Linux, where its Python is the system's).
        process: Some(ProcessEvidence::PythonScript(&[
            "uv/tools/aider-chat/bin/aider",
            "pipx/venvs/aider-chat/bin/aider",
        ])),
        node: NodeRole::None,
        launchers: &["aider.exe"],
        retitles: false,
        cases: &[
            // uv's launcher starts its environment's Python, which starts the base one.
            case(
                Check::InteractiveEntry,
                &[
                    other(0, SHIM, ""),
                    other(1, VENV, r#""C:\Users\me\.local\bin\aider.exe""#),
                    other(2, BASE, r#""C:\Users\me\.local\bin\aider.exe""#),
                ],
                Expect::Run(2),
            ),
            case(
                Check::InteractiveEntry,
                &[
                    other(0, SHIM, ""),
                    other(
                        1,
                        VENV,
                        r#""C:\Users\me\.local\bin\aider.exe" --model sonnet src\main.py"#,
                    ),
                    other(
                        2,
                        BASE,
                        r#""C:\Users\me\.local\bin\aider.exe" --model sonnet src\main.py"#,
                    ),
                ],
                Expect::Run(2),
            ),
            // Typed through a shim that cmd.exe runs.
            case(
                Check::WrapperChild,
                &[
                    other(0, CMD, r#"/d /s /c "aider""#),
                    other(1, SHIM, ""),
                    other(2, VENV, r#""C:\Users\me\.local\bin\aider.exe""#),
                    other(3, BASE, r#""C:\Users\me\.local\bin\aider.exe""#),
                ],
                Expect::Run(3),
            ),
            // The launcher alone, before its Python starts, is no run.
            case(Check::WrapperChild, &[other(0, SHIM, "")], Expect::Other),
            // Another environment's Python running the same launcher.
            case(
                Check::MissingVersion,
                &[other(
                    0,
                    r"C:\Users\me\venv\Scripts\python.exe",
                    r#""C:\Users\me\.local\bin\aider.exe""#,
                )],
                Expect::Other,
            ),
            case(
                Check::SameName,
                &[other(0, r"C:\Tools\aider.exe", "")],
                Expect::Other,
            ),
            case(
                Check::GenericInterpreter,
                &[other(0, BASE, "-m http.server")],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[
                    other(0, SHIM, ""),
                    other(1, VENV, r#""C:\Users\me\.local\bin\aider.exe" --help"#),
                    other(2, BASE, r#""C:\Users\me\.local\bin\aider.exe" --help"#),
                ],
                Expect::Other,
            ),
            case(
                Check::HelpVersion,
                &[
                    other(0, SHIM, ""),
                    other(1, VENV, r#""C:\Users\me\.local\bin\aider.exe" --version"#),
                    other(2, BASE, r#""C:\Users\me\.local\bin\aider.exe" --version"#),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(0, SHIM, ""),
                    other(
                        1,
                        VENV,
                        r#""C:\Users\me\.local\bin\aider.exe" --message "fix the build""#,
                    ),
                    other(
                        2,
                        BASE,
                        r#""C:\Users\me\.local\bin\aider.exe" --message "fix the build""#,
                    ),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(0, SHIM, ""),
                    other(1, VENV, r#""C:\Users\me\.local\bin\aider.exe" --commit"#),
                    other(2, BASE, r#""C:\Users\me\.local\bin\aider.exe" --commit"#),
                ],
                Expect::Other,
            ),
            case(
                Check::LongOneShot,
                &[
                    other(0, SHIM, ""),
                    other(1, VENV, r#""C:\Users\me\.local\bin\aider.exe" --lint"#),
                    other(2, BASE, r#""C:\Users\me\.local\bin\aider.exe" --lint"#),
                ],
                Expect::Other,
            ),
            case(
                Check::BackgroundJob,
                &[
                    other(0, SHIM, ""),
                    other(1, VENV, r#""C:\Users\me\.local\bin\aider.exe""#),
                    other(2, BASE, r#""C:\Users\me\.local\bin\aider.exe""#),
                    other(0, PING, "-t 127.0.0.1"),
                ],
                Expect::Other,
            ),
            case(
                Check::Helper,
                &[
                    other(0, SHIM, ""),
                    other(1, VENV, r#""C:\Users\me\.local\bin\aider.exe""#),
                    other(2, BASE, r#""C:\Users\me\.local\bin\aider.exe""#),
                    other(2, PWSH, "-NoProfile -Command Get-ChildItem"),
                ],
                Expect::Run(2),
            ),
            case(
                Check::CopiedOutput,
                &[other(0, FINDSTR, r"aider C:\Users\me\notes\aider.log")],
                Expect::Other,
            ),
            case(
                Check::VerifiedExit,
                &[
                    other(0, SHIM, ""),
                    other(1, VENV, r#""C:\Users\me\.local\bin\aider.exe""#),
                    other(2, BASE, r#""C:\Users\me\.local\bin\aider.exe""#),
                ],
                Expect::RunThenIdle(2),
            ),
        ],
    }),
    results: &[
        Outcome {
            os: Platform::Windows,
            os_version: "11 Pro 10.0.26300",
            version: "0.86.2",
            inventory: Verdict::Native("found by the app's host scan (#1099)"),
            presence: Verdict::Native(
                "found in real PowerShell panes on ConPTY in 482 ms, and after a delayed start; never for --help; exit seen on Ctrl+C (#1072)",
            ),
            activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
        },
        Outcome {
            os: Platform::Linux,
            os_version: "Ubuntu 24.04 on WSL2",
            version: "0.86.2",
            inventory: Verdict::Native("confirmed by its uv tool environment (#1130)"),
            presence: Verdict::Native(
                "found in 20 of 20 starts in real bash panes, 10 of them delayed; typed starts p50 3630 ms; never for --help or --version; exit seen each time (#1130)",
            ),
            activity: Verdict::Blocked(
                "no status report with no prompt sent; prompts need an account (#1130)",
            ),
        },
    ],
};
