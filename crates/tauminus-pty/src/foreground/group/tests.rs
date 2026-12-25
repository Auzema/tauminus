// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use tauminus_domain::agent_product::AgentProduct;

use super::*;
use tauminus_app::ports::{Candidate, CliId};

/// The product of an observed agent.
fn product_of(read: &ForegroundRead) -> Option<AgentProduct> {
    match read {
        ForegroundRead::Candidate(candidate) => AgentProduct::from_id(candidate.cli.as_str()),
        _ => None,
    }
}

const BASH: &str = "/usr/bin/bash";
const PWSH: &str = "/opt/microsoft/powershell/7/pwsh";
const CLAUDE: &str = "/home/me/.local/share/claude/versions/2.1.355";
const CODEX: &str =
    "/home/me/.codex/packages/standalone/releases/0.154.0-x86_64-unknown-linux-musl/bin/codex";
const NPM_CODEX: &str = "/home/me/.npm-global/lib/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex";
const NODE: &str = "/usr/bin/node";
const CODEX_JS: &str = "/home/me/.npm-global/lib/node_modules/@openai/codex/bin/codex.js";
const CLAUDE_JS: &str = "/home/me/.npm-global/lib/node_modules/@anthropic-ai/claude-code/cli.js";
const RG: &str = "/usr/bin/rg";
const SHELL: u32 = 100;
const SHELL_GROUP: i32 = 100;
const TTY: i32 = 34816;

#[derive(Debug, Clone)]
struct Proc {
    stat: Stat,
    executable: Result<String, Refused>,
    arguments: Vec<String>,
}

/// A fixed `/proc`: one shell (pid 100) on one terminal, and what the
/// test adds to its session.
#[derive(Default)]
struct Fake {
    procs: Mutex<HashMap<u32, Proc>>,
    passes: AtomicUsize,
    argument_reads: AtomicUsize,
    /// A process the second read of a stat finds changed, to model a race.
    changes_on_reread: Mutex<Option<(u32, Stat)>>,
    /// The files every process has open.
    open: Mutex<Vec<String>>,
    /// Paths and the files they link to.
    links: Mutex<HashMap<String, String>>,
}

impl Fake {
    fn new() -> Arc<Self> {
        let fake = Arc::new(Self::default());
        fake.put(
            Stat {
                pid: SHELL,
                parent: 1,
                group: SHELL_GROUP,
                session: SHELL_GROUP,
                tty: TTY,
                foreground: SHELL_GROUP,
                stopped: false,
                start: 10,
            },
            BASH,
            "bash",
        );
        fake
    }

    fn put(&self, stat: Stat, executable: &str, arguments: &str) {
        self.procs.lock().unwrap().insert(
            stat.pid,
            Proc {
                stat,
                executable: Ok(executable.into()),
                arguments: arguments.split(' ').map(Into::into).collect(),
            },
        );
    }

    /// A process in the shell's session and on its terminal.
    fn job(&self, pid: u32, parent: u32, group: u32, executable: &str, arguments: &str) {
        self.put(
            Stat {
                pid,
                parent,
                group: group_of(group),
                session: SHELL_GROUP,
                tty: TTY,
                foreground: 0,
                stopped: false,
                start: 20 + u64::from(pid),
            },
            executable,
            arguments,
        );
    }

    /// Hands the terminal to `group`, as the shell does for a job.
    fn front(&self, group: u32) {
        self.edit(SHELL, |stat| stat.foreground = group_of(group));
    }

    fn edit(&self, pid: u32, change: impl FnOnce(&mut Stat)) {
        change(&mut self.procs.lock().unwrap().get_mut(&pid).unwrap().stat);
    }

    fn refuse(&self, pid: u32, reason: Refused) {
        self.procs.lock().unwrap().get_mut(&pid).unwrap().executable = Err(reason);
    }

    fn remove(&self, pid: u32) {
        self.procs.lock().unwrap().remove(&pid);
    }
}

impl ProcFs for Arc<Fake> {
    fn processes(&self) -> Option<Vec<Stat>> {
        self.passes.fetch_add(1, Ordering::Relaxed);
        Some(
            self.procs
                .lock()
                .unwrap()
                .values()
                .map(|p| p.stat)
                .collect(),
        )
    }

