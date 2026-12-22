// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Each setting id is one independently stamped field. A reset is a null cell;
//! empty app/host records stay reusable, including after resetting their last override.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use tauminus_domain::{
    HostId,
    settings::{Registry, SettingsDoc, SyncPolicy, Value as Setting},
};

use super::{
    Doc, Flat, JoinInput, State,
    choices::Choice,
    documents::{LocalDocument, MergedDocument},
    interchange, join_docs,
};
use crate::doc::Cell;

pub(super) fn policy(registry: &Registry, id: &str) -> SyncPolicy {
    if id.starts_with("agents.") {
        return SyncPolicy::Local;
    }
    registry.get(id).map_or(SyncPolicy::Shared, |def| def.sync)
}

fn wire(value: &Setting) -> Value {
    match value {
        Setting::Bool(v) => json!(v),
        Setting::Int(v) => json!(v),
        Setting::Text(v) => json!(v),
        // Preserve opaque null and numeric spellings distinctly from a reset.
        Setting::Opaque(raw) => json!({ "raw": raw }),
    }
}

fn setting(value: &Value) -> Result<Setting, String> {
    match value {
        Value::Bool(v) => Ok(Setting::Bool(*v)),
        Value::Number(v) if v.is_i64() => Ok(Setting::Int(v.as_i64().expect("integer"))),
        Value::String(v) => Ok(Setting::Text(v.clone())),
        Value::Object(obj) if obj.len() == 1 => {
            let raw = obj
                .get("raw")
                .and_then(Value::as_str)
                .ok_or("invalid opaque setting")?;
            Ok(Setting::Opaque(raw.to_owned()))
        }
        _ => Err("invalid settings cell".into()),
    }
}

fn flat(local: &SettingsDoc, registry: &Registry) -> Flat {
    let fields = |values: &BTreeMap<String, Setting>| {
        values
            .iter()
            .filter(|(id, _)| policy(registry, id) != SyncPolicy::Local)
            .map(|(id, v)| (id.clone(), wire(v)))
            .collect::<BTreeMap<_, _>>()
    };
    let mut flat = Flat::new();
    for (key, values) in std::iter::once(("setting:app".into(), &local.app)).chain(
        local
            .hosts
            .iter()
            .map(|(h, r)| (format!("setting:host/{h}"), r)),
    ) {
        let values = fields(values);
        if !values.is_empty() {
            flat.insert(key, values);
        }
    }
    flat
}

pub(super) fn fingerprint_input(doc: &SettingsDoc) -> Result<Vec<u8>, String> {
    serde_json::to_vec(&flat(doc, &Registry::builtin())).map_err(|e| e.to_string())
}

fn scope_host(key: &str) -> Result<Option<HostId>, String> {
    if key == "setting:app" {
        return Ok(None);
    }
    let id = key
        .strip_prefix("setting:host/")
        .ok_or("invalid setting record")?;
    HostId::parse(id).map(Some).map_err(|e| e.to_string())
}

/// An invalid entry in one device's document must not displace a good cell from another.
pub(super) fn filter_incoming(doc: &mut Doc) -> bool {
    let registry = Registry::builtin();
    let mut invalid = false;
    doc.records.retain(|key, record| {
        if scope_host(key).is_err() {
            invalid = true;
            return false;
        }
        record.fields.retain(|id, cell| {
            if policy(&registry, id) == SyncPolicy::Local {
                return false;
            }
            let valid = tauminus_domain::settings::valid_id(id)
                && (cell.value.is_null()
                    || setting(&cell.value).is_ok_and(|v| {
                        v.size() <= tauminus_domain::settings::MAX_VALUE_BYTES
                            && match v {
                                Setting::Opaque(raw) => {
                                    serde_json::from_str::<&serde_json::value::RawValue>(&raw)
                                        .is_ok()
                                }
                                _ => true,
                            }
                    }));
            invalid |= !valid;
            valid
        });
        true
    });
    invalid
}

