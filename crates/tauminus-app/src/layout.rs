// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The device layout in `state.db` (ADR 0042): the open branches of the
//! sidebar tree, the sidebar's form and width, and the Inspector's width.
//! Every part lives in the same text, and a save of one part keeps the
//! others as they were. Pane ratio overrides are indexed by tab and split.
//!
//! A layout that is missing or cannot be read gives the default tree: hosts
//! open, tab lists closed, and no saved sidebar or Inspector. Losing which
//! branches were open or how wide a panel was closes no tab or session, so
//! a load never fails over it.
//!
//! Complexity: a load or save is one keyed read and at most one keyed write,
//! O(log n) in the layout rows, plus O(b) to encode or decode b <= 64 KiB.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use tauminus_domain::inspector::Inspector;
use tauminus_domain::sidebar::Sidebar;
use tauminus_domain::tree::OpenBranches;
use tokio::sync::Mutex;

use crate::state::{DeviceClass, StateError, StateStore};

/// Sizes indexed by the signature of each split in a tab.
pub type SplitSizes = std::collections::BTreeMap<String, Vec<f64>>;
/// Per-tab split overrides for one device class.
pub type PaneRatios = std::collections::BTreeMap<String, SplitSizes>;

fn decode_ratios(value: Option<&serde_json::Value>) -> PaneRatios {
    let mut result = PaneRatios::new();
    let Some(tabs) = value.and_then(serde_json::Value::as_object) else {
        return result;
    };
    for (tab, entries) in tabs {
        let Some(entries) = entries.as_object() else {
            continue;
        };
        let records: SplitSizes = entries
            .iter()
            .filter_map(|(key, raw)| {
                let sizes = serde_json::from_value::<Vec<f64>>(raw.clone()).ok()?;
                ((2..=16).contains(&sizes.len())
                    && sizes.iter().all(|size| *size > 0.0 && *size <= 100.0)
                    && (sizes.iter().sum::<f64>() - 100.0).abs() < 0.001)
                    .then(|| (key.to_owned(), sizes))
            })
            .collect();
        if !records.is_empty() {
            result.insert(tab.clone(), records);
        }
    }
    result
}

/// Reads the parts of a layout's text and writes each back in.
pub trait LayoutCodec: Send + Sync + 'static {
    /// # Errors
    /// Text that does not hold a layout, with a reason fit to log.
    fn open_branches(&self, layout: &str) -> Result<OpenBranches, String>;
    /// The layout with its open branches replaced. `layout` is the text
    /// stored before, if any; the parts it holds besides the tree are kept.
    ///
    /// # Errors
    /// The new text would not fit in a layout.
    fn with_open_branches(
        &self,
        layout: Option<&str>,
        branches: &OpenBranches,
    ) -> Result<String, String>;
    /// The saved sidebar, `None` when the layout holds none.
    ///
    /// # Errors
    /// Text that does not hold a layout, or a sidebar that cannot be read.
    fn sidebar(&self, layout: &str) -> Result<Option<Sidebar>, String>;
    /// The layout with its sidebar replaced; the other parts are kept.
    ///
    /// # Errors
    /// The new text would not fit in a layout.
    fn with_sidebar(&self, layout: Option<&str>, sidebar: &Sidebar) -> Result<String, String>;
    /// The saved Inspector, `None` when the layout holds none.
    ///
    /// # Errors
    /// Text that does not hold a layout, or an Inspector that cannot be read.
    fn inspector(&self, layout: &str) -> Result<Option<Inspector>, String>;
    /// The layout with its Inspector replaced; the other parts are kept.
    ///
    /// # Errors
    /// The new text would not fit in a layout.
    fn with_inspector(&self, layout: Option<&str>, inspector: &Inspector)
    -> Result<String, String>;
}

/// Why a layout could not be saved.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LayoutError {
    #[error(transparent)]
    State(#[from] StateError),
    #[error("the layout could not be written: {0}")]
    Encode(String),
}

/// The device layout of one device.
pub struct DeviceLayouts {
    state: Arc<dyn StateStore>,
    codec: Arc<dyn LayoutCodec>,
    // A save reads the layout, changes one part and writes it back; the
    // lock keeps two saves from losing each other's part.
    write: Mutex<()>,
}

impl std::fmt::Debug for DeviceLayouts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceLayouts").finish_non_exhaustive()
    }
}

impl DeviceLayouts {
    #[must_use]
    pub fn new(state: Arc<dyn StateStore>, codec: Arc<dyn LayoutCodec>) -> Self {
        Self {
            state,
            codec,
            write: Mutex::new(()),
        }
    }

