// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::{HashMap, HashSet};

use super::*;

#[test]
fn the_catalog_holds_the_eighteen_targets_in_order_with_unique_ids_and_names() {
    assert_eq!(CATALOG.len(), AgentProduct::ALL.len());
    for (at, product) in AgentProduct::ALL.into_iter().enumerate() {
        assert_eq!(product as usize, at);
        assert_eq!(product.profile().product, product);
    }
    let ids: HashSet<_> = AgentProduct::ALL.map(AgentProduct::id).into();
    let names: HashSet<_> = AgentProduct::ALL.map(AgentProduct::name).into();
    assert_eq!(ids.len(), 18);
    assert_eq!(names.len(), 18);
    for product in AgentProduct::ALL {
        let id = product.id();
        assert!(
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "{id}"
        );
        assert_eq!(AgentProduct::from_id(id), Some(product));
    }
    assert_eq!(
        AgentProduct::ALL.map(AgentProduct::id),
        [
            "claude-code",
            "codex",
            "hermes",
            "pi",
            "omp",
            "opencode",
            "gemini-cli",
            "cursor",
            "copilot-cli",
            "qwen-code",
            "kiro-cli",
            "goose",
            "aider",
            "amp",
            "cline",
            "kilo",
            "crush",
            "auggie",
        ],
        "stable ids never change"
    );
}

#[test]
fn every_product_has_a_primary_command_and_aliases_are_plain_names() {
    for product in AgentProduct::ALL {
        let aliases = product.profile().aliases;
        assert_eq!(
            aliases
                .iter()
                .filter(|a| a.kind == AliasKind::Primary)
                .count(),
            1,
            "{product:?}"
        );
        let mut seen = HashSet::new();
        for alias in aliases {
            assert!(seen.insert(alias.command), "{product:?} repeats {alias:?}");
            assert!(
                alias
                    .command
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "{alias:?} must be lower case without an extension"
            );
        }
    }
}

#[test]
fn no_alias_is_a_shell_or_an_interpreter() {
    for generic in [
        "node",
        "nodejs",
        "bun",
        "deno",
        "npx",
        "python",
        "python3",
        "uv",
        "uvx",
        "pipx",
        "sh",
        "bash",
        "zsh",
        "fish",
        "pwsh",
        "powershell",
        "cmd",
        "conhost",
        "wsl",
        "ssh",
    ] {
        assert_eq!(candidates(generic).count(), 0, "{generic}");
    }
}

#[test]
fn a_command_name_is_only_a_candidate_and_may_name_several_products() {
    // `pi` is Pi's command and was Oh My Pi's before it became `omp`.
    let pi: Vec<_> = candidates("pi")
        .map(|c| (c.product, c.alias.kind))
        .collect();
    assert_eq!(
        pi,
        [
            (AgentProduct::Pi, AliasKind::Primary),
            (AgentProduct::OhMyPi, AliasKind::Historical),
        ]
    );
    // Case is ignored the way Windows file names ignore it.
    assert_eq!(
        candidates("Claude").map(|c| c.product).collect::<Vec<_>>(),
        [AgentProduct::ClaudeCode]
    );
    // An extension is the adapter's to strip.
    assert_eq!(candidates("claude.exe").count(), 0);
    assert_eq!(candidates("").count(), 0);
    assert_eq!(candidates("codex-notes").count(), 0);
}

#[test]
fn names_other_programs_use_are_marked_shared() {
    for command in ["agent", "goose", "amp"] {
        let found: Vec<_> = candidates(command).collect();
        assert_eq!(found.len(), 1, "{command}");
        assert!(found[0].alias.shared_with.is_some(), "{command}");
    }
    assert!(candidates("claude").all(|c| c.alias.shared_with.is_none()));
}

