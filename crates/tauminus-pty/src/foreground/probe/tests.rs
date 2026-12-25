// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use tauminus_app::ports::{Candidate, CliId};

const PWSH: &str = r"C:\Program Files\PowerShell\7\pwsh.exe";
const CMD: &str = r"C:\Windows\System32\cmd.exe";
const NODE: &str = r"C:\Program Files\nodejs\node.exe";
const CLAUDE: &str = r"C:\Users\me\.local\bin\claude.exe";
const CODEX_JS: &str = r"C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.js";
const CODEX: &str = r"C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\node_modules\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe";
const CLAUDE_JS: &str =
    r"C:\Users\me\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js";

/// A process tree the test sets, and what it was asked.
#[derive(Default)]
struct Fake {
    /// `None`: the snapshot fails.
    listed: Mutex<Option<Vec<Listed>>>,
    processes: Mutex<HashMap<u32, Result<Inspected, Refused>>>,
    signed: HashMap<String, AgentProduct>,
    inspections: AtomicUsize,
}

impl Fake {
    fn new() -> Self {
        Self {
            listed: Mutex::new(Some(Vec::new())),
            signed: HashMap::from([(CLAUDE.to_owned(), AgentProduct::ClaudeCode)]),
            ..Self::default()
        }
    }

    /// Adds `pid` below `parent`, created at `created`, running `command`
    /// (`image` and arguments, quoted as Windows would).
    fn add(&self, pid: u32, parent: u32, created: u64, image: &str, arguments: &str) -> &Self {
        let name = image.rsplit('\\').next().unwrap_or(image).to_owned();
        self.listed
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .push(Listed { pid, parent, name });
        let command_line = format!("\"{image}\" {arguments}").trim_end().to_owned();
        self.processes.lock().unwrap().insert(
            pid,
            Ok(Inspected {
                created,
                image: image.to_owned(),
                command_line: Some(command_line),
                console: Some(1),
            }),
        );
        self
    }

    /// Gives `pid` the console `host` hosts.
    fn console(&self, pid: u32, host: Option<u32>) {
        let mut processes = self.processes.lock().unwrap();
        let Some(Ok(process)) = processes.get_mut(&pid) else {
            panic!("no process {pid}");
        };
        process.console = host;
    }

    fn refuse(&self, pid: u32, refused: Refused) {
        self.processes.lock().unwrap().insert(pid, Err(refused));
    }

    fn remove(&self, pid: u32) {
        self.listed
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .retain(|p| p.pid != pid);
        self.processes.lock().unwrap().remove(&pid);
    }
}

impl System for Arc<Fake> {
    fn processes(&self) -> Option<Vec<Listed>> {
        self.listed.lock().unwrap().clone()
    }

    fn inspect(&self, pid: u32, command_line: bool) -> Result<Inspected, Refused> {
        self.inspections.fetch_add(1, Ordering::Relaxed);
        let mut found = self
            .processes
            .lock()
            .unwrap()
            .get(&pid)
            .cloned()
            .unwrap_or(Err(Refused::Gone))?;
        if !command_line {
            found.command_line = None;
        }
        Ok(found)
    }

    fn signed_product(&self, image: &str) -> Option<AgentProduct> {
        self.signed.get(image).copied()
    }

    fn watch(
        &self,
        _process: ProcessIdentity,
        _exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError> {
        Err(ExitWatchError::Gone)
    }
}

/// A probe over `fake` with one shell, pid 100 created at 10, as a root.
fn probe_with_shell(fake: &Arc<Fake>) -> (Probe<Arc<Fake>>, RootLease) {
    fake.add(100, 4, 10, PWSH, "-NoLogo");
    let probe = Probe::new(Arc::clone(fake));
    let lease = probe.register(100).expect("the shell is inspectable");
    (probe, lease)
}

fn read(probe: &Probe<Arc<Fake>>, lease: &RootLease) -> ForegroundRead {
    probe.read(&[lease.root()]).remove(0)
}

fn candidate(cli: &str, pid: u32, created: u64) -> ForegroundRead {
    ForegroundRead::Candidate(Candidate {
        cli: CliId::new(cli).unwrap(),
        process: ProcessIdentity::new(pid, created),
    })
}

fn one_shot(cli: &str, pid: u32, created: u64) -> ForegroundRead {
    ForegroundRead::OneShot(Candidate {
        cli: CliId::new(cli).unwrap(),
        process: ProcessIdentity::new(pid, created),
    })
}

#[test]
fn an_idle_shell_has_nothing_in_front() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
}