    /// The open branches saved for `class`, or the default.
    ///
    /// # Errors
    /// `state.db` could not be read.
    pub async fn open_branches(&self, class: DeviceClass) -> Result<OpenBranches, StateError> {
        let Some(text) = self.state.layout(class).await? else {
            return Ok(OpenBranches::default());
        };
        Ok(self.codec.open_branches(&text).unwrap_or_else(|why| {
            tracing::warn!(class = class.as_str(), %why, "the saved tree could not be read");
            OpenBranches::default()
        }))
    }

    /// Saves the open branches for `class` and keeps the rest of its layout.
    ///
    /// # Errors
    /// `state.db` could not be read or written, or the layout is too large.
    pub async fn save_open_branches(
        &self,
        class: DeviceClass,
        branches: &OpenBranches,
    ) -> Result<(), LayoutError> {
        self.save(class, |before| {
            self.codec.with_open_branches(before, branches)
        })
        .await
    }

    /// The sidebar saved for `class`, `None` when none was saved or the
    /// saved one cannot be read.
    ///
    /// # Errors
    /// `state.db` could not be read.
    pub async fn sidebar(&self, class: DeviceClass) -> Result<Option<Sidebar>, StateError> {
        let Some(text) = self.state.layout(class).await? else {
            return Ok(None);
        };
        Ok(self.codec.sidebar(&text).unwrap_or_else(|why| {
            tracing::warn!(class = class.as_str(), %why, "the saved sidebar could not be read");
            None
        }))
    }

    /// Saves the sidebar for `class` and keeps the rest of its layout.
    ///
    /// # Errors
    /// `state.db` could not be read or written, or the layout is too large.
    pub async fn save_sidebar(
        &self,
        class: DeviceClass,
        sidebar: &Sidebar,
    ) -> Result<(), LayoutError> {
        self.save(class, |before| self.codec.with_sidebar(before, sidebar))
            .await
    }

    /// The Inspector saved for `class`, `None` when none was saved or the
    /// saved one cannot be read.
    ///
    /// # Errors
    /// `state.db` could not be read.
    pub async fn inspector(&self, class: DeviceClass) -> Result<Option<Inspector>, StateError> {
        let Some(text) = self.state.layout(class).await? else {
            return Ok(None);
        };
        Ok(self.codec.inspector(&text).unwrap_or_else(|why| {
            tracing::warn!(class = class.as_str(), %why, "the saved Inspector could not be read");
            None
        }))
    }

    /// Saves the Inspector for `class` and keeps the rest of its layout.
    ///
    /// # Errors
    /// `state.db` could not be read or written, or the layout is too large.
    pub async fn save_inspector(
        &self,
        class: DeviceClass,
        inspector: &Inspector,
    ) -> Result<(), LayoutError> {
        self.save(class, |before| self.codec.with_inspector(before, inspector))
            .await
    }

    /// Loads only split sizes. Missing or malformed overrides fall back to workspace sizes.
    pub async fn pane_ratios(&self, class: DeviceClass) -> Result<PaneRatios, StateError> {
        let layout = self.state.layout(class).await?;
        let records = layout
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        Ok(decode_ratios(
            records.as_ref().and_then(|value| value.get("paneRatios")),
        ))
    }

    /// Writes one tab, preserving other tabs and other layout fields under the layout write lock.
    pub async fn save_pane_ratios(
        &self,
        class: DeviceClass,
        tab: &str,
        ratios: &SplitSizes,
    ) -> Result<(), LayoutError> {
        self.save(class, |before| {
            let mut object: serde_json::Map<String, serde_json::Value> = before
                .and_then(|v| serde_json::from_str(v).ok())
                .unwrap_or_default();
            let mut tabs = decode_ratios(object.get("paneRatios"));
            if ratios.is_empty() {
                tabs.remove(tab);
            } else {
                tabs.insert(tab.to_owned(), ratios.clone());
            }
            object.insert(
                "paneRatios".into(),
                serde_json::to_value(tabs).map_err(|e| e.to_string())?,
            );
            let text = serde_json::to_string(&object).map_err(|e| e.to_string())?;
            if text.len() > crate::state::MAX_LAYOUT_BYTES {
                return Err("device layout exceeds its size limit".to_owned());
            }
            Ok(text)
        })
        .await
    }

    /// Reads the layout of `class`, replaces one part with `encode` and
    /// writes it back. The lock keeps two saves from losing each other's part.
    async fn save(
        &self,
        class: DeviceClass,
        encode: impl FnOnce(Option<&str>) -> Result<String, String>,
    ) -> Result<(), LayoutError> {
        let _write = self.write.lock().await;
        let before = self.state.layout(class).await?;
        let text = encode(before.as_deref()).map_err(LayoutError::Encode)?;
        self.state.put_layout(class, text).await?;
        Ok(())
    }
}
