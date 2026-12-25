// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Each product's adapter evidence, in its own slot (#1061).
//!
//! A slot is one file in `evidence/`, named by the product's stable id:
//! `evidence/claude-code.rs` holds `EVIDENCE` for Claude Code. The build
//! script collects the directory, so adding or changing one product's
//! adapter never edits a table another product's change also edits.
//!
//! A slot says how a process adapter tells this product's live,
//! interactive run from everything else that shares its process
//! ([`Presence`]), with the cases every adapter's checks run, and records
//! what was measured, per operating system ([`Outcome`]). A product with no
//! [`Presence`] is never an observed run: a product with a foreground key
//! keeps the badge-only fallback (ADR 0051), and any other shows nothing.
//! [`results_table`] assembles every slot's rows into one report.

use std::fmt::Write as _;

use super::{AgentProduct, Key, Platform};

/// One product's slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evidence {
    pub product: AgentProduct,
    /// How a process adapter verifies a run. `None`: not verified yet.
    pub presence: Option<Presence>,
    /// What was measured, one row per operating system and version.
    pub results: &'static [Outcome],
}

/// What tells this product's interactive run from the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presence {
    pub one_shot: OneShot,
    /// A native binary whose version resource names the product and its
    /// vendor, for an install the catalog has no path for.
    pub signer: Option<Signer>,
    /// What tells a Linux process of the product whose executable is at no
    /// catalog path: a binary in a folder other programs share, or a Python
    /// interpreter.
    pub process: Option<ProcessEvidence>,
    /// What Node running one of the product's scripts is.
    pub node: NodeRole,
    /// File names, lowercase, of launchers that start the product's run as
    /// a child and stay its parent, such as a Python console script's
    /// `aider.exe`. An adapter looks below one; it proves nothing itself.
    pub launchers: &'static [&'static str],
    /// Whether Node running its script replaces its own arguments with a
    /// process title, as Pi does. On Linux `/proc/<pid>/cmdline` then holds
    /// only the title: the run is the product only while it starts, so an
    /// adapter that reads arguments there never counts it.
    pub retitles: bool,
    /// Every [`Check`], each once.
    pub cases: &'static [Case],
}

/// Arguments that run a command which does not open the interactive
/// session, from the product's own `--help`. A command counts only as the
/// first argument that is no option or option's value; a flag anywhere
/// before `--`, with or without `=value`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OneShot {
    /// Where the lists come from: the help text of one version.
    pub source: &'static str,
    pub flags: &'static [&'static str],
    pub commands: &'static [&'static str],
    /// Flags that are one-shot only with some values, as `--mode json`
    /// beside an interactive `--mode text`: the flag, then those values.
    /// The value follows as `--mode=json` or as the next argument.
    pub values: &'static [(&'static str, &'static [&'static str])],
    /// Options whose next argument is their value, required or optional, so
    /// it is never the command: `--profile review`. One not listed is read
    /// both ways, and a command after it counts.
    pub takes_value: &'static [&'static str],
    /// The letters of the short flags that take no value: `cp` reads
    /// `-cp` as `-c -p`. A letter not listed ends a group.
    pub switches: &'static str,
    /// What a prompt given as the first argument starts.
    pub prompt: Prompt,
}

/// What a prompt given as the first argument, not a command, starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    /// The interactive session, seeded with it.
    Interactive,
    /// One answer and an exit, unless one of these flags asks for the
    /// interactive session.
    OneShotUnless(&'static [&'static str]),
}

impl OneShot {
    /// Whether `arguments`, after the program, run a one-shot command.
    /// Anything not listed is interactive, as the product's default is.
    #[must_use]
    pub fn matches(&self, arguments: &[String]) -> bool {
        let options: Vec<&str> = arguments
            .iter()
            .map(String::as_str)
            .take_while(|a| *a != "--")
            .collect();
        if self.runs_command(&options) {
            return true;
        }
        let name = |a: &str| a.split('=').next().unwrap_or(a).to_owned();
        if options
            .iter()
            .any(|a| self.flags.contains(&name(a).as_str()) || self.groups_flag(a))
        {
            return true;
        }
        let valued = options.iter().enumerate().any(|(at, a)| {
            self.values.iter().any(|(flag, values)| {
                let value = match a.split_once('=') {
                    Some((given, value)) if given == *flag => Some(value),
                    None if a == flag => options.get(at + 1).copied(),
                    _ => None,
                };
                value.is_some_and(|v| values.contains(&v))
            })
        });
        if valued {
            return true;
        }
        match self.prompt {
            Prompt::Interactive => false,
            Prompt::OneShotUnless(interactive) => {
                arguments.first().is_some_and(|a| !a.starts_with('-'))
                    && !options
                        .iter()
                        .any(|a| interactive.contains(&name(a).as_str()))
            }
        }
    }

