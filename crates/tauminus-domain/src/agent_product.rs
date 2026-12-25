// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The agent CLI products Tauminus can recognize, kept apart from what it may
//! do with them (epic #1042, W4). No I/O.
//!
//! A product has a stable id, a display name, the command names it is known
//! by, the entry points and install sources that can confirm it, the operating
//! systems its vendor supports, the status sources Tauminus reads from it and
//! the channel each install source releases on. A fact not confirmed by the
//! vendor's own documentation or package registry is [`Fact::Unknown`], never a
//! guess.
//!
//! A command name is only a candidate: `agent`, `goose` and `amp` also name
//! other programs, and `pi` named Oh My Pi in its early releases. Identity
//! needs evidence beyond the name, such as a registered entry point.
//!
//! Detection reads this catalog and grants nothing. Launching stays with
//! [`AgentCli`]: a product reaches it only through its explicit `launch`
//! mapping. Every privilege is a separate [`Permit`] that every product
//! records: a launchable product states all five, and a product with no
//! launch adapter has all five off. Permits are declarations that tests
//! check, not a runtime gate. Grants and launch eligibility belong to the
//! launch policy.
//!
//! Saved data keeps its keys. [`Key`] names each older key space (preflight
//! probe groups, which also key host inventory and the saved launch
//! arguments, the foreground badge, screen rule sets, and the records that
//! store an [`AgentCli`] id) so they map to a product and back without
//! rewriting what was saved.

use crate::agent_launch::AgentCli;
use crate::agent_status::Source;

pub mod evidence;

/// One agent CLI product. The order is the catalog's: the first batch, then
/// the two expansion batches of epic #1042.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AgentProduct {
    ClaudeCode,
    Codex,
    HermesAgent,
    Pi,
    OhMyPi,
    OpenCode,
    GeminiCli,
    CursorCli,
    CopilotCli,
    QwenCode,
    KiroCli,
    Goose,
    Aider,
    Amp,
    Cline,
    Kilo,
    Crush,
    Auggie,
}

/// A fact about a product, or that nobody has confirmed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fact<T> {
    Known(T),
    Unknown,
}

impl<T> Fact<T> {
    /// The fact when it is known.
    #[must_use]
    pub fn known(self) -> Option<T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Unknown => None,
        }
    }
}

/// How a command name relates to its product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasKind {
    /// The command the vendor documents.
    Primary,
    /// Another command the same install provides.
    Alternate,
    /// A command only earlier releases provided.
    Historical,
}

/// A command name that suggests a product. Never proof of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Alias {
    /// Lower case, without an extension such as `.exe` or `.cmd`.
    pub command: &'static str,
    pub kind: AliasKind,
    /// Another, unrelated program known to use the same name.
    pub shared_with: Option<&'static str>,
}

/// What runs at an entry point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A native executable shipped inside a package.
    Native,
    /// A script a JavaScript runtime (Node, Bun) runs.
    Script,
    /// A Python console entry point. Its path names no package, so it is
    /// evidence only when a Python interpreter runs it: a native program at
    /// the same path is not the product, which is why [`by_entry_point`]
    /// takes what runs the file. Even then any console script of that name
    /// matches, so a match is a candidate, not a verified run, and the host
    /// inventory never confirms a product by it alone.
    Python,
    /// A Windows batch or `PowerShell` launcher that the vendor's installer
    /// puts in a folder of its own, and that starts the product by a route
    /// the host check does not follow (a release it picks at run time). Its
    /// own path is the evidence, so an entry of this kind names that folder.
    Launcher,
}

/// A file a product's install places, as a trailing path with `/`
/// separators, matched on whole components. A [`VERSION`] component
/// stands for one release version, as the vendor's own installer names a
/// file after it, and a [`RELEASE`] component for one release folder; such
/// an entry point implies the product's [`InstallSource::Vendor`] install.
///
/// A match says the file lies where the product's install puts it, no
/// more, and how strong that is depends on the entry. A `bin/hermes` match
/// alone does not verify Hermes Agent: any Python console script named
/// `hermes` runs from such a path ([`EntryKind::Python`]).
///
/// A known list may be incomplete, so a miss is never evidence that a
/// program is not the product. A fixed trailing path cannot express a file
/// named after its version, such as Claude Code's native installer's
/// `~/.local/share/claude/versions/<version>`: that layout is listed only
/// through a [`VERSION`] component, and one that no entry expresses, such
/// as the plain `~\.local\bin\claude.exe` the same installer places on
/// Windows, is missed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPoint {
    pub kind: EntryKind,
    pub path: &'static str,
}

/// The [`EntryPoint`] component that matches one release version: three
/// dot-separated numbers, as the native installer of Claude Code names
/// each release.
pub const VERSION: &str = "{version}";

/// A path component naming one release folder of a vendor installer,
/// whatever it holds besides the version: `0.154.0-x86_64-unknown-linux-musl`.
/// Any name that is not hidden.
pub const RELEASE: &str = "{release}";

impl EntryPoint {
    /// Whether `path` ends with this entry point on a component boundary.
    /// Separators may be `/` or `\`; case matters. O(n).
    #[must_use]
    pub fn matches(&self, path: &str) -> bool {
        self.captures(path, false).is_some()
    }

