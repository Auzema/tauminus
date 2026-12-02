// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn spec(kind: ForwardKindSpec, bind: &str) -> ForwardSpec {
    ForwardSpec {
        id: None,
        label: "db".into(),
        kind,
        bind: bind.into(),
        port: 5432,
        to_host: Some("db.internal".into()),
        to_port: Some(5432),
        auto_start: true,
        project: None,
    }
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "parse_rule takes a fallible id source"
)]
fn new_id() -> Result<ForwardId, CommandError> {
    Ok(ForwardId::parse("fresh").unwrap())
}

#[test]
fn a_rule_round_trips_through_its_spec() {
    for kind in [ForwardKindSpec::Local, ForwardKindSpec::Remote] {
        for bind in ["loopback", "any", "10.0.0.2", "::1"] {
            let rule = parse_rule(spec(kind, bind), new_id).unwrap();
            assert_eq!(rule.id.as_str(), "fresh");
            let back = parse_rule(ForwardSpec::from(&rule), new_id).unwrap();
            assert_eq!(back, rule, "{kind:?} {bind}");
        }
    }
    let mut dynamic = spec(ForwardKindSpec::Dynamic, "loopback");
    dynamic.to_host = None;
    dynamic.to_port = None;
    let rule = parse_rule(dynamic, new_id).unwrap();
    assert_eq!(ForwardSpec::from(&rule).to_host, None);
}

#[test]
fn bind_addresses_must_be_ip_literals() {
    for bind in ["lan.local", "0", "*", "127.0.0.1:80"] {
        let error = parse_rule(spec(ForwardKindSpec::Local, bind), new_id).unwrap_err();
        assert!(matches!(error.code, ErrorCode::InvalidArgument), "{bind:?}");
    }
    let rule = parse_rule(spec(ForwardKindSpec::Local, "localhost"), new_id).unwrap();
    assert_eq!(rule.forward.bind().address, BindAddress::Loopback);
}

#[test]
fn nothing_stated_binds_loopback_and_a_wider_bind_is_flagged() {
    let quiet = parse_rule(spec(ForwardKindSpec::Local, ""), new_id).unwrap();
    assert_eq!(quiet.forward.bind().address, BindAddress::Loopback);
    assert_eq!(quiet.forward.exposure(), Exposure::ThisDevice);
    for bind in ["any", "10.0.0.2"] {
        let wide = parse_rule(spec(ForwardKindSpec::Local, bind), new_id).unwrap();
        assert_eq!(wide.forward.exposure(), Exposure::Network, "{bind}");
    }
}

#[test]
fn a_project_is_kept_trimmed_and_an_empty_one_is_none() {
    let mut with = spec(ForwardKindSpec::Local, "loopback");
    with.project = Some(" web-app ".into());
    let rule = parse_rule(with, new_id).unwrap();
    assert_eq!(ForwardSpec::from(&rule).project.as_deref(), Some("web-app"));
    let mut empty = spec(ForwardKindSpec::Local, "loopback");
    empty.project = Some("  ".into());
    assert!(parse_rule(empty, new_id).unwrap().project.is_none());
    let mut bad = spec(ForwardKindSpec::Local, "loopback");
    bad.project = Some("no spaces".into());
    assert!(parse_rule(bad, new_id).is_err());
}

#[test]
fn local_and_remote_rules_need_a_destination() {
    let mut no_host = spec(ForwardKindSpec::Local, "loopback");
    no_host.to_host = Some("  ".into());
    assert!(parse_rule(no_host, new_id).is_err());
    let mut no_port = spec(ForwardKindSpec::Remote, "loopback");
    no_port.to_port = None;
    assert!(parse_rule(no_port, new_id).is_err());
    let mut zero = spec(ForwardKindSpec::Remote, "loopback");
    zero.to_port = Some(0);
    assert!(parse_rule(zero, new_id).is_err());
    let mut bad = spec(ForwardKindSpec::Local, "loopback");
    bad.to_host = Some("db;rm".into());
    assert!(parse_rule(bad, new_id).is_err());
}