#[test]
fn every_alias_outside_pi_names_one_product() {
    let mut owners: HashMap<&str, Vec<AgentProduct>> = HashMap::new();
    for product in AgentProduct::ALL {
        for alias in product.profile().aliases {
            owners.entry(alias.command).or_default().push(product);
        }
    }
    let ambiguous: Vec<_> = owners
        .iter()
        .filter(|(_, products)| products.len() > 1)
        .map(|(command, _)| *command)
        .collect();
    assert_eq!(ambiguous, ["pi"]);
    // No alias doubles as another product's id, so a key from one space
    // cannot be read as a command of another product.
    for (command, products) in &owners {
        if let Some(other) = AgentProduct::from_id(command) {
            assert!(products.contains(&other), "{command}");
        }
    }
}

#[test]
fn entry_points_tell_apart_products_that_share_a_name() {
    let found = |path| by_entry_point(path, EntryKind::Script).collect::<Vec<_>>();
    assert_eq!(
        found("/usr/lib/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js"),
        [AgentProduct::Pi]
    );
    assert_eq!(
        found(
            r"C:\Users\me\.bun\install\global\node_modules\@oh-my-pi\pi-coding-agent\dist\cli.js"
        ),
        [AgentProduct::OhMyPi]
    );
    assert_eq!(
        found("/lib/node_modules/@anthropic-ai/claude-code/cli.js"),
        [AgentProduct::ClaudeCode]
    );
    // Whole components only, and never a bare command.
    assert_eq!(
        found("/lib/node_modules/x@anthropic-ai/claude-code/cli.js").len(),
        0
    );
    assert_eq!(found("/usr/local/bin/claude").len(), 0);
    assert_eq!(found("cli.js").len(), 0);
    assert_eq!(found("").len(), 0);
}

#[test]
fn entry_points_are_relative_paths_that_identify_one_product() {
    let mut seen = HashSet::new();
    for product in AgentProduct::ALL {
        for entry in product.profile().entry_points.known().unwrap_or_default() {
            assert!(
                !entry.path.starts_with('/') && !entry.path.contains('\\'),
                "{entry:?}"
            );
            assert!(
                entry.path.contains('/'),
                "a file name alone is a command name: {entry:?}"
            );
            assert!(seen.insert(entry.path), "{entry:?}");
            // A path as an install leaves it, with a release in place of the placeholder.
            let path = entry.path.replace(VERSION, "2.1.355");
            assert_eq!(
                by_entry_point(&path, entry.kind).collect::<Vec<_>>(),
                [product]
            );
            // Run by anything else, the same file is not evidence.
            for runner in [EntryKind::Native, EntryKind::Script, EntryKind::Python] {
                if runner != entry.kind {
                    assert_eq!(by_entry_point(&path, runner).count(), 0, "{entry:?}");
                }
            }
        }
    }
}

#[test]
fn unverified_entry_points_are_unknown_and_known_ones_are_never_empty() {
    for product in AgentProduct::ALL {
        if let Fact::Known(entries) = product.profile().entry_points {
            assert!(!entries.is_empty(), "{product:?}: an empty list is Unknown");
        }
    }
    // Every product's entry points are now verified on an install.
    let unknown: Vec<_> = AgentProduct::ALL
        .into_iter()
        .filter(|p| p.profile().entry_points == Fact::Unknown)
        .collect();
    assert_eq!(unknown, []);
}

