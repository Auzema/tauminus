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
//! shell, `cmd.exe` running a shim, a launcher with a product's file name,
//! or Node running a catalog entry point.
//! A child counts only when it was created no earlier than its parent, so a
//! parent id that the system reused never adopts an older process, and only
//! on the shell's own console: `Start-Process` gives a program a window of
//! its own and `Start-Job` a hidden one, which are not this pane.
//!
//! A process is an agent only by evidence beyond its name: its image is a
//! catalog native entry point, or a `claude.exe` whose version resource
//! names Claude Code and its vendor. Node is a generic interpreter: it
//! counts only when it runs a catalog script, and for Codex the native
//! `codex.exe` it starts carries the identity. A one-shot invocation
//! (`--help`, `--version`, `claude -p`, `codex exec` and the other commands
//! that do not open the interactive session) is another process, as is a
//! same-name program with no such evidence, unless that very product runs
//! below it: then it is a launcher, as Scoop's shims are.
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
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use tauminus_app::ports::{
    ExitCallback, ExitWatch, ExitWatchError, ForegroundProbe, ForegroundRead, ObserverCapability,
    ProbeRoot, ProcessIdentity, ReadFailure, Unavailable,
};
use tauminus_domain::agent_product::evidence;
use tauminus_domain::agent_product::{AgentProduct, EntryKind, by_entry_point_ignoring_case};

use super::identity::{Kind, Run, agent, launcher, node, observed, verified_read};
pub(crate) use super::roots::RootLease;
use super::roots::{Roots, Shell};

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
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Inspected {
    /// The process's creation time, which with its id survives id reuse.
    pub created: u64,
    /// The full path of its executable.
    pub image: String,
    /// Its command line, when asked for.
    pub command_line: Option<String>,
    /// The id of the process that hosts its console, where it has one.
    pub console: Option<u32>,
}

/// Without the image path and the command line, which can hold a prompt.
impl fmt::Debug for Inspected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inspected")
            .field("created", &self.created)
            .field("console", &self.console)
            .finish_non_exhaustive()
    }
}