#[test]
fn claude_through_a_cmd_shim_is_a_candidate() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(200, 100, 20, CMD, "/d /s /c claude");
    fake.add(300, 200, 30, CLAUDE, "");
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300, 30));
    // Started straight from the shell as well.
    fake.remove(200);
    fake.remove(300);
    fake.add(301, 100, 31, CLAUDE, "--model opus");
    assert_eq!(read(&probe, &lease), candidate("claude-code", 301, 31));
}

/// Git Bash: its `bin\bash.exe` launcher is the root and starts the real
/// shell, and a command runs below a fork of it.
#[test]
fn an_agent_below_git_bash_is_a_candidate_and_its_prompt_is_idle() {
    const LAUNCHER: &str = r"C:\Program Files\Git\bin\bash.exe";
    const BASH: &str = r"C:\Program Files\Git\usr\bin\bash.exe";
    let fake = Arc::new(Fake::new());
    fake.add(100, 4, 10, LAUNCHER, "--login -i");
    let probe = Probe::new(Arc::clone(&fake));
    let lease = probe.register(100).expect("the launcher is inspectable");
    fake.add(200, 100, 20, BASH, "--login -i");
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    fake.add(300, 200, 30, BASH, "--login -i");
    fake.add(400, 300, 40, CLAUDE, "");
    assert_eq!(read(&probe, &lease), candidate("claude-code", 400, 40));
    // Another command there is another process.
    fake.remove(400);
    fake.add(401, 300, 41, r"C:\Program Files\Git\usr\bin\sleep.exe", "5");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

#[test]
fn codex_through_cmd_and_node_is_its_native_binary() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(200, 100, 20, CMD, "/d /s /c codex");
    fake.add(300, 200, 30, NODE, &format!("\"{CODEX_JS}\""));
    // Node has not started the binary yet: not Codex yet.
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.add(400, 300, 40, CODEX, "");
    assert_eq!(read(&probe, &lease), candidate("codex", 400, 40));
}

#[test]
fn the_old_npm_claude_code_runs_in_node_itself() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(
        200,
        100,
        20,
        NODE,
        &format!("--no-warnings \"{CLAUDE_JS}\" --resume"),
    );
    assert_eq!(read(&probe, &lease), candidate("claude-code", 200, 20));
    fake.remove(200);
    fake.add(201, 100, 21, NODE, &format!("\"{CLAUDE_JS}\" --version"));
    assert_eq!(read(&probe, &lease), one_shot("claude-code", 201, 21));
}

#[test]
fn an_agent_keeps_its_place_through_its_own_tool_calls() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(300, 100, 30, CLAUDE, "");
    fake.add(310, 300, 31, r"C:\Program Files\Git\bin\bash.exe", "-c ls");
    fake.add(320, 310, 32, NODE, "tool.js");
    fake.add(330, 300, 33, CLAUDE, "mcp serve");
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300, 30));
}

#[test]
fn two_agents_or_an_agent_beside_a_job_are_ambiguous() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(300, 100, 30, CLAUDE, "");
    fake.add(310, 100, 31, CLAUDE, "");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.remove(310);
    fake.add(
        320,
        100,
        32,
        r"C:\Windows\System32\PING.EXE",
        "-t localhost",
    );
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.remove(320);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300, 30));
}

#[test]
fn a_same_name_program_or_an_interpreter_is_another_process() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    // No version resource of Claude Code, and no catalog path.
    fake.add(300, 100, 30, r"C:\tools\claude.exe", "");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.remove(300);
    fake.add(301, 100, 31, r"C:\tools\codex.exe", "");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.remove(301);
    fake.add(302, 100, 32, NODE, r"C:\work\server.js");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.remove(302);
    fake.add(
        303,
        100,
        33,
        r"C:\Python313\python.exe",
        r"-m hermes_cli.main",
    );
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.remove(303);
    // A helper or app server named in the catalog is still one-shot.
    fake.add(304, 100, 34, CODEX, "app-server");
    assert_eq!(read(&probe, &lease), one_shot("codex", 304, 34));
}

#[test]
fn a_standalone_codex_is_a_candidate_with_and_without_bin() {
    const RELEASE: &str =
        r"C:\Users\Me\.codex\packages\standalone\releases\0.175.0-x86_64-pc-windows-msvc";
    for image in ["bin\\codex.exe", "codex.exe"] {
        let fake = Arc::new(Fake::new());
        let (probe, lease) = probe_with_shell(&fake);
        fake.add(300, 100, 30, &format!("{RELEASE}\\{image}"), "");
        assert_eq!(read(&probe, &lease), candidate("codex", 300, 30), "{image}");
    }
}