    fn stat(&self, pid: u32) -> Result<Stat, Refused> {
        if let Some((changed, stat)) = *self.changes_on_reread.lock().unwrap()
            && changed == pid
        {
            return Ok(stat);
        }
        self.procs
            .lock()
            .unwrap()
            .get(&pid)
            .map(|p| p.stat)
            .ok_or(Refused::Gone)
    }

    fn executable(&self, pid: u32) -> Result<String, Refused> {
        self.procs
            .lock()
            .unwrap()
            .get(&pid)
            .ok_or(Refused::Gone)?
            .executable
            .clone()
    }

    fn arguments(&self, pid: u32) -> Result<Vec<String>, Refused> {
        self.argument_reads.fetch_add(1, Ordering::Relaxed);
        self.procs
            .lock()
            .unwrap()
            .get(&pid)
            .map(|p| p.arguments.clone())
            .ok_or(Refused::Gone)
    }

    fn resolve(&self, _pid: u32, path: &str) -> Option<String> {
        self.links.lock().unwrap().get(path).cloned()
    }

    fn open_files(&self, _pid: u32) -> Result<Vec<String>, Refused> {
        Ok(self.open.lock().unwrap().clone())
    }

    fn watch(
        &self,
        _process: ProcessIdentity,
        _exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError> {
        // No pidfd: the run stays until a read sees the prompt.
        Err(ExitWatchError::Failed(ReadFailure::Identity))
    }
}

fn group_of(pid: u32) -> i32 {
    i32::try_from(pid).unwrap()
}

fn probe(fake: &Arc<Fake>) -> (GroupProbe<Arc<Fake>>, RootLease) {
    let probe = GroupProbe::new(Arc::clone(fake));
    let lease = probe.register(SHELL).expect("the shell is readable");
    (probe, lease)
}

fn read(probe: &GroupProbe<Arc<Fake>>, lease: &RootLease) -> ForegroundRead {
    let mut reads = probe.read(&[lease.root()]);
    assert_eq!(reads.len(), 1);
    reads.remove(0)
}

fn candidate(id: &str, pid: u32) -> ForegroundRead {
    ForegroundRead::Candidate(Candidate {
        cli: CliId::new(id).unwrap(),
        process: ProcessIdentity::new(pid, 20 + u64::from(pid)),
    })
}

fn one_shot(id: &str, pid: u32) -> ForegroundRead {
    ForegroundRead::OneShot(Candidate {
        cli: CliId::new(id).unwrap(),
        process: ProcessIdentity::new(pid, 20 + u64::from(pid)),
    })
}

#[test]
fn stat_lines_parse_past_names_with_spaces_and_parentheses() {
    let line = "4242 (my (odd) name) S 100 4242 100 34816 4242 4194304 1 2 3 4 5 6 7 8 20 0 1 0 98765 1 2 3";
    assert_eq!(
        Stat::parse(line),
        Some(Stat {
            pid: 4242,
            parent: 100,
            group: 4242,
            session: 100,
            tty: 34816,
            foreground: 4242,
            stopped: false,
            start: 98765,
        })
    );
    let stopped = line.replace(") S ", ") T ");
    assert!(Stat::parse(&stopped).unwrap().stopped);
    for bad in ["", "4242 (x)", "4242 (x) S 1 2", "x (y) S 1 2 3 4 5"] {
        assert_eq!(Stat::parse(bad), None, "{bad}");
    }
}

#[test]
fn the_prompt_reads_no_foreground_and_each_install_reads_as_its_product() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    for (executable, id) in [
        (CLAUDE, "claude-code"),
        (CODEX, "codex"),
        (NPM_CODEX, "codex"),
        (
            "/home/me/.npm-global/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe",
            "claude-code",
        ),
        (
            "/home/me/.npm-global/lib/node_modules/@anthropic-ai/claude-code-linux-x64/claude",
            "claude-code",
        ),
    ] {
        fake.job(300, SHELL, 300, executable, "agent");
        fake.front(300);
        assert_eq!(read(&probe, &lease), candidate(id, 300), "{executable}");
        fake.remove(300);
        fake.front(SHELL);
        assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    }
}

