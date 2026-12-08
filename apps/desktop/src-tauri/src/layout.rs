// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The device layout over IPC (ADR 0042): which branches of the sidebar
//! tree are open, the sidebar's form and width, and the Inspector's width.
//! Only the desktop class exists until a phone build ships.

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::layout::{DeviceLayouts, LayoutError};
use tauminus_app::state::DeviceClass;
use tauminus_domain::inspector::Inspector;
use tauminus_domain::sidebar::{Sidebar, SidebarForm};
use tauminus_domain::tree::{OpenBranches, TreeNode};
use tauminus_domain::{HostId, HostRef, ProjectId};
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};
use crate::projects::invalid;

/// The device layouts, or why `state.db` could not be opened.
pub(crate) enum LayoutsState {
    Ready(DeviceLayouts),
    Unavailable(String),
}

impl LayoutsState {
    fn layouts(&self) -> Result<&DeviceLayouts, CommandError> {
        match self {
            Self::Ready(layouts) => Ok(layouts),
            Self::Unavailable(reason) => {
                Err(CommandError::new(ErrorCode::StoreFailed, reason.clone()))
            }
        }
    }
}

/// A branch of the sidebar tree. A host with no id is This computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum TreeNodeSpec {
    Host { id: Option<String> },
    Project { id: String },
}

/// Which branches are open: hosts follow `hostsOpen` and tab lists follow
/// `projectsOpen`, except the nodes in `flipped`, which take the opposite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenBranchesSpec {
    hosts_open: bool,
    projects_open: bool,
    flipped: Vec<TreeNodeSpec>,
}

fn spec_of(branches: &OpenBranches) -> OpenBranchesSpec {
    OpenBranchesSpec {
        hosts_open: branches.hosts_open(),
        projects_open: branches.projects_open(),
        flipped: branches
            .flipped()
            .iter()
            .map(|node| match node {
                TreeNode::Host(HostRef::Local) => TreeNodeSpec::Host { id: None },
                TreeNode::Host(HostRef::Saved(id)) => TreeNodeSpec::Host {
                    id: Some(id.to_string()),
                },
                TreeNode::Project(id) => TreeNodeSpec::Project { id: id.to_string() },
            })
            .collect(),
    }
}

fn branches_of(spec: OpenBranchesSpec) -> Result<OpenBranches, CommandError> {
    let flipped = spec
        .flipped
        .into_iter()
        .map(|node| {
            Ok(match node {
                TreeNodeSpec::Host { id: None } => TreeNode::Host(HostRef::Local),
                TreeNodeSpec::Host { id: Some(id) } => {
                    TreeNode::Host(HostRef::Saved(HostId::parse(&id).map_err(invalid)?))
                }
                TreeNodeSpec::Project { id } => {
                    TreeNode::Project(ProjectId::parse(&id).map_err(invalid)?)
                }
            })
        })
        .collect::<Result<Vec<_>, CommandError>>()?;
    OpenBranches::new(spec.hosts_open, spec.projects_open, flipped).map_err(invalid)
}

impl From<LayoutError> for CommandError {
    fn from(error: LayoutError) -> Self {
        CommandError::new(ErrorCode::StoreFailed, error.to_string())
    }
}

/// The open branches of the sidebar tree on this device. Hosts open and
/// tab lists closed when nothing was saved or the save cannot be read.
#[tauri::command]
#[specta::specta]
pub(crate) async fn layout_open_branches(
    state: State<'_, LayoutsState>,
    device: Option<PaneLayoutClass>,
) -> Result<OpenBranchesSpec, CommandError> {
    let branches = state
        .layouts()?
        .open_branches(device.unwrap_or(PaneLayoutClass::Desktop).into())
        .await
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))?;
    Ok(spec_of(&branches))
}

/// Saves the open branches of the sidebar tree on this device. At most 512
/// nodes in `flipped`, none twice.
#[tauri::command]
#[specta::specta]
pub(crate) async fn layout_save_open_branches(
    state: State<'_, LayoutsState>,
    branches: OpenBranchesSpec,
    device: Option<PaneLayoutClass>,
) -> Result<(), CommandError> {
    let branches = branches_of(branches)?;
    state
        .layouts()?
        .save_open_branches(device.unwrap_or(PaneLayoutClass::Desktop).into(), &branches)
        .await?;
    Ok(())
}