    /// Whether the first positional argument is a one-shot command.
    fn runs_command(&self, arguments: &[&str]) -> bool {
        let mut rest = arguments.iter().peekable();
        while let Some(argument) = rest.next() {
            if !argument.starts_with('-') {
                return self.commands.contains(argument);
            }
            // `--model=opus` holds its own value.
            if argument.contains('=') {
                continue;
            }
            if let Some(next) = rest.next_if(|next| !next.starts_with('-'))
                && !self.takes_value.contains(argument)
                && self.commands.contains(next)
            {
                return true;
            }
        }
        false
    }

    /// Whether `argument` is a group of short flags with a one-shot one.
    fn groups_flag(&self, argument: &str) -> bool {
        argument.strip_prefix('-').is_some_and(|letters| {
            letters
                .chars()
                .take_while(|&letter| self.switches.contains(letter))
                .any(|letter| self.flags.contains(&format!("-{letter}").as_str()))
        })
    }
}

/// A vendor's native binary, by its file name and version resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Signer {
    /// The image's file name, lowercase: `claude.exe`.
    pub image: &'static str,
    pub product_name: &'static str,
    pub company: &'static str,
}

/// Evidence a Linux process carries beyond its executable's name. Each path is
/// written as an [`EntryPoint`](super::EntryPoint) path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessEvidence {
    /// A binary of the file name `image` that keeps `file` open, a file of
    /// the product's own such as its session store. Another program of that
    /// name opens its own files; until this one is open the process is no
    /// run.
    OpenFile {
        image: &'static str,
        file: &'static str,
    },
    /// Python running one of these console scripts, links followed. Each
    /// lies in an environment made for the product's package alone.
    PythonScript(&'static [&'static str]),
    /// The product's own Python, at `interpreter`, running the installer's
    /// launcher with `-I -c`: a text that holds the whole line `line`. The
    /// product's arguments follow it.
    PythonInline {
        interpreter: &'static str,
        line: &'static str,
    },
}

/// What Node is when it runs one of the product's scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeRole {
    /// The product has no Node script.
    None,
    /// The script is the interactive session.
    Agent,
    /// The script starts a native child, which is the session.
    Launcher,
}

/// A case every process adapter's checks run, for every observed product.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Check {
    /// The product started at the prompt: a run.
    InteractiveEntry,
    /// Started through a shim or wrapper, with the run in a child.
    WrapperChild,
    /// The product's file name with no version resource or catalog path.
    MissingVersion,
    /// Another program with the same file name.
    SameName,
    /// Node or another interpreter running something else.
    GenericInterpreter,
    /// `--help` or `--version`.
    HelpVersion,
    /// A long one-shot command, such as a server.
    LongOneShot,
    /// The product beside a background job of the same shell.
    BackgroundJob,
    /// A helper the run starts below it: still the run.
    Helper,
    /// A command that prints the product's output or names it.
    CopiedOutput,
    /// The run exits: the shell is idle again.
    VerifiedExit,
}

impl Check {
    pub const ALL: [Self; 11] = [
        Self::InteractiveEntry,
        Self::WrapperChild,
        Self::MissingVersion,
        Self::SameName,
        Self::GenericInterpreter,
        Self::HelpVersion,
        Self::LongOneShot,
        Self::BackgroundJob,
        Self::Helper,
        Self::CopiedOutput,
        Self::VerifiedExit,
    ];
}

/// One check with its sanitized fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Case {
    pub check: Check,
    pub fixture: Fixture,
}

/// The processes below a local shell at its prompt, and the read expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fixture {
    Tree {
        /// Each below the process at its `parent` index; `0` is the shell,
        /// `n` the `n`th process listed here.
        processes: &'static [Proc],
        expect: Expect,
    },
    /// Why this check cannot apply to this product.
    NotApplicable(&'static str),
}

/// One process of a fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proc {
    pub parent: usize,
    pub image: &'static str,
    /// The arguments after the program, as the command line holds them.
    pub arguments: &'static str,
    /// Its version resource names its product and vendor.
    pub signed: bool,
}