#[test]
fn lookalikes_are_other_processes_and_one_shot_runs_one_shot_reads() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    for (executable, arguments) in [
        // Same names, no installer's or catalog's path.
        ("/usr/local/bin/claude", "claude"),
        ("/home/me/bin/codex", "codex"),
        ("/home/me/.local/share/claude/versions/latest", "claude"),
        // A script named after an agent, run by Python.
        ("/usr/bin/python3", "python3 claude.py"),
        // Node running something else.
        (NODE, "node /home/me/claude/cli.js"),
    ] {
        fake.job(300, SHELL, 300, executable, arguments);
        fake.front(300);
        assert_eq!(
            read(&probe, &lease),
            ForegroundRead::OtherProcess,
            "{arguments}"
        );
        fake.remove(300);
    }
    // One-shot commands of the real binaries: the product, never a run.
    for (executable, arguments, cli) in [
        (CLAUDE, "claude --version", "claude-code"),
        (CLAUDE, "claude -p hello", "claude-code"),
        (CLAUDE, "claude --help", "claude-code"),
        (CLAUDE, "claude mcp list", "claude-code"),
        (CODEX, "codex --version", "codex"),
        (CODEX, "codex exec hello", "codex"),
        (CODEX, "codex login", "codex"),
    ] {
        fake.job(300, SHELL, 300, executable, arguments);
        fake.front(300);
        assert_eq!(read(&probe, &lease), one_shot(cli, 300), "{arguments}");
        fake.remove(300);
    }
}

/// Another product's one-shot command the agent runs as a tool, as an MCP
/// server or `codex exec`, is part of the agent's run.
#[test]
fn another_products_one_shot_below_an_agent_is_its_tool() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    fake.job(300, SHELL, 300, CLAUDE, "claude");
    fake.job(301, 300, 300, CODEX, "codex mcp-server");
    fake.front(300);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300));
    fake.remove(301);
    fake.job(302, 300, 300, CODEX, "codex exec hello");
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300));
    // An interactive agent below another product's one-shot is still two.
    fake.remove(302);
    fake.remove(300);
    fake.job(303, SHELL, 303, CLAUDE, "claude -p hello");
    fake.job(304, 303, 303, CODEX, "codex");
    fake.front(303);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

#[test]
fn a_dead_leader_a_wrapper_and_nested_tools_keep_the_agent_in_front() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    // A script the user ran starts the agent; the agent runs its tools.
    fake.job(300, SHELL, 300, BASH, "bash ./start.sh");
    fake.job(301, 300, 300, CLAUDE, "claude");
    fake.job(302, 301, 300, BASH, "bash -c rg x");
    fake.job(303, 302, 300, RG, "rg x");
    fake.front(300);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 301));
    // The script, the group's leader, exits; the agent lives on in the
    // group, reparented.
    fake.remove(300);
    fake.edit(301, |stat| stat.parent = 1);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 301));
    // Node starting Codex is a wrapper; the native child is the run.
    fake.remove(301);
    fake.remove(302);
    fake.remove(303);
    fake.job(400, SHELL, 400, NODE, &format!("node {CODEX_JS}"));
    fake.job(401, 400, 400, NPM_CODEX, "codex");
    fake.front(400);
    assert_eq!(read(&probe, &lease), candidate("codex", 401));
    // Node running Claude's script is the run itself.
    fake.remove(400);
    fake.remove(401);
    fake.job(500, SHELL, 500, NODE, &format!("node {CLAUDE_JS}"));
    fake.front(500);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 500));
}

#[test]
fn a_pipe_a_second_agent_or_a_sibling_hides_which_one_is_in_front() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    // `claude | tee log`: both are the shell's children in one group.
    fake.job(300, SHELL, 300, CLAUDE, "claude");
    fake.job(301, SHELL, 300, "/usr/bin/tee", "tee log");
    fake.front(300);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    // Two agents in one group.
    fake.remove(301);
    fake.job(301, SHELL, 300, CODEX, "codex");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    // A plain program in front, with no agent at all.
    fake.remove(300);
    fake.remove(301);
    fake.job(300, SHELL, 300, "/usr/bin/vim", "vim");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

#[test]
fn only_the_shells_terminal_and_session_count() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    // An agent in the foreground group's number but on another terminal,
    // or in another session, is not in front of this shell.
    fake.job(301, 1, 300, CLAUDE, "claude");
    fake.edit(301, |stat| stat.tty = TTY + 1);
    fake.job(302, 1, 300, CODEX, "codex");
    fake.edit(302, |stat| stat.session = 999);
    fake.front(300);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    // A background job's agent is not in front of a foreground program.
    fake.remove(301);
    fake.remove(302);
    fake.job(300, SHELL, 300, "/usr/bin/vim", "vim");
    fake.job(400, SHELL, 400, CLAUDE, "claude");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

