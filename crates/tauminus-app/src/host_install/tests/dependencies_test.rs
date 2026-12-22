// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Write as _;

use super::*;
use crate::host_install::dependencies::{
    DependencyAction, DependencyStatus, HostDependency, dependencies,
};
use crate::inventory::{
    Reason, RuntimeFact, RuntimeState, ScanFacts, SessionRecord, SessionScanner,
};
use tauminus_domain::preflight::{
    CheckStatus, Discovery, HostInventory, LatestRelease, ProbeResult, SignIn, TmuxPackage,
};
use tauminus_domain::{DiscoveredSession, RuntimeId, RuntimeInstance, RuntimeKind, SessionKey};

pub(super) struct Scanner;
impl SessionScanner for Scanner {
    fn argv(&self, family: OsFamily) -> Option<Vec<String>> {
        Some(crate::preflight::probe_argv(family, "os", None))
    }

    fn parse(&self, host: &HostRef, family: OsFamily, _: &ExecOutput) -> Result<ScanFacts, Reason> {
        let sessions = ["build", "review"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| SessionRecord {
                session: DiscoveredSession {
                    key: SessionKey::new(
                        host.clone(),
                        RuntimeInstance::tmux(921, 11),
                        RuntimeId::parse(&format!("${index}")).unwrap(),
                    ),
                    name: name.into(),
                    os: family,
                    home: None,
                    windows: vec![],
                },
                witness: 12,
                attached: 1,
                panes: vec![],
                space: None,
                metadata_unavailable: false,
            })
            .collect();
        Ok(ScanFacts {
            agent_candidates: Vec::new(),
            sessions,
            skipped: 0,
            runtimes: vec![RuntimeFact {
                kind: RuntimeKind::Tmux,
                state: RuntimeState::Running,
                version: Some("3.4".into()),
                observed_ms: None,
                session_list_complete: None,
            }],
        })
    }
}

fn facts(installed: &str, candidate: &str, relation: &str) -> String {
    format!(
        "{FACTS_APT_USER}tmux\t/usr/bin/tmux\towned\ncandidate\t{candidate}\t\npackage\t{installed}\t{relation}\n"
    )
}

#[tokio::test]
async fn update_requires_review_of_live_sessions_and_verifies_the_exact_package() {
    for installed_afterwards in [false, true] {
        let r = rig(&facts("3.4-1", "3.4-2", "newer"));
        r.host.set_runtimes(Ok(TMUX_34));
        let inventory = r.installs.check_dependencies(&r.web).await.unwrap();
        let rows = dependencies(&inventory);
        assert_eq!(rows[0].action, Some(DependencyAction::Update));
        assert_eq!(rows[0].available_version.as_deref(), Some("3.4-2"));
        let plan = r
            .installs
            .update_plan(&r.web, InstallRuntime::Tmux)
            .await
            .unwrap();
        assert!(plan.update);
        assert!(plan.changes.contains("3.4-1 to 3.4-2"));
        assert_eq!(plan.sessions, ["build", "review"]);
        assert!(
            plan.commands
                .iter()
                .any(|cmd| cmd.contains("--only-upgrade") && cmd.contains("tmux=3.4-2"))
        );
        assert_eq!(r.host.steps_run().len(), 0);
        assert_eq!(
            r.installs.check_dependencies(&r.web).await.unwrap_err(),
            Refusal::InProgress
        );
        if installed_afterwards {
            let weak_host = Arc::downgrade(&r.host);
            r.host.on_step(move |args| {
                if args.iter().any(|a| a == "--only-upgrade") {
                    weak_host
                        .upgrade()
                        .unwrap()
                        .set_facts(&facts("3.4-2", "3.4-2", "equal"));
                }
                Reply::Exit(0, "")
            });
        }
        let end = r.run(&plan.id).await.unwrap();
        let outcome = end.outcome.unwrap();
        let saved = dependencies(&r.installs.dependency_inventory(&r.web).await.unwrap());
        if installed_afterwards {
            assert!(outcome.outcome.is_success());
            assert!(
                end.log
                    .contains("Verified package tmux 3.4-2. The running tmux server reports 3.3a.")
            );
            assert!(end.log.trim_end().ends_with("Verified tmux 3.4"));
            assert_eq!(saved[0].status, DependencyStatus::UpToDate);
        } else {
            assert_eq!(outcome.outcome, Outcome::CheckFailed);
            assert!(outcome.retry);
            assert_eq!(saved[0].status, DependencyStatus::UpdateAvailable);
        }
        assert!(
            r.host
                .steps_run()
                .iter()
                .flatten()
                .all(|w| !matches!(w.as_str(), "kill-server" | "restart"))
        );
    }
}

#[tokio::test]
async fn offline_and_failed_checks_preserve_data_and_block_actions() {
    let r = rig(&facts("3.4-1", "3.4-2", "newer"));
    r.host.set_runtimes(Ok(TMUX_34));
    r.installs.check_dependencies(&r.web).await.unwrap();
    for online in [true, false] {
        r.leases.live.store(online, Ordering::SeqCst);
        r.host.set_runtimes(Err(ExecError::TimedOut));
        let checked = r.installs.check_dependencies(&r.web).await.unwrap();
        let row = dependencies(&checked).remove(0);
        assert_eq!(row.version.as_deref(), Some("3.4"));
        assert_eq!(row.available_version.as_deref(), Some("3.4-2"));
        assert_eq!(row.status, DependencyStatus::CheckFailed);
        assert_eq!(row.action, None);
    }
}

#[tokio::test]
async fn permission_and_manual_source_are_refused_even_when_asked_directly() {
    for (facts, refusal) in [
        (
            facts("3.4-1", "3.4-2", "newer").replace("sudo\tyes", "sudo\tno"),
            Refusal::NeedsRoot,
        ),
        (
            facts("3.4-1", "3.4-2", "newer").replace("\towned", "\tmanual"),
            Refusal::ManagedOutside,
        ),
    ] {
        let r = rig(&facts);
        r.host.set_runtimes(Ok(TMUX_34));
        let row = dependencies(&r.installs.check_dependencies(&r.web).await.unwrap()).remove(0);
        assert_eq!(row.action, None);
        assert_eq!(row.reason.as_deref(), Some(refusal.message()));
        assert_eq!(
            r.installs
                .update_plan(&r.web, InstallRuntime::Tmux)
                .await
                .unwrap_err()
                .refusal,
            refusal
        );
        assert_eq!(r.host.steps_run().len(), 0);
    }
}