    /// [`Self::matches`] with ASCII case ignored, as Windows paths are. O(n).
    #[must_use]
    pub fn matches_ignoring_case(&self, path: &str) -> bool {
        self.captures(path, true).is_some()
    }

    /// The release version a [`VERSION`] component of this entry point
    /// matched in `path`, when it has one and `path` matches. O(n).
    #[must_use]
    pub fn version<'a>(&self, path: &'a str) -> Option<&'a str> {
        self.captures(path, false)?.version
    }

    /// `Some` when `path` matches, with what a [`VERSION`] component held.
    fn captures<'a>(&self, path: &'a str, fold: bool) -> Option<Captured<'a>> {
        let mut have = path.rsplit(['/', '\\']);
        let mut version = None;
        for want in self.path.rsplit('/') {
            let part = have.next()?;
            if want == VERSION {
                release(part).then_some(())?;
                version = Some(part);
            } else if want == RELEASE {
                (!part.is_empty() && !part.starts_with('.')).then_some(())?;
            } else if !(part == want || fold && part.eq_ignore_ascii_case(want)) {
                return None;
            }
        }
        Some(Captured { version })
    }
}

/// What a matching path held for an entry point's placeholders.
struct Captured<'a> {
    version: Option<&'a str>,
}

/// Three dot-separated numbers and nothing else.
fn release(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Where a vendor publishes a product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallSource {
    /// An npm package.
    Npm(&'static str),
    /// A Homebrew formula.
    HomebrewFormula(&'static str),
    /// A Homebrew cask.
    HomebrewCask(&'static str),
    /// A Python Package Index (`PyPI`) package.
    PyPi(&'static str),
    /// A `WinGet` package id.
    WinGet(&'static str),
    /// The vendor's own install script or installer.
    Vendor,
}

/// Where newer releases of an install source appear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// An npm dist-tag, such as `latest`.
    NpmTag(&'static str),
    /// The Homebrew formula or cask version.
    Homebrew,
    /// The newest `PyPI` release.
    PyPi,
    /// The `WinGet` manifest version.
    WinGet,
    /// The product updates itself.
    SelfUpdate,
}

/// One install source and its release channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Install {
    pub source: InstallSource,
    pub channel: Fact<Channel>,
}

/// An operating system a product may run on natively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    Windows,
    MacOs,
    Linux,
}

impl Platform {
    pub const ALL: [Self; 3] = [Self::Windows, Self::MacOs, Self::Linux];
}

/// Whether a product runs natively on a platform, as its vendor says.
/// A Windows product that needs WSL is unsupported on Windows: WSL is a
/// Linux host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Supported,
    Unsupported,
    Unknown,
}

/// Native support per platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Platforms {
    pub windows: Os,
    pub macos: Os,
    pub linux: Os,
}

impl Platforms {
    #[must_use]
    pub const fn on(&self, platform: Platform) -> Os {
        match platform {
            Platform::Windows => self.windows,
            Platform::MacOs => self.macos,
            Platform::Linux => self.linux,
        }
    }
}

/// Whether Tauminus may do something with a product. Every product records
/// every permit: a launchable product states each one, and a product with no
/// launch adapter gets every one off from the catalog's `detected` entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permit {
    Supported,
    NotSupported,
}

/// The most Tauminus may do with a product, beyond recognizing it, as a
/// declaration. Nothing reads a permit at runtime: tests hold the capability
/// matrix and the launch adapter inside it, so turning one off fails those
/// tests until the code stops doing it, and stops nothing by itself. Work
/// that needs a runtime gate, such as #1040, enforces it where it acts and
/// does not rely on flipping a permit here. A permit is never a grant: the
/// matrix, the adapter and the launch policy still decide per host, version
/// and user, and may do less.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permits {
    /// Starting it through its [`AgentCli`] launch adapter.
    pub launch: Permit,
    /// Offering to install it on a host.
    pub install: Permit,
    /// Comparing an installed copy with its release channel to report a
    /// newer release. Tauminus never runs the update.
    pub update: Permit,
    /// Status or pre-tool hooks the launch adapter passes to it.
    pub hooks: Permit,
    /// Mandatory approval settings for supervised (orchestrated) launches.
    pub supervised: Permit,
}

/// Recognition only: every privilege off.
const DETECT_ONLY: Permits = Permits {
    launch: Permit::NotSupported,
    install: Permit::NotSupported,
    update: Permit::NotSupported,
    hooks: Permit::NotSupported,
    supervised: Permit::NotSupported,
};

/// An existing key space that names agents. Each keeps the keys already saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// The catalog's own stable id.
    Product,
    /// A preflight probe group, which also keys a host inventory's agent
    /// sources, release reads and dependency rows, and the saved launch
    /// arguments `agents.{group}Args` (`agents.claudeArgs`,
    /// `agents.geminiArgs`): `claude`, `gemini`.
    ProbeGroup,
    /// The local foreground badge: `claude-code`, `cursor`.
    Foreground,
    /// A built-in screen rule set's `agent`: `claude-code`, `codex`.
    RuleSet,
    /// An [`AgentCli`] id, as workspace files, launch records, the local
    /// launch policy's grants, agent tokens and supervised requests store
    /// it: `claude-code`, `gemini-cli`. Settings ids are not in this space:
    /// the saved launch arguments are keyed by [`Key::ProbeGroup`]. A custom
    /// command has no product.
    LaunchAdapter,
}