#[test]
fn a_reused_pid_never_reads_as_the_shell_or_as_a_parent() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    // The shell exits and its pid names a new process.
    fake.edit(SHELL, |stat| stat.start = 99);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::RootUnknown)
    );
    // A dropped lease forgets the root.
    fake.edit(SHELL, |stat| stat.start = 10);
    let root = lease.root();
    drop(lease);
    assert_eq!(
        probe.read(&[root]),
        [ForegroundRead::Unavailable(Unavailable::RootUnknown)]
    );
    // A tool whose parent id was reused by a newer process is no child of
    // the agent: beside it, it hides which one is in front.
    let lease = probe.register(SHELL).unwrap();
    fake.job(300, SHELL, 300, CLAUDE, "claude");
    fake.job(301, 300, 300, RG, "rg x");
    fake.front(300);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300));
    fake.edit(300, |stat| stat.start = 1_000);
    fake.edit(301, |stat| stat.start = 500);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

#[test]
fn ctrl_z_and_bg_suspend_and_only_a_clean_prompt_is_no_foreground() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    fake.job(300, SHELL, 300, CLAUDE, "claude");
    fake.front(300);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300));
    // Ctrl+Z: stopped, and the shell takes the terminal back.
    fake.edit(300, |stat| stat.stopped = true);
    fake.front(SHELL);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::Suspended)
    );
    // `bg`: running again, in the background.
    fake.edit(300, |stat| stat.stopped = false);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::Suspended)
    );
    // `fg`: the same process in front again.
    fake.front(300);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300));
    // A background job that is no agent leaves the prompt clean.
    fake.front(SHELL);
    fake.remove(300);
    fake.job(400, SHELL, 400, "/usr/bin/sleep", "sleep 100");
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    // A stopped one of any kind suspends.
    fake.edit(400, |stat| stat.stopped = true);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::Suspended)
    );
}

/// PowerShell has no job control: what it runs stays in its own group, so
/// the terminal's foreground group never leaves the shell (#1152).
#[test]
fn under_pwsh_the_shells_own_group_holds_what_runs_in_front() {
    let fake = Fake::new();
    let shell = fake.stat(SHELL).unwrap();
    fake.put(shell, PWSH, "pwsh");
    let (probe, lease) = probe(&fake);
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    // An agent with a tool below it, then the prompt again.
    fake.job(300, SHELL, SHELL, CLAUDE, "claude");
    fake.job(301, 300, SHELL, RG, "rg x");
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300));
    // The agent exits; a tool it leaves behind is not in front.
    fake.remove(300);
    fake.edit(301, |stat| stat.parent = 1);
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    fake.remove(301);
    // npm's Codex, below Node.
    fake.job(300, SHELL, SHELL, NODE, &format!("node {CODEX_JS}"));
    fake.job(301, 300, SHELL, NPM_CODEX, "codex");
    assert_eq!(read(&probe, &lease), candidate("codex", 301));
    fake.remove(300);
    fake.remove(301);
    // A script in a second PowerShell.
    fake.job(300, SHELL, SHELL, PWSH, "pwsh ./start.ps1");
    fake.job(301, 300, SHELL, CLAUDE, "claude");
    assert_eq!(read(&probe, &lease), candidate("claude-code", 301));
    fake.remove(301);
    // Alone, a script's PowerShell is another process, and so is an agent
    // beside it.
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.job(302, SHELL, SHELL, CLAUDE, "claude");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.remove(300);
    // A one-shot command.
    fake.remove(302);
    fake.job(302, SHELL, SHELL, CLAUDE, "claude --version");
    assert_eq!(read(&probe, &lease), one_shot("claude-code", 302));
    fake.remove(302);
    // A nested bash has job control and hands the terminal to its jobs.
    fake.job(400, SHELL, 400, BASH, "bash");
    fake.job(401, 400, 401, CLAUDE, "claude");
    fake.front(401);
    assert_eq!(read(&probe, &lease), candidate("claude-code", 401));
}