/// The system calls a read needs. One process list per batch.
pub(crate) trait System: Send + Sync + 'static {
    /// Every process, from one snapshot. `None` when it could not be taken.
    fn processes(&self) -> Option<Vec<Listed>>;

    /// Opens `pid` once and reads its creation time, its image and, with
    /// `command_line`, its command line.
    fn inspect(&self, pid: u32, command_line: bool) -> Result<Inspected, Refused>;

    /// Whether the observer can rely on this system: its terminal must pass
    /// the mode switches a CLI makes through to the session's output.
    fn capability(&self) -> ObserverCapability {
        ObserverCapability::Supported
    }

    /// The product whose vendor's version resource `image` carries, if any.
    fn signed_product(&self, image: &str) -> Option<AgentProduct>;

    /// Registers a one-shot wait for `process` to exit.
    fn watch(
        &self,
        process: ProcessIdentity,
        exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError>;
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
        Some(self.roots.mint(Shell { pid, created }))
    }

    #[cfg(test)]
    fn snapshots(&self) -> usize {
        self.snapshots.load(Ordering::Relaxed)
    }

    fn read_shell(&self, tree: &Tree, shell: Shell) -> ForegroundRead {
        if !tree.has(shell.pid) {
            return ForegroundRead::Unavailable(Unavailable::RootUnknown);
        }
        let console = match self.system.inspect(shell.pid, false) {
            Ok(found) if found.created == shell.created => found.console,
            // The id now names another process: the shell ended.
            Ok(_) | Err(Refused::Gone) => {
                return ForegroundRead::Unavailable(Unavailable::RootUnknown);
            }
            Err(Refused::Denied) => {
                return ForegroundRead::Unavailable(Unavailable::AccessDenied);
            }
            Err(Refused::Failed) => return ForegroundRead::Failed(ReadFailure::Identity),
        };
        let mut walk = Walk {
            system: &self.system,
            tree,
            console,
            budget: MAX_INSPECTED,
        };
        let found = walk.children(shell.pid, shell.created, 0);
        if found.is_empty() {
            return ForegroundRead::NoForeground;
        }
        match combine(found) {
            Found::Agent(product, run, process) => verified_read(product, run, process),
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
        self.system.capability()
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
    Agent(AgentProduct, Run, ProcessIdentity),
    Other,
    Refused(Refused),
}

struct Walk<'a, S> {
    system: &'a S,
    tree: &'a Tree,
    /// The console of the pane's shell.
    console: Option<u32>,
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
        if !self.child(&inspected, parent_created) {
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
            Kind::Agent(product, run) => {
                Found::Agent(product, run, ProcessIdentity::new(pid, inspected.created))
            }
            Kind::Other => Found::Other,
            Kind::Wrapper if depth + 1 >= MAX_DEPTH => Found::Other,
            Kind::Wrapper => {
                let below = self.children(pid, inspected.created, depth + 1);
                if below.is_empty() && posix_shell(name) {
                    // A POSIX shell at its own prompt, as the one Git
                    // Bash's launcher starts below the pane's root: no
                    // command is in front.
                    return None;
                }
                if below.is_empty() {
                    // A Windows shell at its own prompt, or a shim still
                    // starting.
                    Found::Other
                } else {
                    match combine(below) {
                        // An unverified Claude Code whose MCP server is
                        // Codex is no launcher of Codex.
                        Found::Agent(product, ..) if !may_launch(name, product) => Found::Other,
                        found => found,
                    }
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
            Ok(inspected) if !self.child(&inspected, parent_created) => None,
            Err(Refused::Gone) => None,
            // Unreadable or not: some process runs there.
            Ok(_) | Err(_) => Some(()),
        }
    }

    /// Whether `inspected` is a real child, on the pane's console. One whose
    /// console is not known counts.
    fn child(&self, inspected: &Inspected, parent_created: u64) -> bool {
        let elsewhere = matches!(
            (self.console, inspected.console),
            (Some(ours), Some(theirs)) if ours != theirs
        );
        inspected.created >= parent_created && !elsewhere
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
            Found::Agent(product, run, process) => {
                agents += 1;
                agent = Some((product, run, process));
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
        (Some((product, run, process)), 1, false, None) => Found::Agent(product, run, process),
        (None, _, _, Some(reason)) if !other => Found::Refused(reason),
        _ => Found::Other,
    }
}

/// The lowercase list names worth inspecting: an agent, a wrapper.
fn interesting(name: &str) -> bool {
    windows_shell(name) || posix_shell(name) || wants_arguments(name) || launcher(name)
}

/// A Windows shell, which runs what is typed as its children.
fn windows_shell(name: &str) -> bool {
    matches!(name, "cmd.exe" | "powershell.exe" | "pwsh.exe" | "nu.exe")
}

/// A POSIX shell built for Windows (Git Bash, MSYS2, Cygwin). Git Bash's
/// `bin\bash.exe` is a launcher that starts `usr\bin\bash.exe`, and a
/// fork there is a new process of the same image: what is typed runs
/// below one or more of them.
fn posix_shell(name: &str) -> bool {
    matches!(
        name,
        "bash.exe" | "sh.exe" | "dash.exe" | "zsh.exe" | "fish.exe"
    )
}

/// Whether identifying a process of this list name needs its arguments:
/// Node, and the native images the observed products' slots name.
fn wants_arguments(name: &str) -> bool {
    name == "node.exe" || agent_image(name)
}

/// Whether an observed product's binary has this list name.
fn agent_image(name: &str) -> bool {
    agent_images().iter().any(|(image, _)| image == name)
}

/// Whether a wrapper of this list name may have started `product`: any
/// but a program with only other products' file names.
fn may_launch(name: &str, product: AgentProduct) -> bool {
    !agent_image(name)
        || agent_images()
            .iter()
            .any(|(image, owner)| image == name && *owner == product)
}

/// The file names of the observed products' native entry points and
/// signed binaries, lowercase, from their evidence slots.
fn agent_images() -> &'static [(String, AgentProduct)] {
    static IMAGES: OnceLock<Vec<(String, AgentProduct)>> = OnceLock::new();
    IMAGES.get_or_init(|| {
        let mut images = Vec::new();
        for (product, presence) in evidence::observed() {
            let natives = product.profile().entry_points.known().unwrap_or_default();
            let names = natives
                .iter()
                .filter(|entry| entry.kind == EntryKind::Native)
                .filter_map(|entry| entry.path.rsplit('/').next())
                .chain(presence.signer.map(|signer| signer.image));
            for name in names {
                let image = (name.to_ascii_lowercase(), product);
                if !images.contains(&image) {
                    images.push(image);
                }
            }
        }
        images
    })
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
    if let Some((product, _)) = observed(by_entry_point_ignoring_case(image, EntryKind::Native)) {
        return agent(product, rest);
    }
    // A vendor installer's copy has no catalog path; its version resource
    // names it.
    let vendor_copy =
        evidence::observed().find(|(_, presence)| presence.signer.is_some_and(|s| s.image == name));
    if let Some((product, _)) = vendor_copy
        && signed(image) == Some(product)
    {
        return agent(product, rest);
    }
    match name {
        _ if windows_shell(name) => Kind::Wrapper,
        // `System32\bash.exe` is WSL's launcher: what runs there is not
        // this machine's process tree.
        _ if posix_shell(name) && !lower.contains(r"\windows\system32\") => Kind::Wrapper,
        "node.exe" => node(rest),
        // An unverified program with a product's name may be its shim.
        _ if launcher(name) || agent_image(name) => Kind::Wrapper,
        _ => Kind::Other,
    }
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