/// The keys saved data already uses for a product, where it has any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegacyKeys {
    pub probe_group: Option<&'static str>,
    pub foreground: Option<&'static str>,
    pub rule_set: Option<&'static str>,
    /// The npm package the host check reads the newest release of. One of
    /// the product's npm install sources. `agent_release` matches a read to
    /// a copy by product and package: only a copy of this very package, on
    /// the channel the catalog verified for it, is compared with the read.
    pub release_package: Option<&'static str>,
}

const NO_KEYS: LegacyKeys = LegacyKeys {
    probe_group: None,
    foreground: None,
    rule_set: None,
    release_package: None,
};

/// Everything the catalog knows about one product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub product: AgentProduct,
    /// Stable: saved data and the wire may hold it. Never reused or renamed.
    pub id: &'static str,
    pub name: &'static str,
    pub aliases: &'static [Alias],
    /// The files an install places. Unknown where nobody has confirmed them;
    /// a known list is never empty, and may still miss a layout, so a path
    /// outside it proves nothing.
    pub entry_points: Fact<&'static [EntryPoint]>,
    pub installs: &'static [Install],
    pub platforms: Platforms,
    /// The status sources Tauminus reads from this product beyond its
    /// process. Unknown until measured (ADR 0037).
    pub status: Fact<&'static [Source]>,
    /// The launch adapter, only where one exists.
    pub launch: Option<AgentCli>,
    pub permits: Permits,
    pub keys: LegacyKeys,
}

/// A product whose alias matched a command name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub product: AgentProduct,
    pub alias: Alias,
}

impl AgentProduct {
    /// Every product, in catalog order.
    pub const ALL: [Self; 18] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::HermesAgent,
        Self::Pi,
        Self::OhMyPi,
        Self::OpenCode,
        Self::GeminiCli,
        Self::CursorCli,
        Self::CopilotCli,
        Self::QwenCode,
        Self::KiroCli,
        Self::Goose,
        Self::Aider,
        Self::Amp,
        Self::Cline,
        Self::Kilo,
        Self::Crush,
        Self::Auggie,
    ];

    /// What the catalog holds for this product. O(1).
    #[must_use]
    pub fn profile(self) -> &'static Profile {
        &CATALOG[self as usize]
    }

    /// The stable id.
    #[must_use]
    pub fn id(self) -> &'static str {
        self.profile().id
    }

    /// The name the user sees.
    #[must_use]
    pub fn name(self) -> &'static str {
        self.profile().name
    }

    /// The product a stable id names. O(n) in the catalog.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::from_key(Key::Product, id)
    }

    /// This product's key in `space`, where it has one.
    #[must_use]
    pub fn key(self, space: Key) -> Option<&'static str> {
        let profile = self.profile();
        match space {
            Key::Product => Some(profile.id),
            Key::ProbeGroup => profile.keys.probe_group,
            Key::Foreground => profile.keys.foreground,
            Key::RuleSet => profile.keys.rule_set,
            Key::LaunchAdapter => profile.launch.map(AgentCli::id),
        }
    }

    /// The product a saved key names in `space`. Exact match: a key from
    /// another space, or an unknown or custom key, names none. O(n) in the
    /// catalog.
    #[must_use]
    pub fn from_key(space: Key, key: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|product| product.key(space) == Some(key))
    }

    /// The product a launch adapter belongs to; none for a custom command.
    #[must_use]
    pub fn for_cli(cli: AgentCli) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|product| product.profile().launch == Some(cli))
    }

    /// Whether the vendor supports this product on `platform`.
    #[must_use]
    pub fn on(self, platform: Platform) -> Os {
        self.profile().platforms.on(platform)
    }
}

/// Products whose alias matches `command`, ASCII case ignored, in catalog
/// order. Several can match, and a match is a candidate only: identity
/// needs evidence beyond the name. O(n) in the catalog's aliases.
pub fn candidates(command: &str) -> impl Iterator<Item = Candidate> + '_ {
    CATALOG.iter().flat_map(move |profile| {
        profile
            .aliases
            .iter()
            .filter(move |alias| alias.command.eq_ignore_ascii_case(command))
            .map(|&alias| Candidate {
                product: profile.product,
                alias,
            })
    })
}

/// Candidates for `command` on `platform`: a product its vendor does not
/// support there is left out, one not known to be supported is kept.
pub fn candidates_on(command: &str, platform: Platform) -> impl Iterator<Item = Candidate> + '_ {
    candidates(command).filter(move |c| c.product.on(platform) != Os::Unsupported)
}

/// The products with a known entry point of kind `runner` at the end of
/// `path`, in catalog order. `runner` is what runs the file: `Native` when it
/// is executed itself, `Script` under a JavaScript runtime, `Python` under a
/// Python interpreter. An entry of another kind never matches, so a native
/// `bin/hermes` is not Hermes, and neither is a product whose entry points
/// are unknown. O(n) in the catalog's entry points times the path length.
pub fn by_entry_point(path: &str, runner: EntryKind) -> impl Iterator<Item = AgentProduct> + '_ {
    entry_point_products(path, runner, EntryPoint::matches)
}

