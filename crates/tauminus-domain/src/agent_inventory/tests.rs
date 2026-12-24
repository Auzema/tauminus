// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

const NPM: &str = r"C:\Users\dev\AppData\Roaming\npm";
const CLAUDE_JS: &str =
    r"C:\Users\dev\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js";
const CODEX_JS: &str = r"C:\Users\dev\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.js";

#[expect(
    clippy::unnecessary_wraps,
    reason = "fills the optional package field of a fixture"
)]
fn package(name: &str, version: &str) -> Option<PackageMeta> {
    Some(PackageMeta {
        name: name.to_owned(),
        version: Some(version.to_owned()),
    })
}

/// A `.cmd` or `.ps1` npm shim followed to a Node script.
fn shim(command: &str, path: &str, target: &str, meta: Option<PackageMeta>) -> PathMatch {
    PathMatch {
        command: command.to_owned(),
        path: path.to_owned(),
        target: Some(target.to_owned()),
        state: TargetState::Resolved,
        runner: Some(EntryKind::Script),
        package: meta,
        file: None,
    }
}

/// A program file on `PATH`, not a link or shim.
fn program(command: &str, path: &str, runner: Option<EntryKind>) -> PathMatch {
    PathMatch {
        command: command.to_owned(),
        path: path.to_owned(),
        target: Some(path.to_owned()),
        state: TargetState::Itself,
        runner,
        package: None,
        file: None,
    }
}

fn link(command: &str, path: &str, target: &str, runner: EntryKind) -> PathMatch {
    PathMatch {
        target: Some(target.to_owned()),
        state: TargetState::Resolved,
        runner: Some(runner),
        ..program(command, path, None)
    }
}

fn confirmed(product: AgentProduct, by: Evidence) -> Identity {
    Identity::Confirmed { product, by }
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "compared with the optional version of an install"
)]
fn versioned(version: &str, from: VersionFrom) -> Option<Versioned> {
    Some(Versioned {
        version: version.to_owned(),
        from,
    })
}

#[test]
fn the_commands_are_every_catalog_alias_once_and_safe_to_embed_in_a_script() {
    let commands = commands();
    for product in AgentProduct::ALL {
        for alias in product.profile().aliases {
            assert_eq!(
                commands.iter().filter(|c| **c == alias.command).count(),
                1,
                "{}",
                alias.command
            );
        }
    }
    for command in &commands {
        assert!(
            !command.is_empty()
                && command
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "{command}"
        );
    }
    // `pi` names two products and is listed once.
    assert_eq!(commands.iter().filter(|c| **c == "pi").count(), 1);
    assert_eq!(&commands[..2], ["claude", "codex"]);
}

/// npm writes `claude.cmd` and `claude.ps1` next to each other: one install,
/// both paths kept, its source and version from the package's own metadata.
#[test]
fn claude_code_and_codex_npm_shims_resolve_to_their_packages() {
    let found = [
        shim(
            "claude",
            &format!(r"{NPM}\claude.cmd"),
            CLAUDE_JS,
            package("@anthropic-ai/claude-code", "2.1.100"),
        ),
        shim(
            "claude",
            &format!(r"{NPM}\claude.ps1"),
            CLAUDE_JS,
            package("@anthropic-ai/claude-code", "2.1.100"),
        ),
        shim(
            "codex",
            &format!(r"{NPM}\codex.cmd"),
            CODEX_JS,
            package("@openai/codex", "0.179.0"),
        ),
    ];
    let installs = resolve(&found, &[], OsFamily::Windows);
    assert_eq!(installs.len(), 2, "{installs:#?}");
    let claude = &installs[0];
    assert_eq!(
        claude.identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::EntryPoint)
    );
    assert_eq!(
        claude.paths,
        [format!(r"{NPM}\claude.cmd"), format!(r"{NPM}\claude.ps1")]
    );
    assert_eq!(
        claude.source,
        Fact::Known(InstallSource::Npm("@anthropic-ai/claude-code"))
    );
    assert_eq!(
        claude.version,
        versioned("2.1.100", VersionFrom::PackageMetadata)
    );
    assert_eq!(claude.target.as_deref(), Some(CLAUDE_JS));
    let codex = &installs[1];
    assert_eq!(
        codex.identity,
        confirmed(AgentProduct::Codex, Evidence::EntryPoint)
    );
    assert_eq!(
        codex.source,
        Fact::Known(InstallSource::Npm("@openai/codex"))
    );
    assert_eq!(
        codex.version,
        versioned("0.179.0", VersionFrom::PackageMetadata)
    );
}

/// Shims of one npm package are one install, and each keeps where it leads:
/// the install's target is the best-read entry's, so a grant for one entry
/// binds that entry's own (#1136). An entry whose target was not read has
/// none, whatever the others lead to.
#[test]
fn each_entry_of_an_install_keeps_its_own_target() {
    let other = r"C:\Users\dev\AppData\Roaming\npm\node_modules\@openai\codex\bin\other.js";
    let cmd = format!(r"{NPM}\codex.cmd");
    let ps1 = format!(r"{NPM}\codex.ps1");
    let exe = format!(r"{NPM}\codex.exe");
    let meta = || package("@openai/codex", "0.179.0");
    let mut denied = shim("codex", &exe, CODEX_JS, None);
    denied.state = TargetState::Denied;
    let found = [
        shim("codex", &cmd, CODEX_JS, meta()),
        shim("codex", &ps1, other, meta()),
        denied,
    ];
    let installs = resolve(&found, &[], OsFamily::Windows);
    assert_eq!(installs.len(), 1, "{installs:#?}");
    let codex = &installs[0];
    assert_eq!(codex.paths, [cmd.clone(), ps1.clone(), exe.clone()]);
    assert_eq!(codex.target.as_deref(), Some(CODEX_JS));
    assert_eq!(
        codex.entry_targets,
        [Some(CODEX_JS.to_owned()), Some(other.to_owned()), None]
    );
    assert_eq!(codex.target_of(&ps1, OsFamily::Windows), Some(other));
    // Spelled as the inventory compares paths on Windows.
    assert_eq!(
        codex.target_of(&cmd.to_uppercase(), OsFamily::Windows),
        Some(CODEX_JS)
    );
    assert_eq!(codex.target_of(&exe, OsFamily::Windows), None);
    assert_eq!(
        codex.target_of(r"C:\elsewhere\codex.cmd", OsFamily::Windows),
        None
    );
    // A record whose targets do not match its paths names none.
    let mut short = codex.clone();
    short.entry_targets.pop();
    assert_eq!(short.target_of(&cmd, OsFamily::Windows), None);
}

