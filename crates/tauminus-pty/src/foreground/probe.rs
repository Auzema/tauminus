// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The passive observer's process adapter for Windows (ADR 0051, #1045):
//! which agent CLI runs in front of a local shell, and when it exits.
//!
//! The rules here do no I/O. They read the system through [`System`], which
//! `super::windows` implements over Toolhelp and the process APIs, and which
//! tests replace with a fixed process tree.
//!
//! # A read
//!
//! [`Probe::read`] takes one process list for the whole batch and indexes it
//! by parent once. For each root it checks that the shell is still the one
//! its session started (the same creation time), then looks only at the
//! shell's descendants, and of those only at what can lead to an agent: a
//! shell, `cmd.exe` running a shim, or Node running a catalog entry point.
//! A child counts only when it was created no earlier than its parent, so a
//! parent id that the system reused never adopts an older process.
//!
//! A process is an agent only by evidence beyond its name: its image is a
//! catalog native entry point, or a `claude.exe` whose version resource
//! names Claude Code and its vendor. Node is a generic interpreter: it
//! counts only when it runs a catalog script, and for Codex the native
//! `codex.exe` it starts carries the identity. A one-shot invocation
//! (`--help`, `--version`, `claude -p`, `codex exec` and the other commands
//! that do not open the interactive session) is another process, as is a
//! same-name program with no such evidence.
//!
//! The shell's children decide the read: none is [`ForegroundRead::NoForeground`];
//! exactly one chain that ends in one verified agent, beside nothing else,
//! is a [`ForegroundRead::Candidate`]; anything else is
//! [`ForegroundRead::OtherProcess`], two agents or an agent beside a
//! background job included, since which of them is in front cannot be told.
//! The walk stops at the agent, so its own tool calls never hide it.
//!
//! Command lines are split and checked here and then dropped: no path,
//! argument or process id leaves this module except as the opaque
//! [`ProcessIdentity`] of a verified agent.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tauminus_app::ports::{
    Candidate, CliId, ExitCallback, ExitWatch, ExitWatchError, ForegroundProbe, ForegroundRead,
    ObserverCapability, ProbeRoot, ProcessIdentity, ReadFailure, Unavailable,
};
use tauminus_domain::agent_product::{AgentProduct, EntryKind, by_entry_point};

/// The products this adapter verifies. Others stay on the legacy badge.
const OBSERVED: [AgentProduct; 2] = [AgentProduct::ClaudeCode, AgentProduct::Codex];

/// How deep a chain of shells, shims and interpreters may go below the root.
const MAX_DEPTH: usize = 6;

/// How many processes one root's read may inspect.
const MAX_INSPECTED: usize = 32;

/// One process from the system's process list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    pub pid: u32,
    pub parent: u32,
    /// The executable's file name, as the list gives it.
    pub name: String,
}

/// Why a process could not be inspected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    /// It exited, or its id names no process.
    Gone,
    /// The system denied access to it.
    Denied,
    /// The query failed for another reason.
    Failed,
}

/// What one inspection of a live process found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inspected {
    /// The process's creation time, which with its id survives id reuse.
    pub created: u64,
    /// The full path of its executable.
    pub image: String,
    /// Its command line, when asked for.
    pub command_line: Option<String>,
}

/// The system calls a read needs. One process list per batch.
pub(crate) trait System: Send + Sync + 'static {
    /// Every process, from one snapshot. `None` when it could not be taken.
    fn processes(&self) -> Option<Vec<Listed>>;

    /// Opens `pid` once and reads its creation time, its image and, with
    /// `command_line`, its command line.
    fn inspect(&self, pid: u32, command_line: bool) -> Result<Inspected, Refused>;

    /// The product whose vendor's version resource `image` carries, if any.
    fn signed_product(&self, image: &str) -> Option<AgentProduct>;

    /// Registers a one-shot wait for `process` to exit.
    fn watch(
        &self,
        process: ProcessIdentity,
        exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError>;
}

/// The shell a root stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shell {
    pid: u32,
    created: u64,
}

/// The roots this adapter minted, by number.
#[derive(Debug, Default)]
struct Roots {
    next: AtomicU64,
    shells: Mutex<HashMap<u64, Shell>>,
}

impl Roots {
    fn get(&self, root: ProbeRoot) -> Option<Shell> {
        self.shells
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&root.get())
            .copied()
    }
}

/// A root a session holds. Dropping it, when the session ends, forgets it:
/// later reads of it are [`Unavailable::RootUnknown`].
#[derive(Debug)]
pub(crate) struct RootLease {
    id: u64,
    roots: Weak<Roots>,
}

impl RootLease {
    pub(crate) fn root(&self) -> ProbeRoot {
        ProbeRoot::new(self.id)
    }
}