/// The native installer names each release's file after its version; only a
/// release version stands in for the placeholder, and only there.
#[test]
fn the_native_claude_installer_layout_matches_with_its_version() {
    let native = |path| by_entry_point(path, EntryKind::Native).collect::<Vec<_>>();
    for (path, version) in [
        (
            "/Users/test/.local/share/claude/versions/2.1.354",
            "2.1.354",
        ),
        ("/home/test/.local/share/claude/versions/10.0.1", "10.0.1"),
        (
            r"C:\Users\dev\.local\share\claude\versions\2.1.355",
            "2.1.355",
        ),
    ] {
        assert_eq!(native(path), [AgentProduct::ClaudeCode], "{path}");
        let entry = AgentProduct::ClaudeCode
            .profile()
            .entry_points
            .known()
            .unwrap()
            .iter()
            .find(|e| e.matches(path))
            .unwrap();
        assert_eq!(entry.version(path), Some(version));
    }
    for path in [
        "/Users/test/.local/share/claude/versions/2.1",
        "/Users/test/.local/share/claude/versions/2.1.354.bak",
        "/Users/test/.local/share/claude/versions/2.1.x",
        "/Users/test/.local/share/claude/versions/{version}",
        "/Users/test/.local/share/other/versions/2.1.354",
        "/Users/test/claude/versions/2.1.354",
        "/opt/bin/2.1.354",
        // The Windows installer's own copy is a name, not a layout.
        r"C:\Users\dev\.local\bin\claude.exe",
    ] {
        assert_eq!(native(path).len(), 0, "{path}");
    }
    assert_eq!(
        by_entry_point("/u/.local/share/claude/versions/2.1.354", EntryKind::Script).count(),
        0
    );
    // An entry point without the placeholder has no version to give.
    let npm = EntryPoint {
        kind: EntryKind::Script,
        path: "node_modules/@anthropic-ai/claude-code/cli.js",
    };
    assert_eq!(
        npm.version("/lib/node_modules/@anthropic-ai/claude-code/cli.js"),
        None
    );
}

#[test]
fn hermes_is_found_by_its_python_console_script() {
    assert_eq!(
        by_entry_point("/test/venv/bin/hermes", EntryKind::Python).collect::<Vec<_>>(),
        [AgentProduct::HermesAgent]
    );
    // A native program at the same path is someone else's `hermes`.
    for path in ["/usr/local/bin/hermes", "/opt/homebrew/bin/hermes"] {
        assert_eq!(by_entry_point(path, EntryKind::Native).count(), 0, "{path}");
        assert_eq!(by_entry_point(path, EntryKind::Script).count(), 0, "{path}");
    }
    assert_eq!(
        AgentProduct::HermesAgent.profile().entry_points,
        Fact::Known(
            &[
                EntryPoint {
                    kind: EntryKind::Python,
                    path: "bin/hermes",
                },
                EntryPoint {
                    kind: EntryKind::Native,
                    path: "AppData/Local/hermes/bin/hermes.exe",
                },
            ][..]
        )
    );
    // Another program's script, or a longer name, is not Hermes.
    assert_eq!(
        by_entry_point("/test/venv/bin/hermes-x", EntryKind::Python).count(),
        0
    );
    assert_eq!(
        by_entry_point("/test/venv/sbin/hermes", EntryKind::Python).count(),
        0
    );
}

#[test]
fn unsupported_platforms_drop_candidates_and_unknown_ones_keep_them() {
    let on = |command, platform| {
        candidates_on(command, platform)
            .map(|c| c.product)
            .collect::<Vec<_>>()
    };
    // Auggie runs on Windows only through WSL, which is a Linux host.
    assert_eq!(AgentProduct::Auggie.on(Platform::Windows), Os::Unsupported);
    assert_eq!(on("auggie", Platform::Windows), Vec::<AgentProduct>::new());
    assert_eq!(on("auggie", Platform::Linux), [AgentProduct::Auggie]);
    assert_eq!(on("auggie", Platform::MacOs), [AgentProduct::Auggie]);
    // Not known either way: still a candidate, never assumed supported.
    assert_eq!(AgentProduct::CursorCli.on(Platform::Windows), Os::Unknown);
    assert_eq!(
        on("cursor-agent", Platform::Windows),
        [AgentProduct::CursorCli]
    );
    for product in AgentProduct::ALL {
        let platforms = product.profile().platforms;
        for platform in Platform::ALL {
            assert_eq!(product.on(platform), platforms.on(platform));
        }
    }
}