#[tokio::test]
async fn a_different_candidate_after_review_does_not_run_the_old_approval() {
    let r = rig(&facts("3.4-1", "3.4-2", "newer"));
    r.host.set_runtimes(Ok(TMUX_34));
    r.installs.check_dependencies(&r.web).await.unwrap();
    let plan = r
        .installs
        .update_plan(&r.web, InstallRuntime::Tmux)
        .await
        .unwrap();
    r.host.set_facts(&facts("3.4-1", "3.4-3", "newer"));
    assert_eq!(
        r.run(&plan.id).await.unwrap_err().refusal,
        Refusal::NeedsCheck
    );
    assert_eq!(r.host.steps_run().len(), 0);
}

#[tokio::test]
async fn an_absent_core_and_a_present_core_without_a_source_have_different_states() {
    let r = rig(FACTS_APT_USER);
    let absent = dependencies(&r.installs.check_dependencies(&r.web).await.unwrap());
    assert_eq!(absent[1].status, DependencyStatus::NotInstalled);
    r.host.set_runtimes(Ok(
        "found\therdr-core\t/usr/bin/herdr-core\therdr-core 0.1.22\u{1f}0\u{1f}\tunknown\tno\n",
    ));
    let present = dependencies(&r.installs.check_dependencies(&r.web).await.unwrap());
    assert_eq!(present[1].status, DependencyStatus::Unsupported);
    assert_eq!(present[1].action, None);
    assert!(present[1].instructions.is_some());
}

#[tokio::test]
async fn postpone_releases_only_the_same_unclaimed_offer() {
    let r = rig(FACTS_APT_USER).checked().await;
    let stale = r.plan().await.unwrap();
    let latest = r.plan().await.unwrap();
    assert_eq!(
        r.installs.postpone(&r.web, &stale.id),
        Err(Refusal::PlanGone)
    );
    r.installs.postpone(&r.web, &latest.id).unwrap();
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle);
    let offered = r.plan().await.unwrap();
    let _claimed = r.installs.claim(&r.web, &offered.id).unwrap();
    assert_eq!(
        r.installs.postpone(&r.web, &offered.id),
        Err(Refusal::PlanGone)
    );
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Running);
}

#[tokio::test]
async fn a_check_retires_only_an_unclaimed_offer_on_the_old_endpoint_or_past_its_expiry() {
    for repointed in [true, false] {
        let r = rig(FACTS_APT_USER).checked().await;
        let offer = r.plan().await.unwrap();
        if repointed {
            *locked(&r.bind.0) = Some("b2".into());
            *locked(&r.leases.binding) = Some("b2".into());
        } else {
            r.clock.0.fetch_add(PLAN_TTL_MS + 1, Ordering::SeqCst);
        }
        assert!(r.installs.check_dependencies(&r.web).await.is_ok());
        assert_eq!(r.installs.status_now(&r.web).await.phase, PhaseName::Idle);
        assert_eq!(
            r.installs.postpone(&r.web, &offer.id),
            Err(Refusal::PlanGone)
        );
    }
    let r = rig(FACTS_APT_USER).checked().await;
    let expired = r.plan().await.unwrap();
    r.clock.0.fetch_add(PLAN_TTL_MS + 1, Ordering::SeqCst);
    assert_eq!(r.installs.status_now(&r.web).await.phase, PhaseName::Idle);
    assert_eq!(
        r.installs.postpone(&r.web, &expired.id),
        Err(Refusal::PlanGone)
    );
    let offered = r.plan().await.unwrap();
    let _run = r.installs.claim(&r.web, &offered.id).unwrap();
    *locked(&r.bind.0) = Some("b2".into());
    *locked(&r.leases.binding) = Some("b2".into());
    assert_eq!(
        r.installs.check_dependencies(&r.web).await.unwrap_err(),
        Refusal::InProgress
    );
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Running);
}

#[tokio::test]
async fn an_updated_binary_does_not_make_the_existing_old_server_ready() {
    let r = rig(&facts("3.4-1", "3.4-2", "newer"));
    r.host.set_runtimes(Ok(TMUX_34));
    *locked(&r.host.server) = "3.1c\n".into();
    r.installs.check_dependencies(&r.web).await.unwrap();
    let plan = r
        .installs
        .update_plan(&r.web, InstallRuntime::Tmux)
        .await
        .unwrap();
    let host = Arc::downgrade(&r.host);
    r.host.on_step(move |args| {
        if args.iter().any(|a| a == "--only-upgrade") {
            host.upgrade()
                .unwrap()
                .set_facts(&facts("3.4-2", "3.4-2", "equal"));
        }
        Reply::Exit(0, "")
    });
    let end = r.run(&plan.id).await.unwrap();
    assert!(!end.ready);
    let outcome = end.outcome.unwrap();
    assert!(matches!(outcome.outcome, Outcome::ServerTooOld { .. }));
    assert!(outcome.message.contains("3.4") && outcome.message.contains("3.1c"));
    assert!(!outcome.retry);
    let saved = r.installs.dependency_inventory(&r.web).await.unwrap();
    assert!(saved.tmux_control().needs_update);
    assert_eq!(
        dependencies(&saved)[0].status,
        DependencyStatus::Unsupported
    );
    r.installs.dismiss(&r.web).unwrap();
    *locked(&r.host.server) = "3.4\n".into();
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(dependencies(&checked)[0].status, DependencyStatus::UpToDate);
    assert!(!checked.tmux_control().needs_update);
}

fn found(group: &str, name: &str, path: &str, version: Option<&str>) -> ProbeResult {
    ProbeResult {
        group: group.into(),
        status: CheckStatus::Found,
        reason: None,
        checked_ms: 10,
        observed_ms: Some(10),
        data: vec![Discovery {
            name: name.into(),
            path: path.into(),
            version: version.map(Into::into),
            distro_id: None,
            signed_in: SignIn::Unknown,
            login: false,
            args: Vec::new(),
            observed_ms: Some(10),
        }],
    }
}

fn status_of(inventory: &HostInventory, id: &str) -> DependencyStatus {
    dependencies(inventory)
        .into_iter()
        .find(|row| row.id == id)
        .unwrap()
        .status
}