/// The sidebar's form: the full tree or the icon rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SidebarFormSpec {
    Tree,
    Rail,
}

/// The sidebar of this device. `width` is the tree's in whole CSS px, kept
/// while the rail shows; the backend clamps it to 184 to 420.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SidebarSpec {
    form: SidebarFormSpec,
    width: u32,
}

fn sidebar_spec(sidebar: Sidebar) -> SidebarSpec {
    SidebarSpec {
        form: match sidebar.form() {
            SidebarForm::Tree => SidebarFormSpec::Tree,
            SidebarForm::Rail => SidebarFormSpec::Rail,
        },
        width: u32::from(sidebar.width()),
    }
}

/// The sidebar saved on this device, clamped to its bounds, or `null` when
/// none was saved or the save cannot be read.
#[tauri::command]
#[specta::specta]
pub(crate) async fn layout_sidebar(
    state: State<'_, LayoutsState>,
) -> Result<Option<SidebarSpec>, CommandError> {
    let sidebar = state
        .layouts()?
        .sidebar(DeviceClass::Desktop)
        .await
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))?;
    Ok(sidebar.map(sidebar_spec))
}

/// Saves the sidebar of this device. A width out of range is clamped.
#[tauri::command]
#[specta::specta]
pub(crate) async fn layout_save_sidebar(
    state: State<'_, LayoutsState>,
    sidebar: SidebarSpec,
) -> Result<(), CommandError> {
    let form = match sidebar.form {
        SidebarFormSpec::Tree => SidebarForm::Tree,
        SidebarFormSpec::Rail => SidebarForm::Rail,
    };
    state
        .layouts()?
        .save_sidebar(
            DeviceClass::Desktop,
            &Sidebar::new(form, f64::from(sidebar.width)),
        )
        .await?;
    Ok(())
}

/// The Inspector of this device. `width` is in whole CSS px; the backend
/// clamps it to 200 to 460.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InspectorSpec {
    width: u32,
}

/// The Inspector saved on this device, clamped to its bounds, or `null`
/// when none was saved or the save cannot be read.
#[tauri::command]
#[specta::specta]
pub(crate) async fn layout_inspector(
    state: State<'_, LayoutsState>,
) -> Result<Option<InspectorSpec>, CommandError> {
    let inspector = state
        .layouts()?
        .inspector(DeviceClass::Desktop)
        .await
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))?;
    Ok(inspector.map(|inspector| InspectorSpec {
        width: u32::from(inspector.width()),
    }))
}

/// Saves the Inspector of this device. A width out of range is clamped.
#[tauri::command]
#[specta::specta]
pub(crate) async fn layout_save_inspector(
    state: State<'_, LayoutsState>,
    inspector: InspectorSpec,
) -> Result<(), CommandError> {
    state
        .layouts()?
        .save_inspector(
            DeviceClass::Desktop,
            &Inspector::new(f64::from(inspector.width)),
        )
        .await?;
    Ok(())
}

#[derive(Clone, Copy, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PaneLayoutClass {
    Desktop,
    Phone,
}

impl From<PaneLayoutClass> for DeviceClass {
    fn from(value: PaneLayoutClass) -> Self {
        match value {
            PaneLayoutClass::Desktop => Self::Desktop,
            PaneLayoutClass::Phone => Self::Phone,
        }
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn layout_pane_ratios(
    state: State<'_, LayoutsState>,
    device: PaneLayoutClass,
) -> Result<tauminus_app::layout::PaneRatios, CommandError> {
    state
        .layouts()?
        .pane_ratios(device.into())
        .await
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn layout_save_pane_ratios(
    state: State<'_, LayoutsState>,
    device: PaneLayoutClass,
    tab: String,
    ratios: tauminus_app::layout::SplitSizes,
) -> Result<(), CommandError> {
    if tab.is_empty()
        || tab.len() > 64
        || ratios.len() > 16
        || ratios.iter().any(|(key, sizes)| {
            key.len() > 512
                || !(2..=16).contains(&sizes.len())
                || sizes
                    .iter()
                    .any(|n| !n.is_finite() || *n <= 0.0 || *n > 100.0)
        })
    {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "Invalid pane ratios",
        ));
    }
    state
        .layouts()?
        .save_pane_ratios(device.into(), &tab, &ratios)
        .await?;
    Ok(())
}