/// Claude Code 2.1.113 and later ship a native `bin/claude.exe` in the npm
/// package, which the shim starts directly.
#[test]
fn a_native_binary_inside_the_npm_package_is_its_entry_point_when_run_natively() {
    let exe = r"C:\npm\node_modules\@anthropic-ai\claude-code\bin\claude.exe";
    let mut native = shim(
        "claude",
        r"C:\npm\claude.cmd",
        exe,
        package("@anthropic-ai/claude-code", "2.1.355"),
    );
    native.runner = Some(EntryKind::Native);
    let installs = resolve(std::slice::from_ref(&native), &[], OsFamily::Windows);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::EntryPoint)
    );
    // The same file run as a Node script is not that entry point.
    native.runner = Some(EntryKind::Script);
    let installs = resolve(&[native], &[], OsFamily::Windows);
    assert_eq!(
        installs[0].identity,
        Identity::Inconclusive {
            candidates: vec![AgentProduct::ClaudeCode]
        }
    );
}

/// The native installer's `~\.local\bin\claude.exe` is no catalog entry
/// point. Its explicit version check and its version resource confirm it.
#[test]
fn a_native_claude_install_is_confirmed_by_its_version_check_or_version_resource() {
    let path = r"C:\Users\PC\.local\bin\claude.exe";
    let exe = program("claude", path, Some(EntryKind::Native));
    // The name alone is a candidate, not a product.
    let alone = resolve(std::slice::from_ref(&exe), &[], OsFamily::Windows);
    assert_eq!(
        alone[0].identity,
        Identity::Inconclusive {
            candidates: vec![AgentProduct::ClaudeCode]
        }
    );
    assert_eq!(alone[0].version, None);
    assert_eq!(alone[0].source, Fact::Unknown);
    // The explicit check ran the same file, spelled with another case.
    let check = ExplicitCheck {
        product: AgentProduct::ClaudeCode,
        path: r"c:\users\pc\.local\bin\CLAUDE.exe",
        version: Some("2.1.355"),
        names_product: true,
    };
    let checked = resolve(std::slice::from_ref(&exe), &[check], OsFamily::Windows);
    assert_eq!(
        checked[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::VersionCommand)
    );
    assert_eq!(
        checked[0].version,
        versioned("2.1.355", VersionFrom::VersionCommand)
    );
    assert_eq!(checked[0].source, Fact::Unknown);
    // The version resource names the product.
    let mut resource = exe.clone();
    resource.file = Some(FileMeta {
        product: "Claude Code".to_owned(),
        version: Some("2.1.355.0".to_owned()),
    });
    let read = resolve(std::slice::from_ref(&resource), &[], OsFamily::Windows);
    assert_eq!(
        read[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::FileMetadata)
    );
    assert_eq!(
        read[0].version,
        versioned("2.1.355.0", VersionFrom::FileMetadata)
    );
    // With both, the version check's answer is the version.
    let both = resolve(&[resource], &[check], OsFamily::Windows);
    assert_eq!(
        both[0].version,
        versioned("2.1.355", VersionFrom::VersionCommand)
    );
    // Another product's check, a check of another path, or one with no banner, proves
    // nothing.
    for other in [
        ExplicitCheck {
            product: AgentProduct::Codex,
            ..check
        },
        ExplicitCheck {
            version: None,
            ..check
        },
        ExplicitCheck {
            path: r"C:\other\claude.exe",
            ..check
        },
    ] {
        let installs = resolve(std::slice::from_ref(&exe), &[other], OsFamily::Windows);
        assert_eq!(installs[0].identity.product(), None, "{other:?}");
    }
}

/// The native installer's `~/.local/bin/claude` link leads to a release file
/// named after its version: the vendor's own install, with that version.
#[test]
fn the_native_installers_release_link_is_a_vendor_install() {
    let found = link(
        "claude",
        "/home/dev/.local/bin/claude",
        "/home/dev/.local/share/claude/versions/2.1.355",
        EntryKind::Native,
    );
    let installs = resolve(std::slice::from_ref(&found), &[], OsFamily::Posix);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::EntryPoint)
    );
    assert_eq!(installs[0].source, Fact::Known(InstallSource::Vendor));
    assert_eq!(
        installs[0].version,
        versioned("2.1.355", VersionFrom::InstallPath)
    );
    // Run as a script, or named like no release, it is not that layout.
    for (target, runner) in [
        (
            "/home/dev/.local/share/claude/versions/2.1.355",
            EntryKind::Script,
        ),
        (
            "/home/dev/.local/share/claude/versions/latest",
            EntryKind::Native,
        ),
    ] {
        let other = link("claude", "/home/dev/.local/bin/claude", target, runner);
        assert_eq!(
            resolve(&[other], &[], OsFamily::Posix)[0]
                .identity
                .product(),
            None,
            "{target}"
        );
    }
}

/// Two `PATH` entries that lead to the same file, and two that lead into
/// the same package by different bins, are each one install.
#[test]
fn alternate_paths_to_one_installation_are_one_install() {
    let target = "/usr/lib/node_modules/@openai/codex/bin/codex.js";
    let found = [
        link("codex", "/usr/local/bin/codex", target, EntryKind::Script),
        link("codex", "/home/dev/bin/codex", target, EntryKind::Script),
        // The same path twice (a directory listed twice on PATH) is kept once.
        link("codex", "/usr/local/bin/codex", target, EntryKind::Script),
    ];
    let installs = resolve(&found, &[], OsFamily::Posix);
    assert_eq!(installs.len(), 1);
    assert_eq!(
        installs[0].paths,
        ["/usr/local/bin/codex", "/home/dev/bin/codex"]
    );
    let kilo = "/usr/lib/node_modules/@kilocode/cli/bin/kilo";
    let found = [
        link("kilo", "/usr/bin/kilo", kilo, EntryKind::Script),
        link("kilocode", "/usr/bin/kilocode", kilo, EntryKind::Script),
    ];
    let installs = resolve(&found, &[], OsFamily::Posix);
    assert_eq!(installs.len(), 1);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::Kilo, Evidence::EntryPoint)
    );
    // Windows compares names without case.
    let found = [
        shim("claude", r"C:\npm\claude.cmd", CLAUDE_JS, None),
        shim(
            "claude",
            r"C:\NPM\Claude.ps1",
            &CLAUDE_JS
                .to_uppercase()
                .replace("NODE_MODULES", "node_modules"),
            None,
        ),
    ];
    assert_eq!(resolve(&found, &[], OsFamily::Windows).len(), 1);
}

