// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `settings.json` format, version 1 (ADR 0042), and its store.
//!
//! ```json
//! { "version": 1,
//!   "app":   { "appearance.theme": "dark" },
//!   "hosts": { "<host id>": { "terminal.bell": true } } }
//! ```
//!
//! Structure is strict: an unknown top-level field, a missing version or a
//! host id that is not an id is an error, as in `hosts.json`. Setting ids are
//! open: an id this build does not define is kept with its value and written
//! back, so an older device never erases a newer one's setting. A value that
//! is a boolean, an integer or a string is read as such; any other JSON value
//! (null, a float, an array, an object) is carried as its JSON text and
//! written back as the same JSON value. Object keys of such a value come back
//! in sorted order.
//!
//! A file at another version, or one that does not parse, is refused in
//! place: [`JsonSettingsStore`] reports it from `load` and from every later
//! `save`, and writes nothing.
//!
//! Caps (ADR 0030): 1 MiB per file, 512 values per record, 128-byte ids,
//! 16 KiB per value. Reading or writing costs O(v) in the values.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde::de::{Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize, ser::Error as _};
use serde_json::value::RawValue;
use tauminus_app::ports::{BoxFuture, StoreError};
use tauminus_app::settings::SettingsStore;
use tauminus_domain::HostId;
use tauminus_domain::settings::{MAX_FILE_BYTES, SettingsDoc, Value};

use crate::JsonFile;

pub(crate) const VERSION: u32 = 1;

/// Only the version, read first so a newer file is named as such even when
/// it has fields this build does not know.
#[derive(Deserialize)]
struct Head {
    version: u32,
}