#[test]
fn an_agent_below_nu_or_a_same_name_launcher_is_found() {
    for wrapper in [
        r"C:\Program Files\nu\bin\nu.exe",
        r"C:\Users\me\scoop\shims\claude.exe",
    ] {
        let fake = Arc::new(Fake::new());
        let (probe, lease) = probe_with_shell(&fake);
        fake.add(200, 100, 20, wrapper, "");
        assert_eq!(
            read(&probe, &lease),
            ForegroundRead::OtherProcess,
            "{wrapper}"
        );
        fake.add(300, 200, 30, CLAUDE, "");
        assert_eq!(
            read(&probe, &lease),
            candidate("claude-code", 300, 30),
            "{wrapper}"
        );
        // Something else below it is another process.
        fake.remove(300);
        fake.add(301, 200, 31, r"C:\Windows\System32\PING.EXE", "");
        assert_eq!(
            read(&probe, &lease),
            ForegroundRead::OtherProcess,
            "{wrapper}"
        );
    }
}

/// An unverified `claude.exe` with Codex as its MCP server is not Codex.
#[test]
fn another_product_below_a_same_name_program_is_not_its_run() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(200, 100, 20, r"C:\tools\claude.exe", "");
    fake.add(300, 200, 30, CODEX, "mcp-server");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

/// `Start-Process claude`: a child of the shell in a window of its own.
#[test]
fn an_agent_on_another_console_is_not_in_this_pane() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(300, 100, 30, CLAUDE, "");
    fake.console(300, Some(2));
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    // It does not hide the pane's own agent.
    fake.add(400, 100, 40, CODEX, "");
    assert_eq!(read(&probe, &lease), candidate("codex", 400, 40));
    // A console that could not be read counts as the pane's.
    fake.remove(400);
    fake.console(300, None);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300, 30));
}

/// `Start-Job { claude }`: the job's host has a hidden console of its own.
#[test]
fn an_agent_in_a_powershell_background_job_is_not_in_front() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(200, 100, 20, PWSH, r"-s -NoLogo -NoProfile -wd C:\work");
    fake.add(300, 200, 30, CLAUDE, "");
    fake.console(200, Some(2));
    fake.console(300, Some(2));
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    fake.add(400, 100, 40, CODEX, "");
    assert_eq!(read(&probe, &lease), candidate("codex", 400, 40));
}

#[test]
fn an_inspected_process_prints_no_path_or_argument() {
    let inspected = Inspected {
        created: 7,
        image: CLAUDE.to_owned(),
        command_line: Some("claude \"a private prompt\"".to_owned()),
        console: None,
    };
    let printed = format!("{inspected:?}");
    assert!(printed.contains("created: 7"), "{printed}");
    assert!(
        !printed.contains("prompt") && !printed.contains("claude"),
        "{printed}"
    );
}

#[test]
fn one_shot_invocations_are_one_shot_reads_never_candidates() {
    for (image, arguments) in [
        (CLAUDE, "--version"),
        (CLAUDE, "-v"),
        (CLAUDE, "--help"),
        (CLAUDE, "-p \"summarize\""),
        (CLAUDE, "--model opus --print=text hi"),
        (CLAUDE, "mcp list"),
        (CLAUDE, "doctor"),
        (CLAUDE, "update"),
        (CLAUDE, "--bg fix it"),
        (CLAUDE, "--model opus mcp serve"),
        (CLAUDE, "-cp \"query\""),
        (CODEX, "-m gpt-5 exec \"fix the bug\""),
        (CODEX, "--profile work exec x"),
        (CODEX, "-c k=v app-server"),
        (CODEX, "--sandbox read-only review"),
        (CODEX, "exec \"fix the bug\""),
        (CODEX, "e hi"),
        (CODEX, "--version"),
        (CODEX, "-V"),
        (CODEX, "--help"),
        (CODEX, "login"),
        (CODEX, "mcp-server"),
        (CODEX, "review"),
    ] {
        let fake = Arc::new(Fake::new());
        let (probe, lease) = probe_with_shell(&fake);
        fake.add(300, 100, 30, image, arguments);
        let cli = if image == CLAUDE {
            "claude-code"
        } else {
            "codex"
        };
        assert_eq!(
            read(&probe, &lease),
            one_shot(cli, 300, 30),
            "{image} {arguments}"
        );
    }
    for (image, arguments) in [
        (CLAUDE, ""),
        (CLAUDE, "\"fix the update script\""),
        (CLAUDE, "attach 3"),
        (CLAUDE, "-- --print"),
        (CLAUDE, "--resume"),
        (CODEX, ""),
        (CODEX, "resume --last"),
        (CODEX, "fork"),
        (CODEX, "-p work"),
        (CODEX, "\"explain exec\""),
        (CODEX, "-m gpt-5 resume"),
        (CODEX, "--profile review"),
        (CODEX, "-- exec"),
        (CLAUDE, "-c"),
    ] {
        let fake = Arc::new(Fake::new());
        let (probe, lease) = probe_with_shell(&fake);
        fake.add(300, 100, 30, image, arguments);
        assert!(
            matches!(read(&probe, &lease), ForegroundRead::Candidate(_)),
            "{image} {arguments}"
        );
    }
}