fn saved_value(doc: &SettingsDoc, record: &str, field: &str) -> Option<Value> {
    let values = match scope_host(record).ok()? {
        Some(host) => doc.hosts.get(&host),
        None => Some(&doc.app),
    };
    Some(values.and_then(|r| r.get(field)).map_or(Value::Null, wire))
}

pub(super) fn held_values_match(doc: &SettingsDoc, choices: &[Choice]) -> bool {
    choices.iter().filter(|c| c.held).all(|choice| {
        saved_value(doc, &choice.record, &choice.field).as_ref() == Some(&choice.local)
    })
}

fn field_value<'a>(flat: &'a Flat, key: &str, field: &str) -> &'a Value {
    flat.get(key)
        .and_then(|r| r.get(field))
        .unwrap_or(&Value::Null)
}

fn held_choice(
    policy: SyncPolicy,
    record: &str,
    field: &str,
    effective: &Value,
    candidate: &Cell,
) -> Option<Choice> {
    if policy != SyncPolicy::Held || effective == &candidate.value {
        return None;
    }
    Some(Choice {
        record: record.to_owned(),
        field: field.to_owned(),
        at: candidate.at.clone(),
        local: effective.clone(),
        remote: candidate.value.clone(),
        device: candidate.at.device.clone(),
        held: true,
        use_remote: None,
        recovery_only: false,
    })
}

fn merge_inputs(
    state: &State,
    theirs: &Doc,
    staged: Option<&LocalDocument>,
    first: bool,
    local: &SettingsDoc,
    registry: &Registry,
) -> (Flat, Flat) {
    let mut effective = flat(local, registry);
    let mut pending = BTreeMap::new();
    // A stale, unapproved row may also have been copied into the local file.
    for choice in state
        .choices
        .iter()
        .filter(|c| c.held && c.use_remote != Some(true))
    {
        if saved_value(local, &choice.record, &choice.field).as_ref() == Some(&choice.remote) {
            effective
                .entry(choice.record.clone())
                .or_default()
                .insert(choice.field.clone(), choice.local.clone());
        }
    }
    // Rebuild the effective/candidate pairs for both listed and deferred
    // fields. The staged candidate wins when a newer merge was interrupted.
    for saved in std::iter::once(&state.settings).chain(staged) {
        let listed = state
            .choices
            .iter()
            .filter(|c| c.held && c.current(&saved.doc))
            .map(|c| (&c.record, &c.field, &c.local, &c.remote));
        let deferred = saved.deferred.iter().flat_map(|(key, fields)| {
            fields.iter().filter_map(move |(field, old)| {
                let cell = saved.doc.records.get(key)?.fields.get(field)?;
                Some((key, field, old, &cell.value))
            })
        });
        for (key, field, old, candidate) in listed.chain(deferred) {
            if saved_value(local, key, field).as_ref() == Some(candidate) {
                effective
                    .entry(key.clone())
                    .or_default()
                    .insert(field.clone(), old.clone());
            }
            pending.insert((key, field), (old, candidate));
        }
    }
    let staged = staged.map(|s| &s.doc);
    let mut current = effective.clone();
    for key in state
        .settings
        .doc
        .records
        .keys()
        .chain(staged.into_iter().flat_map(|s| s.records.keys()))
    {
        current.entry(key.clone()).or_default();
    }
    // An absent value on a first sync has never been reset on this device.
    if first {
        for (key, record) in &theirs.records {
            if let Some(values) = current.get_mut(key) {
                for (id, cell) in &record.fields {
                    values
                        .entry(id.clone())
                        .or_insert_with(|| cell.value.clone());
                }
            }
        }
    }
    // Keeping the earlier value during review is not an edit to publish.
    for ((key, field), (old, candidate)) in pending {
        if field_value(&effective, key, field) == old {
            current
                .entry(key.clone())
                .or_default()
                .insert(field.clone(), candidate.clone());
        }
    }
    (effective, current)
}

