// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::agent_inventory::VersionFrom;
use crate::agent_product::InstallSource::{HomebrewCask, Npm, Vendor, WinGet};

/// A version the CLI's own `--version` gave.
fn reported(text: &str) -> Versioned {
    Versioned {
        version: text.to_owned(),
        from: VersionFrom::VersionCommand,
    }
}

fn copy(product: AgentProduct, source: InstallSource, version: &str) -> Installation {
    Installation::from_source(product, Fact::Known(source), Some(reported(version)))
}

fn read<'a>(package: &'a str, latest: &'a str) -> ChannelRead<'a> {
    ChannelRead {
        package,
        latest: Ok(latest),
    }
}

#[test]
fn an_automatic_check_asks_only_for_the_catalogs_release_packages() {
    let asked: Vec<_> = checked_packages()
        .map(|(product, package)| (product.id(), package.name))
        .collect();
    assert_eq!(
        asked,
        [
            ("claude-code", "@anthropic-ai/claude-code"),
            ("codex", "@openai/codex"),
            ("opencode", "opencode-ai"),
            ("gemini-cli", "@google/gemini-cli"),
        ]
    );
    // Eighteen catalog targets, four requests: a product without a release
    // package, npm sources or not, adds none.
    assert_eq!(AgentProduct::ALL.len(), 18);
    for product in AgentProduct::ALL {
        let asked = checked_packages().any(|(p, _)| p == product);
        assert_eq!(
            asked,
            product.profile().keys.release_package.is_some(),
            "{product:?}"
        );
    }
}

/// An answer is kept under its product's probe group, so a package with no
/// probe group would be asked for and its answer never used.
#[test]
fn every_checked_package_has_a_probed_cli() {
    for (product, package) in checked_packages() {
        assert!(
            probed_clis().any(|(probed, _)| probed == product),
            "{}",
            package.name
        );
    }
}

#[test]
fn the_probed_clis_are_the_catalogs_probe_groups() {
    let groups: Vec<_> = probed_clis().map(|(_, group)| group).collect();
    assert_eq!(groups, ["claude", "codex", "opencode", "gemini"]);
    for (product, group) in probed_clis() {
        assert_eq!(
            AgentProduct::from_key(Key::ProbeGroup, group),
            Some(product)
        );
    }
}

#[test]
fn a_copy_is_judged_only_by_the_npm_package_it_came_from() {
    use AgentProduct::{ClaudeCode, Codex, GeminiCli, OpenCode, Pi};
    let lookup = |product, source| {
        release_lookup(&Installation::from_source(product, source, None)).map(|p| p.name)
    };
    let known = Fact::Known;
    assert_eq!(
        lookup(ClaudeCode, known(Npm("@anthropic-ai/claude-code"))),
        Some("@anthropic-ai/claude-code")
    );
    assert_eq!(
        lookup(Codex, known(Npm("@openai/codex"))),
        Some("@openai/codex")
    );
    assert_eq!(
        lookup(GeminiCli, known(Npm("@google/gemini-cli"))),
        Some("@google/gemini-cli")
    );
    assert_eq!(
        lookup(OpenCode, known(Npm("opencode-ai"))),
        Some("opencode-ai")
    );
    // Another package of the same product is another channel.
    assert_eq!(lookup(OpenCode, known(Npm("@opencode/cli"))), None);
    // The native installer updates itself; a cask and WinGet have their own
    // manifests. None of them is read.
    assert_eq!(lookup(ClaudeCode, known(Vendor)), None);
    assert_eq!(lookup(ClaudeCode, known(HomebrewCask("claude-code"))), None);
    assert_eq!(
        lookup(ClaudeCode, known(WinGet("Anthropic.ClaudeCode"))),
        None
    );
    assert_eq!(lookup(ClaudeCode, Fact::Unknown), None);
    // Another product's package, or one the catalog does not list for it.
    assert_eq!(lookup(ClaudeCode, known(Npm("@openai/codex"))), None);
    // A detect-only product has no release package, whatever its source.
    assert_eq!(
        lookup(Pi, known(Npm("@earendil-works/pi-coding-agent"))),
        None
    );
}