/// Two independent installs of one product, with different versions, stay
/// apart, in PATH order.
#[test]
fn two_independent_versions_are_two_installs() {
    let found = [
        link(
            "claude",
            "/home/dev/.npm-global/bin/claude",
            "/home/dev/.npm-global/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            EntryKind::Script,
        ),
        link(
            "claude",
            "/usr/local/bin/claude",
            "/usr/local/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            EntryKind::Script,
        ),
    ];
    let mut found = found.to_vec();
    found[0].package = package("@anthropic-ai/claude-code", "2.1.100");
    found[1].package = package("@anthropic-ai/claude-code", "1.0.30");
    let installs = resolve(&found, &[], OsFamily::Posix);
    assert_eq!(installs.len(), 2);
    let versions: Vec<_> = installs
        .iter()
        .map(|i| i.version.as_ref().unwrap().version.as_str())
        .collect();
    assert_eq!(versions, ["2.1.100", "1.0.30"]);
    assert!(
        installs
            .iter()
            .all(|i| i.identity.product() == Some(AgentProduct::ClaudeCode))
    );
}

/// A shim alone is inconclusive: a target that is gone, unreadable or never
/// found names no product, keeps no version and no source.
#[test]
fn a_shim_whose_target_cannot_be_read_is_inconclusive() {
    for state in [
        TargetState::Missing,
        TargetState::Denied,
        TargetState::Unknown,
    ] {
        let mut found = shim(
            "claude",
            r"C:\npm\claude.cmd",
            CLAUDE_JS,
            package("@anthropic-ai/claude-code", "2.1.100"),
        );
        found.state = state;
        if state == TargetState::Unknown {
            found.target = None;
        }
        let installs = resolve(&[found], &[], OsFamily::Windows);
        assert_eq!(installs.len(), 1);
        let install = &installs[0];
        assert_eq!(
            install.identity,
            Identity::Inconclusive {
                candidates: vec![AgentProduct::ClaudeCode]
            },
            "{state:?}"
        );
        assert_eq!(install.state, state);
        assert_eq!(install.source, Fact::Unknown);
        assert_eq!(install.version, None);
    }
    // Two shims of one package whose target is gone are still one install.
    let mut cmd = shim("codex", r"C:\npm\codex.cmd", CODEX_JS, None);
    cmd.state = TargetState::Missing;
    let mut ps1 = cmd.clone();
    ps1.path = r"C:\npm\codex.ps1".to_owned();
    assert_eq!(resolve(&[cmd, ps1], &[], OsFamily::Windows).len(), 1);
}