/// A shell that cannot be read is no proof of a prompt: the run of an agent
/// still in its group must not end.
#[test]
fn an_unreadable_pwsh_never_reads_as_the_prompt() {
    let fake = Fake::new();
    let shell = fake.stat(SHELL).unwrap();
    fake.put(shell, PWSH, "pwsh");
    let (probe, lease) = probe(&fake);
    // Nothing runs below it: the prompt, without reading the shell.
    fake.refuse(SHELL, Refused::Denied);
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
    fake.job(300, SHELL, SHELL, CLAUDE, "claude");
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Unavailable(Unavailable::AccessDenied)
    );
    fake.refuse(SHELL, Refused::Failed);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Failed(ReadFailure::Identity)
    );
    fake.refuse(SHELL, Refused::Gone);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Failed(ReadFailure::Identity)
    );
    // A shell that reads as another program is at its prompt.
    fake.put(shell, BASH, "bash");
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
}

/// The members come from one pass: a wrapper that exits after it leaves the
/// agent an orphan, which is no longer below the shell.
#[test]
fn under_pwsh_an_agent_orphaned_after_the_pass_is_not_in_front() {
    let fake = Fake::new();
    let shell = fake.stat(SHELL).unwrap();
    fake.put(shell, PWSH, "pwsh");
    let (probe, lease) = probe(&fake);
    fake.job(300, SHELL, SHELL, PWSH, "pwsh ./start.ps1");
    fake.job(301, 300, SHELL, CLAUDE, "claude");
    // The wrapper is still its parent.
    assert_eq!(read(&probe, &lease), candidate("claude-code", 301));
    let agent = fake.stat(301).unwrap();
    let rechecked_as = |parent: u32| {
        *fake.changes_on_reread.lock().unwrap() = Some((301, Stat { parent, ..agent }));
        read(&probe, &lease)
    };
    // The wrapper exited: its parent is a process the table does not know.
    assert_eq!(rechecked_as(1), ForegroundRead::OtherProcess);
    // A parent that started after its child is a reused id.
    fake.job(302, SHELL, SHELL, RG, "rg x");
    fake.edit(302, |stat| stat.session = 999);
    assert_eq!(rechecked_as(302), ForegroundRead::OtherProcess);
    // A parent that is the shell itself, or a chain that reaches it.
    assert_eq!(rechecked_as(SHELL), candidate("claude-code", 301));
    assert_eq!(rechecked_as(300), candidate("claude-code", 301));
}

/// The walk up from the agent has a bound, so a changed parent cannot send
/// it round a loop or through a chain the pass never saw.
#[test]
fn under_pwsh_the_recheck_walks_only_so_far_up_from_the_agent() {
    let fake = Fake::new();
    let shell = fake.stat(SHELL).unwrap();
    fake.put(shell, PWSH, "pwsh");
    let (probe, lease) = probe(&fake);
    fake.job(400, SHELL, SHELL, CLAUDE, "claude");
    let agent = fake.stat(400).unwrap();
    // `length` processes between the agent and the shell, off its terminal.
    let chain = |length: u32| {
        for step in 0..length {
            let pid = 399 - step;
            let parent = if step + 1 == length { SHELL } else { pid - 1 };
            fake.job(pid, parent, SHELL, RG, "rg x");
            fake.edit(pid, |stat| stat.session = 999);
        }
        *fake.changes_on_reread.lock().unwrap() = Some((
            400,
            Stat {
                parent: 399,
                ..agent
            },
        ));
        let found = read(&probe, &lease);
        for step in 0..length {
            fake.remove(399 - step);
        }
        found
    };
    assert_eq!(chain(3), candidate("claude-code", 400));
    let too_long = u32::try_from(MAX_INSPECTED).unwrap() + 8;
    assert_eq!(chain(too_long), ForegroundRead::OtherProcess);
}

/// A shell with job control hands the terminal to the job's own group, and
/// the agent's parent after the pass is no concern of the read.
#[test]
fn with_job_control_an_orphaned_agent_is_still_in_front() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    fake.job(300, SHELL, 300, CLAUDE, "claude");
    fake.front(300);
    let agent = fake.stat(300).unwrap();
    *fake.changes_on_reread.lock().unwrap() = Some((300, Stat { parent: 1, ..agent }));
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300));
}