fn retain_device_settings(next: &mut SettingsDoc, local: &SettingsDoc, registry: &Registry) {
    // Keep device-specific per-host values on this device through every rewrite.
    let local_values = |record: &BTreeMap<String, Setting>| {
        record
            .iter()
            .filter(|(id, _)| policy(registry, id) == SyncPolicy::Local)
            .map(|(id, v)| (id.clone(), v.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    next.app.extend(local_values(&local.app));
    for (host, values) in &local.hosts {
        next.hosts
            .entry(host.clone())
            .or_default()
            .extend(local_values(values));
    }
    next.hosts.retain(|_, r| !r.is_empty());
}

fn apply_merged_settings(
    state: &State,
    registry: &Registry,
    mut doc: Doc,
    effective: &Flat,
    local: &mut SettingsDoc,
    notices: &mut Vec<String>,
) -> Result<(LocalDocument, Vec<Choice>), String> {
    // Give outstanding reviews their slots first, including legacy queues over
    // the limit. Those queues drain before any new rows are admitted.
    let reserved: BTreeSet<_> = state
        .choices
        .iter()
        .filter(|c| {
            c.held && c.current(&doc) && field_value(effective, &c.record, &c.field) != &c.remote
        })
        .map(|c| (c.record.as_str(), c.field.as_str()))
        .collect();
    let mut slots = super::MAX_CLASHES.saturating_sub(reserved.len());
    let mut deferred = Flat::new();
    let mut deferred_count = 0;
    let mut next = SettingsDoc::default();
    let mut held = Vec::new();
    let mut previous = Vec::new();
    for (key, record) in &mut doc.records {
        let host = scope_host(key)?;
        let values = match &host {
            Some(host) => next.hosts.entry(host.clone()).or_default(),
            None => &mut next.app,
        };
        record
            .fields
            .retain(|id, _| policy(registry, id) != SyncPolicy::Local);
        for (field, cell) in &record.fields {
            if !tauminus_domain::settings::valid_id(field) {
                return Err("invalid setting id".into());
            }
            if !cell.value.is_null() {
                let decoded = setting(&cell.value)?;
                if let Some(def) = registry.get(field)
                    && def.kind.check(field, &def.stored_value(&decoded)).is_err()
                {
                    notices.push(format!(
                        "the synced value for {field} cannot be applied on this device"
                    ));
                }
                values.insert(field.clone(), decoded);
            }
            let old = field_value(effective, key, field);
            if let Some(choice) = held_choice(policy(registry, field), key, field, old, cell) {
                if reserved.contains(&(key.as_str(), field.as_str())) {
                    held.push(choice);
                } else if slots > 0 {
                    slots -= 1;
                    held.push(choice);
                } else {
                    deferred
                        .entry(key.clone())
                        .or_default()
                        .insert(field.clone(), old.clone());
                    deferred_count += 1;
                }
                previous.push((host.clone(), field.clone(), old));
            }
        }
    }
    if deferred_count > 0 {
        notices.push(format!(
            "Held settings deferred: {deferred_count}. Resolve a listed review and sync again."
        ));
    }
    super::Kind::Settings.check_size(&doc)?;
    interchange::settings_to_json(&next)?;
    for (host, field, old) in previous {
        let values = match host {
            Some(host) => next.hosts.entry(host).or_default(),
            None => &mut next.app,
        };
        if old.is_null() {
            values.remove(&field);
        } else {
            values.insert(field.clone(), setting(old)?);
        }
    }
    retain_device_settings(&mut next, local, registry);
    interchange::settings_to_json(&next)?;
    *local = next;
    Ok((LocalDocument { doc, deferred }, held))
}

pub(super) fn merge(
    state: &State,
    theirs: &Doc,
    staged: Option<&LocalDocument>,
    first: bool,
    local: &mut SettingsDoc,
    now: u64,
) -> Result<(MergedDocument, Vec<String>), String> {
    let registry = Registry::builtin();
    let (mut effective, current) = merge_inputs(state, theirs, staged, first, local, &registry);
    let staged = staged.map(|s| &s.doc);
    let mut clock = state.clock.clone();
    let mut notices = Vec::new();
    let (mut doc, clashes, mut edited) = join_docs(
        JoinInput {
            ancestor: None,
            base: &state.settings.doc,
            theirs,
            flat: &current,
            staged,
            first,
        },
        &state.device,
        &mut clock,
        now,
        &mut notices,
    );
    let mut resolved = Vec::new();
    for choice in &state.choices {
        if choice.held && field_value(&effective, &choice.record, &choice.field) != &choice.local {
            continue;
        }
        if let Some(selected) = choice.apply(&mut doc, &mut clock, now) {
            effective
                .entry(choice.record.clone())
                .or_default()
                .insert(choice.field.clone(), selected.clone());
            resolved.push(choice.id());
            edited = true;
        }
    }
    let (saved, held) =
        apply_merged_settings(state, &registry, doc, &effective, local, &mut notices)?;
    Ok((
        MergedDocument {
            held,
            saved,
            clashes,
            edited,
            clock,
            notices,
        },
        resolved,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stamp::Clock;

    #[test]
    fn legacy_typography_syncs_without_a_warning_and_zoom_stays_local() {
        let state = State::new().unwrap();
        let mut clock = Clock::new("peer".into());
        let mut theirs = Doc::default();
        for (id, value) in [
            ("appearance.uiSize", json!("small")),
            ("terminal.lineHeight", json!("1.75")),
            ("appearance.zoom", json!(150)),
        ] {
            theirs
                .records
                .entry("setting:app".into())
                .or_default()
                .fields
                .insert(
                    id.into(),
                    Cell {
                        at: clock.tick(1),
                        value,
                    },
                );
        }
        let mut local = SettingsDoc::default();
        let (merged, _) = merge(&state, &theirs, None, false, &mut local, 2).unwrap();
        assert_eq!(merged.notices, Vec::<String>::new());
        assert_eq!(
            local.app["appearance.uiSize"],
            Setting::Text("small".into())
        );
        assert_eq!(
            local.app["terminal.lineHeight"],
            Setting::Text("1.75".into())
        );
        assert!(!local.app.contains_key("appearance.zoom"));
    }

    #[test]
    fn a_legacy_held_queue_drains_before_new_reviews_are_listed() {
        let mut state = State::new().unwrap();
        let mut clock = Clock::new("peer".into());
        let field = "terminal.clipboard";
        for n in 0..=super::super::MAX_CLASHES {
            let record = format!("setting:host/host-{n:03}");
            let cell = Cell {
                at: clock.tick(1),
                value: json!("both"),
            };
            state
                .choices
                .push(held_choice(SyncPolicy::Held, &record, field, &Value::Null, &cell).unwrap());
            state
                .settings
                .doc
                .records
                .entry(record)
                .or_default()
                .fields
                .insert(field.into(), cell);
        }
        let mut theirs = Doc::default();
        theirs
            .records
            .entry("setting:app".into())
            .or_default()
            .fields
            .insert(
                field.into(),
                Cell {
                    at: clock.tick(1),
                    value: json!("write"),
                },
            );
        let mut local = SettingsDoc::default();
        let (initial, _) = merge(&state, &theirs, None, false, &mut local, 2).unwrap();
        assert_eq!(initial.held.len(), state.choices.len());
        assert!(initial.saved.deferred["setting:app"][field].is_null());
        state.settings = initial.saved;
        state.choices[0].use_remote = Some(true);
        let (one, _) = merge(&state, &theirs, None, false, &mut local, 3).unwrap();
        assert_eq!(one.held.len(), super::super::MAX_CLASHES);
        assert!(one.saved.deferred["setting:app"][field].is_null());
        state.settings = one.saved;
        state.choices = one.held;
        state.choices[0].use_remote = Some(true);
        let (two, _) = merge(&state, &theirs, None, false, &mut local, 4).unwrap();
        assert_eq!(two.held.len(), super::super::MAX_CLASHES);
        assert!(two.saved.deferred.is_empty());
        assert!(two.held.iter().any(|c| c.record == "setting:app"));
        assert!(!local.app.contains_key(field));
    }

    #[test]
    fn held_changes_compare_the_candidate_with_the_local_effective_value() {
        let mut clock = Clock::new("test-device".into());
        let saved = json!("earlier");
        for value in [json!("later"), Value::Null] {
            let candidate = Cell {
                at: clock.tick(1),
                value,
            };
            let review = |policy, effective| {
                held_choice(
                    policy,
                    "setting:app",
                    "fixture.value",
                    effective,
                    &candidate,
                )
            };
            let held = review(SyncPolicy::Held, &saved).unwrap();
            assert_eq!(held.local, saved);
            assert_eq!(held.remote, candidate.value);
            assert_eq!(held.use_remote, None);
            assert!(review(SyncPolicy::Held, &candidate.value).is_none());
            assert!(review(SyncPolicy::Shared, &saved).is_none());
        }
    }

    #[test]
    fn agent_mode_setting_keys_are_local_only_and_stripped_from_incoming_docs() {
        use tauminus_domain::{HostRef, agent_launch::AgentMode};

        let registry = Registry::builtin();
        let host_id = HostId::parse("prod-1").unwrap();
        let local_key = AgentMode::host_setting_key(&HostRef::Local);
        let saved_key = AgentMode::host_setting_key(&HostRef::Saved(host_id.clone()));

        assert_eq!(policy(&registry, &local_key), SyncPolicy::Local);
        assert_eq!(policy(&registry, &saved_key), SyncPolicy::Local);

        // Local-only agent mode keys are excluded from outgoing flat settings.
        let mut local_doc = SettingsDoc::default();
        local_doc
            .app
            .insert("appearance.theme".into(), Setting::Text("dark".into()));
        local_doc
            .app
            .insert(local_key.clone(), Setting::Text("full-access".into()));
        local_doc
            .app
            .insert(saved_key.clone(), Setting::Text("full-access".into()));
        local_doc
            .hosts
            .entry(host_id.clone())
            .or_default()
            .insert(saved_key.clone(), Setting::Text("full-access".into()));

        let outgoing = flat(&local_doc, &registry);
        assert!(outgoing["setting:app"].contains_key("appearance.theme"));
        assert!(!outgoing["setting:app"].contains_key(&local_key));
        assert!(!outgoing["setting:app"].contains_key(&saved_key));
        assert!(!outgoing.contains_key("setting:host/prod-1"));

        // Incoming sync documents containing agent mode keys are stripped.
        let mut clock = Clock::new("peer".into());
        let mut incoming = Doc::default();
        let app_fields = &mut incoming
            .records
            .entry("setting:app".into())
            .or_default()
            .fields;
        app_fields.insert(
            "appearance.theme".into(),
            Cell {
                at: clock.tick(1),
                value: json!("light"),
            },
        );
        app_fields.insert(
            local_key.clone(),
            Cell {
                at: clock.tick(1),
                value: json!("full-access"),
            },
        );
        app_fields.insert(
            saved_key.clone(),
            Cell {
                at: clock.tick(1),
                value: json!("full-access"),
            },
        );
        incoming
            .records
            .entry("setting:host/prod-1".into())
            .or_default()
            .fields
            .insert(
                saved_key.clone(),
                Cell {
                    at: clock.tick(1),
                    value: json!("full-access"),
                },
            );

        assert!(!filter_incoming(&mut incoming));
        assert!(
            incoming.records["setting:app"]
                .fields
                .contains_key("appearance.theme")
        );
        assert!(
            !incoming.records["setting:app"]
                .fields
                .contains_key(&local_key)
        );
        assert!(
            !incoming.records["setting:app"]
                .fields
                .contains_key(&saved_key)
        );
        assert!(
            !incoming.records["setting:host/prod-1"]
                .fields
                .contains_key(&saved_key)
        );
    }
}