/// Names other programs use never become the product without evidence; a
/// `pi` that is Oh My Pi's entry point is Oh My Pi.
#[test]
fn collisions_stay_candidates_until_evidence_picks_one() {
    let goose = program("goose", "/usr/local/bin/goose", Some(EntryKind::Native));
    let pi = program("pi", "/usr/local/bin/pi", Some(EntryKind::Native));
    let agent = program("agent", "/usr/bin/agent", Some(EntryKind::Native));
    let installs = resolve(&[goose, pi, agent], &[], OsFamily::Posix);
    let candidates: Vec<_> = installs
        .iter()
        .map(|i| match &i.identity {
            Identity::Inconclusive { candidates } => candidates.clone(),
            other @ Identity::Confirmed { .. } => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        candidates,
        [
            vec![AgentProduct::Goose],
            vec![AgentProduct::Pi, AgentProduct::OhMyPi],
            vec![AgentProduct::CursorCli],
        ]
    );
    let omp = link(
        "pi",
        "/usr/local/bin/pi",
        "/usr/local/lib/node_modules/@oh-my-pi/pi-coding-agent/dist/cli.js",
        EntryKind::Script,
    );
    assert_eq!(
        resolve(&[omp], &[], OsFamily::Posix)[0].identity,
        confirmed(AgentProduct::OhMyPi, Evidence::EntryPoint)
    );
    // pressly's goose from Homebrew is not Block's Goose (`block-goose-cli`).
    let pressly = link(
        "goose",
        "/opt/homebrew/bin/goose",
        "/opt/homebrew/Cellar/goose/3.24.1/bin/goose",
        EntryKind::Native,
    );
    assert_eq!(
        resolve(&[pressly], &[], OsFamily::Posix)[0]
            .identity
            .product(),
        None
    );
    // A version resource naming another product confirms nothing.
    let mut other = program("claude", r"C:\bin\claude.exe", Some(EntryKind::Native));
    other.file = Some(FileMeta {
        product: "Something Else".to_owned(),
        version: Some("1.0".to_owned()),
    });
    assert_eq!(
        resolve(&[other], &[], OsFamily::Windows)[0]
            .identity
            .product(),
        None
    );
}

#[test]
fn the_npm_source_needs_the_packages_own_metadata_and_a_top_level_package() {
    let target = "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js";
    let mut found = link("claude", "/usr/bin/claude", target, EntryKind::Script);
    // No package.json read: the product is known, its source and version are not.
    let none = resolve(std::slice::from_ref(&found), &[], OsFamily::Posix);
    assert_eq!(
        none[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::EntryPoint)
    );
    assert_eq!(none[0].source, Fact::Unknown);
    assert_eq!(none[0].version, None);
    // A package.json of another name is not this package's.
    found.package = package("claude-code-wrapper", "9.9.9");
    let wrong = resolve(std::slice::from_ref(&found), &[], OsFamily::Posix);
    assert_eq!(wrong[0].source, Fact::Unknown);
    assert_eq!(wrong[0].version, None);
    // A package.json without a plain version: the source is known, the version is not.
    found.package = Some(PackageMeta {
        name: "@anthropic-ai/claude-code".to_owned(),
        version: None,
    });
    let unknown = resolve(std::slice::from_ref(&found), &[], OsFamily::Posix);
    assert_eq!(
        unknown[0].source,
        Fact::Known(InstallSource::Npm("@anthropic-ai/claude-code"))
    );
    assert_eq!(unknown[0].version, None);
    // The explicit check then gives the version, with its provenance.
    let check = ExplicitCheck {
        product: AgentProduct::ClaudeCode,
        path: "/usr/bin/claude",
        version: Some("2.1.100"),
        names_product: true,
    };
    let checked = resolve(std::slice::from_ref(&found), &[check], OsFamily::Posix);
    assert_eq!(
        checked[0].version,
        versioned("2.1.100", VersionFrom::VersionCommand)
    );
    // A copy bundled inside another package follows that package.
    let mut bundled = link(
        "claude",
        "/usr/bin/claude",
        "/usr/lib/node_modules/some-tool/node_modules/@anthropic-ai/claude-code/cli.js",
        EntryKind::Script,
    );
    bundled.package = package("@anthropic-ai/claude-code", "2.1.100");
    let installs = resolve(&[bundled], &[], OsFamily::Posix);
    assert_eq!(
        installs[0].identity.product(),
        Some(AgentProduct::ClaudeCode)
    );
    assert_eq!(installs[0].source, Fact::Unknown);
    // pnpm's store is not another package.
    let mut pnpm = link(
        "claude",
        "/home/dev/.local/share/pnpm/claude",
        "/home/dev/.local/share/pnpm/global/5/node_modules/.pnpm/@anthropic-ai+claude-code@2.1.100/node_modules/@anthropic-ai/claude-code/cli.js",
        EntryKind::Script,
    );
    pnpm.package = package("@anthropic-ai/claude-code", "2.1.100");
    assert_eq!(
        resolve(&[pnpm], &[], OsFamily::Posix)[0].source,
        Fact::Known(InstallSource::Npm("@anthropic-ai/claude-code"))
    );
    // A package the catalog does not list for the product is no source.
    let mut gemini_old = link(
        "opencode",
        "/usr/bin/opencode",
        "/usr/lib/node_modules/opencode-ai/bin/opencode",
        EntryKind::Script,
    );
    gemini_old.package = package("opencode-ai", "1.19.6");
    let installs = resolve(&[gemini_old], &[], OsFamily::Posix);
    assert_eq!(
        installs[0].source,
        Fact::Known(InstallSource::Npm("opencode-ai"))
    );
}

/// `OpenCode`'s two npm packages are two sources; neither stands for the other.
#[test]
fn opencode_cli_and_opencode_ai_are_different_sources() {
    let mut cli = shim(
        "opencode",
        r"C:\npm\opencode.cmd",
        r"C:\npm\node_modules\@opencode\cli\bin\opencode.exe",
        package("@opencode/cli", "2.6.6"),
    );
    cli.runner = Some(EntryKind::Native);
    let mut ai = shim(
        "opencode",
        r"C:\other\opencode.cmd",
        r"C:\other\node_modules\opencode-ai\bin\opencode.exe",
        package("opencode-ai", "1.19.6"),
    );
    ai.runner = Some(EntryKind::Native);
    let installs = resolve(&[cli, ai], &[], OsFamily::Windows);
    let sources: Vec<_> = installs.iter().map(|i| i.source).collect();
    assert_eq!(
        sources,
        [
            Fact::Known(InstallSource::Npm("@opencode/cli")),
            Fact::Known(InstallSource::Npm("opencode-ai")),
        ]
    );
}

#[test]
fn homebrew_and_winget_installs_name_their_catalog_source() {
    let cask = link(
        "claude",
        "/opt/homebrew/bin/claude",
        "/opt/homebrew/Caskroom/claude-code/2.1.100/claude",
        EntryKind::Native,
    );
    let tap = link(
        "omp",
        "/opt/homebrew/bin/omp",
        "/opt/homebrew/Cellar/omp/3.1.0/bin/omp",
        EntryKind::Native,
    );
    let installs = resolve(&[cask, tap], &[], OsFamily::Posix);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::InstallPath)
    );
    assert_eq!(
        installs[0].source,
        Fact::Known(InstallSource::HomebrewCask("claude-code"))
    );
    assert_eq!(
        installs[0].version,
        versioned("2.1.100", VersionFrom::InstallPath)
    );
    assert_eq!(
        installs[1].source,
        Fact::Known(InstallSource::HomebrewFormula("can1357/tap/omp"))
    );
    // A keg outside the trusted prefixes is not Homebrew's.
    let elsewhere = link(
        "claude",
        "/tmp/Caskroom/claude-code/2.1.100/claude",
        "/tmp/Caskroom/claude-code/2.1.100/claude",
        EntryKind::Native,
    );
    assert_eq!(
        resolve(&[elsewhere], &[], OsFamily::Posix)[0].source,
        Fact::Unknown
    );
    let winget = PathMatch {
        target: Some(
            r"C:\Users\dev\AppData\Local\Microsoft\WinGet\Packages\Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe\claude.exe"
                .to_owned(),
        ),
        state: TargetState::Resolved,
        ..program(
            "claude",
            r"C:\Users\dev\AppData\Local\Microsoft\WinGet\Links\claude.exe",
            Some(EntryKind::Native),
        )
    };
    let installs = resolve(&[winget], &[], OsFamily::Windows);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::InstallPath)
    );
    assert_eq!(
        installs[0].source,
        Fact::Known(InstallSource::WinGet("Anthropic.ClaudeCode"))
    );
    assert_eq!(installs[0].version, None);
    // WinGet may put a package's own folder on `PATH` instead of a link, as
    // it does for Goose's CLI.
    let goose = program(
        "goose",
        r"C:\Users\dev\AppData\Local\Microsoft\WinGet\Packages\AgenticAIFoundation.gooseCLI_Microsoft.Winget.Source_8wekyb3d8bbwe\goose-package\goose.exe",
        Some(EntryKind::Native),
    );
    let installs = resolve(&[goose], &[], OsFamily::Windows);
    // The binary is the catalog's entry point there, and the folder still
    // names WinGet as its source.
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::Goose, Evidence::EntryPoint)
    );
    assert_eq!(
        installs[0].source,
        Fact::Known(InstallSource::WinGet("AgenticAIFoundation.gooseCLI"))
    );
}