/// `claude -p hello &` under PowerShell starts a job host (`pwsh -s`) and
/// runs the agent below it, while the prompt is already back.
#[test]
fn under_pwsh_an_agent_below_a_background_jobs_host_is_not_in_front() {
    let fake = Fake::new();
    let shell = fake.stat(SHELL).unwrap();
    fake.put(shell, PWSH, "pwsh");
    let (probe, lease) = probe(&fake);
    for host in [
        "pwsh -s -NoLogo -NoProfile -wd /src",
        "pwsh -S -NoLogo",
        "pwsh -NoLogo -ServerMode",
    ] {
        for agent in ["claude -p hello", "claude"] {
            fake.job(300, SHELL, SHELL, PWSH, host);
            fake.job(301, 300, SHELL, CLAUDE, agent);
            assert_eq!(
                read(&probe, &lease),
                ForegroundRead::OtherProcess,
                "{host}, {agent}"
            );
            fake.remove(300);
            fake.remove(301);
        }
    }
    // A script of the user's, which only has an option of its own after it.
    for wrapper in [
        "pwsh ./start.ps1 -s",
        "pwsh -NoProfile ./start.ps1 -s",
        "pwsh -c -s",
        "pwsh -Command -s",
        "pwsh -f -s",
        "pwsh -File -s",
    ] {
        fake.job(300, SHELL, SHELL, PWSH, wrapper);
        fake.job(301, 300, SHELL, CLAUDE, "claude");
        assert_eq!(
            read(&probe, &lease),
            candidate("claude-code", 301),
            "{wrapper}"
        );
        fake.remove(300);
        fake.remove(301);
    }
}

/// Another shell's own group in front is its prompt, whatever a prompt hook
/// left there.
#[test]
fn only_pwsh_is_read_through_its_own_group() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    fake.job(300, SHELL, SHELL, CLAUDE, "claude");
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
}

#[test]
fn a_change_between_the_pass_and_the_recheck_is_no_candidate() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    fake.job(300, SHELL, 300, CLAUDE, "claude");
    fake.front(300);
    let mut moved = fake.stat(SHELL).unwrap();
    // The terminal moved to another group after the pass.
    moved.foreground = 301;
    *fake.changes_on_reread.lock().unwrap() = Some((SHELL, moved));
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    // The agent exited and its pid was reused after the pass.
    let mut reused = fake.stat(300).unwrap();
    reused.start = 9_999;
    *fake.changes_on_reread.lock().unwrap() = Some((300, reused));
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    *fake.changes_on_reread.lock().unwrap() = None;
    assert_eq!(read(&probe, &lease), candidate("claude-code", 300));
}

#[test]
fn refusals_say_why_and_never_read_as_an_exit() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    fake.job(300, SHELL, 300, CLAUDE, "claude");
    fake.front(300);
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
    // A member gone between the pass and its read is skipped.
    fake.refuse(300, Refused::Gone);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    // A shell with no terminal.
    fake.edit(SHELL, |stat| stat.tty = 0);
    assert_eq!(
        read(&probe, &lease),
        ForegroundRead::Failed(ReadFailure::Identity)
    );
}

#[test]
fn one_pass_serves_a_batch_and_arguments_are_read_only_when_needed() {
    let fake = Fake::new();
    let probe = GroupProbe::new(Arc::clone(&fake));
    let lease = probe.register(SHELL).unwrap();
    // A second shell on another terminal, running Codex.
    fake.put(
        Stat {
            pid: 200,
            parent: 1,
            group: 200,
            session: 200,
            tty: TTY + 1,
            foreground: 210,
            stopped: false,
            start: 11,
        },
        BASH,
        "bash",
    );
    let other = probe.register(200).unwrap();
    fake.put(
        Stat {
            pid: 210,
            parent: 200,
            group: 210,
            session: 200,
            tty: TTY + 1,
            foreground: 0,
            stopped: false,
            start: 230,
        },
        CODEX,
        "codex",
    );
    fake.job(300, SHELL, 300, "/usr/bin/vim", "vim notes");
    fake.front(300);
    let before = fake.argument_reads.load(Ordering::Relaxed);
    assert_eq!(
        probe.read(&[lease.root(), other.root()]),
        [
            ForegroundRead::OtherProcess,
            ForegroundRead::Candidate(Candidate {
                cli: CliId::new("codex").unwrap(),
                process: ProcessIdentity::new(210, 230),
            }),
        ]
    );
    assert_eq!(fake.passes.load(Ordering::Relaxed), 1);
    // Vim's arguments were never read; Codex's were, for one-shot checks.
    assert_eq!(fake.argument_reads.load(Ordering::Relaxed) - before, 1);
    assert_eq!(
        product_of(&probe.read(&[other.root()])[0]),
        Some(AgentProduct::Codex)
    );
}