#[test]
fn old_records_map_to_products_and_back_without_rewriting() {
    use AgentProduct as P;
    // Preflight groups and host inventory keys.
    for (group, product, setting) in [
        ("claude", P::ClaudeCode, "claude-code"),
        ("codex", P::Codex, "codex"),
        ("opencode", P::OpenCode, "opencode"),
        ("gemini", P::GeminiCli, "gemini-cli"),
    ] {
        assert_eq!(P::from_key(Key::ProbeGroup, group), Some(product));
        assert_eq!(product.key(Key::LaunchAdapter), Some(setting));
        assert_eq!(P::from_key(Key::LaunchAdapter, setting), Some(product));
        assert_eq!(product.key(Key::ProbeGroup), Some(group));
        let cli = AgentCli::from_id(setting).unwrap();
        assert_eq!(P::for_cli(cli), Some(product));
        assert_eq!(product.profile().launch, Some(cli));
    }
    // The foreground badge's eight ids.
    for (badge, product) in [
        ("claude-code", P::ClaudeCode),
        ("codex", P::Codex),
        ("opencode", P::OpenCode),
        ("gemini-cli", P::GeminiCli),
        ("hermes", P::HermesAgent),
        ("omp", P::OhMyPi),
        ("pi", P::Pi),
        ("cursor", P::CursorCli),
    ] {
        assert_eq!(P::from_key(Key::Foreground, badge), Some(product));
        assert_eq!(product.key(Key::Foreground), Some(badge));
    }
    assert_eq!(
        P::ALL
            .into_iter()
            .filter(|p| p.key(Key::Foreground).is_some())
            .count(),
        8
    );
    // Screen rule sets.
    assert_eq!(
        P::from_key(Key::RuleSet, "claude-code"),
        Some(P::ClaudeCode)
    );
    assert_eq!(P::from_key(Key::RuleSet, "codex"), Some(P::Codex));
    // Each space keeps its own keys.
    assert_eq!(P::from_key(Key::Foreground, "claude"), None);
    assert_eq!(P::from_key(Key::ProbeGroup, "claude-code"), None);
    assert_eq!(P::from_key(Key::LaunchAdapter, "claude"), None);
    assert_eq!(P::from_key(Key::LaunchAdapter, "gemini"), None);
    // A custom command is still a custom command, with no product.
    assert_eq!(AgentCli::from_id("custom"), Some(AgentCli::Custom));
    assert_eq!(P::from_key(Key::LaunchAdapter, "custom"), None);
    assert_eq!(P::for_cli(AgentCli::Custom), None);
    for unknown in ["", "my-agent", "Claude-Code", "claude-code "] {
        for space in [
            Key::Product,
            Key::ProbeGroup,
            Key::Foreground,
            Key::RuleSet,
            Key::LaunchAdapter,
        ] {
            assert_eq!(P::from_key(space, unknown), None, "{space:?} {unknown:?}");
        }
    }
}

#[test]
fn saved_launch_arguments_are_keyed_by_probe_group() {
    let mut want: HashSet<String> = AgentProduct::ALL
        .into_iter()
        .filter(|p| p.profile().launch.is_some())
        .map(|p| format!("agents.{}Args", p.key(Key::ProbeGroup).unwrap()))
        .collect();
    want.insert("agents.customArgs".to_owned());
    let have: HashSet<String> = crate::settings::BUILTIN
        .iter()
        .map(|d| d.id)
        .filter(|id| id.starts_with("agents.") && id.ends_with("Args"))
        .map(str::to_owned)
        .collect();
    // Never a launch adapter id: no `agents.gemini-cliArgs`.
    assert_eq!(have, want);
}

#[test]
fn every_saved_key_round_trips_through_its_product() {
    for space in [
        Key::Product,
        Key::ProbeGroup,
        Key::Foreground,
        Key::RuleSet,
        Key::LaunchAdapter,
    ] {
        let mut keys = HashSet::new();
        for product in AgentProduct::ALL {
            if let Some(key) = product.key(space) {
                assert!(keys.insert(key), "{space:?} repeats {key}");
                assert_eq!(AgentProduct::from_key(space, key), Some(product));
            }
        }
    }
}