/// [`by_entry_point`] with ASCII case ignored, for Windows paths. O(c·n)
/// for c catalog entry points and a path of n bytes.
pub fn by_entry_point_ignoring_case(
    path: &str,
    runner: EntryKind,
) -> impl Iterator<Item = AgentProduct> + '_ {
    entry_point_products(path, runner, EntryPoint::matches_ignoring_case)
}

fn entry_point_products(
    path: &str,
    runner: EntryKind,
    matches: fn(&EntryPoint, &str) -> bool,
) -> impl Iterator<Item = AgentProduct> + '_ {
    CATALOG
        .iter()
        .filter(move |profile| {
            profile
                .entry_points
                .known()
                .unwrap_or_default()
                .iter()
                .any(|e| e.kind == runner && matches(e, path))
        })
        .map(|profile| profile.product)
}

const fn primary(command: &'static str) -> Alias {
    Alias {
        command,
        kind: AliasKind::Primary,
        shared_with: None,
    }
}

const fn alternate(command: &'static str) -> Alias {
    Alias {
        command,
        kind: AliasKind::Alternate,
        shared_with: None,
    }
}

const fn shared(command: &'static str, kind: AliasKind, other: &'static str) -> Alias {
    Alias {
        command,
        kind,
        shared_with: Some(other),
    }
}

const fn node(path: &'static str) -> EntryPoint {
    EntryPoint {
        kind: EntryKind::Script,
        path,
    }
}

const fn native(path: &'static str) -> EntryPoint {
    EntryPoint {
        kind: EntryKind::Native,
        path,
    }
}

const fn launcher(path: &'static str) -> EntryPoint {
    EntryPoint {
        kind: EntryKind::Launcher,
        path,
    }
}

const fn python(path: &'static str) -> EntryPoint {
    EntryPoint {
        kind: EntryKind::Python,
        path,
    }
}

/// An npm package whose `latest` dist-tag carries its releases.
const fn npm(package: &'static str) -> Install {
    Install {
        source: InstallSource::Npm(package),
        channel: Fact::Known(Channel::NpmTag("latest")),
    }
}

const fn formula(name: &'static str) -> Install {
    Install {
        source: InstallSource::HomebrewFormula(name),
        channel: Fact::Known(Channel::Homebrew),
    }
}

const fn cask(name: &'static str) -> Install {
    Install {
        source: InstallSource::HomebrewCask(name),
        channel: Fact::Known(Channel::Homebrew),
    }
}

const fn winget(id: &'static str) -> Install {
    Install {
        source: InstallSource::WinGet(id),
        channel: Fact::Known(Channel::WinGet),
    }
}

/// The vendor's installer, with the update path its documentation names.
const fn vendor(channel: Fact<Channel>) -> Install {
    Install {
        source: InstallSource::Vendor,
        channel,
    }
}

const fn platforms(windows: Os, macos: Os, linux: Os) -> Platforms {
    Platforms {
        windows,
        macos,
        linux,
    }
}

const ALL_THREE: Platforms = platforms(Os::Supported, Os::Supported, Os::Supported);

const fn badge(foreground: &'static str) -> LegacyKeys {
    LegacyKeys {
        foreground: Some(foreground),
        ..NO_KEYS
    }
}

/// A product with no launch adapter: recognized, never launched.
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per catalog field keeps each entry a readable table row"
)]
const fn detected(
    product: AgentProduct,
    id: &'static str,
    name: &'static str,
    aliases: &'static [Alias],
    entry_points: Fact<&'static [EntryPoint]>,
    installs: &'static [Install],
    platforms: Platforms,
    keys: LegacyKeys,
) -> Profile {
    Profile {
        product,
        id,
        name,
        aliases,
        entry_points,
        installs,
        platforms,
        status: Fact::Unknown,
        launch: None,
        permits: DETECT_ONLY,
        keys,
    }
}