#[test]
fn without_pidfd_the_watch_fails_and_the_prompt_still_ends_the_run() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    fake.job(300, SHELL, 300, CLAUDE, "claude");
    fake.front(300);
    let ForegroundRead::Candidate(found) = read(&probe, &lease) else {
        panic!("claude is in front");
    };
    assert!(probe.watch_exit(found.process, Box::new(|| {})).is_err());
    fake.remove(300);
    fake.front(SHELL);
    assert_eq!(read(&probe, &lease), ForegroundRead::NoForeground);
}

#[test]
fn a_products_own_children_of_the_same_product_stay_its_run() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    // Gemini CLI restarts Node below itself with more memory.
    let gemini = "/home/me/.npm-global/lib/node_modules/@google/gemini-cli/bundle/gemini.js";
    fake.job(300, SHELL, 300, NODE, &format!("node {gemini}"));
    fake.job(
        301,
        300,
        300,
        NODE,
        &format!("node --max-old-space-size=16290 {gemini}"),
    );
    fake.front(300);
    assert_eq!(read(&probe, &lease), candidate("gemini-cli", 300));
    // Two runs of different products in one job are still not one run.
    fake.job(302, 301, 300, CLAUDE, "claude");
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    // Nor are two of the same product side by side.
    fake.remove(302);
    fake.job(303, SHELL, 300, NODE, &format!("node {gemini}"));
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

/// npm runs a package's script through its `.bin` link; the read follows the
/// link to the script the catalog names, and a link to nothing a catalog
/// names stays another process (#1130). Copilot's loader is a launcher: its
/// native child is the run.
#[test]
fn a_script_run_through_its_npm_link_is_its_product() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    let bin = "/home/me/.npm-global/lib/node_modules/.bin";
    let links = [
        (
            format!("{bin}/gemini"),
            "/home/me/.npm-global/lib/node_modules/@google/gemini-cli/bundle/gemini.js",
        ),
        (
            format!("{bin}/copilot"),
            "/home/me/.npm-global/lib/node_modules/@github/copilot/npm-loader.js",
        ),
        (format!("{bin}/other"), "/home/me/tools/other.js"),
    ];
    for (link, real) in &links {
        fake.links
            .lock()
            .unwrap()
            .insert(link.clone(), (*real).to_owned());
    }
    fake.job(300, SHELL, 300, NODE, &format!("node {bin}/gemini"));
    fake.front(300);
    assert_eq!(read(&probe, &lease), candidate("gemini-cli", 300));

    fake.remove(300);
    fake.job(310, SHELL, 310, NODE, &format!("node {bin}/copilot"));
    fake.job(
        311,
        310,
        310,
        "/home/me/.npm-global/lib/node_modules/@github/copilot-linux-x64/copilot",
        "copilot",
    );
    fake.front(310);
    assert_eq!(read(&probe, &lease), candidate("copilot-cli", 311));

    fake.remove(310);
    fake.remove(311);
    fake.job(320, SHELL, 320, NODE, &format!("node {bin}/other"));
    fake.front(320);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

/// Pi replaces its arguments with its process title once started, so on
/// Linux only its start-up shows the script: it is never a run there, also
/// not in that first moment, so no row appears and goes (#1130).
#[test]
fn a_product_that_retitles_itself_is_never_a_run() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    let pi =
        "/home/me/.npm-global/lib/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js";
    fake.job(300, SHELL, 300, NODE, &format!("node {pi}"));
    fake.front(300);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    fake.remove(300);
    fake.job(301, SHELL, 301, NODE, "pi");
    fake.front(301);
    assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
}

/// A binary in the shared `~/.local/bin` is its product only while it holds
/// the product's own file open: a program of the same name, or the product
/// before it opened the file, is another process (#1130).
#[test]
fn a_shared_folder_binary_is_its_product_only_with_its_own_file_open() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    let hold = |path: &str| *fake.open.lock().unwrap() = vec!["/dev/pts/3".into(), path.into()];
    for (name, id, file, one_shot_line) in [
        (
            "goose",
            "goose",
            "/home/me/.local/state/goose/logs/cli/2026-12-25/20261225_114754.log",
            "goose run -t hello",
        ),
        ("omp", "omp", "/home/me/.omp/agent/agent.db", "omp -p hello"),
        (
            "kiro-cli",
            "kiro-cli",
            "/home/me/.local/share/kiro-cli/data.sqlite3",
            "kiro-cli whoami",
        ),
    ] {
        let executable = format!("/home/me/.local/bin/{name}");
        fake.job(300, SHELL, 300, &executable, name);
        fake.front(300);
        // Pressly's goose with a database of the user's, and nothing open.
        for other in ["/home/me/app/goose/data.sqlite3", "/home/me/agent.db"] {
            hold(other);
            assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess, "{name}");
        }
        hold(file);
        assert_eq!(read(&probe, &lease), candidate(id, 300));
        // Another program with that file open, as `sqlite3` or `tail` has.
        fake.job(300, SHELL, 300, "/usr/bin/tail", &format!("tail {file}"));
        assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess, "{name}");
        fake.job(300, SHELL, 300, &executable, one_shot_line);
        assert_eq!(read(&probe, &lease), one_shot(id, 300));
        fake.remove(300);
    }
}