#[test]
fn detection_stays_apart_from_the_four_launch_adapters() {
    let launchable: Vec<_> = AgentProduct::ALL
        .into_iter()
        .filter_map(|p| p.profile().launch)
        .collect();
    assert_eq!(
        launchable,
        [
            AgentCli::ClaudeCode,
            AgentCli::Codex,
            AgentCli::OpenCode,
            AgentCli::GeminiCli,
        ]
    );
    // Every built-in launch adapter keeps its id, which is its product's id.
    for cli in AgentCli::ALL {
        match AgentProduct::for_cli(cli) {
            Some(product) => {
                assert_eq!(product.id(), cli.id());
                assert_eq!(product.name(), cli.name());
            }
            None => assert_eq!(cli, AgentCli::Custom),
        }
    }
    assert_eq!(AgentCli::ALL.len(), 5);
}

#[test]
fn every_privilege_is_explicit_and_launch_bound_ones_need_an_adapter() {
    use Permit::{NotSupported as No, Supported as Yes};
    for product in AgentProduct::ALL {
        let profile = product.profile();
        let permits = profile.permits;
        // Launching, hooks and supervised mode go through a launch adapter.
        assert_eq!(
            permits.launch == Yes,
            profile.launch.is_some(),
            "{product:?}"
        );
        if profile.launch.is_none() {
            assert_eq!(permits.hooks, No, "{product:?}");
            assert_eq!(permits.supervised, No, "{product:?}");
        }
        // Tauminus installs no agent CLI.
        assert_eq!(permits.install, No, "{product:?}");
        // A release comparison needs the package it reads.
        assert_eq!(
            permits.update == Yes,
            profile.keys.release_package.is_some(),
            "{product:?}"
        );
    }
    // Recognized only, for now: a product with no adapter states every
    // permit off.
    for product in AgentProduct::ALL {
        if product.profile().launch.is_none() {
            assert_eq!(product.profile().permits, DETECT_ONLY, "{product:?}");
        }
    }
    let flags = |p: AgentProduct| {
        let s = p.profile().permits;
        [s.launch, s.install, s.update, s.hooks, s.supervised]
    };
    assert_eq!(flags(AgentProduct::ClaudeCode), [Yes, No, Yes, Yes, Yes]);
    assert_eq!(flags(AgentProduct::Codex), [Yes, No, Yes, Yes, Yes]);
    assert_eq!(flags(AgentProduct::OpenCode), [Yes, No, Yes, No, No]);
    assert_eq!(flags(AgentProduct::GeminiCli), [Yes, No, Yes, No, Yes]);
}

#[test]
fn a_release_package_is_one_of_the_products_npm_sources() {
    for product in AgentProduct::ALL {
        let profile = product.profile();
        if let Some(package) = profile.keys.release_package {
            assert!(
                profile
                    .installs
                    .iter()
                    .any(|i| i.source == InstallSource::Npm(package)
                        && i.channel == Fact::Known(Channel::NpmTag("latest"))),
                "{product:?}"
            );
        }
    }
}

#[test]
fn unmeasured_status_stays_unknown() {
    for product in AgentProduct::ALL {
        let status = product.profile().status;
        match product {
            AgentProduct::ClaudeCode => assert_eq!(
                status,
                Fact::Known(&[Source::Screen, Source::Osc7501, Source::Hook][..])
            ),
            AgentProduct::Codex => {
                assert_eq!(status, Fact::Known(&[Source::Screen, Source::Osc7501][..]));
            }
            _ => assert_eq!(status, Fact::Unknown, "{product:?}"),
        }
        if let Fact::Known(sources) = status {
            assert!(
                !sources.contains(&Source::Process),
                "implied for every product"
            );
        }
    }
}

#[test]
fn every_product_has_an_install_source_and_npm_names_are_valid() {
    for product in AgentProduct::ALL {
        let installs = product.profile().installs;
        assert!(!installs.is_empty(), "{product:?}");
        for install in installs {
            if let InstallSource::Npm(name) = install.source {
                let bare = name.strip_prefix('@').map_or(name, |scoped| {
                    let (scope, rest) = scoped.split_once('/').unwrap();
                    assert_ne!(scope, "", "{name}");
                    rest
                });
                assert!(!bare.is_empty() && !bare.contains('/'), "{name}");
            }
        }
    }
}