#[test]
fn a_host_never_checked_reads_as_not_checked() {
    let inventory = HostInventory::default();
    for id in ["tmux", "herdr", "claude", "codex", "opencode", "gemini"] {
        assert_eq!(
            status_of(&inventory, id),
            DependencyStatus::NotChecked,
            "{id}"
        );
    }
}

#[test]
fn a_found_agent_cli_reads_as_installed_with_its_version() {
    let mut inventory = HostInventory::default();
    inventory.probes.push(found(
        "claude",
        "claude",
        "/usr/local/bin/claude",
        Some("2.1.4"),
    ));
    inventory.probes.push(ProbeResult {
        group: "codex".into(),
        status: CheckStatus::NotFound,
        reason: None,
        checked_ms: 10,
        observed_ms: Some(10),
        data: Vec::new(),
    });
    let rows = dependencies(&inventory);
    let claude = rows.iter().find(|row| row.id == "claude").unwrap();
    assert_eq!(claude.status, DependencyStatus::Installed);
    assert_eq!(claude.version.as_deref(), Some("2.1.4"));
    assert_eq!(claude.action, None);
    // No package identified: the path is the whole source, with no warning.
    assert_eq!(claude.source.as_deref(), Some("/usr/local/bin/claude"));
    assert_eq!(claude.reason, None);
    assert_eq!(
        status_of(&inventory, "codex"),
        DependencyStatus::NotInstalled
    );
    // Not probed in this check: still unread, never shown as missing.
    assert_eq!(
        status_of(&inventory, "gemini"),
        DependencyStatus::NotChecked
    );
}

#[test]
fn tmux_found_without_a_package_read_reads_as_installed() {
    let mut inventory = HostInventory::default();
    inventory
        .probes
        .push(found("runtimes", "tmux", "/usr/bin/tmux", Some("3.4")));
    assert_eq!(status_of(&inventory, "tmux"), DependencyStatus::Installed);
}

#[test]
fn a_found_agent_cli_from_a_known_package_names_its_manager() {
    let mut inventory = HostInventory::default();
    inventory.probes.push(found(
        "codex",
        "codex",
        "/usr/lib/node_modules/.bin/codex",
        Some("0.9.0"),
    ));
    inventory.agent_sources.insert(
        "codex".into(),
        ("/usr/lib/node_modules/.bin/codex".into(), "npm".into()),
    );
    let row = dependencies(&inventory)
        .into_iter()
        .find(|row| row.id == "codex")
        .unwrap();
    assert_eq!(row.status, DependencyStatus::Installed);
    assert_eq!(row.source.as_deref(), Some("npm"));
    assert_eq!(row.reason, None);
    assert!(
        row.instructions
            .unwrap()
            .starts_with("Use the npm that provides codex")
    );
}

#[test]
fn tmux_with_a_current_package_read_and_no_answer_on_newer_reads_as_installed() {
    let mut inventory = HostInventory::default();
    inventory
        .probes
        .push(found("runtimes", "tmux", "/usr/bin/tmux", Some("3.4")));
    inventory.tmux_package = Some(TmuxPackage {
        source: Some("apt-get".into()),
        installed: Some("3.4-1".into()),
        newer: None,
        checked_ms: 10,
        ..TmuxPackage::default()
    });
    let row = dependencies(&inventory).remove(0);
    assert_eq!(row.status, DependencyStatus::Installed);
    assert_eq!(row.action, None);
    assert_eq!(row.source.as_deref(), Some("apt-get"));
    // The check already ran: the row says why, so Update never points at it again.
    assert_eq!(
        row.reason.as_deref(),
        Some("Could not tell whether a newer tmux exists.")
    );
}

#[test]
fn only_a_tmux_below_the_minimum_gets_a_compatibility_line() {
    for (version, server, line) in [
        ("3.4", None, None),
        ("3.4", Some("3.4"), None),
        (
            "3.4",
            Some("3.1"),
            Some(
                "Installed tmux 3.4. Running server 3.1. Control mode requires tmux 3.2 or later.",
            ),
        ),
        (
            "3.1",
            None,
            Some("Control mode requires tmux 3.2 or later."),
        ),
        (
            "3.1",
            Some("3.4"),
            Some(
                "Installed tmux 3.1. Running server 3.4. Control mode requires tmux 3.2 or later.",
            ),
        ),
    ] {
        let mut inventory = HostInventory::default();
        inventory
            .probes
            .push(found("runtimes", "tmux", "/usr/bin/tmux", Some(version)));
        inventory.tmux_package = Some(TmuxPackage {
            installed: Some(version.into()),
            newer: Some(false),
            server_version: server.map(Into::into),
            checked_ms: 10,
            ..TmuxPackage::default()
        });
        let row = dependencies(&inventory).remove(0);
        assert_eq!(row.compatibility.as_deref(), line, "{version} {server:?}");
    }
}

/// npm as a table: every package asked for is kept in `asked`.
#[derive(Default)]
struct Releases {
    asked: Mutex<Vec<&'static str>>,
}

impl crate::ports::ReleaseRegistry for Releases {
    fn latest<'a>(
        &'a self,
        package: &'a tauminus_domain::agent_release::CliPackage,
    ) -> BoxFuture<'a, Result<String, String>> {
        locked(&self.asked).push(package.name);
        Box::pin(async move {
            match package.name {
                "@anthropic-ai/claude-code" => Ok("2.1.5".to_owned()),
                "@openai/codex" => Err("npm timed out".to_owned()),
                "opencode-ai" => Ok("1.0.0".to_owned()),
                _ => Ok("not a version".to_owned()),
            }
        })
    }
}

