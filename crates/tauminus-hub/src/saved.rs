// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Local, data-only team items. Only the selected fields cross the sealing boundary.
//! The caller handles encryption, any separate credential grant and all file I/O.

use std::fmt;

use serde::de::{DeserializeOwned, MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use tauminus_domain::{Label, Snippet, SnippetId, settings::MAX_FILE_BYTES};
use zeroize::{Zeroize, Zeroizing};

mod host;
mod setting;

#[cfg(test)]
mod tests;

/// The desktop store's document cap. Settings and snippets have smaller limits.
pub const MAX_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
// A 64 KiB snippet may double in size when JSON escapes its text.
const MAX_ITEM_BYTES: usize = 256 * 1024;
const VERSION: u8 = 1;

/// Sender's explicit selection. Snippet export already selects exactly one snippet.
#[derive(Clone, Copy, Debug)]
pub enum Selection<'a> {
    /// An SSH host id in `tauminus-host-inventory.json`.
    Host(&'a str),
    /// A registered shared App boolean, integer or choice in `settings.json`.
    Setting(&'a str),
    /// `tauminus-snippet.json` exported with command text and defaults enabled.
    Snippet,
}

/// The recipient chooses which format to accept before opening a saved item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Host,
    Setting,
    Snippet,
}

/// Never include a field, a parser diagnostic or document contents in an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedError(&'static str);

impl fmt::Display for SavedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for SavedError {}

const INVALID: SavedError = SavedError("invalid saved item or unsupported version");

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    version: u8,
    item: Item,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Item {
    Host(#[serde(deserialize_with = "object")] host::SshHost),
    Setting(#[serde(deserialize_with = "object")] setting::AppSetting),
    Snippet(#[serde(deserialize_with = "object")] SnippetInput),
}

impl Item {
    fn validate(&self) -> Result<(), SavedError> {
        match self {
            Self::Host(host) => host.validate(),
            Self::Setting(setting) => setting.validate(),
            Self::Snippet(snippet) => snippet.validate(),
        }
    }
}

/// Select from a desktop inventory, App `settings.json` or opted-in snippet export.
/// Pass the returned plaintext directly to the client for sealing as data.
pub fn encode(selection: Selection<'_>, document: &[u8]) -> Result<Zeroizing<Vec<u8>>, SavedError> {
    let item = match selection {
        Selection::Host(id) => Item::Host(host::select(id, document)?),
        Selection::Setting(id) => Item::Setting(setting::select(id, document)?),
        Selection::Snippet => {
            let export: SnippetExport = read(document, MAX_FILE_BYTES).map_err(|_| {
                SavedError(
                    "expected a snippet export with Include command text and defaults enabled",
                )
            })?;
            if export.version != VERSION {
                return Err(INVALID);
            }
            Item::Snippet(export.snippet.0)
        }
    };
    item.validate()?;
    json(&Payload {
        version: VERSION,
        item,
    })
}

/// Validate opened data again. Return one CSV row with its header, a stand-alone
/// `settings.json`, or the desktop's new-snippet input. Review before importing.
/// Nothing is installed, overwritten, filled in or run.
pub fn decode(expected: Kind, plain: &[u8]) -> Result<Zeroizing<Vec<u8>>, SavedError> {
    let payload: Payload = read(plain, MAX_ITEM_BYTES)?;
    if payload.version != VERSION {
        return Err(INVALID);
    }
    payload.item.validate()?;
    match (expected, payload.item) {
        (Kind::Host, Item::Host(host)) => Ok(Zeroizing::new(host.csv())),
        (Kind::Setting, Item::Setting(setting)) => setting.document(),
        (Kind::Snippet, Item::Snippet(snippet)) => json(&snippet),
        _ => Err(SavedError("unexpected saved item kind")),
    }
}

fn json(value: &impl Serialize) -> Result<Zeroizing<Vec<u8>>, SavedError> {
    serde_json::to_vec(value)
        .map(Zeroizing::new)
        .map_err(|_| INVALID)
}

fn read<T: DeserializeOwned>(bytes: &[u8], limit: usize) -> Result<T, SavedError> {
    if bytes.len() > limit {
        return Err(SavedError("saved document exceeds its size limit"));
    }
    serde_json::from_slice::<Object<T>>(bytes)
        .map(|v| v.0)
        .map_err(|_| INVALID)
}

// Serde also accepts positional arrays for a struct. Require named JSON fields.
#[derive(Deserialize)]
#[serde(transparent, bound(deserialize = "T: Deserialize<'de>"))]
struct Object<T>(#[serde(deserialize_with = "object")] T);

fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<T, D::Error> {
    struct Fields<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object")
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
            T::deserialize(MapAccessDeserializer::new(map))
        }
    }
    input.deserialize_map(Fields(std::marker::PhantomData))
}

fn label(text: &str) -> Result<Label, SavedError> {
    if text.trim() != text {
        return Err(INVALID);
    }
    Label::parse(text).map_err(|_| INVALID)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnippetExport {
    version: u8,
    snippet: Object<SnippetInput>,
}

// No id: the desktop assigns a fresh one when the recipient saves this draft.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SnippetInput {
    name: String,
    #[serde(deserialize_with = "Option::deserialize")]
    folder: Option<String>,
    body: String,
}

impl SnippetInput {
    fn validate(&self) -> Result<(), SavedError> {
        Snippet::new(
            SnippetId::parse("draft").map_err(|_| INVALID)?,
            label(&self.name)?,
            self.folder.as_deref().map(label).transpose()?,
            self.body.clone(),
        )
        .map(|_| ())
        .map_err(|_| SavedError("invalid snippet command or placeholders"))
    }
}

impl Drop for SnippetInput {
    fn drop(&mut self) {
        self.body.zeroize();
    }
}
