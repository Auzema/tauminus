// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashSet;

use super::*;
use crate::hosts::HostId;

fn key(host: HostRef, instance: RuntimeInstance, id: &str) -> SessionKey {
    SessionKey::new(host, instance, RuntimeId::parse(id).unwrap())
}

#[test]
fn same_name_on_two_instances_gives_two_keys() {
    // A restarted tmux server counts from $0 again: `$3` on the old server is
    // another session than `$3` on the new one.
    let before = key(HostRef::Local, RuntimeInstance::tmux(100, 1_000), "$3");
    let after = key(HostRef::Local, RuntimeInstance::tmux(100, 2_000), "$3");
    let other_pid = key(HostRef::Local, RuntimeInstance::tmux(101, 1_000), "$3");
    assert_ne!(before, after);
    assert_ne!(before, other_pid);
    let set: HashSet<_> = [before.clone(), after, other_pid, before].into();
    assert_eq!(set.len(), 3);
}

#[test]
fn key_differs_by_host_and_by_runtime_id() {
    let i = RuntimeInstance::tmux(1, 1);
    let host = HostRef::Saved(HostId::parse("h1").unwrap());
    assert_ne!(
        key(HostRef::Local, i.clone(), "$1"),
        key(host, i.clone(), "$1")
    );
    assert_ne!(
        key(HostRef::Local, i.clone(), "$1"),
        key(HostRef::Local, i, "$2")
    );
}

#[test]
fn key_ignores_agent_ref() {
    // AgentRef is no field of the key: two agent conversations in one session
    // leave one key, and one conversation id says nothing about a terminal.
    let a = AgentRef::parse("conv-1").unwrap();
    let b = AgentRef::parse("conv-2").unwrap();
    assert_ne!(a, b);
    let k1 = key(
        HostRef::Local,
        RuntimeInstance::herdr("core-1").unwrap(),
        "t7",
    );
    let k2 = key(
        HostRef::Local,
        RuntimeInstance::herdr("core-1").unwrap(),
        "t7",
    );
    assert_eq!(k1, k2);
    let mut paired = vec![(k1.clone(), Some(a)), (k2, Some(b)), (k1, None)];
    paired.dedup_by(|x, y| x.0 == y.0);
    assert_eq!(paired.len(), 1);
}

#[test]
fn instance_round_trips_through_text() {
    for i in [
        RuntimeInstance::tmux(4242, 1_764_000_000),
        RuntimeInstance::tmux(0, 0),
        RuntimeInstance::tmux(u32::MAX, u64::MAX),
        RuntimeInstance::herdr("a1B2-c_3.d").unwrap(),
    ] {
        assert_eq!(RuntimeInstance::parse(i.as_str()).unwrap(), i);
    }
    assert_eq!(RuntimeInstance::tmux(7, 9).to_string(), "tmux:7:9");
    assert_eq!(RuntimeInstance::tmux(7, 9).kind(), RuntimeKind::Tmux);
    assert_eq!(
        RuntimeInstance::herdr("x").unwrap().kind(),
        RuntimeKind::Herdr
    );
}

#[test]
fn instance_refuses_other_spellings() {
    for bad in [
        "",
        "tmux",
        "tmux:",
        "tmux:1",
        "tmux:1:",
        "tmux::1",
        "tmux:+1:2",
        "tmux:01:2",
        "tmux:1:02",
        "tmux:-1:2",
        "tmux:1:2:3",
        "tmux:4294967296:1",
        "tmux:1:18446744073709551616",
        "herdr:",
        "herdr:a b",
        "herdr:a:b",
        "Herdr:abc",
        "screen:1:2",
    ] {
        assert!(
            matches!(RuntimeInstance::parse(bad), Err(RuntimeError::Instance(_))),
            "{bad:?}"
        );
    }
    assert!(RuntimeInstance::parse(&format!("herdr:{}", "a".repeat(65))).is_err());
    assert!(RuntimeInstance::parse(&format!("herdr:{}", "a".repeat(64))).is_ok());
}

#[test]
fn core_id_and_runtime_id_limits() {
    assert_eq!(RuntimeInstance::herdr(""), Err(RuntimeError::CoreId));
    assert_eq!(RuntimeInstance::herdr("a/b"), Err(RuntimeError::CoreId));
    assert!(RuntimeId::parse("$3").is_ok());
    assert!(RuntimeId::parse("t7").is_ok());
    assert!(RuntimeId::parse(&"x".repeat(64)).is_ok());
    for bad in ["", "a b", "a\n", "\t", &"x".repeat(65)] {
        assert_eq!(
            RuntimeId::parse(bad),
            Err(RuntimeError::RuntimeId),
            "{bad:?}"
        );
    }
}

#[test]
fn agent_ref_limits() {
    assert!(AgentRef::parse("0b7e1c2a-3d4f-4a5b-8c9d-0e1f2a3b4c5d").is_ok());
    assert!(AgentRef::parse("with space is fine").is_ok());
    assert!(AgentRef::parse(&"x".repeat(MAX_AGENT_REF)).is_ok());
    for bad in ["", "a\u{0}b", "a\nb", &"x".repeat(MAX_AGENT_REF + 1)] {
        assert_eq!(AgentRef::parse(bad), Err(RuntimeError::AgentRef), "{bad:?}");
    }
}

#[test]
fn a_key_names_its_runtime() {
    let k = key(HostRef::Local, RuntimeInstance::tmux(1, 2), "$0");
    assert_eq!(k.kind(), RuntimeKind::Tmux);
    assert_ne!(RuntimeKind::Plain, k.kind());
}