impl Drop for RootLease {
    fn drop(&mut self) {
        if let Some(roots) = self.roots.upgrade() {
            roots
                .shells
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.id);
        }
    }
}

/// The adapter: the roots it minted and the system it reads.
pub(crate) struct Probe<S> {
    system: S,
    roots: Arc<Roots>,
    /// Process lists taken, for tests of the one-list-per-batch rule.
    snapshots: AtomicUsize,
}

impl<S: System> Probe<S> {
    pub(crate) fn new(system: S) -> Self {
        Self {
            system,
            roots: Arc::default(),
            snapshots: AtomicUsize::new(0),
        }
    }

    /// Mints a root for the shell `pid` a session just started, bound to its
    /// creation time. `None` when the shell cannot be inspected.
    pub(crate) fn register(&self, pid: u32) -> Option<RootLease> {
        let created = self.system.inspect(pid, false).ok()?.created;
        let id = self.roots.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.roots
            .shells
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, Shell { pid, created });
        Some(RootLease {
            id,
            roots: Arc::downgrade(&self.roots),
        })
    }

    #[cfg(test)]
    fn snapshots(&self) -> usize {
        self.snapshots.load(Ordering::Relaxed)
    }

    fn read_shell(&self, tree: &Tree, shell: Shell) -> ForegroundRead {
        if !tree.has(shell.pid) {
            return ForegroundRead::Unavailable(Unavailable::RootUnknown);
        }
        match self.system.inspect(shell.pid, false) {
            Ok(found) if found.created == shell.created => {}
            // The id now names another process: the shell ended.
            Ok(_) | Err(Refused::Gone) => {
                return ForegroundRead::Unavailable(Unavailable::RootUnknown);
            }
            Err(Refused::Denied) => {
                return ForegroundRead::Unavailable(Unavailable::AccessDenied);
            }
            Err(Refused::Failed) => return ForegroundRead::Failed(ReadFailure::Identity),
        }
        let mut walk = Walk {
            system: &self.system,
            tree,
            budget: MAX_INSPECTED,
        };
        let found = walk.children(shell.pid, shell.created, 0);
        if found.is_empty() {
            return ForegroundRead::NoForeground;
        }
        match combine(found) {
            Found::Agent(product, process) => match CliId::new(product.id()) {
                Some(cli) => ForegroundRead::Candidate(Candidate { cli, process }),
                None => ForegroundRead::OtherProcess,
            },
            Found::Other => ForegroundRead::OtherProcess,
            Found::Refused(Refused::Denied) => {
                ForegroundRead::Unavailable(Unavailable::AccessDenied)
            }
            Found::Refused(Refused::Failed | Refused::Gone) => {
                ForegroundRead::Failed(ReadFailure::Identity)
            }
        }
    }
}

impl<S: System> ForegroundProbe for Probe<S> {
    fn capability(&self) -> ObserverCapability {
        ObserverCapability::Supported
    }

    fn read(&self, roots: &[ProbeRoot]) -> Vec<ForegroundRead> {
        let shells: Vec<Option<Shell>> = roots.iter().map(|&root| self.roots.get(root)).collect();
        if shells.iter().all(Option::is_none) {
            return vec![ForegroundRead::Unavailable(Unavailable::RootUnknown); roots.len()];
        }
        self.snapshots.fetch_add(1, Ordering::Relaxed);
        let Some(list) = self.system.processes() else {
            return shells
                .iter()
                .map(|shell| match shell {
                    Some(_) => ForegroundRead::Failed(ReadFailure::Snapshot),
                    None => ForegroundRead::Unavailable(Unavailable::RootUnknown),
                })
                .collect();
        };
        let tree = Tree::new(list);
        shells
            .into_iter()
            .map(|shell| match shell {
                Some(shell) => self.read_shell(&tree, shell),
                None => ForegroundRead::Unavailable(Unavailable::RootUnknown),
            })
            .collect()
    }

    fn watch_exit(
        &self,
        process: ProcessIdentity,
        exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError> {
        self.system.watch(process, exited)
    }
}

/// One process list, indexed by parent once per batch.
struct Tree {
    names: HashMap<u32, String>,
    children: HashMap<u32, Vec<u32>>,
}

impl Tree {
    fn new(list: Vec<Listed>) -> Self {
        let mut names = HashMap::with_capacity(list.len());
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for entry in list {
            // The idle process lists itself as its own parent.
            if entry.pid != entry.parent {
                children.entry(entry.parent).or_default().push(entry.pid);
            }
            names.insert(entry.pid, entry.name.to_ascii_lowercase());
        }
        Self { names, children }
    }