/// What the adapter must read for a fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// A run of this product, the process at this index (from 1).
    Run(usize),
    /// Something else in front: no run.
    Other,
    /// A run of the process at this index; after it exits, the prompt.
    RunThenIdle(usize),
}

/// What one product's checks found on one operating system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Outcome {
    pub os: Platform,
    /// The operating system's version.
    pub os_version: &'static str,
    /// The product's version, as `--version` prints it.
    pub version: &'static str,
    /// Found by a host's inventory scan.
    pub inventory: Verdict,
    /// A run observed in a pane, checked by hand.
    pub presence: Verdict,
    /// Its status beyond its process (ADR 0037).
    pub activity: Verdict,
}

/// A measured outcome and its evidence, or why there is none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Passed on a real install.
    Native(&'static str),
    /// Covered by fixtures only.
    Fixture(&'static str),
    Failed(&'static str),
    /// Could not be run here.
    Blocked(&'static str),
    /// Not offered for this product or system.
    Unsupported(&'static str),
}

impl Verdict {
    fn cell(self) -> String {
        let (word, why) = match self {
            Self::Native(why) => ("native pass", why),
            Self::Fixture(why) => ("fixtures only", why),
            Self::Failed(why) => ("failed", why),
            Self::Blocked(why) => ("blocked", why),
            Self::Unsupported(why) => ("unsupported", why),
        };
        format!("{word}: {why}")
    }
}

mod slots {
    #[allow(
        clippy::wildcard_imports,
        reason = "each slot file names the evidence types bare"
    )]
    use super::*;
    include!(concat!(env!("OUT_DIR"), "/evidence_slots.rs"));
}

/// Every slot, by stable id.
#[must_use]
pub fn slots() -> &'static [(&'static str, &'static Evidence)] {
    slots::SLOTS
}

/// A product's slot, where it has one.
#[must_use]
pub fn of(product: AgentProduct) -> Option<&'static Evidence> {
    slots()
        .iter()
        .find(|(_, evidence)| evidence.product == product)
        .map(|(_, evidence)| *evidence)
}

/// The products a process adapter observes: those with a [`Presence`].
pub fn observed() -> impl Iterator<Item = (AgentProduct, &'static Presence)> {
    slots()
        .iter()
        .filter_map(|(_, e)| e.presence.as_ref().map(|p| (e.product, p)))
}

/// How a product's run shows in a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A verified adapter observes its runs.
    Observed,
    /// Its name only, from the legacy foreground key, never a run.
    Badge,
    /// Nothing: no adapter and no foreground key.
    None,
}

/// The one route a product's runs take.
#[must_use]
pub fn route(product: AgentProduct) -> Route {
    if of(product).is_some_and(|e| e.presence.is_some()) {
        Route::Observed
    } else if product.key(Key::Foreground).is_some() {
        Route::Badge
    } else {
        Route::None
    }
}

/// The results report: one row per product and operating system, in
/// catalog order, from the slots. A product with no row says so.
#[must_use]
pub fn results_table() -> String {
    let mut out = String::from(
        "# Agent CLI results\n\n\
         Generated from `crates/tauminus-domain/src/agent_product/evidence/`, one\n\
         file per product (#1061). Do not edit: change the product's file and run\n\
         `cargo xtask bindings`.\n\n\
         Inventory is a host scan finding the install. Presence is a run observed\n\
         in a pane, checked by hand. Activity is status beyond the process\n\
         (ADR 0037). Route is how a run shows: observed by a verified adapter, a\n\
         badge from the legacy foreground key, or nothing.\n\n\
         | Product | Route | OS | Version | Inventory | Presence | Activity |\n\
         | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for product in AgentProduct::ALL {
        let route = match route(product) {
            Route::Observed => "observed",
            Route::Badge => "badge",
            Route::None => "none",
        };
        let rows = of(product).map_or(&[][..], |e| e.results);
        if rows.is_empty() {
            let _ = writeln!(
                out,
                "| {} | {route} | | | not measured | not measured | not measured |",
                product.name()
            );
        }
        for row in rows {
            let os = match row.os {
                Platform::Windows => "Windows",
                Platform::MacOs => "macOS",
                Platform::Linux => "Linux",
            };
            let _ = writeln!(
                out,
                "| {} | {route} | {os} {} | {} | {} | {} | {} |",
                product.name(),
                row.os_version,
                row.version,
                row.inventory.cell(),
                row.presence.cell(),
                row.activity.cell(),
            );
        }
    }
    out
}
