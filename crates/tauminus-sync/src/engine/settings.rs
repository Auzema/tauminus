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
    Doc, Flat, JoinInput, State,
    choices::{self, Choice},
    documents::MergedDocument,
    interchange, join_docs,
};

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

pub(super) fn merge(
    state: &State,
    theirs: &Doc,
    staged: Option<&Doc>,
    first: bool,
    local: &mut SettingsDoc,
    now: u64,
) -> Result<MergedDocument, String> {
    let registry = Registry::builtin();
    let disk = flat(local, &registry);
    let mut current = disk.clone();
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
    // A held field intentionally differs on disk from its accepted wire base.
    for choice in state.choices.iter().filter(|c| c.held) {
        let value = disk
            .get(&choice.record)
            .and_then(|r| r.get(&choice.field))
            .unwrap_or(&Value::Null);
        if value == &choice.local && choice.current(&state.settings) {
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
    edited |= choices::apply(&state.choices, &mut doc, &mut clock, now);
    let mut next = SettingsDoc::default();
    let mut held = Vec::new();
    let mut previous = Vec::new();
    for (key, record) in &mut doc.records {
        let host = if key == "setting:app" {
            None
        } else {
            let id = key
                .strip_prefix("setting:host/")
                .ok_or("invalid setting record")?;
            Some(HostId::parse(id).map_err(|e| e.to_string())?)
        };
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
            let old = disk
                .get(key)
                .and_then(|r| r.get(field))
                .unwrap_or(&Value::Null);
            if policy(&registry, field) == SyncPolicy::Held
                && cell.at.device != state.device
                && *old != cell.value
            {
                held.push(Choice {
                    record: key.clone(),
                    field: field.clone(),
                    at: cell.at.clone(),
                    local: old.clone(),
                    remote: cell.value.clone(),
                    device: cell.at.device.clone(),
                    held: true,
                    use_remote: None,
                });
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
    Ok(MergedDocument {
        doc,
        edited,
        clock,
        clashes,
        notices,
        held,
    })
}