#[tokio::test]
async fn a_check_compares_each_found_cli_with_its_newest_npm_release_and_keeps_it() {
    let releases = Arc::new(Releases::default());
    let r = rig_with(
        &facts_inspecting(&["claude", "codex", "opencode", "gemini"]),
        Some(Arc::clone(&releases) as Arc<dyn crate::ports::ReleaseRegistry>),
    );
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    r.host
        .has_cli("codex", "/usr/local/bin/codex", "codex-cli 0.9.0");
    r.host
        .has_cli("opencode", "/usr/local/bin/opencode", "1.0.0");
    r.host.has_cli("gemini", "/usr/local/bin/gemini", "0.70.0");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    // All four are asked, found or not, so the requests do not tell which the host has.
    let mut asked = locked(&releases.asked).clone();
    asked.sort_unstable();
    assert_eq!(
        asked,
        [
            "@anthropic-ai/claude-code",
            "@google/gemini-cli",
            "@openai/codex",
            "opencode-ai"
        ]
    );
    let saved = r.installs.dependency_inventory(&r.web).await.unwrap();
    assert_eq!(
        saved.agent_latest, checked.agent_latest,
        "kept with the inventory"
    );
    let rows = dependencies(&saved);
    let row = |id: &str| rows.iter().find(|row| row.id == id).unwrap();
    assert_eq!(row("claude").status, DependencyStatus::UpdateAvailable);
    assert_eq!(row("claude").available_version.as_deref(), Some("2.1.5"));
    assert_eq!(
        row("claude").action,
        None,
        "agents update through their own method"
    );
    assert_eq!(row("opencode").status, DependencyStatus::UpToDate);
    assert_eq!(
        row("opencode").available_version,
        None,
        "nothing newer to name"
    );
    assert_eq!(row("codex").status, DependencyStatus::Installed);
    assert_eq!(
        row("codex").reason.as_deref(),
        Some("Could not read the newest release: npm timed out.")
    );
    // An answer that is no plain version is a failed read.
    assert_eq!(row("gemini").status, DependencyStatus::Installed);
    assert_eq!(
        row("gemini").reason.as_deref(),
        Some("Could not read the newest release: the registry gave no plain version.")
    );
    // Tauminus installs and updates no agent CLI, whatever the advice.
    for (_, cli) in tauminus_domain::agent_release::probed_clis() {
        assert_eq!(row(cli).action, None, "{cli}");
    }
}