#[test]
fn a_reused_process_id_is_neither_the_shell_nor_its_child() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    // An older process whose parent id happens to be the shell's.
    fake.add(300, 100, 5, CLAUDE, "");
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    // The shell ended and its id went to a new process.
    fake.remove(100);
    fake.add(100, 4, 99, PWSH, "");
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::RootUnknown)
    );
}

#[test]
fn a_parent_that_disappears_mid_read_is_not_followed() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(200, 100, 20, CMD, "/c claude");
    fake.add(300, 200, 30, CLAUDE, "");
    // Listed, then gone before it was opened.
    fake.processes.lock().unwrap().remove(&200);
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    // The shell itself gone from the list: its session ended.
    fake.remove(100);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::RootUnknown)
    );
}

#[test]
fn denied_and_failed_inspections_are_their_own_outcomes() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(300, 100, 30, CLAUDE, "");
    fake.refuse(300, Refused::Denied);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::AccessDenied)
    );
    fake.refuse(300, Refused::Failed);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Failed(ReadFailure::Identity)
    );
    fake.refuse(100, Refused::Denied);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::AccessDenied)
    );
    *fake.listed.lock().unwrap() = None;
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Failed(ReadFailure::Snapshot)
    );
}

#[test]
fn one_process_list_serves_every_root_of_a_batch() {
    let fake = Arc::new(Fake::new());
    let (probe, first) = probe_with_shell(&fake);
    fake.add(101, 4, 11, PWSH, "");
    fake.add(102, 4, 12, CMD, "");
    let second = probe.register(101).unwrap();
    let third = probe.register(102).unwrap();
    fake.add(300, 101, 30, CLAUDE, "");
    let unknown = ProbeRoot::new(999);
    let reads = probe.read(&[first.root(), second.root(), unknown, third.root()]);
    assert_eq!(probe.snapshots(), 1);
    assert_eq!(
        reads,
        [
            ForegroundRead::NoForeground,
            candidate("claude-code", 300, 30),
            ForegroundRead::Unavailable(Unavailable::RootUnknown),
            ForegroundRead::NoForeground,
        ]
    );
    // Roots it never minted, or whose session ended, take no list at all.
    drop((first, second, third));
    assert_eq!(
        probe.read(&[unknown, ProbeRoot::new(1)]),
        vec![ForegroundRead::Unavailable(Unavailable::RootUnknown); 2]
    );
    assert_eq!(probe.snapshots(), 1);
}

#[test]
fn a_read_inspects_only_what_can_lead_to_an_agent() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    // Unrelated processes elsewhere on the system are never opened.
    for pid in 1000..1200 {
        fake.add(pid, 4, 1, r"C:\Windows\System32\svchost.exe", "-k netsvcs");
    }
    fake.add(300, 100, 30, CLAUDE, "");
    let before = fake.inspections.load(Ordering::Relaxed);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300, 30));
    // The shell, then its one child.
    assert_eq!(fake.inspections.load(Ordering::Relaxed) - before, 2);
}

#[test]
fn deep_or_wide_trees_stop_at_their_bounds() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    let mut parent = 100;
    for depth in 0..10_u32 {
        let pid = 200 + depth;
        fake.add(pid, parent, 20 + u64::from(depth), CMD, "/c");
        parent = pid;
    }
    fake.add(400, parent, 40, CLAUDE, "");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

#[test]
fn a_session_end_forgets_its_root() {
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    let root = lease.root();
    drop(lease);
    assert_eq!(
        probe.read(&[root]),
        [ForegroundRead::Unavailable(Unavailable::RootUnknown)]
    );
    assert!(probe.register(12345).is_none(), "no such shell");
}