/// Every npm source but a product's release package, a superseded package
/// (Pi's `@mariozechner/pi-coding-agent`, Amp's `@sourcegraph/amp`) or a
/// sibling one (`@opencode/cli` beside `opencode-ai`), is never compared, so its copy is
/// never called current.
#[test]
fn only_the_release_package_of_a_product_is_ever_read() {
    for product in AgentProduct::ALL {
        let release = product.profile().keys.release_package;
        for install in product.profile().installs {
            let copy = Installation::from_source(
                product,
                Fact::Known(install.source),
                Some(reported("1.0.0")),
            );
            let lookup = release_lookup(&copy).map(|p| p.name);
            match install.source {
                Npm(name) if Some(name) == release => assert_eq!(lookup, Some(name), "{product:?}"),
                _ => {
                    assert_eq!(lookup, None, "{product:?} {:?}", install.source);
                    for package in release.into_iter().chain(match install.source {
                        Npm(name) => Some(name),
                        _ => None,
                    }) {
                        assert_eq!(
                            advise(&copy, &read(package, "1.0.0")),
                            Advice::Unmatched,
                            "{product:?} {:?}",
                            install.source
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_copy_on_another_channel_of_the_right_package_is_not_judged() {
    let on = |channel| {
        let mut copy = copy(AgentProduct::Codex, Npm("@openai/codex"), "0.9.0");
        copy.channel = channel;
        release_lookup(&copy)
    };
    assert_eq!(on(Fact::Unknown), None);
    assert_eq!(on(Fact::Known(Channel::NpmTag("next"))), None);
    assert_eq!(on(Fact::Known(Channel::SelfUpdate)), None);
    assert!(on(Fact::Known(Channel::NpmTag("latest"))).is_some());
}

#[test]
fn a_native_claude_code_gets_no_npm_advice() {
    let native = copy(AgentProduct::ClaudeCode, Vendor, "2.1.4 (Claude Code)");
    assert_eq!(native.channel, Fact::Known(Channel::SelfUpdate));
    for latest in ["2.1.4", "2.1.5", "2.1.3"] {
        assert_eq!(
            advise(&native, &read("@anthropic-ai/claude-code", latest)),
            Advice::Unmatched
        );
    }
    let failed = ChannelRead {
        package: "@anthropic-ai/claude-code",
        latest: Err("npm timed out"),
    };
    assert_eq!(advise(&native, &failed), Advice::Unmatched);
}

#[test]
fn opencode_packages_are_not_taken_for_each_other() {
    let cli = copy(AgentProduct::OpenCode, Npm("@opencode/cli"), "1.0.0");
    let ai = copy(AgentProduct::OpenCode, Npm("opencode-ai"), "1.0.0");
    // Same numbers, other package: still nothing to say.
    assert_eq!(
        advise(&cli, &read("opencode-ai", "1.0.0")),
        Advice::Unmatched
    );
    assert_eq!(
        advise(&cli, &read("opencode-ai", "1.2.0")),
        Advice::Unmatched
    );
    assert_eq!(advise(&ai, &read("opencode-ai", "1.0.0")), Advice::UpToDate);
    assert_eq!(
        advise(&ai, &read("opencode-ai", "1.2.0")),
        Advice::UpdateAvailable("1.2.0")
    );
    // A read of `@opencode/cli` is not this copy's channel either way.
    assert_eq!(
        advise(&ai, &read("@opencode/cli", "1.2.0")),
        Advice::Unmatched
    );
    assert_eq!(
        advise(&cli, &read("@opencode/cli", "1.2.0")),
        Advice::Unmatched
    );
}

#[test]
fn a_matched_copy_is_compared_by_its_version() {
    let package = "@anthropic-ai/claude-code";
    let npm = |version: Option<Versioned>| {
        Installation::from_source(AgentProduct::ClaudeCode, Fact::Known(Npm(package)), version)
    };
    let at = |version| npm(Some(reported(version)));
    assert_eq!(
        advise(&at("2.1.4 (Claude Code)"), &read(package, "2.1.5")),
        Advice::UpdateAvailable("2.1.5")
    );
    assert_eq!(
        advise(&at("2.1.5 (Claude Code)"), &read(package, "2.1.5")),
        Advice::UpToDate
    );
    // Newer than the registry's newest is not proof of being current.
    assert_eq!(
        advise(&at("2.1.6"), &read(package, "2.1.5")),
        Advice::Inconclusive
    );
    assert_eq!(
        advise(&at("dev build"), &read(package, "2.1.5")),
        Advice::Inconclusive
    );
    assert_eq!(
        advise(&npm(None), &read(package, "2.1.5")),
        Advice::Inconclusive
    );
    // Every version the inventory records compares the same way as the CLI's own.
    for from in [
        VersionFrom::PackageMetadata,
        VersionFrom::InstallPath,
        VersionFrom::FileMetadata,
    ] {
        let recorded = npm(Some(Versioned {
            version: "2.1.4".into(),
            from,
        }));
        assert_eq!(
            advise(&recorded, &read(package, "2.1.5")),
            Advice::UpdateAvailable("2.1.5"),
            "{from:?}"
        );
    }
    // A failed read says why, whether or not the version is known.
    let failed = ChannelRead {
        package,
        latest: Err("npm timed out"),
    };
    assert_eq!(
        advise(&at("2.1.4"), &failed),
        Advice::ReadFailed("npm timed out")
    );
    assert_eq!(
        advise(&npm(None), &failed),
        Advice::ReadFailed("npm timed out")
    );
}

#[test]
fn an_entry_point_names_the_npm_package_a_copy_came_from() {
    use AgentProduct::{ClaudeCode, Codex, CursorCli, GeminiCli, OpenCode};
    let known = |name| Fact::Known(Npm(name));
    assert_eq!(
        npm_source_at(
            ClaudeCode,
            "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"
        ),
        known("@anthropic-ai/claude-code")
    );
    assert_eq!(
        npm_source_at(
            ClaudeCode,
            r"C:\Users\me\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\bin\claude.exe"
        ),
        known("@anthropic-ai/claude-code")
    );
    assert_eq!(
        npm_source_at(
            GeminiCli,
            "/opt/homebrew/lib/node_modules/@google/gemini-cli/bundle/gemini.js"
        ),
        known("@google/gemini-cli")
    );
    assert_eq!(
        npm_source_at(
            OpenCode,
            "/usr/lib/node_modules/@opencode/cli/bin/opencode.exe"
        ),
        known("@opencode/cli")
    );
    assert_eq!(
        npm_source_at(OpenCode, "/usr/lib/node_modules/opencode-ai/bin/opencode"),
        known("opencode-ai")
    );
    // A native install, another package, another product's file, a lookalike
    // directory, or a product whose entry points are unknown: unknown.
    for (product, path) in [
        (ClaudeCode, "/home/me/.local/share/claude/versions/2.1.4"),
        (ClaudeCode, r"C:\Users\me\.local\bin\claude.exe"),
        (
            ClaudeCode,
            "/usr/lib/node_modules/@openai/codex/bin/codex.js",
        ),
        (Codex, "/usr/lib/node_modules/@openai/codex-x/bin/codex.js"),
        (OpenCode, "/usr/lib/node_modules/opencode-ai-x/bin/opencode"),
        (CursorCli, "/usr/local/bin/cursor-agent"),
    ] {
        assert_eq!(npm_source_at(product, path), Fact::Unknown, "{path}");
    }
}

/// A store's copy wraps an npm entry point but follows the store, and a
/// package nested in another one follows the outer package: neither is
/// npm's, without the caller checking first. npm's global packages in
/// Node's own keg stay npm's.
#[test]
fn a_store_copy_or_a_nested_package_is_never_npm_s() {
    use AgentProduct::{Codex, GeminiCli};
    let gemini = "lib/node_modules/@google/gemini-cli/dist/index.js";
    for (product, path) in [
        (GeminiCli, format!("/nix/store/abc-gemini-cli-0.9.0/{gemini}")),
        (
            GeminiCli,
            format!("/opt/homebrew/Cellar/gemini-cli/0.9.0/libexec/{gemini}"),
        ),
        (
            GeminiCli,
            format!("/home/u/.linuxbrew/Cellar/gemini-cli/0.9.0/libexec/{gemini}"),
        ),
        (
            GeminiCli,
            format!("/opt/homebrew/Caskroom/gemini/0.9.0/{gemini}"),
        ),
        (
            Codex,
            "/usr/lib/node_modules/wrapper/node_modules/@openai/codex/bin/codex.js".to_owned(),
        ),
        (
            Codex,
            r"C:\Users\me\AppData\Roaming\npm\node_modules\wrapper\node_modules\@openai\codex\bin\codex.js"
                .to_owned(),
        ),
    ] {
        assert_eq!(npm_source_at(product, &path), Fact::Unknown, "{path}");
    }
    for (product, path, package) in [
        (
            GeminiCli,
            format!("/opt/homebrew/Cellar/node@22/22.11.0/{gemini}"),
            "@google/gemini-cli",
        ),
        (
            Codex,
            "/home/u/.local/share/pnpm/global/5/node_modules/.pnpm/@openai+codex@0.9.0/node_modules/@openai/codex/bin/codex.js"
                .to_owned(),
            "@openai/codex",
        ),
    ] {
        assert_eq!(
            npm_source_at(product, &path),
            Fact::Known(Npm(package)),
            "{path}"
        );
    }
}

#[test]
fn a_stored_package_maps_back_to_the_catalog() {
    assert_eq!(
        npm_source(AgentProduct::OpenCode, "opencode-ai"),
        Fact::Known(Npm("opencode-ai"))
    );
    assert_eq!(
        npm_source(AgentProduct::OpenCode, "@opencode/cli"),
        Fact::Known(Npm("@opencode/cli"))
    );
    assert_eq!(
        npm_source(AgentProduct::OpenCode, "opencode"),
        Fact::Unknown
    );
    assert_eq!(
        npm_source(AgentProduct::ClaudeCode, "opencode-ai"),
        Fact::Unknown
    );
}

#[test]
fn a_registry_answer_is_kept_only_as_a_plain_version() {
    assert_eq!(release(" 2.1.4\n"), Some("2.1.4"));
    assert_eq!(
        release("1.0.0-beta.2+build.7"),
        Some("1.0.0-beta.2+build.7")
    );
    for bad in [
        "",
        "v2.1.4",
        "2.1.4 rm -rf",
        "2.1.4\u{1b}[31m",
        &"9".repeat(65),
    ] {
        assert_eq!(release(bad), None, "{bad:?}");
    }
}

#[test]
fn versions_compare_by_their_release_numbers_whatever_words_surround_them() {
    assert_eq!(
        compare("2.1.4 (Claude Code)", "2.1.5"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare("codex-cli 0.10.0", "0.9.9"),
        Some(Ordering::Greater)
    );
    assert_eq!(compare("1.2", "1.2.0"), Some(Ordering::Equal));
    assert_eq!(compare("0.3.12", "0.3.12"), Some(Ordering::Equal));
    assert_eq!(compare("2.10.0", "2.9.0"), Some(Ordering::Greater));
    assert_eq!(compare("dev build", "1.0.0"), None);
    assert_eq!(compare("1.0.0", "latest"), None);
    // A pre-release is older than the release of the same numbers.
    assert_eq!(compare("2.1.5-beta.1", "2.1.5"), Some(Ordering::Less));
    assert_eq!(compare("2.1.5", "2.1.6-rc.1"), Some(Ordering::Less));
    assert_eq!(compare("2.1.5", "2.1.5-rc.1"), Some(Ordering::Greater));
    assert_eq!(compare("0.9.0-preview.0", "0.9.0"), Some(Ordering::Less));
    assert_eq!(
        compare("codex-cli 0.47.0-alpha.2", "0.47.0"),
        Some(Ordering::Less)
    );
    assert_eq!(compare("2.1.4", "2.1.4+build.9"), Some(Ordering::Equal));
    // Two pre-releases of the same numbers: their tags are not compared.
    assert_eq!(compare("1.0.0-beta (build 7)", "1.0.0-beta.2"), None);
    assert_eq!(compare("codex-cli 0.47.0-alpha.2", "0.48.0-beta.1"), None);
    assert_eq!(compare("0.48.0-beta.1", "0.47.0-alpha.2"), None);
}