#[tokio::test]
async fn a_cli_not_found_is_still_asked_for_and_its_answer_dropped() {
    let (releases, wired) = registry();
    let r = rig_with(&facts_inspecting(&["claude"]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(locked(&releases.asked).len(), 4);
    let rows = dependencies(&checked);
    let gemini = rows.iter().find(|row| row.id == "gemini").unwrap();
    assert_eq!(gemini.status, DependencyStatus::NotInstalled);
    assert_eq!(gemini.action, None, "no install action");
    assert!(!checked.agent_latest.contains_key("gemini"));
}

#[tokio::test]
async fn every_check_asks_once_for_each_checked_package_and_never_for_other_products() {
    use tauminus_domain::agent_product::AgentProduct;
    use tauminus_domain::agent_release::checked_packages;
    let (releases, wired) = registry();
    let r = rig_with(&facts_inspecting(&["claude", "opencode"]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    r.host
        .has_cli("opencode", "/usr/local/bin/opencode", "1.0.0");
    let checked: Vec<_> = checked_packages()
        .map(|(_, package)| package.name)
        .collect();
    for round in 1..=3 {
        r.clock.0.store(1_000_000 + round, Ordering::SeqCst);
        r.installs.check_dependencies(&r.web).await.unwrap();
        let asked = locked(&releases.asked).clone();
        // One request per checked package per check, no retry, nothing for the other
        // catalog products, whatever the host has or the registry answers.
        assert_eq!(asked.len(), checked.len() * usize::try_from(round).unwrap());
        for chunk in asked.chunks(checked.len()) {
            let mut chunk = chunk.to_vec();
            chunk.sort_unstable();
            let mut want = checked.clone();
            want.sort_unstable();
            assert_eq!(chunk, want, "round {round}");
        }
    }
    assert_eq!(checked.len(), 4);
    assert!(AgentProduct::ALL.len() > checked.len());
}

#[tokio::test]
async fn a_native_claude_code_is_not_compared_with_the_npm_release() {
    // The native installer's link: `~/.local/bin/claude` to a version file of its own.
    let (releases, wired) = registry();
    let r = rig_with(
        &facts_resolving("claude", "/home/me/.local/share/claude/versions/2.1.5"),
        wired,
    );
    r.host.set_runtimes(Ok(TMUX_34));
    // The table answers 2.1.5 for the npm package: the same numbers, another channel.
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.5 (Claude Code)");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(locked(&releases.asked).len(), 4, "asked as on any host");
    assert!(!checked.agent_latest.contains_key("claude"));
    let claude = dependencies(&checked).remove(2);
    assert_eq!(claude.status, DependencyStatus::Installed, "not Up to date");
    assert_eq!(claude.version.as_deref(), Some("2.1.5"));
    assert_eq!(claude.available_version, None);
    assert_eq!(claude.reason, None);
    assert_eq!(claude.action, None);
}

#[tokio::test]
async fn opencode_from_its_cli_package_is_not_judged_by_opencode_ai() {
    // The table answers 1.0.0 for `opencode-ai`, the copy's own version too.
    for (target, status) in [
        (
            "/usr/lib/node_modules/@opencode/cli/bin/opencode.exe",
            DependencyStatus::Installed,
        ),
        (
            "/usr/lib/node_modules/opencode-ai/bin/opencode",
            DependencyStatus::UpToDate,
        ),
        // A lookalike package directory is neither.
        (
            "/usr/lib/node_modules/opencode-ai-next/bin/opencode",
            DependencyStatus::Installed,
        ),
    ] {
        let (_, wired) = registry();
        let r = rig_with(&facts_resolving("opencode", target), wired);
        r.host.set_runtimes(Ok(TMUX_34));
        r.host
            .has_cli("opencode", "/usr/local/bin/opencode", "1.0.0");
        let checked = r.installs.check_dependencies(&r.web).await.unwrap();
        let rows = dependencies(&checked);
        let opencode = rows.iter().find(|row| row.id == "opencode").unwrap();
        assert_eq!(opencode.status, status, "{target}");
        assert_eq!(opencode.available_version, None, "{target}");
        assert_eq!(
            checked
                .agent_latest
                .get("opencode")
                .map(|read| read.package.as_deref()),
            (status == DependencyStatus::UpToDate).then_some(Some("opencode-ai")),
            "{target}"
        );
    }
}

#[tokio::test]
async fn a_store_copy_of_an_npm_package_is_not_compared_with_npm() {
    let node = "lib/node_modules/@google/gemini-cli/dist/index.js";
    for (target, layout) in [
        (
            format!("/nix/store/abc-gemini-cli-0.70.0/{node}"),
            "Nix store",
        ),
        (
            format!("/opt/homebrew/Cellar/gemini-cli/0.70.0/libexec/{node}"),
            "Homebrew Cellar",
        ),
        // Linuxbrew's older prefix: still a keg, so its row never points at npm.
        (
            format!("/home/me/.linuxbrew/Cellar/gemini-cli/0.70.0/libexec/{node}"),
            "Homebrew Cellar",
        ),
    ] {
        let (_, wired) = registry();
        let r = rig_with(&facts_resolving("gemini", &target), wired);
        r.host.set_runtimes(Ok(TMUX_34));
        r.host.has_cli("gemini", "/usr/local/bin/gemini", "0.70.0");
        let checked = r.installs.check_dependencies(&r.web).await.unwrap();
        assert!(!checked.agent_latest.contains_key("gemini"), "{target}");
        let rows = dependencies(&checked);
        let gemini = rows.iter().find(|row| row.id == "gemini").unwrap();
        assert_eq!(gemini.status, DependencyStatus::Installed, "{target}");
        assert_eq!(gemini.source.as_deref(), Some(layout), "{target}");
        let instructions = gemini.instructions.as_deref().unwrap();
        assert!(
            !instructions.contains("Node package"),
            "{target}: {instructions}"
        );
    }
}

#[tokio::test]
async fn a_current_npm_entry_point_shows_its_node_package_beside_its_npm_advice() {
    let (_, wired) = registry();
    let target = "/usr/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe";
    let r = rig_with(&facts_resolving("claude", target), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(
        checked
            .agent_latest
            .get("claude")
            .and_then(|read| read.package.as_deref()),
        Some("@anthropic-ai/claude-code")
    );
    let rows = dependencies(&checked);
    let claude = rows.iter().find(|row| row.id == "claude").unwrap();
    assert_eq!(claude.source.as_deref(), Some("Node package"));
    assert!(
        claude
            .instructions
            .as_deref()
            .unwrap()
            .starts_with("Use the Node package that provides claude on this host.")
    );
    assert!(claude.available_version.is_some() || claude.status == DependencyStatus::UpToDate);
}

/// npm whose request for `@openai/codex` stops before it answers; the rest answer as
/// [`Releases`] does.
#[derive(Default)]
struct Stopping(Releases);

impl crate::ports::ReleaseRegistry for Stopping {
    fn latest<'a>(
        &'a self,
        package: &'a tauminus_domain::agent_release::CliPackage,
    ) -> BoxFuture<'a, Result<String, String>> {
        let answer = self.0.latest(package);
        Box::pin(async move {
            assert_ne!(package.name, "@openai/codex", "the request stops here");
            answer.await
        })
    }
}

#[tokio::test]
async fn a_request_that_stops_reads_as_failed_and_the_others_still_land() {
    let stopping = Arc::new(Stopping::default());
    let r = rig_with(
        &facts_inspecting(&["claude", "codex"]),
        Some(Arc::clone(&stopping) as Arc<dyn crate::ports::ReleaseRegistry>),
    );
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    r.host
        .has_cli("codex", "/usr/local/bin/codex", "codex-cli 0.9.0");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(locked(&stopping.0.asked).len(), 4);
    let rows = dependencies(&checked);
    let row = |id: &str| rows.iter().find(|row| row.id == id).unwrap();
    assert_eq!(row("codex").status, DependencyStatus::Installed);
    assert_eq!(
        row("codex").reason.as_deref(),
        Some("Could not read the newest release: the request did not finish.")
    );
    assert_eq!(row("claude").status, DependencyStatus::UpdateAvailable);
    assert_eq!(row("claude").available_version.as_deref(), Some("2.1.5"));
}

/// npm that fails every request.
#[derive(Default)]
struct Offline {
    asked: AtomicUsize,
}

impl crate::ports::ReleaseRegistry for Offline {
    fn latest<'a>(
        &'a self,
        _: &'a tauminus_domain::agent_release::CliPackage,
    ) -> BoxFuture<'a, Result<String, String>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err("npm could not be reached".to_owned()) })
    }
}

#[tokio::test]
async fn an_unreachable_registry_is_asked_once_per_package_and_each_matched_row_says_so() {
    let offline = Arc::new(Offline::default());
    let r = rig_with(
        &facts_inspecting(&["claude", "codex"]),
        Some(Arc::clone(&offline) as Arc<dyn crate::ports::ReleaseRegistry>),
    );
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    r.host
        .has_cli("codex", "/usr/local/bin/codex", "codex-cli 0.9.0");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(offline.asked.load(Ordering::SeqCst), 4, "no retry");
    let rows = dependencies(&checked);
    for cli in ["claude", "codex"] {
        let row = rows.iter().find(|row| row.id == cli).unwrap();
        assert_eq!(row.status, DependencyStatus::Installed, "{cli}");
        assert_eq!(
            row.reason.as_deref(),
            Some("Could not read the newest release: npm could not be reached."),
            "{cli}"
        );
        assert_eq!(row.action, None, "{cli}");
    }
}

#[tokio::test]
async fn without_a_registry_a_found_cli_stays_installed() {
    let r = rig(&facts("3.4-1", "3.4-1", "equal"));
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert!(checked.agent_latest.is_empty());
    let claude = dependencies(&checked).remove(2);
    assert_eq!(claude.id, "claude");
    assert_eq!(claude.status, DependencyStatus::Installed);
}

#[tokio::test]
async fn a_copy_on_its_own_channel_is_still_asked_for_and_its_answer_dropped() {
    let releases = Arc::new(Releases::default());
    let facts_text = facts_resolving("codex", "/opt/homebrew/Cellar/codex/0.9.0/bin/codex");
    let r = rig_with(
        &facts_text,
        Some(Arc::clone(&releases) as Arc<dyn crate::ports::ReleaseRegistry>),
    );
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("codex", "/usr/local/bin/codex", "codex-cli 0.9.0");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(
        checked.agent_sources["codex"].1, "Homebrew Cellar",
        "the fixture names the formula layout"
    );
    // Four requests, as for any host: the pattern says nothing about the formula.
    assert_eq!(locked(&releases.asked).len(), 4);
    assert!(!checked.agent_latest.contains_key("codex"));
    let rows = dependencies(&checked);
    let codex = rows.iter().find(|row| row.id == "codex").unwrap();
    assert_eq!(codex.status, DependencyStatus::Installed);
    assert_eq!(codex.reason, None);
}

#[tokio::test]
async fn a_copy_newer_than_the_registry_says_is_not_called_up_to_date() {
    let releases = Arc::new(Releases::default());
    let r = rig_with(
        &facts_inspecting(&["opencode"]),
        Some(Arc::clone(&releases) as Arc<dyn crate::ports::ReleaseRegistry>),
    );
    r.host.set_runtimes(Ok(TMUX_34));
    // The table answers 1.0.0 for OpenCode.
    r.host
        .has_cli("opencode", "/usr/local/bin/opencode", "1.2.0");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    let rows = dependencies(&checked);
    let opencode = rows.iter().find(|row| row.id == "opencode").unwrap();
    assert_eq!(opencode.status, DependencyStatus::Installed);
    assert_eq!(opencode.available_version, None);
}

fn registry() -> (
    Arc<Releases>,
    Option<Arc<dyn crate::ports::ReleaseRegistry>>,
) {
    let releases = Arc::new(Releases::default());
    let wired = Some(Arc::clone(&releases) as Arc<dyn crate::ports::ReleaseRegistry>);
    (releases, wired)
}

fn codex_from(target: &str) -> String {
    facts_resolving("codex", target)
}

/// The entry point of the npm package each CLI's release is read from, under a global
/// `node_modules`.
fn npm_target(cli: &str) -> &'static str {
    match cli {
        "claude" => "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
        "codex" => "/usr/lib/node_modules/@openai/codex/bin/codex.js",
        "opencode" => "/usr/lib/node_modules/opencode-ai/bin/opencode",
        "gemini" => "/usr/lib/node_modules/@google/gemini-cli/dist/index.js",
        _ => unreachable!("{cli}"),
    }
}