/// A Windows install script's own folder identifies its product; the same
/// command in a shared folder stays a name.
#[test]
fn windows_vendor_folders_confirm_their_product() {
    let installs = resolve(
        &[
            program(
                "hermes",
                r"C:\Users\dev\AppData\Local\hermes\bin\hermes.exe",
                Some(EntryKind::Native),
            ),
            program(
                "omp",
                r"C:\Users\dev\AppData\Local\omp\omp.exe",
                Some(EntryKind::Native),
            ),
            program(
                "amp",
                r"C:\Users\dev\.amp\bin\amp.exe",
                Some(EntryKind::Native),
            ),
            program(
                "aider",
                r"C:\Users\dev\.local\bin\aider.exe",
                Some(EntryKind::Native),
            ),
        ],
        &[],
        OsFamily::Windows,
    );
    let found: Vec<_> = installs.iter().map(|i| i.identity.clone()).collect();
    assert_eq!(
        found,
        [
            confirmed(AgentProduct::HermesAgent, Evidence::EntryPoint),
            confirmed(AgentProduct::OhMyPi, Evidence::EntryPoint),
            confirmed(AgentProduct::Amp, Evidence::EntryPoint),
            Identity::Inconclusive {
                candidates: vec![AgentProduct::Aider]
            },
        ]
    );
    // The folder says what it is, not where it came from or which release.
    assert!(
        installs
            .iter()
            .all(|i| i.source == Fact::Unknown && i.version.is_none())
    );
}

/// A launcher whose target the check did not follow.
fn launcher(command: &str, path: &str) -> PathMatch {
    PathMatch {
        target: None,
        state: TargetState::Unknown,
        ..program(command, path, None)
    }
}

/// Cursor's Windows installer puts `cursor-agent` and `agent` launchers, a
/// `.cmd` and a `.ps1` each, in its own folder: they are one Cursor CLI
/// install from its installer, in `PATH` order. The same names anywhere else
/// stay candidates, as does a launcher the check could read but not trust.
#[test]
fn a_vendor_launcher_folder_confirms_one_install() {
    const DIR: &str = r"C:\Users\dev\AppData\Local\cursor-agent";
    let installs = resolve(
        &[
            launcher("cursor-agent", &format!(r"{DIR}\cursor-agent.cmd")),
            launcher("cursor-agent", &format!(r"{DIR}\cursor-agent.ps1")),
            launcher("agent", &format!(r"{DIR}\agent.cmd")),
            launcher("agent", &format!(r"{DIR}\agent.ps1")),
            launcher("agent", r"C:\tools\agent.cmd"),
        ],
        &[],
        OsFamily::Windows,
    );
    assert_eq!(installs.len(), 2, "{installs:#?}");
    let cursor = &installs[0];
    assert_eq!(
        cursor.identity,
        confirmed(AgentProduct::CursorCli, Evidence::EntryPoint)
    );
    assert_eq!(cursor.source, Fact::Known(InstallSource::Vendor));
    assert_eq!(cursor.version, None);
    assert_eq!(cursor.state, TargetState::Unknown);
    assert_eq!(
        cursor.paths,
        [
            format!(r"{DIR}\cursor-agent.cmd"),
            format!(r"{DIR}\cursor-agent.ps1"),
            format!(r"{DIR}\agent.cmd"),
            format!(r"{DIR}\agent.ps1"),
        ]
    );
    assert_eq!(
        installs[1].identity,
        Identity::Inconclusive {
            candidates: vec![AgentProduct::CursorCli]
        }
    );
    // Its path is the evidence only for a launcher the check did not follow: one it
    // could not read at all, or one in another folder, names nothing.
    let mut denied = launcher(
        "cursor-agent",
        r"C:\Users\dev\AppData\Local\cursor-agent\cursor-agent.cmd",
    );
    denied.state = TargetState::Denied;
    let nested = launcher(
        "cursor-agent",
        r"C:\Users\dev\AppData\Local\other\cursor-agent\bin\cursor-agent.cmd",
    );
    for found in [denied, nested] {
        assert_eq!(
            resolve(&[found], &[], OsFamily::Windows)[0]
                .identity
                .product(),
            None
        );
    }
}

/// A console script in a uv tool environment is the `PyPI` package that
/// environment is named after: on Windows through the interpreter its
/// trampoline names, elsewhere through the link uv puts on `PATH`. Any other
/// virtual environment, or a uv tool of another package, stays a candidate.
#[test]
fn a_uv_tool_environment_names_its_pypi_package() {
    let windows = link(
        "aider",
        r"C:\Users\dev\.local\bin\aider.exe",
        r"C:\Users\dev\AppData\Roaming\uv\tools\aider-chat\Scripts\python.exe",
        EntryKind::Python,
    );
    let posix = link(
        "aider",
        "/home/dev/.local/bin/aider",
        "/home/dev/.local/share/uv/tools/aider-chat/bin/aider",
        EntryKind::Python,
    );
    for (found, family) in [(windows, OsFamily::Windows), (posix, OsFamily::Posix)] {
        let install = &resolve(&[found], &[], family)[0];
        assert_eq!(
            install.identity,
            confirmed(AgentProduct::Aider, Evidence::InstallPath)
        );
        assert_eq!(
            install.source,
            Fact::Known(InstallSource::PyPi("aider-chat"))
        );
        assert_eq!(install.version, None);
    }
    // PyPI compares names normalized: `Aider_Chat` is `aider-chat`.
    let spelled = link(
        "aider",
        "/home/dev/.local/bin/aider",
        "/home/dev/.local/share/uv/tools/Aider_Chat/bin/aider",
        EntryKind::Python,
    );
    assert_eq!(
        resolve(&[spelled], &[], OsFamily::Posix)[0]
            .identity
            .product(),
        Some(AgentProduct::Aider)
    );
    for target in [
        "/home/dev/venv/bin/aider",
        "/home/dev/.local/share/uv/tools/aider-fork/bin/aider",
        "/home/dev/.local/share/uv/tools/aider-chat",
        "/home/dev/.local/share/pipx/venvs/aider-chat/bin/aider",
    ] {
        let found = link(
            "aider",
            "/home/dev/.local/bin/aider",
            target,
            EntryKind::Python,
        );
        assert_eq!(
            resolve(&[found], &[], OsFamily::Posix)[0]
                .identity
                .product(),
            None,
            "{target}"
        );
    }
    // Two console scripts of one tool environment are one install.
    let first = link(
        "aider",
        r"C:\Users\dev\.local\bin\aider.exe",
        r"C:\Users\dev\AppData\Roaming\uv\tools\aider-chat\Scripts\python.exe",
        EntryKind::Python,
    );
    let second = link(
        "aider",
        r"C:\other\bin\aider.exe",
        r"C:\Users\dev\AppData\Roaming\uv\tools\aider-chat\Scripts\python.exe",
        EntryKind::Python,
    );
    let installs = resolve(&[first, second], &[], OsFamily::Windows);
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0].paths.len(), 2);
}