    fn has(&self, pid: u32) -> bool {
        self.names.contains_key(&pid)
    }
}

/// What a chain below the root led to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Found {
    Agent(AgentProduct, ProcessIdentity),
    Other,
    Refused(Refused),
}

/// What a process is, by its own evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Agent(AgentProduct),
    /// Something an agent may run below: a shell, a shim's `cmd.exe`, or
    /// Node running Codex's script, whose native child is the agent.
    Wrapper,
    Other,
}

struct Walk<'a, S> {
    system: &'a S,
    tree: &'a Tree,
    budget: usize,
}

impl<S: System> Walk<'_, S> {
    /// What each live child of `parent` leads to. A child created before
    /// its parent is no child: its parent id was reused.
    fn children(&mut self, parent: u32, parent_created: u64, depth: usize) -> Vec<Found> {
        let Some(pids) = self.tree.children.get(&parent) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for &pid in pids {
            if let Some(result) = self.process(pid, parent_created, depth) {
                found.push(result);
            }
        }
        found
    }

    /// What `pid` leads to, or `None` when it is gone or no real child.
    fn process(&mut self, pid: u32, parent_created: u64, depth: usize) -> Option<Found> {
        let name = self.tree.names.get(&pid).map_or("", String::as_str);
        if !interesting(name) {
            // Not inspected, beyond telling a real child from a reused id.
            return self.alive_child(pid, parent_created).map(|()| Found::Other);
        }
        if self.budget == 0 {
            return Some(Found::Other);
        }
        self.budget -= 1;
        let inspected = match self.system.inspect(pid, wants_arguments(name)) {
            Ok(inspected) => inspected,
            Err(Refused::Gone) => return None,
            Err(refused) => return Some(Found::Refused(refused)),
        };
        if inspected.created < parent_created {
            return None;
        }
        let arguments = inspected
            .command_line
            .as_deref()
            .map(split_command_line)
            .unwrap_or_default();
        let kind = identify(&inspected.image, &arguments, |image| {
            self.system.signed_product(image)
        });
        Some(match kind {
            Kind::Agent(product) => {
                Found::Agent(product, ProcessIdentity::new(pid, inspected.created))
            }
            Kind::Other => Found::Other,
            Kind::Wrapper if depth + 1 >= MAX_DEPTH => Found::Other,
            Kind::Wrapper => {
                let below = self.children(pid, inspected.created, depth + 1);
                if below.is_empty() {
                    // A shell at its own prompt, or a shim still starting.
                    Found::Other
                } else {
                    combine(below)
                }
            }
        })
    }

    fn alive_child(&mut self, pid: u32, parent_created: u64) -> Option<()> {
        if self.budget == 0 {
            return Some(());
        }
        self.budget -= 1;
        match self.system.inspect(pid, false) {
            Ok(inspected) if inspected.created < parent_created => None,
            Err(Refused::Gone) => None,
            // Unreadable or not: some process runs there.
            Ok(_) | Err(_) => Some(()),
        }
    }
}

/// Exactly one agent beside nothing else is that agent. Two agents, or an
/// agent beside another process, cannot be told apart: another process.
fn combine(found: Vec<Found>) -> Found {
    let mut agent = None;
    let mut agents = 0;
    let mut other = false;
    let mut refused = None;
    for item in found {
        match item {
            Found::Agent(product, process) => {
                agents += 1;
                agent = Some((product, process));
            }
            Found::Other => other = true,
            Found::Refused(reason) => {
                refused = Some(match (refused, reason) {
                    (Some(Refused::Denied), _) | (_, Refused::Denied) => Refused::Denied,
                    _ => reason,
                });
            }
        }
    }
    match (agent, agents, other, refused) {
        (Some((product, process)), 1, false, None) => Found::Agent(product, process),
        (None, _, _, Some(reason)) if !other => Found::Refused(reason),
        _ => Found::Other,
    }
}

/// The lowercase list names worth inspecting: an agent, a wrapper.
fn interesting(name: &str) -> bool {
    matches!(
        name,
        "claude.exe" | "codex.exe" | "node.exe" | "cmd.exe" | "powershell.exe" | "pwsh.exe"
    )
}

/// Whether identifying a process of this list name needs its arguments.
fn wants_arguments(name: &str) -> bool {
    matches!(name, "claude.exe" | "codex.exe" | "node.exe")
}