/// The Linux installs the passive observer verified on 2026-12-23: each
/// vendor installer's release and each x64 npm package's binary, and
/// nothing beside them.
#[test]
fn linux_vendor_layouts_identify_their_product() {
    let native = |path: &str| by_entry_point(path, EntryKind::Native).collect::<Vec<_>>();
    for (path, product) in [
        (
            "/home/me/.local/share/claude/versions/2.1.355",
            AgentProduct::ClaudeCode,
        ),
        (
            "/home/me/.codex/packages/standalone/releases/0.154.0-x86_64-unknown-linux-musl/bin/codex",
            AgentProduct::Codex,
        ),
        (
            "/usr/lib/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex",
            AgentProduct::Codex,
        ),
        (
            "/usr/lib/node_modules/@anthropic-ai/claude-code-linux-x64/claude",
            AgentProduct::ClaudeCode,
        ),
    ] {
        assert_eq!(native(path), [product], "{path}");
    }
    for path in [
        "/home/me/.local/share/claude/versions/latest",
        "/home/me/.local/share/claude/versions/2.1.355/claude",
        "/home/me/.local/bin/claude",
        "/home/me/.codex/packages/standalone/releases/.staging/bin/codex",
        "/home/me/.codex/packages/standalone/releases/x/bin/codex-code-mode-host",
        "/home/me/.codex/packages/standalone/current/bin/codex",
        "/home/me/.codex/packages/standalone/releases/bin/codex",
        "/usr/local/bin/codex",
    ] {
        assert_eq!(native(path).len(), 0, "{path}");
    }
}

/// The Windows install scripts put each product in a folder of its own, as
/// they were seen on 2026-12-23; the same file name in a shared folder, or a
/// folder of another name, is only a command name.
#[test]
fn windows_vendor_layouts_identify_their_product() {
    let native = |path: &str| by_entry_point(path, EntryKind::Native).collect::<Vec<_>>();
    for (path, product) in [
        (
            r"C:\Users\dev\AppData\Local\hermes\bin\hermes.exe",
            AgentProduct::HermesAgent,
        ),
        (
            r"C:\Users\dev\AppData\Local\omp\omp.exe",
            AgentProduct::OhMyPi,
        ),
        (r"C:\Users\dev\.amp\bin\amp.exe", AgentProduct::Amp),
        (
            r"C:\Users\dev\.codex\packages\standalone\releases\0.175.0-x86_64-pc-windows-msvc\bin\codex.exe",
            AgentProduct::Codex,
        ),
        (
            r"C:\Users\dev\.codex\packages\standalone\releases\0.175.0-x86_64-pc-windows-msvc\codex.exe",
            AgentProduct::Codex,
        ),
    ] {
        assert_eq!(native(path), [product], "{path}");
    }
    for path in [
        r"C:\Users\dev\.local\bin\hermes.exe",
        r"C:\Users\dev\AppData\Local\other\omp.exe",
        r"C:\Users\dev\AppData\Local\hermes\hermes.exe",
        r"C:\Program Files\amp\bin\amp.exe",
        r"C:\Users\dev\.codex\packages\standalone\releases\codex.exe",
        r"C:\Users\dev\.codex\packages\standalone\releases\.staging\codex.exe",
        r"C:\Users\dev\.codex\packages\standalone\releases\x\other\codex.exe",
        r"C:\Users\dev\.local\bin\aider.exe",
    ] {
        assert_eq!(native(path).len(), 0, "{path}");
    }
    // Cursor's launchers are evidence only as launchers, and only in its own folder.
    let launcher = |path: &str| by_entry_point(path, EntryKind::Launcher).collect::<Vec<_>>();
    for file in [
        "cursor-agent.cmd",
        "cursor-agent.ps1",
        "agent.cmd",
        "agent.ps1",
    ] {
        let path = format!(r"C:\Users\dev\AppData\Local\cursor-agent\{file}");
        assert_eq!(launcher(&path), [AgentProduct::CursorCli], "{path}");
        assert_eq!(native(&path).len(), 0, "{path}");
    }
    for path in [
        r"C:\Users\dev\AppData\Local\cursor-agent\versions\agent.cmd",
        r"C:\Users\dev\AppData\Local\cursor\agent.cmd",
        r"C:\Users\dev\AppData\Local\cursor-agent\cursor-agent.exe",
        r"C:\Users\dev\AppData\Local\hermes\bin\hermes.exe",
    ] {
        assert_eq!(launcher(path).len(), 0, "{path}");
    }
}