/// Aider runs as the system's Python with its tool environment's script,
/// typed through a link in `~/.local/bin` (#1130).
#[test]
fn python_running_a_package_environments_script_is_its_product() {
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    let python = "/usr/bin/python3.12";
    let env = "/home/me/.local/share/uv/tools/aider-chat/bin";
    let shim = "/home/me/.local/bin/aider";
    fake.links
        .lock()
        .unwrap()
        .insert(shim.into(), format!("{env}/aider"));
    fake.job(300, SHELL, 300, python, &format!("{env}/python {shim}"));
    fake.front(300);
    assert_eq!(read(&probe, &lease), candidate("aider", 300));
    let line = format!("{env}/python {shim} --message hello");
    fake.job(300, SHELL, 300, python, &line);
    assert_eq!(read(&probe, &lease), one_shot("aider", 300));
    // Another tool of that environment, and a script of the same name in an
    // environment of the user's own.
    for script in [
        format!("{env}/litellm"),
        "/home/me/venv/bin/aider".to_owned(),
        "/home/me/venv/bin/hermes".to_owned(),
    ] {
        fake.links
            .lock()
            .unwrap()
            .insert(script.clone(), script.clone());
        let line = format!("{env}/python {script}");
        fake.job(300, SHELL, 300, python, &line);
        assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    }
    // The script of a link that leads nowhere, a module, and no argument.
    for line in ["python3 gone/aider", "python3 -m aider", "python3"] {
        fake.job(300, SHELL, 300, python, line);
        assert_eq!(read(&probe, &lease), ForegroundRead::OtherProcess);
    }
}

/// Hermes runs as the Python its installer put in its own folder, with the
/// launcher as inline code (#1130).
#[test]
fn hermes_is_its_own_python_running_its_own_launcher() {
    const LAUNCHER: &str =
        "import os, re, sys\nfrom hermes_cli.main import main\nsys.exit(main())\n";
    let fake = Fake::new();
    let (probe, lease) = probe(&fake);
    let own = "/home/me/.hermes/tools/python-3.14.9+20261021-linux-x64/bin/python3.14";
    let run = |python: &str, after: &[&str]| {
        fake.job(300, SHELL, 300, python, "");
        fake.procs.lock().unwrap().get_mut(&300).unwrap().arguments = [python]
            .iter()
            .chain(after)
            .map(|&argument| argument.to_owned())
            .collect();
        fake.front(300);
        read(&probe, &lease)
    };
    assert_eq!(run(own, &["-I", "-c", LAUNCHER]), candidate("hermes", 300));
    assert_eq!(
        run(own, &["-I", "-c", LAUNCHER, "--resume", "x"]),
        candidate("hermes", 300)
    );
    for after in [
        &["--version"][..],
        &["gateway"],
        &["--run-module", "run_agent"],
    ] {
        let line = [&["-I", "-c", LAUNCHER], after].concat();
        assert_eq!(run(own, &line), one_shot("hermes", 300), "{after:?}");
    }
    // `hermes-acp`, other code that names the line, a script, and the same
    // text in another Python.
    let acp = LAUNCHER.replace("hermes_cli.main", "acp_adapter.entry");
    let quoted = "print('from hermes_cli.main import main')";
    for (python, after) in [
        (own, &["-I", "-c", acp.as_str()][..]),
        (own, &["-I", "-c", quoted]),
        (own, &["-c", LAUNCHER]),
        (own, &["/home/me/.hermes/hermes-agent/hermes_cli/main.py"]),
        ("/usr/bin/python3.12", &["-I", "-c", LAUNCHER]),
    ] {
        assert_eq!(
            run(python, after),
            ForegroundRead::OtherProcess,
            "{python} {after:?}"
        );
    }
}