/// Facts were checked on 2026-12-22 against the sources named with each
/// product. npm package names, `bin` entries and dist-tags come from
/// `registry.npmjs.org`, Homebrew names from `formulae.brew.sh`, `PyPI` names
/// from `pypi.org`. A platform counts as supported when the vendor states it or
/// documents a native installer for it; WSL alone does not count for Windows.
/// The status sources, launch adapters and permits of the four launchable
/// products restate what the capability matrix, the launch adapter and the
/// built-in rule sets already do, and tests hold them together.
static CATALOG: [Profile; 18] = [
    // https://code.claude.com/docs/en/setup: native installer that updates
    // itself, npm, Homebrew cask `claude-code`, WinGet `Anthropic.ClaudeCode`;
    // macOS 13+, Windows 10 1809+, Ubuntu 20.04+, Debian 10+, Alpine 3.19+.
    // npm `bin`: `cli.js` in 0.2.33 to 2.1.112, `bin/claude.exe` from 2.1.113.
    // The native installer keeps each release at
    // `~/.local/share/claude/versions/<version>` behind a `~/.local/bin/claude`
    // link on macOS and Linux, as the foreground badge already reads it. On
    // Windows it places a plain `~\.local\bin\claude.exe`, a name any program
    // could have, so that path is not listed: its version resource or version
    // check has to say what it is.
    Profile {
        product: AgentProduct::ClaudeCode,
        id: "claude-code",
        name: "Claude Code",
        aliases: &[primary("claude")],
        entry_points: Fact::Known(&[
            node("node_modules/@anthropic-ai/claude-code/cli.js"),
            native("node_modules/@anthropic-ai/claude-code/bin/claude.exe"),
            native(".local/share/claude/versions/{version}"),
            // The Linux x64 package's binary (`npm pack`, 2.1.355).
            native("node_modules/@anthropic-ai/claude-code-linux-x64/claude"),
        ]),
        installs: &[
            vendor(Fact::Known(Channel::SelfUpdate)),
            npm("@anthropic-ai/claude-code"),
            cask("claude-code"),
            winget("Anthropic.ClaudeCode"),
        ],
        platforms: ALL_THREE,
        status: Fact::Known(&[Source::Screen, Source::Osc7501, Source::Hook]),
        launch: Some(AgentCli::ClaudeCode),
        permits: Permits {
            launch: Permit::Supported,
            install: Permit::NotSupported,
            update: Permit::Supported,
            hooks: Permit::Supported,
            supervised: Permit::Supported,
        },
        keys: LegacyKeys {
            probe_group: Some("claude"),
            foreground: Some("claude-code"),
            rule_set: Some("claude-code"),
            release_package: Some("@anthropic-ai/claude-code"),
        },
    },
    // https://github.com/openai/codex: install script (no self-update
    // documented), npm, Homebrew cask `codex`; macOS, Linux and Windows.
    // npm `bin`: `bin/codex.js` from 0.1.2504211509. It starts the native
    // `vendor/<target>/bin/codex.exe` of the platform package npm installs
    // beside it (`@openai/codex-win32-x64` in 0.179.0), or of its own
    // `vendor` folder when there is none (`bin/codex.js`,
    // `findCodexExecutable`).
    Profile {
        product: AgentProduct::Codex,
        id: "codex",
        name: "Codex",
        aliases: &[primary("codex")],
        entry_points: Fact::Known(&[
            node("node_modules/@openai/codex/bin/codex.js"),
            native(
                "node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe",
            ),
            native(
                "node_modules/@openai/codex-win32-arm64/vendor/aarch64-pc-windows-msvc/bin/codex.exe",
            ),
            native("node_modules/@openai/codex/vendor/x86_64-pc-windows-msvc/bin/codex.exe"),
            native("node_modules/@openai/codex/vendor/aarch64-pc-windows-msvc/bin/codex.exe"),
            // The standalone installer's release (Linux, 0.154.0; Windows,
            // 0.175.0, whose older layout has no `bin`).
            native(".codex/packages/standalone/releases/{release}/bin/codex"),
            native(".codex/packages/standalone/releases/{release}/bin/codex.exe"),
            native(".codex/packages/standalone/releases/{release}/codex.exe"),
            // The Linux x64 package's binary (`npm pack`, 0.154.0).
            native(
                "node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex",
            ),
        ]),
        installs: &[vendor(Fact::Unknown), npm("@openai/codex"), cask("codex")],
        platforms: ALL_THREE,
        status: Fact::Known(&[Source::Screen, Source::Osc7501]),
        launch: Some(AgentCli::Codex),
        permits: Permits {
            launch: Permit::Supported,
            install: Permit::NotSupported,
            update: Permit::Supported,
            hooks: Permit::Supported,
            supervised: Permit::Supported,
        },
        keys: LegacyKeys {
            probe_group: Some("codex"),
            foreground: Some("codex"),
            rule_set: Some("codex"),
            release_package: Some("@openai/codex"),
        },
    },
    // https://github.com/NousResearch/hermes-agent and
    // https://hermesagent.com/docs/getting-started/installation: install
    // scripts only, `hermes update`; Linux, macOS, WSL2 and native Windows.
    // The install scripts put it in a Python virtual environment, and its
    // `pyproject.toml` declares the console script `hermes`, which the
    // foreground badge already reads from a Python command line. That is
    // the POSIX layout. On Windows the install script puts a launcher at
    // `%LOCALAPPDATA%\hermes\bin\hermes.exe`, in Hermes's own folder (seen
    // installing 1.0.8 on Windows 11, 2026-12-23).
    // The npm package `hermes-agent` is someone else's wrapper, not listed.
    detected(
        AgentProduct::HermesAgent,
        "hermes",
        "Hermes Agent",
        &[primary("hermes")],
        Fact::Known(&[
            python("bin/hermes"),
            native("AppData/Local/hermes/bin/hermes.exe"),
        ]),
        &[vendor(Fact::Known(Channel::SelfUpdate))],
        ALL_THREE,
        badge("hermes"),
    ),
    // https://github.com/earendil-works/pi and https://pi.dev: install
    // scripts for macOS, Linux and Windows, `pi update`, npm. The older
    // `@mariozechner/pi-coding-agent` is deprecated in favor of it.
    detected(
        AgentProduct::Pi,
        "pi",
        "Pi",
        &[primary("pi")],
        Fact::Known(&[
            node("node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js"),
            node("node_modules/@earendil-works/pi-coding-agent/dist/cli.js"),
            node("node_modules/@mariozechner/pi-coding-agent/dist/cli.js"),
        ]),
        &[
            vendor(Fact::Known(Channel::SelfUpdate)),
            npm("@earendil-works/pi-coding-agent"),
            Install {
                source: InstallSource::Npm("@mariozechner/pi-coding-agent"),
                channel: Fact::Unknown,
            },
        ],
        ALL_THREE,
        badge("pi"),
    ),
    // https://github.com/can1357/oh-my-pi and https://omp.sh: install
    // scripts, Homebrew `can1357/tap/omp`, bun with the npm package; macOS,
    // Linux and Windows. Its npm `bin` was `pi` in 1.337.0 to 2.3.1337.
    // The Windows install script puts `omp.exe` in its own
    // `%LOCALAPPDATA%\omp` (seen installing 19.8.9, 2026-12-23).
    detected(
        AgentProduct::OhMyPi,
        "omp",
        "Oh My Pi",
        &[
            primary("omp"),
            shared("pi", AliasKind::Historical, "Pi, whose command it is now"),
        ],
        Fact::Known(&[
            node("node_modules/@oh-my-pi/pi-coding-agent/dist/cli.js"),
            node("node_modules/@oh-my-pi/pi-coding-agent/src/cli.ts"),
            native("AppData/Local/omp/omp.exe"),
        ]),
        &[
            vendor(Fact::Unknown),
            formula("can1357/tap/omp"),
            npm("@oh-my-pi/pi-coding-agent"),
        ],
        ALL_THREE,
        badge("omp"),
    ),
    // https://opencode.ai/docs, https://opencode.ai/docs/config and
    // https://github.com/anomalyco/opencode: install script with an `update`
    // setting, npm `@opencode/cli` (bins `opencode`, `opencode2`), Homebrew
    // `opencode` and `anomalyco/tap/opencode-v2`; macOS, Linux and Windows.
    // `opencode-ai` stays the package the host check reads, and only its own
    // copies are compared with it. Checked on the npm registry on 2026-12-22:
    // it is not deprecated and its `latest` tag names its newest stable
    // release (1.19.6, 2026-11-17), so **Up to date** is true for that
    // package, while `@opencode/cli` is at 2.6.7. A copy of `@opencode/cli`
    // gets no advice, though its `latest` channel is known: the update
    // advice compares only copies of the product's release package,
    // `opencode-ai`, and never reads `@opencode/cli`. If `opencode-ai` is
    // deprecated, its channel becomes `Unknown`, as Pi's old package's.
    Profile {
        product: AgentProduct::OpenCode,
        id: "opencode",
        name: "OpenCode",
        aliases: &[primary("opencode"), alternate("opencode2")],
        entry_points: Fact::Known(&[
            native("node_modules/@opencode/cli/bin/opencode.exe"),
            node("node_modules/opencode-ai/bin/opencode"),
            native("node_modules/opencode-ai/bin/opencode.exe"),
        ]),
        installs: &[
            vendor(Fact::Known(Channel::SelfUpdate)),
            npm("@opencode/cli"),
            npm("opencode-ai"),
            formula("opencode"),
            formula("anomalyco/tap/opencode-v2"),
        ],
        platforms: ALL_THREE,
        status: Fact::Unknown,
        launch: Some(AgentCli::OpenCode),
        permits: Permits {
            launch: Permit::Supported,
            install: Permit::NotSupported,
            update: Permit::Supported,
            hooks: Permit::NotSupported,
            supervised: Permit::NotSupported,
        },
        keys: LegacyKeys {
            probe_group: Some("opencode"),
            foreground: Some("opencode"),
            rule_set: None,
            release_package: Some("opencode-ai"),
        },
    },
    // https://geminicli.com/docs/get-started/installation: npm, Homebrew
    // `gemini-cli`; macOS 15+, Windows 11 24H2+, Ubuntu 20.04+. npm `bin`:
    // `dist/index.js` up to 0.35.3, `bundle/gemini.js` after.
    Profile {
        product: AgentProduct::GeminiCli,
        id: "gemini-cli",
        name: "Gemini CLI",
        aliases: &[primary("gemini")],
        entry_points: Fact::Known(&[
            node("node_modules/@google/gemini-cli/dist/index.js"),
            node("node_modules/@google/gemini-cli/bundle/gemini.js"),
        ]),
        installs: &[npm("@google/gemini-cli"), formula("gemini-cli")],
        platforms: ALL_THREE,
        status: Fact::Unknown,
        launch: Some(AgentCli::GeminiCli),
        permits: Permits {
            launch: Permit::Supported,
            install: Permit::NotSupported,
            update: Permit::Supported,
            hooks: Permit::NotSupported,
            supervised: Permit::Supported,
        },
        keys: LegacyKeys {
            probe_group: Some("gemini"),
            foreground: Some("gemini-cli"),
            rule_set: None,
            release_package: Some("@google/gemini-cli"),
        },
    },
    // Homebrew cask `cursor-cli` installs `cursor-agent`; https://cursor.com/cli
    // shows `agent`. Its documentation now redirects to
    // https://docs.grok.com/build/overview: macOS and Linux (glibc 2.28+);
    // Windows is not stated plainly. Its Windows installer puts
    // `cursor-agent` and `agent` launchers, each a `.cmd` and a `.ps1`, in its
    // own `%LOCALAPPDATA%\cursor-agent`, and runs the newest release under
    // `versions\` with the node.exe shipped there (seen installing it,
    // 2026-12-23).
    detected(
        AgentProduct::CursorCli,
        "cursor",
        "Cursor CLI",
        &[
            primary("cursor-agent"),
            shared(
                "agent",
                AliasKind::Alternate,
                "a generic name other programs use",
            ),
        ],
        Fact::Known(&[
            launcher("AppData/Local/cursor-agent/cursor-agent.cmd"),
            launcher("AppData/Local/cursor-agent/cursor-agent.ps1"),
            launcher("AppData/Local/cursor-agent/agent.cmd"),
            launcher("AppData/Local/cursor-agent/agent.ps1"),
            // The release its launchers run, with the node.exe beside it.
            node("AppData/Local/cursor-agent/versions/{release}/index.js"),
        ]),
        &[vendor(Fact::Unknown), cask("cursor-cli")],
        platforms(Os::Unknown, Os::Supported, Os::Supported),
        badge("cursor"),
    ),
    // https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli:
    // npm, WinGet `GitHub.Copilot`, Homebrew cask `copilot-cli`, install
    // script, `copilot update`; Windows, macOS 14+, Linux. npm `bin`:
    // `index.js` up to 0.0.369, `npm-loader.js` after.
    detected(
        AgentProduct::CopilotCli,
        "copilot-cli",
        "GitHub Copilot CLI",
        &[primary("copilot")],
        Fact::Known(&[
            node("node_modules/@github/copilot/npm-loader.js"),
            node("node_modules/@github/copilot/index.js"),
            // The binary `npm-loader.js` starts on Windows x64 (1.0.129).
            native("node_modules/@github/copilot-win32-x64/copilot.exe"),
            // And on Linux x64 (1.0.129).
            native("node_modules/@github/copilot-linux-x64/copilot"),
        ]),
        &[
            npm("@github/copilot"),
            winget("GitHub.Copilot"),
            cask("copilot-cli"),
            vendor(Fact::Known(Channel::SelfUpdate)),
        ],
        ALL_THREE,
        NO_KEYS,
    ),
    // https://github.com/QwenLM/qwen-code: install scripts for Linux, macOS
    // and Windows, `qwen update`, npm, Homebrew `qwen-code`.
    detected(
        AgentProduct::QwenCode,
        "qwen-code",
        "Qwen Code",
        &[primary("qwen")],
        Fact::Known(&[node("node_modules/@qwen-code/qwen-code/cli-entry.js")]),
        &[
            vendor(Fact::Known(Channel::SelfUpdate)),
            npm("@qwen-code/qwen-code"),
            formula("qwen-code"),
        ],
        ALL_THREE,
        NO_KEYS,
    ),
    // https://kiro.dev/docs/getting-started/installation: install scripts
    // and an MSI, one native `kiro-cli` binary; macOS, Windows 11, Linux.
    // Homebrew cask `kiro-cli`. The npm and PyPI packages named `kiro-cli`
    // are other projects.
    detected(
        AgentProduct::KiroCli,
        "kiro-cli",
        "Kiro CLI",
        &[primary("kiro-cli")],
        // The Windows installer's own folder (seen with 3.13.0).
        Fact::Known(&[native("AppData/Local/Kiro-Cli/kiro-cli.exe")]),
        &[vendor(Fact::Unknown), cask("kiro-cli")],
        ALL_THREE,
        NO_KEYS,
    ),
    // https://goose-docs.ai/docs/getting-started/installation: install
    // scripts, `goose update`, Homebrew `block-goose-cli`; macOS, Linux and
    // native Windows; WinGet `AgenticAIFoundation.gooseCLI` (installed with
    // it, 2026-12-23). Homebrew `goose` is pressly's migration tool.
    detected(
        AgentProduct::Goose,
        "goose",
        "Goose",
        &[shared(
            "goose",
            AliasKind::Primary,
            "pressly goose, a database migration tool (Homebrew formula goose)",
        )],
        // WinGet's package folder, named by its publisher's package id and
        // source hash (seen with 1.64.0).
        Fact::Known(&[native(
            "WinGet/Packages/AgenticAIFoundation.gooseCLI_Microsoft.Winget.Source_8wekyb3d8bbwe/goose-package/goose.exe",
        )]),
        &[
            vendor(Fact::Known(Channel::SelfUpdate)),
            formula("block-goose-cli"),
            winget("AgenticAIFoundation.gooseCLI"),
        ],
        ALL_THREE,
        NO_KEYS,
    ),
    // https://aider.chat/docs/install.html: PyPI `aider-chat` through
    // aider-install, uv, pipx or pip, and install scripts for macOS, Linux
    // and Windows; `aider --upgrade` reinstalls from PyPI.
    detected(
        AgentProduct::Aider,
        "aider",
        "Aider",
        &[primary("aider")],
        // The Python of the virtual environment uv or pipx makes for the
        // `aider-chat` package: its console script's launcher starts it
        // (seen with uv and 0.86.2).
        Fact::Known(&[
            native("uv/tools/aider-chat/Scripts/python.exe"),
            native("pipx/venvs/aider-chat/Scripts/python.exe"),
        ]),
        &[
            Install {
                source: InstallSource::PyPi("aider-chat"),
                channel: Fact::Known(Channel::PyPi),
            },
            vendor(Fact::Known(Channel::PyPi)),
        ],
        ALL_THREE,
        NO_KEYS,
    ),
    // https://ampcode.com/docs/cli and https://ampcode.com/news/npm-package-changes:
    // install script that updates itself, npm `@ampcode/cli` (formerly
    // `@sourcegraph/amp`); "macOS, Linux, and Windows through WSL", yet a
    // native Windows installer is published, so Windows stays unknown.
    // That installer (`https://ampcode.com/install.ps1`) puts `amp.exe` in
    // Amp's own `~\.amp\bin` (seen installing it, 2026-12-23).
    // Homebrew `amp` is a text editor.
    detected(
        AgentProduct::Amp,
        "amp",
        "Amp",
        &[shared(
            "amp",
            AliasKind::Primary,
            "amp.rs, a text editor (Homebrew formula amp)",
        )],
        Fact::Known(&[
            native("node_modules/@ampcode/cli/bin/amp.exe"),
            native(".amp/bin/amp.exe"),
            // The package's own binary on Linux, its `bin` (0.0.1798012850).
            native("node_modules/@ampcode/cli/bin/amp"),
        ]),
        &[
            vendor(Fact::Known(Channel::SelfUpdate)),
            npm("@ampcode/cli"),
            // The former name still releases in step, so its `latest` tag
            // names the current release: on 2026-12-22 both packages'
            // `latest` dist-tag named 0.0.1797912038-g99059a, and on
            // 2026-12-24 both named 0.0.1798041645-g10a51e, both modified on
            // 2026-12-23, neither deprecated. Amp has no release package, so
            // nothing compares a copy with either channel yet; before it gets
            // one, check this again. If the former name stops releasing, its
            // channel becomes `Unknown`, as Pi's old package's.
            npm("@sourcegraph/amp"),
        ],
        platforms(Os::Unknown, Os::Supported, Os::Supported),
        NO_KEYS,
    ),
    // https://docs.cline.bot/cline-cli/installation: npm `cline` only, with
    // `cline update`. Its platforms are not stated.
    detected(
        AgentProduct::Cline,
        "cline",
        "Cline",
        &[primary("cline")],
        Fact::Known(&[
            node("node_modules/cline/bin/cline"),
            // The binary the script starts on Windows x64 (3.0.77).
            native("node_modules/@cline/cli-windows-x64/bin/cline.exe"),
            // On Linux x64 npm links `cline` to it directly (3.0.77).
            native("node_modules/@cline/cli-linux-x64/bin/cline"),
        ]),
        &[npm("cline")],
        platforms(Os::Unknown, Os::Unknown, Os::Unknown),
        NO_KEYS,
    ),
    // https://kilo.ai/docs/cli: npm `@kilocode/cli` (bins `kilo` and
    // `kilocode`), release archives for Linux, macOS and Windows.
    detected(
        AgentProduct::Kilo,
        "kilo",
        "Kilo CLI",
        &[primary("kilo"), alternate("kilocode")],
        Fact::Known(&[
            node("node_modules/@kilocode/cli/bin/kilo"),
            // The binary the script starts on Windows x64 (7.10.0).
            native("node_modules/@kilocode/cli-windows-x64/bin/kilo.exe"),
            // And on Linux x64, a hidden file beside it (7.11.2).
            native("node_modules/@kilocode/cli/bin/.kilo"),
        ]),
        &[npm("@kilocode/cli")],
        ALL_THREE,
        NO_KEYS,
    ),
    // https://github.com/charmbracelet/crush: Homebrew
    // `charmbracelet/tap/crush`, npm, WinGet `charmbracelet.crush` and more;
    // macOS, Linux, Windows and others.
    detected(
        AgentProduct::Crush,
        "crush",
        "Crush",
        &[primary("crush")],
        Fact::Known(&[
            node("node_modules/@charmland/crush/run-crush.js"),
            // The binary the script starts (1.1.0 on Windows).
            native("node_modules/@charmland/crush/bin/crush.exe"),
            // And on Linux (1.1.0).
            native("node_modules/@charmland/crush/bin/crush"),
        ]),
        &[
            formula("charmbracelet/tap/crush"),
            npm("@charmland/crush"),
            winget("charmbracelet.crush"),
        ],
        ALL_THREE,
        NO_KEYS,
    ),
    // https://docs.augmentcode.com/cli/setup-auggie/install-auggie-cli: npm
    // only, updates itself; "MacOS, Windows WSL, Linux".
    detected(
        AgentProduct::Auggie,
        "auggie",
        "Auggie",
        &[primary("auggie")],
        Fact::Known(&[node("node_modules/@augmentcode/auggie/auggie-v2.mjs")]),
        &[npm("@augmentcode/auggie")],
        platforms(Os::Unsupported, Os::Supported, Os::Supported),
        NO_KEYS,
    ),
];

#[cfg(test)]
mod tests;