/// What a process is, from its image path and arguments (`arguments[0]` is
/// the program). `signed` reads an image's version resource.
fn identify(
    image: &str,
    arguments: &[String],
    signed: impl FnOnce(&str) -> Option<AgentProduct>,
) -> Kind {
    // The catalog's entries are lowercase; Windows paths ignore case.
    let lower = image.to_ascii_lowercase();
    let name = lower.rsplit(['\\', '/']).next().unwrap_or_default();
    let rest = arguments.get(1..).unwrap_or_default();
    if let Some(product) = observed(by_entry_point(&lower, EntryKind::Native)) {
        return agent(product, rest);
    }
    match name {
        // Its own installer's copy has no catalog path; its version
        // resource names it.
        "claude.exe" if signed(image) == Some(AgentProduct::ClaudeCode) => {
            agent(AgentProduct::ClaudeCode, rest)
        }
        "cmd.exe" | "powershell.exe" | "pwsh.exe" => Kind::Wrapper,
        "node.exe" => node(rest),
        _ => Kind::Other,
    }
}

/// Node with its arguments after the program: the script is the first
/// argument that is not an option.
fn node(arguments: &[String]) -> Kind {
    let Some(at) = arguments.iter().position(|a| !a.starts_with('-')) else {
        return Kind::Other;
    };
    let script = arguments[at].to_ascii_lowercase();
    match observed(by_entry_point(&script, EntryKind::Script)) {
        // The npm package before 2.1.113 runs in Node itself.
        Some(AgentProduct::ClaudeCode) => agent(AgentProduct::ClaudeCode, &arguments[at + 1..]),
        // `codex.js` starts the native `codex.exe`, which is the agent.
        Some(AgentProduct::Codex) => Kind::Wrapper,
        _ => Kind::Other,
    }
}

fn observed(mut products: impl Iterator<Item = AgentProduct>) -> Option<AgentProduct> {
    products.find(|product| OBSERVED.contains(product))
}

fn agent(product: AgentProduct, arguments: &[String]) -> Kind {
    if one_shot(product, arguments) {
        Kind::Other
    } else {
        Kind::Agent(product)
    }
}

/// Whether these arguments run a command that does not open the
/// interactive session. A subcommand counts only as the first argument; a
/// flag anywhere before `--`. What is not listed is taken as interactive,
/// and the observer still needs a run's own interactive evidence.
fn one_shot(product: AgentProduct, arguments: &[String]) -> bool {
    let (flags, commands): (&[&str], &[&str]) = match product {
        // `claude --help` on 2.1.355.
        AgentProduct::ClaudeCode => (
            &[
                "-p",
                "--print",
                "-v",
                "--version",
                "-h",
                "--help",
                "--bg",
                "--background",
            ],
            &[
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
        ),
        // `codex --help` on 0.179.0. `-p` is its profile, not a print mode.
        AgentProduct::Codex => (
            &["-h", "--help", "-V", "--version"],
            &[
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
        ),
        _ => return false,
    };
    if arguments
        .first()
        .is_some_and(|first| commands.contains(&first.as_str()))
    {
        return true;
    }
    arguments
        .iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| flags.contains(&a.split('=').next().unwrap_or(a)))
}

/// Splits a Windows command line the way the C runtime does for `argv`:
/// the program name ends at the next quote or space with no escapes, then
/// spaces and tabs separate arguments, quotes group, `2n` backslashes before
/// a quote are `n` backslashes, `2n + 1` are `n` and a literal quote, and
/// `""` inside quotes is a literal quote.
pub(crate) fn split_command_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut arguments = Vec::new();
    let mut i = 0;
    // The program name.
    let mut program = String::new();
    if chars.first() == Some(&'"') {
        i = 1;
        while i < chars.len() && chars[i] != '"' {
            program.push(chars[i]);
            i += 1;
        }
        i += 1;
    } else {
        while i < chars.len() && !matches!(chars[i], ' ' | '\t') {
            program.push(chars[i]);
            i += 1;
        }
    }
    arguments.push(program);
    loop {
        while i < chars.len() && matches!(chars[i], ' ' | '\t') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let mut argument = String::new();
        let mut quoted = false;
        while i < chars.len() {
            match chars[i] {
                ' ' | '\t' if !quoted => break,
                '\\' => {
                    let start = i;
                    while i < chars.len() && chars[i] == '\\' {
                        i += 1;
                    }
                    let count = i - start;
                    if i < chars.len() && chars[i] == '"' {
                        argument.extend(std::iter::repeat_n('\\', count / 2));
                        if count % 2 == 1 {
                            argument.push('"');
                            i += 1;
                        }
                    } else {
                        argument.extend(std::iter::repeat_n('\\', count));
                    }
                    continue;
                }
                '"' if quoted && chars.get(i + 1) == Some(&'"') => {
                    argument.push('"');
                    i += 2;
                    continue;
                }
                '"' => quoted = !quoted,
                c => argument.push(c),
            }
            i += 1;
        }
        arguments.push(argument);
    }
    arguments
}

#[cfg(test)]
mod tests;