/// A map that refuses a key it has already read, as a struct refuses a
/// repeated field: the value that would win must not depend on the order.
struct Unique<V>(BTreeMap<String, V>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Unique<V> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Walk<V>(std::marker::PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for Walk<V> {
            type Value = Unique<V>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some((k, v)) = map.next_entry::<String, V>()? {
                    if out.contains_key(&k) {
                        return Err(serde::de::Error::custom(format!("duplicate key `{k}`")));
                    }
                    out.insert(k, v);
                }
                Ok(Unique(out))
            }
        }
        d.deserialize_map(Walk(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileIn {
    #[serde(rename = "version")]
    _version: u32,
    #[serde(default = "empty")]
    app: Unique<Box<RawValue>>,
    #[serde(default = "empty")]
    hosts: Unique<Unique<Box<RawValue>>>,
}

fn empty<T>() -> Unique<T> {
    Unique(BTreeMap::new())
}

#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    app: BTreeMap<&'a str, Box<RawValue>>,
    hosts: BTreeMap<String, BTreeMap<&'a str, Box<RawValue>>>,
}

/// A JSON integer in canonical form that fits `i64` (no sign on zero).
fn canonical_int(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let plain = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'));
    if !plain || text == "-0" {
        return None;
    }
    text.parse().ok()
}

/// A boolean, an integer or a string is read as such; every other JSON text
/// (null, a float, an exponent, a number outside `i64`, an array, an object)
/// is kept as the exact text it had.
fn from_raw(raw: &RawValue) -> Value {
    let text = raw.get();
    match text {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    if let Some(i) = canonical_int(text) {
        return Value::Int(i);
    }
    if text.starts_with('"')
        && let Ok(s) = serde_json::from_str::<String>(text)
    {
        return Value::Text(s);
    }
    Value::Opaque(text.to_owned())
}

fn to_raw(v: &Value) -> Result<Box<RawValue>, serde_json::Error> {
    match v {
        Value::Bool(b) => RawValue::from_string(b.to_string()),
        Value::Int(i) => RawValue::from_string(i.to_string()),
        Value::Text(t) => serde_json::value::to_raw_value(t),
        Value::Opaque(t) => RawValue::from_string(t.clone()),
    }
}

fn record(r: BTreeMap<String, Box<RawValue>>) -> BTreeMap<String, Value> {
    r.into_iter().map(|(k, v)| (k, from_raw(&v))).collect()
}

fn record_out(
    r: &BTreeMap<String, Value>,
) -> Result<BTreeMap<&str, Box<RawValue>>, serde_json::Error> {
    r.iter()
        .map(|(k, v)| Ok((k.as_str(), to_raw(v)?)))
        .collect()
}

/// Compact, so what is written never exceeds what a reader accepted. O(v).
pub(crate) fn to_json(doc: &SettingsDoc) -> Result<Vec<u8>, serde_json::Error> {
    doc.check_limits().map_err(serde_json::Error::custom)?;
    let file = FileOut {
        version: VERSION,
        app: record_out(&doc.app)?,
        hosts: doc
            .hosts
            .iter()
            .map(|(h, r)| Ok((h.to_string(), record_out(r)?)))
            .collect::<Result<_, serde_json::Error>>()?,
    };
    let mut bytes = serde_json::to_vec(&file)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_FILE_BYTES {
        return Err(serde_json::Error::custom(format!(
            "the settings file would take {} bytes; the limit is {MAX_FILE_BYTES}",
            bytes.len()
        )));
    }
    Ok(bytes)
}

/// Checks the version, the structure and the caps. A document that could not
/// be saved again (its compact form is over the cap) is refused here, so a
/// file that loads can always be saved. O(v).
pub(crate) fn from_json(bytes: &[u8]) -> Result<SettingsDoc, String> {
    if bytes.len() > MAX_FILE_BYTES {
        return Err(format!(
            "it is {} bytes, over the limit of {MAX_FILE_BYTES}",
            bytes.len()
        ));
    }
    let head: Head = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    if head.version != VERSION {
        return Err(format!(
            "it is version {}, and this build reads version {VERSION}; update Tauminus",
            head.version
        ));
    }
    let file: FileIn = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let hosts = file
        .hosts
        .0
        .into_iter()
        .map(|(h, r)| {
            let id = HostId::parse(&h).map_err(|e| e.to_string())?;
            Ok((id, record(r.0)))
        })
        .collect::<Result<_, String>>()?;
    let doc = SettingsDoc {
        app: record(file.app.0),
        hosts,
    };
    doc.check_limits().map_err(|e| e.to_string())?;
    to_json(&doc).map_err(|e| format!("it cannot be saved again: {e}"))?;
    Ok(doc)
}

/// Settings kept in `path`, usually `settings.json` in the app's config
/// directory. The write is atomic and refused when the file changed since
/// this store last read it, as for `hosts.json`.
#[derive(Debug, Clone)]
pub struct JsonSettingsStore {
    file: JsonFile,
    /// Why the last load refused the file; saves refuse with it too.
    refused: Arc<Mutex<Option<String>>>,
}

impl JsonSettingsStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            file: JsonFile::new(path, "settings file").strict(),
            refused: Arc::default(),
        }
    }
}

impl SettingsStore for JsonSettingsStore {
    fn hold_writers(&self) -> BoxFuture<'_, Result<tauminus_app::ports::StoreLock, StoreError>> {
        Box::pin(self.file.hold_writers())
    }

    fn load(&self) -> BoxFuture<'_, Result<SettingsDoc, StoreError>> {
        Box::pin(async move {
            let loaded = self.file.load(SettingsDoc::default, from_json).await;
            *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = match &loaded {
                Err(StoreError::Corrupt(why)) => Some(why.clone()),
                _ => None,
            };
            loaded
        })
    }

    fn save<'a>(&'a self, doc: &'a SettingsDoc) -> BoxFuture<'a, Result<(), StoreError>> {
        let bytes = to_json(doc);
        Box::pin(async move {
            let refused = self
                .refused
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(why) = refused {
                return Err(StoreError::Corrupt(why));
            }
            self.file.save(bytes).await
        })
    }
}

#[cfg(test)]
mod tests;
