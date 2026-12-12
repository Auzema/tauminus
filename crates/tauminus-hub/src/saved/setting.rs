// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Select one shared App value. A host override or an opaque, held or local
//! setting in the same file must never become part of the item.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value as Json;
use tauminus_domain::HostId;
use tauminus_domain::settings::{
    self, MAX_FILE_BYTES, MAX_VALUE_BYTES, MAX_VALUES_PER_RECORD, Registry, SyncPolicy, Value,
};
use zeroize::Zeroizing;

use super::{INVALID, SavedError, VERSION, json, read};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    app: Record,
    #[serde(default, deserialize_with = "unique")]
    hosts: BTreeMap<String, Record>,
}

#[derive(Deserialize)]
#[serde(transparent)]
struct Record(#[serde(deserialize_with = "unique")] BTreeMap<String, Json>);

impl Record {
    fn valid(&self) -> bool {
        self.0.len() <= MAX_VALUES_PER_RECORD
            && self.0.iter().all(|(id, value)| {
                settings::valid_id(id)
                    && match value {
                        Json::String(text) => text.len() <= MAX_VALUE_BYTES,
                        _ => value.to_string().len() <= MAX_VALUE_BYTES,
                    }
            })
    }
}

// Match the desktop store: duplicate ids are ambiguous, including escaped spellings.
fn unique<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<BTreeMap<String, T>, D::Error> {
    struct Entries<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Entries<T> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("unique settings keys")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut out = BTreeMap::new();
            while let Some((key, value)) = map.next_entry()? {
                if out.insert(key, value).is_some() {
                    return Err(serde::de::Error::custom("duplicate settings key"));
                }
            }
            Ok(out)
        }
    }
    input.deserialize_map(Entries(std::marker::PhantomData))
}

pub(super) fn select(id: &str, bytes: &[u8]) -> Result<AppSetting, SavedError> {
    let mut doc: Document = read(bytes, MAX_FILE_BYTES)?;
    if doc.version != VERSION
        || !doc.app.valid()
        || doc
            .hosts
            .iter()
            .any(|(id, record)| HostId::parse(id).is_err() || !record.valid())
    {
        return Err(INVALID);
    }
    let value = doc
        .app
        .0
        .remove(id)
        .ok_or(SavedError("setting absent from App settings"))?;
    Ok(AppSetting {
        id: id.to_owned(),
        value: serde_json::from_value(value).map_err(|_| INVALID)?,
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AppSetting {
    id: String,
    value: Scalar,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Scalar {
    Bool(bool),
    Int(i64),
    Choice(String),
}

impl AppSetting {
    pub(super) fn validate(&self) -> Result<(), SavedError> {
        let registry = Registry::builtin();
        let def = registry
            .get(&self.id)
            .filter(|def| {
                !def.device
                    && def.sync == SyncPolicy::Shared
                    && matches!(
                        def.kind,
                        settings::Kind::Bool
                            | settings::Kind::Int { .. }
                            | settings::Kind::Choice(_)
                    )
            })
            .ok_or(SavedError(
                "select a shared boolean, integer or choice setting",
            ))?;
        let value = match &self.value {
            Scalar::Bool(v) => Value::Bool(*v),
            Scalar::Int(v) => Value::Int(*v),
            Scalar::Choice(v) => Value::Text(v.clone()),
        };
        def.kind
            .check(def.id, &value)
            .map_err(|_| SavedError("invalid value for this setting"))
    }

    pub(super) fn document(&self) -> Result<Zeroizing<Vec<u8>>, SavedError> {
        json(&serde_json::json!({
            "version": VERSION,
            "app": { (self.id.as_str()): self.value },
            "hosts": {}
        }))
    }
}