mod evidence_slots {
    use super::super::evidence::{
        Check, Expect, Fixture, NodeRole, Route, Verdict, observed, of, results_table, route, slots,
    };
    use super::*;

    #[test]
    fn each_product_has_one_slot_named_by_its_stable_id() {
        assert_eq!(slots().len(), AgentProduct::ALL.len());
        for (id, evidence) in slots() {
            assert_eq!(*id, evidence.product.id(), "{id}.rs holds another product");
        }
        for product in AgentProduct::ALL {
            assert!(of(product).is_some(), "{} has no slot", product.id());
        }
        // One file per product: the build collects the directory, so no
        // table lists them.
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agent_product/evidence");
        let files = std::fs::read_dir(dir).unwrap().count();
        assert_eq!(files, slots().len());
    }

    #[test]
    fn every_observed_product_covers_every_check_with_a_sound_fixture() {
        for (product, presence) in observed() {
            let id = product.id();
            for check in Check::ALL {
                assert!(
                    presence.cases.iter().any(|case| case.check == check),
                    "{id} has no case for {check:?}"
                );
            }
            for case in presence.cases {
                let Fixture::Tree { processes, expect } = case.fixture else {
                    continue;
                };
                assert!(!processes.is_empty(), "{id} {:?}", case.check);
                for (at, process) in processes.iter().enumerate() {
                    // Below the shell or a process listed before it.
                    assert!(process.parent <= at, "{id} {:?}: parent", case.check);
                }
                if let Expect::Run(at) | Expect::RunThenIdle(at) = expect {
                    assert!((1..=processes.len()).contains(&at), "{id} {:?}", case.check);
                }
            }
            if let Some(signer) = presence.signer {
                assert_eq!(signer.image, signer.image.to_ascii_lowercase());
            }
            let has_script = product
                .profile()
                .entry_points
                .known()
                .is_some_and(|e| e.iter().any(|e| e.kind == EntryKind::Script));
            assert_eq!(
                presence.node != NodeRole::None,
                has_script,
                "{id}: node role"
            );
        }
    }

    #[test]
    fn the_eight_foreground_ids_each_take_one_route() {
        let foreground: Vec<_> = AgentProduct::ALL
            .into_iter()
            .filter(|p| p.key(Key::Foreground).is_some())
            .collect();
        assert_eq!(foreground.len(), 8);
        for product in foreground {
            assert_ne!(route(product), Route::None, "{}", product.id());
        }
        // Every product now has a verified slot (#1062 to #1077).
        let observed: Vec<_> = observed().map(|(p, _)| p).collect();
        assert_eq!(observed.len(), AgentProduct::ALL.len());
        assert!(AgentProduct::ALL.iter().all(|p| observed.contains(p)));
        for product in AgentProduct::ALL {
            let expected = if observed.contains(&product) {
                Route::Observed
            } else if product.key(Key::Foreground).is_some() {
                Route::Badge
            } else {
                Route::None
            };
            assert_eq!(route(product), expected, "{}", product.id());
            // A slot's own words agree with its route.
            for row in of(product).unwrap().results {
                if let Verdict::Unsupported(why) = row.presence {
                    assert_eq!(why.contains("badge"), expected == Route::Badge, "{why}");
                }
            }
        }
    }