#[test]
fn candidates_carry_catalog_ids() {
    let observed: Vec<_> = evidence::observed().map(|(p, _)| p).collect();
    for product in &observed {
        assert!(CliId::new(product.id()).is_some(), "{product:?}");
    }
    // Every catalog product has a verified slot (#1062 to #1077).
    assert_eq!(observed.len(), AgentProduct::ALL.len());
}

/// Every case of every observed product's slot, through this adapter's walk
/// (#1061): the shared table each process adapter runs.
#[test]
fn every_slot_case_reads_as_its_fixture_says() {
    use tauminus_domain::agent_product::evidence::{Expect, Fixture};
    let pid = |at: usize| 200 + u32::try_from(at).unwrap();
    let created = |at: usize| 20 + at as u64;
    let mut ran = 0;
    for (product, presence) in evidence::observed() {
        for case in presence.cases {
            let Fixture::Tree { processes, expect } = case.fixture else {
                continue;
            };
            let what = format!("{} {:?} {processes:?}", product.id(), case.check);
            let mut fake = Fake::new();
            fake.signed.clear();
            for process in processes.iter().filter(|p| p.signed) {
                fake.signed.insert(process.image.to_owned(), product);
            }
            let fake = Arc::new(fake);
            let (probe, lease) = probe_with_shell(&fake);
            for (at, process) in processes.iter().enumerate() {
                let at = at + 1;
                let parent = if process.parent == 0 {
                    100
                } else {
                    pid(process.parent)
                };
                fake.add(
                    pid(at),
                    parent,
                    created(at),
                    process.image,
                    process.arguments,
                );
            }
            let run = |at: usize| candidate(product.id(), pid(at), created(at));
            match expect {
                Expect::Run(at) => assert_eq!(read(&probe, &lease), run(at), "{what}"),
                // The product's own one-shot commands read as one-shot,
                // everything else as another process: never a run.
                Expect::Other
                    if matches!(
                        case.check,
                        evidence::Check::HelpVersion | evidence::Check::LongOneShot
                    ) =>
                {
                    let read = read(&probe, &lease);
                    assert!(
                        matches!(&read, ForegroundRead::OneShot(c) if c.cli.as_str() == product.id()),
                        "{what}: {read:?}"
                    );
                }
                Expect::Other => {
                    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess, "{what}");
                }
                Expect::RunThenIdle(at) => {
                    assert_eq!(read(&probe, &lease), run(at), "{what}");
                    for at in (1..=processes.len()).rev() {
                        fake.remove(pid(at));
                    }
                    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground, "{what}");
                }
            }
            ran += 1;
        }
    }
    assert!(ran >= 2 * 10, "{ran} cases");
}

#[test]
fn command_lines_split_as_the_c_runtime_does() {
    let cases: [(&str, &[&str]); 8] = [
        (
            r#""C:\Program Files\x.exe" a b"#,
            &[r"C:\Program Files\x.exe", "a", "b"],
        ),
        (r"x.exe  a	b ", &["x.exe", "a", "b"]),
        (r#"x "a b" "c""d""#, &["x", "a b", r#"c"d"#]),
        (r#"x a\\\"b"#, &["x", r#"a\"b"#]),
        (r#"x "a\\" b"#, &["x", r"a\", "b"]),
        (r"x C:\dir\ y", &["x", r"C:\dir\", "y"]),
        (r"C:\a\b.exe", &[r"C:\a\b.exe"]),
        ("", &[""]),
    ];
    for (line, want) in cases {
        assert_eq!(split_command_line(line), want, "{line}");
    }
}

/// WSL typed inside a local shell (#1053): this machine sees only the
/// launcher, so nothing below it is ever a candidate, whatever its
/// arguments name, and its children are never opened.
#[test]
fn wsl_below_a_shell_is_never_a_candidate() {
    const WSL: &str = r"C:\Windows\System32\wsl.exe";
    let fake = Arc::new(Fake::new());
    let (probe, lease) = probe_with_shell(&fake);
    fake.add(200, 100, 20, WSL, "-d Ubuntu -- claude");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    // A Windows binary WSL interop starts below it, even a signed one.
    fake.add(201, 200, 21, CLAUDE, "");
    let before = fake.inspections.load(Ordering::Relaxed);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    // The shell, and the launcher only to see it is a live child: never
    // its arguments, and never what runs below it.
    assert_eq!(fake.inspections.load(Ordering::Relaxed) - before, 2);
    fake.remove(201);
    fake.remove(200);
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    // WSL's own `bash.exe` is no Git Bash: never idle, never walked.
    fake.add(202, 100, 22, r"C:\Windows\System32\bash.exe", "");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}