/// The facts read, having resolved `cli` at `/usr/local/bin/<cli>` to the file `target`,
/// with no layout record.
fn facts_resolving(cli: &str, target: &str) -> String {
    format!(
        "{}inspected\t{cli}\t/usr/local/bin/{cli}\ntarget\t{cli}\t{target}\n",
        facts("3.4-1", "3.4-1", "equal")
    )
}

/// The facts read, having resolved each of `clis` at `/usr/local/bin/<cli>` to its npm
/// package's entry point ([`npm_target`]).
fn facts_inspecting(clis: &[&str]) -> String {
    let mut text = facts("3.4-1", "3.4-1", "equal");
    for cli in clis {
        let _ = write!(
            text,
            "inspected\t{cli}\t/usr/local/bin/{cli}\ntarget\t{cli}\t{}\n",
            npm_target(cli)
        );
    }
    text
}

#[tokio::test]
async fn a_copy_found_since_by_a_connect_check_is_not_judged_by_an_older_read() {
    let (_, wired) = registry();
    let r = rig_with(&facts_inspecting(&["gemini"]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host.has_cli("gemini", "/usr/local/bin/gemini", "0.70.0");
    r.installs.check_dependencies(&r.web).await.unwrap();
    // A newer copy arrives after the check; a reconnect's ordinary check reads it.
    r.host.has_cli("gemini", "/usr/local/bin/gemini", "0.72.0");
    let later = r
        .preflight
        .run_with(
            &r.web,
            OsFamily::Posix,
            2_000_000,
            Some("b1".into()),
            &*r.host,
        )
        .await
        .unwrap();
    assert!(
        later.agent_latest.contains_key("gemini"),
        "the old read is kept"
    );
    let rows = dependencies(&later);
    let gemini = rows.iter().find(|row| row.id == "gemini").unwrap();
    assert_eq!(gemini.status, DependencyStatus::Installed);
    assert_eq!(gemini.available_version, None);
    assert_eq!(gemini.reason, None);
}

#[tokio::test]
async fn a_copy_that_moves_to_its_own_channel_loses_its_earlier_read() {
    let (_, wired) = registry();
    let r = rig_with(&codex_from(npm_target("codex")), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("codex", "/usr/local/bin/codex", "codex-cli 0.9.0");
    let first = r.installs.check_dependencies(&r.web).await.unwrap();
    assert!(first.agent_latest.contains_key("codex"));
    r.host
        .set_facts(&codex_from("/opt/homebrew/Cellar/codex/0.9.0/bin/codex"));
    let second = r.installs.check_dependencies(&r.web).await.unwrap();
    assert!(!second.agent_latest.contains_key("codex"));
}

#[tokio::test]
async fn a_failed_facts_read_keeps_the_reads_of_the_last_check() {
    let (releases, wired) = registry();
    let r = rig_with(&facts_inspecting(&["claude"]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    let first = r.installs.check_dependencies(&r.web).await.unwrap();
    // A later check, whose reads would carry a later time if they were kept.
    r.clock.0.store(2_000_000, Ordering::SeqCst);
    r.host.set_facts("");
    let second = r.installs.check_dependencies(&r.web).await.unwrap();
    // Asked again, as on every check, but nothing of it is kept.
    assert_eq!(locked(&releases.asked).len(), 8);
    assert_eq!(second.agent_latest, first.agent_latest);
}

#[tokio::test]
async fn a_windows_host_with_no_facts_read_keeps_no_answer() {
    let (releases, wired) = registry();
    let r = rig_with(&facts("3.4-1", "3.4-1", "equal"), wired);
    *locked(&r.leases.family) = OsFamily::Windows;
    // An answer an earlier version kept there, with no copy or package it was matched to.
    r.store
        .put(
            &r.web,
            &HostInventory {
                agent_latest: [("claude".to_owned(), legacy_read())].into(),
                host_binding: Some("b1".into()),
                ..HostInventory::default()
            },
            1,
        )
        .await
        .unwrap();
    let before = r.installs.dependency_inventory(&r.web).await.unwrap();
    assert!(before.agent_latest.contains_key("claude"));
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    // Asked as on any host, but no install source can be read there yet: a native
    // installer's copy and an npm one look alike, so no answer is kept, and the old one
    // goes.
    assert_eq!(locked(&releases.asked).len(), 4);
    assert!(checked.agent_latest.is_empty());
}

/// An answer as an earlier version saved it on Windows: no copy, no package.
fn legacy_read() -> LatestRelease {
    LatestRelease {
        version: Some("2.1.5".into()),
        failed: None,
        checked_ms: 10,
        path: None,
        package: None,
    }
}

/// A Claude Code found at `/usr/local/bin/claude`, version 2.1.4, with `read` kept for it
/// by the same check.
fn claude_with(read: LatestRelease) -> HostDependency {
    let mut inventory = HostInventory::default();
    inventory.probes.push(found(
        "claude",
        "claude",
        "/usr/local/bin/claude",
        Some("2.1.4 (Claude Code)"),
    ));
    inventory.agent_latest.insert("claude".into(), read);
    dependencies(&inventory).remove(2)
}

#[test]
fn a_read_judges_only_the_copy_and_package_it_was_matched_to() {
    let matched = LatestRelease {
        path: Some("/usr/local/bin/claude".into()),
        package: Some("@anthropic-ai/claude-code".into()),
        ..legacy_read()
    };
    let row = claude_with(matched.clone());
    assert_eq!(row.status, DependencyStatus::UpdateAvailable);
    assert_eq!(row.available_version.as_deref(), Some("2.1.5"));
    assert_eq!(row.action, None, "never an install action");
    for (why, read) in [
        ("saved before reads named their package", legacy_read()),
        (
            "no package",
            LatestRelease {
                package: None,
                ..matched.clone()
            },
        ),
        (
            "another copy",
            LatestRelease {
                path: Some("/opt/claude/claude".into()),
                ..matched.clone()
            },
        ),
        (
            "another product's package",
            LatestRelease {
                package: Some("@openai/codex".into()),
                ..matched.clone()
            },
        ),
        (
            "an earlier check",
            LatestRelease {
                checked_ms: 9,
                ..matched.clone()
            },
        ),
    ] {
        let row = claude_with(read);
        assert_eq!(row.status, DependencyStatus::Installed, "{why}");
        assert_eq!(row.available_version, None, "{why}");
        assert_eq!(row.reason, None, "{why}");
    }
}

#[test]
fn a_clean_negative_probe_says_not_installed_only_in_its_state() {
    let mut inventory = HostInventory::default();
    inventory.probes.push(ProbeResult {
        group: "codex".into(),
        status: CheckStatus::NotFound,
        reason: Some(crate::preflight::Reason::NotInstalled.message().into()),
        checked_ms: 10,
        observed_ms: Some(10),
        data: Vec::new(),
    });
    let row = dependencies(&inventory)
        .into_iter()
        .find(|row| row.id == "codex")
        .unwrap();
    assert_eq!(row.status, DependencyStatus::NotInstalled);
    assert_eq!(row.reason, None);
}

#[tokio::test]
async fn an_owned_package_whose_comparison_is_inconclusive_reads_as_installed() {
    // The repository's candidate is older than the installed package: dpkg says neither
    // newer nor equal, so the read records `unknown`.
    let r = rig(&facts("3.4-2", "3.4-1", "unknown"));
    r.host.set_runtimes(Ok(TMUX_34));
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(checked.tmux_package.as_ref().unwrap().reason, None);
    let tmux = dependencies(&checked).remove(0);
    assert_eq!(tmux.status, DependencyStatus::Installed);
    assert_eq!(tmux.action, None, "no Update without a known newer version");
    assert_eq!(
        tmux.reason.as_deref(),
        Some("Could not tell whether a newer tmux exists.")
    );
}

#[tokio::test]
async fn a_facts_read_that_distrusts_its_own_tools_keeps_no_new_reads() {
    let (_, wired) = registry();
    let r = rig_with(&facts_inspecting(&["claude"]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    let first = r.installs.check_dependencies(&r.web).await.unwrap();
    assert!(
        first.agent_latest.contains_key("claude"),
        "the first check kept its answer"
    );
    // The script stops at `bootstrap bad`, before it looks at any agent path: a Nix or
    // Homebrew copy would look like one with no source.
    r.clock.0.store(2_000_000, Ordering::SeqCst);
    r.host
        .set_facts(&format!("{FACTS_APT_USER}bootstrap\tbad\t\n"));
    let second = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(second.agent_latest, first.agent_latest);
    let rows = dependencies(&second);
    let claude = rows.iter().find(|row| row.id == "claude").unwrap();
    assert_eq!(
        claude.status,
        DependencyStatus::Installed,
        "never compared with a read its sources could not back"
    );
    assert_eq!(claude.available_version, None);
}

#[tokio::test]
async fn a_copy_the_facts_read_could_not_resolve_is_not_compared_with_npm() {
    // A space in the PATH entry: the read skips the copy before resolving it, so it
    // may be a Nix or Homebrew copy behind a link. Preflight still finds it.
    let (releases, wired) = registry();
    let r = rig_with(&facts_inspecting(&[]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host.has_cli(
        "claude",
        "/home/me/Agent Tools/claude",
        "2.1.4 (Claude Code)",
    );
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    // Still asked for, so the requests say nothing about the host.
    assert_eq!(locked(&releases.asked).len(), 4);
    assert!(!checked.agent_latest.contains_key("claude"));
    let rows = dependencies(&checked);
    let claude = rows.iter().find(|row| row.id == "claude").unwrap();
    assert_eq!(claude.status, DependencyStatus::Installed);
    assert_eq!(claude.available_version, None);
}

#[tokio::test]
async fn an_answer_kept_for_one_copy_never_applies_to_another_found_in_the_same_check() {
    // The facts read resolves an npm claude first on PATH; by the time the probe runs it
    // is gone, and the probe finds a Nix copy later on PATH, whose layout was never read.
    let (_, wired) = registry();
    let r = rig_with(&facts_inspecting(&["claude"]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host.has_cli(
        "claude",
        "/home/me/Agent Tools/claude",
        "2.1.4 (Claude Code)",
    );
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert!(!checked.agent_latest.contains_key("claude"));
    let rows = dependencies(&checked);
    let claude = rows.iter().find(|row| row.id == "claude").unwrap();
    assert_eq!(claude.status, DependencyStatus::Installed);
    assert_eq!(claude.available_version, None);
}

#[tokio::test]
async fn an_inspected_path_the_read_cannot_keep_leaves_only_that_cli_uncompared() {
    // A no-break space passes the script's C-locale check but not the path check.
    let (_, wired) = registry();
    // Both records the script writes for that copy: inspected, and its target.
    let text = format!(
        "{}inspected\tclaude\t/home/me/Agent\u{a0}Tools/claude\ntarget\tclaude\t{}\n",
        facts("3.4-1", "3.4-1", "equal"),
        npm_target("claude")
    );
    let r = rig_with(&text, wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host.has_cli(
        "claude",
        "/home/me/Agent\u{a0}Tools/claude",
        "2.1.4 (Claude Code)",
    );
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    // The rest of the facts still count: the tmux package was read.
    let package = checked.tmux_package.as_ref().unwrap();
    assert!(!package.failed);
    assert_eq!(package.installed.as_deref(), Some("3.4-1"));
    assert!(!checked.agent_latest.contains_key("claude"));
    let rows = dependencies(&checked);
    let claude = rows.iter().find(|row| row.id == "claude").unwrap();
    assert_eq!(claude.status, DependencyStatus::Installed);
}

#[tokio::test]
async fn an_answer_is_dropped_when_the_link_it_was_read_through_now_leads_elsewhere() {
    // `/usr/local/bin/claude` led to an npm copy when the facts were read, and to a Nix copy
    // by the time the probe ran it: same entry, new target.
    let (_, wired) = registry();
    let r = rig_with(&facts_inspecting(&["claude"]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    let reads = Arc::new(AtomicUsize::new(0));
    let host = Arc::downgrade(&r.host);
    let counted = Arc::clone(&reads);
    r.host.during_facts(move || {
        if counted.fetch_add(1, Ordering::SeqCst) == 1 {
            let moved = facts_inspecting(&["claude"]).replace(
                npm_target("claude"),
                "/nix/store/abc-claude-2.1.4/lib/node_modules/@anthropic-ai/claude-code/cli.js",
            );
            host.upgrade().unwrap().set_facts(&moved);
        }
    });
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    assert_eq!(
        reads.load(Ordering::SeqCst),
        2,
        "the link was read again after the probe"
    );
    assert!(!checked.agent_latest.contains_key("claude"));
    let saved = r.installs.dependency_inventory(&r.web).await.unwrap();
    assert!(!saved.agent_latest.contains_key("claude"));
    let rows = dependencies(&saved);
    let claude = rows.iter().find(|row| row.id == "claude").unwrap();
    assert_eq!(claude.status, DependencyStatus::Installed);
    assert_eq!(claude.available_version, None);
}

#[tokio::test]
async fn an_answer_whose_link_still_leads_to_the_same_copy_is_kept() {
    let (_, wired) = registry();
    let r = rig_with(&facts_inspecting(&["claude"]), wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    let rows = dependencies(&checked);
    let claude = rows.iter().find(|row| row.id == "claude").unwrap();
    assert_eq!(claude.status, DependencyStatus::UpdateAvailable);
    assert_eq!(claude.available_version.as_deref(), Some("2.1.5"));
}

#[tokio::test]
async fn an_answer_is_saved_only_once_its_link_is_verified() {
    for cancel in [false, true] {
        let (_, wired) = registry();
        let r = rig_with(&facts_inspecting(&["claude"]), wired);
        r.host.set_runtimes(Ok(TMUX_34));
        r.host
            .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
        // The first facts read sets the gate, so the second one (the recheck after the
        // probe) waits on it.
        let gate = Arc::new(Notify::new());
        let held = Arc::clone(&gate);
        let host = Arc::downgrade(&r.host);
        let reads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&reads);
        r.host.during_facts(move || {
            if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                *locked(&host.upgrade().unwrap().facts_gate) = Some(Arc::clone(&held));
            }
        });
        let installs = Arc::clone(&r.installs);
        let web = r.web.clone();
        let check = tokio::spawn(async move { installs.check_dependencies(&web).await });
        r.host.reading_facts.notified().await;
        // While the link is being verified, a reopened host shows no npm answer.
        let saved = r.installs.dependency_inventory(&r.web).await.unwrap();
        assert!(
            !saved.agent_latest.contains_key("claude"),
            "cancel={cancel}"
        );
        let claude = dependencies(&saved).remove(2);
        assert_eq!(
            claude.status,
            DependencyStatus::Installed,
            "cancel={cancel}"
        );
        if cancel {
            check.abort();
            let _ = check.await;
            let saved = r.installs.dependency_inventory(&r.web).await.unwrap();
            assert!(
                !saved.agent_latest.contains_key("claude"),
                "nothing left behind"
            );
        } else {
            gate.notify_one();
            check.await.unwrap().unwrap();
            let saved = r.installs.dependency_inventory(&r.web).await.unwrap();
            assert!(saved.agent_latest.contains_key("claude"));
            let claude = dependencies(&saved).remove(2);
            assert_eq!(claude.status, DependencyStatus::UpdateAvailable);
        }
    }
}

#[tokio::test]
async fn a_link_whose_target_the_record_cannot_hold_leaves_the_cli_uncompared() {
    // The script leaves out a target with a tab in it: only `inspected` arrives.
    let (_, wired) = registry();
    let text = format!(
        "{}inspected\tclaude\t/usr/local/bin/claude\n",
        facts("3.4-1", "3.4-1", "equal")
    );
    let r = rig_with(&text, wired);
    r.host.set_runtimes(Ok(TMUX_34));
    r.host
        .has_cli("claude", "/usr/local/bin/claude", "2.1.4 (Claude Code)");
    let checked = r.installs.check_dependencies(&r.web).await.unwrap();
    let package = checked.tmux_package.as_ref().unwrap();
    assert!(!package.failed, "the install facts were read");
    assert!(!checked.agent_latest.contains_key("claude"));
    let claude = dependencies(&checked).remove(2);
    assert_eq!(claude.status, DependencyStatus::Installed);
}

/// Agent rows keep their saved ids, the catalog's probe groups.
#[test]
fn agent_dependency_rows_are_keyed_by_catalog_probe_groups() {
    use tauminus_domain::agent_product::{AgentProduct, Key};
    let rows = dependencies(&HostInventory::default());
    let agents: Vec<_> = rows
        .iter()
        .map(|row| row.id)
        .filter(|id| AgentProduct::from_key(Key::ProbeGroup, id).is_some())
        .collect();
    // Every agent CLI the host check probes has its row, under its saved id.
    let probed: Vec<_> = tauminus_domain::agent_release::probed_clis()
        .map(|(_, cli)| cli)
        .collect();
    assert_eq!(agents, probed);
}