    #[test]
    fn one_shot_arguments_follow_the_help_text() {
        let claude = of(AgentProduct::ClaudeCode)
            .unwrap()
            .presence
            .unwrap()
            .one_shot;
        let words = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert!(claude.matches(&words("mcp serve")));
        assert!(claude.matches(&words("--model sonnet -p hello")));
        assert!(claude.matches(&words("--print=json")));
        assert!(!claude.matches(&words("--model sonnet")));
        // An option's value is no command; a flag counts only before `--`.
        assert!(!claude.matches(&words("--model mcp")));
        assert!(!claude.matches(&words("-- --help")));
        let codex = of(AgentProduct::Codex).unwrap().presence.unwrap().one_shot;
        assert!(!codex.matches(&words("-p work")));
        assert!(codex.matches(&words("exec fix it")));
    }

    #[test]
    fn a_one_shot_command_counts_behind_options() {
        let reads = |product, line: &str| {
            let arguments: Vec<String> = line.split(' ').map(str::to_owned).collect();
            of(product)
                .unwrap()
                .presence
                .unwrap()
                .one_shot
                .matches(&arguments)
        };
        for (product, line) in [
            (AgentProduct::Codex, "-m gpt-5 exec fix"),
            (AgentProduct::Codex, "--profile work exec x"),
            (AgentProduct::Codex, "-c k=v app-server"),
            (AgentProduct::Codex, "--sandbox read-only review"),
            (AgentProduct::Codex, "--model=gpt-5 --search exec x"),
            // Unknown options, without and with a value.
            (AgentProduct::Codex, "--new exec x"),
            (AgentProduct::Codex, "--new value exec x"),
            (AgentProduct::ClaudeCode, "--model opus mcp serve"),
            (AgentProduct::ClaudeCode, "-cp query"),
            (AgentProduct::QwenCode, "--model x mcp list"),
            (AgentProduct::QwenCode, "fix"),
            (AgentProduct::Cline, "fix"),
        ] {
            assert!(reads(product, line), "{product:?} {line}");
        }
        for (product, line) in [
            (AgentProduct::Codex, "-m gpt-5 resume"),
            (AgentProduct::Codex, "--profile review"),
            (AgentProduct::Codex, "-- exec"),
            (AgentProduct::Codex, "-m gpt-5 -- exec"),
            (AgentProduct::Codex, "resume exec"),
            (AgentProduct::ClaudeCode, "-c"),
            (AgentProduct::ClaudeCode, "--resume update"),
            // The group ends at `-n`, whose value is the rest.
            (AgentProduct::ClaudeCode, "-cnp"),
            // A model's name is no group of flags.
            (AgentProduct::GeminiCli, "-mgemini-pro"),
            // A value cannot be told from a prompt behind an option.
            (AgentProduct::QwenCode, "--model x"),
            (AgentProduct::QwenCode, "-i review"),
            (AgentProduct::Cline, "-i fix"),
        ] {
            assert!(!reads(product, line), "{product:?} {line}");
        }
    }

    #[test]
    fn the_results_table_has_a_row_for_every_product() {
        let table = results_table();
        for product in AgentProduct::ALL {
            assert!(
                table.contains(&format!("| {} |", product.name())),
                "{}",
                product.id()
            );
        }
        assert_eq!(
            table
                .lines()
                .filter(|l| l.starts_with("| ")
                    && !l.starts_with("| Product")
                    && !l.starts_with("| ---"))
                .count(),
            slots()
                .iter()
                .map(|(_, e)| e.results.len().max(1))
                .sum::<usize>()
        );
        assert!(slots().iter().all(|(_, e)| !e.results.is_empty()));
    }
}

/// The inventory runs a version check only for a product with a probe group.
/// Several later products print their version through a path that also
/// looks for updates, or beside other programs' versions (`hermes --version`
/// on 1.0.8 prints its Python and `OpenAI` SDK versions and "Up to date"),
/// so none of them gets one: their versions come from files alone (#1130).
#[test]
fn only_the_first_four_products_have_a_version_check() {
    let probed: Vec<AgentProduct> = AgentProduct::ALL
        .into_iter()
        .filter(|product| product.key(Key::ProbeGroup).is_some())
        .collect();
    assert_eq!(
        probed,
        [
            AgentProduct::ClaudeCode,
            AgentProduct::Codex,
            AgentProduct::OpenCode,
            AgentProduct::GeminiCli,
        ]
    );
}
