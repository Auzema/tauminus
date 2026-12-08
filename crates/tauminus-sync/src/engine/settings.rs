// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Each setting id is one independently stamped field. A reset is a null cell;
//! empty app/host records stay reusable, including after resetting their last override.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use tauminus_domain::{
    HostId,
    settings::{Registry, SettingsDoc, SyncPolicy, Value as Setting},
};

use super::{
    Doc, Flat, JoinInput, State, choices::Choice, documents::MergedDocument, interchange, join_docs,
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

fn saved_value(doc: &SettingsDoc, choice: &Choice) -> Option<Value> {
    let values = match scope_host(&choice.record).ok()? {
        Some(host) => doc.hosts.get(&host),
        None => Some(&doc.app),
    };
    Some(
        values
            .and_then(|r| r.get(&choice.field))
            .map_or(Value::Null, wire),
    )
}

pub(super) fn held_values_match(doc: &SettingsDoc, choices: &[Choice]) -> bool {
    choices
        .iter()
        .filter(|c| c.held)
        .all(|choice| saved_value(doc, choice).as_ref() == Some(&choice.local))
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
    })
}

pub(super) fn merge(
    state: &State,
    theirs: &Doc,
    staged: Option<&Doc>,
    first: bool,
    local: &mut SettingsDoc,
    now: u64,
) -> Result<(MergedDocument, Vec<String>), String> {
    let registry = Registry::builtin();
    let mut effective = flat(local, &registry);
    let mut pending = Vec::new();
    for choice in state.choices.iter().filter(|c| c.held) {
        let current =
            choice.current(&state.settings) || staged.is_some_and(|doc| choice.current(doc));
        if current {
            pending.push(choice);
        }
        // A saved copy of a pending candidate still needs its local review.
        if (current || choice.use_remote != Some(true))
            && saved_value(local, choice).as_ref() == Some(&choice.remote)
        {
            effective
                .entry(choice.record.clone())
                .or_default()
                .insert(choice.field.clone(), choice.local.clone());
        }
    }
    let mut current = effective.clone();
    for key in state
        .settings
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
    for choice in pending {
        if field_value(&effective, &choice.record, &choice.field) == &choice.local {
            current
                .entry(choice.record.clone())
                .or_default()
                .insert(choice.field.clone(), choice.remote.clone());
        }
    }
    let mut clock = state.clock.clone();
    let mut notices = Vec::new();
    let (mut doc, clashes, mut edited) = join_docs(
        JoinInput {
            ancestor: None,
            base: &state.settings,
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
    // Older headers can hold more reviews. Allow them to drain without adding to the backlog.
    let review_limit = super::MAX_CLASHES.max(state.choices.iter().filter(|c| c.held).count());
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
            .retain(|id, _| policy(&registry, id) != SyncPolicy::Local);
        for (field, cell) in &record.fields {
            if !tauminus_domain::settings::valid_id(field) {
                return Err("invalid setting id".into());
            }
            if !cell.value.is_null() {
                let decoded = setting(&cell.value)?;
                if let Some(def) = registry.get(field)
                    && def.kind.check(field, &decoded).is_err()
                {
                    notices.push(format!(
                        "the synced value for {field} cannot be applied on this device"
                    ));
                }
                values.insert(field.clone(), decoded);
            }
            let old = field_value(&effective, key, field);
            if let Some(choice) = held_choice(policy(&registry, field), key, field, old, cell) {
                if held.len() == review_limit {
                    return Err(format!(
                        "more than {review_limit} held settings need review; reduce the outstanding changes and sync again"
                    ));
                }
                held.push(choice);
                previous.push((host.clone(), field.clone(), old));
            }
        }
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
    // Keep device-specific per-host values on this device through every rewrite.
    let local_values = |record: &BTreeMap<String, Setting>| {
        record
            .iter()
            .filter(|(id, _)| policy(&registry, id) == SyncPolicy::Local)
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
    interchange::settings_to_json(&next)?;
    *local = next;
    Ok((
        MergedDocument {
            doc,
            edited,
            clock,
            clashes,
            notices,
            held,
        },
        resolved,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stamp::Clock;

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
}