#[test]
fn an_inventory_reads_its_products_and_stale_installs() {
    let installs = resolve(
        &[
            shim("claude", r"C:\npm\claude.cmd", CLAUDE_JS, None),
            program("goose", r"C:\bin\goose.exe", Some(EntryKind::Native)),
        ],
        &[],
        OsFamily::Windows,
    );
    let mut inventory = AgentInventory {
        status: CheckStatus::Failed,
        reason: None,
        checked_ms: 20,
        observed_ms: Some(10),
        installs,
    };
    inventory.installs[0].observed_ms = Some(10);
    inventory.installs[1].observed_ms = Some(20);
    assert_eq!(inventory.installs_of(AgentProduct::ClaudeCode).count(), 1);
    assert_eq!(inventory.installs_of(AgentProduct::Goose).count(), 0);
    assert!(inventory.is_stale(&inventory.installs[0]));
    assert!(!inventory.is_stale(&inventory.installs[1]));
}

#[test]
fn install_keys_follow_the_package_keg_or_winget_directory() {
    let key = |target: &str, family| {
        install_key(
            &PathMatch {
                target: Some(target.to_owned()),
                ..program("x", "/p", None)
            },
            family,
        )
    };
    assert_eq!(
        key("/a/node_modules/@s/n/bin/x.js", OsFamily::Posix),
        "/a/node_modules/@s/n"
    );
    assert_eq!(
        key("/a/node_modules/n/x.js", OsFamily::Posix),
        "/a/node_modules/n"
    );
    assert_eq!(
        key("/opt/homebrew/Cellar/omp/3.1.0/bin/omp", OsFamily::Posix),
        "/opt/homebrew/Cellar/omp/3.1.0"
    );
    // A directory that only shares the name is not a keg.
    assert_eq!(
        key("/srv/Cellar/a/b/c", OsFamily::Posix),
        "/srv/Cellar/a/b/c"
    );
    assert_eq!(
        key(r"C:\x\WinGet\Packages\A.B_src\bin\a.exe", OsFamily::Windows),
        "c:/x/winget/packages/a.b_src"
    );
    assert_eq!(
        key(r"C:\packages\bin\a.exe", OsFamily::Windows),
        "c:/packages/bin/a.exe"
    );
}

/// A multi-call launcher (Volta, mise, snap) that commands of different
/// products lead to is one install per product, and one product's check
/// never names the other's path.
#[test]
fn one_launcher_for_unrelated_commands_is_one_install_per_product() {
    let launcher = "/home/dev/.volta/bin/volta-shim";
    let found = [
        link(
            "claude",
            "/home/dev/.volta/bin/claude",
            launcher,
            EntryKind::Native,
        ),
        link(
            "codex",
            "/home/dev/.volta/bin/codex",
            launcher,
            EntryKind::Native,
        ),
        // An alias of the same product still joins its install.
        link(
            "kilo",
            "/home/dev/.volta/bin/kilo",
            launcher,
            EntryKind::Native,
        ),
        link(
            "kilocode",
            "/home/dev/.volta/bin/kilocode",
            launcher,
            EntryKind::Native,
        ),
    ];
    let check = ExplicitCheck {
        product: AgentProduct::ClaudeCode,
        path: "/home/dev/.volta/bin/claude",
        version: Some("2.1.0"),
        names_product: true,
    };
    let installs = resolve(&found, &[check], OsFamily::Posix);
    let summary: Vec<_> = installs
        .iter()
        .map(|i| (i.identity.product(), i.paths.clone()))
        .collect();
    assert_eq!(
        summary,
        [
            (
                Some(AgentProduct::ClaudeCode),
                vec!["/home/dev/.volta/bin/claude".to_owned()]
            ),
            (None, vec!["/home/dev/.volta/bin/codex".to_owned()]),
            (
                None,
                vec![
                    "/home/dev/.volta/bin/kilo".to_owned(),
                    "/home/dev/.volta/bin/kilocode".to_owned()
                ]
            ),
        ]
    );
}

/// A Homebrew formula built from an npm package keeps the package in its
/// keg: the formula is the source, never npm.
#[test]
fn an_npm_package_inside_a_homebrew_keg_is_the_formulas() {
    let target = "/opt/homebrew/Cellar/gemini-cli/0.9.0/libexec/lib/node_modules/@google/gemini-cli/dist/index.js";
    let found = link(
        "gemini",
        "/opt/homebrew/bin/gemini",
        target,
        EntryKind::Script,
    );
    let found = PathMatch {
        package: package("@google/gemini-cli", "0.9.0"),
        ..found
    };
    let installs = resolve(std::slice::from_ref(&found), &[], OsFamily::Posix);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::GeminiCli, Evidence::EntryPoint)
    );
    assert_eq!(
        installs[0].source,
        Fact::Known(InstallSource::HomebrewFormula("gemini-cli"))
    );
    assert_eq!(
        installs[0].version,
        versioned("0.9.0", VersionFrom::InstallPath)
    );
    // A keg the catalog does not list for the product proves no source at all.
    let other = PathMatch {
        target: Some(target.replace("Cellar/gemini-cli", "Cellar/other")),
        ..found.clone()
    };
    let installs = resolve(&[other], &[], OsFamily::Posix);
    assert_eq!(installs[0].source, Fact::Unknown);
    assert_eq!(installs[0].version, None);
    // A keg-only Node's npm installs its global packages in the Node keg: those are npm's.
    let node = PathMatch {
        target: Some(
            "/opt/homebrew/Cellar/node@22/22.11.0/lib/node_modules/@google/gemini-cli/dist/index.js"
                .to_owned(),
        ),
        ..found
    };
    let installs = resolve(&[node], &[], OsFamily::Posix);
    assert_eq!(
        installs[0].source,
        Fact::Known(InstallSource::Npm("@google/gemini-cli"))
    );
    assert_eq!(
        installs[0].version,
        versioned("0.9.0", VersionFrom::PackageMetadata)
    );
}

