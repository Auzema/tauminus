// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashSet;

use super::*;
use crate::agent_launch::LaunchToken;
use crate::hosts::HostId;

fn instance(byte: u8) -> RuntimeInstance {
    RuntimeInstance::plain_agent(&LaunchToken::from_bytes([byte; 16]))
}

fn key(host: HostRef, instance: RuntimeInstance, id: &str) -> SessionKey {
    SessionKey::new(host, instance, RuntimeId::parse(id).unwrap())
}

#[test]
fn same_name_on_two_instances_gives_two_keys() {
    let first = key(HostRef::Local, instance(1), "pty");
    let second = key(HostRef::Local, instance(2), "pty");
    assert_ne!(first, second);
    let set: HashSet<_> = [first.clone(), second, first].into();
    assert_eq!(set.len(), 2);
}

#[test]
fn key_differs_by_host_and_by_runtime_id() {
    let i = instance(1);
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
    let k1 = key(HostRef::Local, instance(1), "t7");
    let k2 = key(HostRef::Local, instance(1), "t7");
    assert_eq!(k1, k2);
    let mut paired = vec![(k1.clone(), Some(a)), (k2, Some(b)), (k1, None)];
    paired.dedup_by(|x, y| x.0 == y.0);
    assert_eq!(paired.len(), 1);
}

#[test]
fn runtime_id_limits() {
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