fn rule(id: &str, port: u16) -> ForwardRule {
    let mut spec = spec(ForwardKindSpec::Local, "loopback");
    spec.id = Some(id.into());
    spec.port = port;
    parse_rule(spec, new_id).unwrap()
}

#[test]
fn only_removed_rules_stop_and_an_edit_waits_for_apply() {
    let before = [rule("a", 1), rule("b", 2), rule("c", 3)];
    let mut relabelled = rule("a", 1);
    relabelled.label = Label::parse("renamed").unwrap();
    relabelled.auto_start = false;
    // `b` moved to another port: it keeps running as it started.
    let after = [relabelled, rule("b", 20)];
    let removed: Vec<_> = removed_rules(&before, &after)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(removed, ["c"]);
    assert_eq!(removed_rules(&[], &after), Vec::<ForwardId>::new());
}

#[test]
fn a_failure_reaches_the_view_with_its_owner_and_a_free_port() {
    use tauminus_domain::{PortConflict, ProcessName};
    let busy = Failure::PortInUse(PortConflict {
        address: BindAddress::Loopback,
        port: 8080,
        owner: PortOwner::Process(ProcessName::new("node").unwrap()),
        suggestion: Some(8081),
    });
    let view = ForwardFailure::from(&busy);
    assert_eq!(view.kind, ForwardFailureKind::PortInUse);
    assert_eq!(
        (view.port, view.owner.as_deref(), view.suggestion),
        (Some(8080), Some("node"), Some(8081))
    );
    // An owner the OS did not give is absent, never a guess.
    let unknown = Failure::PortInUse(PortConflict {
        address: BindAddress::Loopback,
        port: 8080,
        owner: PortOwner::Unknown,
        suggestion: None,
    });
    assert_eq!(ForwardFailure::from(&unknown).owner, None);
    assert_eq!(
        ForwardFailure::from(&Failure::BindPermission("127.0.0.1:80".into())).kind,
        ForwardFailureKind::BindPermission
    );
    assert_eq!(
        ForwardFailure::from(&Failure::ServerRefused("localhost:9000".into())).kind,
        ForwardFailureKind::ServerRefused
    );
}

#[test]
fn a_service_that_does_not_answer_is_not_an_error_of_the_tunnel() {
    let down = ServiceSpec::from(&ServiceState::NotResponding {
        cause: "connection refused".into(),
        at: 1_700_000_000_000,
    });
    assert_eq!(down.state, ServiceKind::NotResponding);
    assert_eq!(down.cause.as_deref(), Some("connection refused"));
    assert!(
        down.at
            .is_some_and(|at| (at - 1_700_000_000_000.0).abs() < 1.0)
    );
    assert_eq!(
        ServiceSpec::from(&ServiceState::NotChecked).state,
        ServiceKind::NotChecked
    );
    // The error codes of a failed start differ by cause.
    let codes = [
        CommandError::from(StartError::BindPermission("x".into())).code,
        CommandError::from(StartError::ServerRefused("x".into())).code,
    ];
    assert!(matches!(codes[0], ErrorCode::BindDenied));
    assert!(matches!(codes[1], ErrorCode::ServerRefused));
}

#[test]
fn a_failed_save_of_a_copy_is_a_store_failure_and_a_bad_rule_is_invalid() {
    use tauminus_app::HostBookError;
    use tauminus_app::ports::StoreError;
    use tauminus_domain::{ForwardError, HostsError};
    let store = CommandError::from(HostBookError::Store(StoreError::Conflict));
    assert!(matches!(store.code, ErrorCode::StoreFailed));
    let missing = CommandError::from(HostBookError::Hosts(HostsError::Forward(
        ForwardError::NoSuchRule("nope".into()),
    )));
    assert!(matches!(missing.code, ErrorCode::InvalidArgument));
}