/// One file reached through two `PATH` directories, one a link to the
/// other (`/bin` to `/usr/bin` on a merged `/usr`), is one install: the
/// check gives both the file's canonical path as target.
#[test]
fn one_file_through_a_linked_directory_is_one_install() {
    let found = [
        program("aider", "/usr/bin/aider", Some(EntryKind::Native)),
        PathMatch {
            target: Some("/usr/bin/aider".to_owned()),
            ..program("aider", "/bin/aider", Some(EntryKind::Native))
        },
    ];
    let installs = resolve(&found, &[], OsFamily::Posix);
    assert_eq!(installs.len(), 1);
    assert_eq!(installs[0].paths, ["/usr/bin/aider", "/bin/aider"]);
}

/// A bare version banner proves only that something printed a version: it
/// names no product, but gives a confirmed install its version.
#[test]
fn a_bare_version_banner_gives_a_version_but_no_identity() {
    let path = "/usr/local/bin/gemini";
    let bare = ExplicitCheck {
        product: AgentProduct::GeminiCli,
        path,
        version: Some("1.0.0"),
        names_product: false,
    };
    let unknown = program("gemini", path, Some(EntryKind::Native));
    let installs = resolve(std::slice::from_ref(&unknown), &[bare], OsFamily::Posix);
    assert_eq!(installs[0].identity.product(), None);
    assert_eq!(installs[0].version, None);
    let npm = link(
        "gemini",
        path,
        "/usr/local/lib/node_modules/@google/gemini-cli/dist/index.js",
        EntryKind::Script,
    );
    let installs = resolve(&[npm], &[bare], OsFamily::Posix);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::GeminiCli, Evidence::EntryPoint)
    );
    assert_eq!(
        installs[0].version,
        versioned("1.0.0", VersionFrom::VersionCommand)
    );
}

/// A shell joins a `PATH` entry that ends in `/` with a name as `dir//name`;
/// the check's path and the inventory's are still the same file.
#[test]
fn a_doubled_separator_names_the_same_path() {
    let check = ExplicitCheck {
        product: AgentProduct::ClaudeCode,
        path: "/home/dev/.local/bin//claude",
        version: Some("2.1.0"),
        names_product: true,
    };
    let found = program(
        "claude",
        "/home/dev/.local/bin/claude",
        Some(EntryKind::Native),
    );
    let installs = resolve(&[found], &[check], OsFamily::Posix);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::VersionCommand)
    );
    assert!(same_path(r"C:\a\\b", "c:/A/b", OsFamily::Windows));
}

/// A version resource gives a version only when it names the product: a
/// runtime's resource on a product's program is the runtime's version.
#[test]
fn a_foreign_version_resource_gives_no_version() {
    let path = r"C:\Users\dev\AppData\Local\Microsoft\WinGet\Packages\Anthropic.ClaudeCode_Microsoft.Winget.Source_8wekyb3d8bbwe\claude.exe";
    let found = |product: &str| PathMatch {
        file: Some(FileMeta {
            product: product.to_owned(),
            version: Some("1.3.0".to_owned()),
        }),
        ..program("claude", path, Some(EntryKind::Native))
    };
    let installs = resolve(&[found("Bun")], &[], OsFamily::Windows);
    assert_eq!(
        installs[0].identity,
        confirmed(AgentProduct::ClaudeCode, Evidence::InstallPath)
    );
    assert_eq!(installs[0].version, None);
    let installs = resolve(&[found("Claude Code")], &[], OsFamily::Windows);
    assert_eq!(
        installs[0].version,
        versioned("1.3.0", VersionFrom::FileMetadata)
    );
}

/// Any Python console script named `hermes` in a virtual environment on `PATH`
/// matches Hermes Agent's entry point, so that match alone names no product.
#[test]
fn a_python_console_script_alone_stays_a_candidate() {
    let found = program(
        "hermes",
        "/home/me/other-tool/venv/bin/hermes",
        Some(EntryKind::Python),
    );
    let installs = resolve(&[found], &[], OsFamily::Posix);
    assert_eq!(
        installs[0].identity,
        Identity::Inconclusive {
            candidates: vec![AgentProduct::HermesAgent]
        }
    );
    assert_eq!(installs[0].source, Fact::Unknown);
    assert_eq!(installs[0].version, None);
}

/// A copy in the Nix store, or in a keg under a Homebrew prefix the check does
/// not trust, is the store's even with a matching `package.json`: never npm's.
#[test]
fn a_store_copy_of_an_npm_package_is_never_npm_s() {
    let node = "lib/node_modules/@google/gemini-cli/dist/index.js";
    for target in [
        format!("/nix/store/abc-gemini-cli-0.9.0/{node}"),
        format!("/home/u/.linuxbrew/Cellar/gemini-cli/0.9.0/libexec/{node}"),
    ] {
        let found = PathMatch {
            package: package("@google/gemini-cli", "0.9.0"),
            ..link("gemini", "/home/u/bin/gemini", &target, EntryKind::Script)
        };
        let installs = resolve(&[found], &[], OsFamily::Posix);
        assert_eq!(
            installs[0].identity,
            confirmed(AgentProduct::GeminiCli, Evidence::EntryPoint),
            "{target}"
        );
        assert_eq!(installs[0].source, Fact::Unknown, "{target}");
        assert_eq!(installs[0].version, None, "{target}");
    }
}

#[test]
fn store_managed_copies_are_told_by_their_store_under_any_prefix() {
    for (path, managed) in [
        ("/nix/store/abc-codex/bin/codex", true),
        ("/opt/homebrew/Cellar/codex/1.0/bin/codex", true),
        ("/home/u/.linuxbrew/Cellar/gemini-cli/1/libexec/x.js", true),
        ("/srv/brew/Cellar/goose/2/bin/goose", true),
        // Node's own keg holds what a keg-only Node's npm installed.
        (
            "/opt/homebrew/Cellar/node/23.1.0/lib/node_modules/x/cli.js",
            false,
        ),
        (
            "/home/u/.linuxbrew/Cellar/node@22/22.1/lib/node_modules/x/cli.js",
            false,
        ),
        (
            "/usr/lib/node_modules/@google/gemini-cli/dist/index.js",
            false,
        ),
        ("/opt/nix/store/x", false),
        ("/opt/Cellar", false),
        ("/home/u/brew/Caskroom/codex/1.0/codex", true),
        ("/opt/Caskroom", false),
    ] {
        assert_eq!(store_managed(path), managed, "{path}");
    }
}

#[test]
fn the_managing_store_is_named_by_its_kind() {
    for (path, store) in [
        ("/nix/store/abc-codex/bin/codex", Some(Store::Nix)),
        (
            "/srv/brew/Cellar/goose/2/bin/goose",
            Some(Store::HomebrewKeg),
        ),
        (
            "/home/u/brew/Caskroom/codex/1.0/codex",
            Some(Store::HomebrewCask),
        ),
        (
            "/opt/homebrew/Cellar/node/23.1.0/lib/node_modules/x/cli.js",
            None,
        ),
        ("/usr/lib/node_modules/x/cli.js", None),
    ] {
        assert_eq!(managing_store(path), store, "{path}");
    }
}

#[test]
fn a_package_inside_another_packages_node_modules_is_nested() {
    for (path, nested) in [
        ("/usr/lib/node_modules/@openai/codex/bin/codex.js", false),
        (
            "/usr/lib/node_modules/wrapper/node_modules/@openai/codex/bin/codex.js",
            true,
        ),
        (
            r"C:\npm\node_modules\wrapper\node_modules\@openai\codex\bin\codex.js",
            true,
        ),
        // pnpm's store is not a package.
        (
            "/p/global/5/node_modules/.pnpm/@openai+codex@0.9.0/node_modules/@openai/codex/bin/codex.js",
            false,
        ),
        ("/usr/local/bin/codex", false),
    ] {
        assert_eq!(nested_package(path), nested, "{path}");
    }
}

/// The update advice reads a copy's npm source from its path alone
/// (`agent_release::npm_source_at`); the inventory reads it from the path and
/// the package's own metadata. For one copy both name the same npm package, or
/// both name none: a store's copy and a package nested in another are npm's in
/// neither.
#[test]
fn the_update_advice_and_the_inventory_agree_on_the_npm_package_of_a_copy() {
    let codex = "node_modules/@openai/codex/bin/codex.js";
    let npm_of = |source: Fact<InstallSource>| match source {
        Fact::Known(InstallSource::Npm(name)) => Some(name),
        _ => None,
    };
    for (target, npm) in [
        (format!("/usr/lib/{codex}"), Some("@openai/codex")),
        (
            format!(
                "/home/u/.local/share/pnpm/global/5/node_modules/.pnpm/@openai+codex@0.9.0/{codex}"
            ),
            Some("@openai/codex"),
        ),
        (
            format!("/opt/homebrew/Cellar/node/23.1.0/lib/{codex}"),
            Some("@openai/codex"),
        ),
        (format!("/usr/lib/node_modules/wrapper/{codex}"), None),
        (format!("/nix/store/abc-codex-0.9.0/lib/{codex}"), None),
        (
            format!("/home/u/.linuxbrew/Cellar/codex/0.9.0/libexec/lib/{codex}"),
            None,
        ),
        (
            format!("/opt/homebrew/Caskroom/codex/0.9.0/lib/{codex}"),
            None,
        ),
    ] {
        let found = PathMatch {
            package: package("@openai/codex", "0.9.0"),
            ..link("codex", "/usr/bin/codex", &target, EntryKind::Script)
        };
        let installs = resolve(&[found], &[], OsFamily::Posix);
        assert_eq!(
            installs[0].identity,
            confirmed(AgentProduct::Codex, Evidence::EntryPoint),
            "{target}"
        );
        assert_eq!(npm_of(installs[0].source), npm, "inventory: {target}");
        assert_eq!(
            npm_of(crate::agent_release::npm_source_at(
                AgentProduct::Codex,
                &target
            )),
            npm,
            "update advice: {target}"
        );
    }
}

/// A package manager's own store or a prefix under a folder named
/// `node_modules` is no package, so a copy there is not nested.
#[test]
fn only_a_package_between_two_node_modules_is_nesting() {
    for nested in [
        "/home/u/proj/node_modules/wrapper/node_modules/@openai/codex/bin/codex.js",
        "/home/u/proj/node_modules/@scope/wrapper/node_modules/@openai/codex/bin/codex.js",
        r"C:\Users\u\AppData\Roaming\npm\node_modules\wrapper\node_modules\@openai\codex\bin\codex.js",
    ] {
        assert!(nested_package(nested), "{nested}");
    }
    for store in [
        "/home/u/proj/node_modules/.pnpm/@openai+codex@0.9.0/node_modules/@openai/codex/bin/codex.js",
        "/home/u/proj/node_modules/.bun/@openai+codex@0.9.0/node_modules/@openai/codex/bin/codex.js",
        "/home/u/proj/node_modules/.store/@openai-codex-npm-0.9.0-ab/node_modules/@openai/codex/bin/codex.js",
        "/home/u/node_modules/.npm-global/lib/node_modules/@openai/codex/bin/codex.js",
        "/usr/lib/node_modules/@openai/codex/bin/codex.js",
        "/a/node_modules/node_modules/@openai/codex/bin/codex.js",
    ] {
        assert!(!nested_package(store), "{store}");
    }
}
