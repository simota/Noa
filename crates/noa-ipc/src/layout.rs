//! The window layout on the wire (`docs/specs/remote-control.md` §5.1):
//! `noa.windows.list`, `noa.layout.apply` and the `noa.layout` notification.

use serde::{Deserialize, Deserializer, Serialize};

use crate::WireId;
use crate::protocol::variant_name;

pub const CAPABILITY_REMOTE_WINDOWS_V1: &str = "remoteWindowsV1";
pub const MAX_SPLIT_PATH_LEN: usize = 32;
pub const MAX_TAB_TITLE_BYTES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowLayout {
    pub revision: u64,
    pub tabs: Vec<TabLayout>,
    pub window_group_id: WireId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TabLayout {
    pub auto_approve: bool,
    pub floats: Vec<FloatLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operated_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<LayoutNode>,
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlisted_splits: bool,
    pub window_id: WireId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LayoutNode {
    #[serde(rename_all = "camelCase")]
    Pane {
        cols: u32,
        pane_id: WireId,
        rows: u32,
    },
    Split {
        first: Box<LayoutNode>,
        orientation: SplitOrientation,
        ratio: f64,
        second: Box<LayoutNode>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitOrientation {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FloatLayout {
    pub cols: u32,
    pub h: f64,
    pub pane_id: WireId,
    pub rows: u32,
    pub state: FloatState,
    pub w: f64,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FloatState {
    Normal,
    Collapsed,
    Maximized,
}

impl WindowLayout {
    pub(crate) fn visible_part(&self, shows: &impl Fn(u64) -> bool) -> Option<Self> {
        let tabs: Vec<TabLayout> = self
            .tabs
            .iter()
            .filter_map(|tab| tab.visible_part(shows))
            .collect();
        (!tabs.is_empty()).then_some(Self {
            revision: self.revision,
            tabs,
            window_group_id: self.window_group_id,
        })
    }

    pub(crate) fn shares_a_pane_with(&self, other: &Self) -> bool {
        self.visibility(&|pane| other.visibility(&|own| own == pane) > Visibility::Hidden)
            > Visibility::Hidden
    }

    pub(crate) fn visibility(&self, shows: &impl Fn(u64) -> bool) -> Visibility {
        self.tabs
            .iter()
            .map(|tab| tab.visibility(shows))
            .max()
            .unwrap_or(Visibility::Hidden)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Visibility {
    Hidden,
    FloatsOnly,
    Shown,
}

impl TabLayout {
    fn visibility(&self, shows: &impl Fn(u64) -> bool) -> Visibility {
        let shows_a_float = self.floats.iter().any(|float| shows(float.pane_id.0));
        match &self.root {
            Some(root) if root.visible_part(shows).is_some() => Visibility::Shown,
            None if shows_a_float => Visibility::Shown,
            Some(_) if shows_a_float => Visibility::FloatsOnly,
            _ => Visibility::Hidden,
        }
    }

    fn visible_part(&self, shows: &impl Fn(u64) -> bool) -> Option<Self> {
        if self.visibility(shows) != Visibility::Shown {
            return None;
        }
        Some(Self {
            auto_approve: self.auto_approve,
            floats: self
                .floats
                .iter()
                .filter(|float| shows(float.pane_id.0))
                .cloned()
                .collect(),
            operated_by: self.operated_by.clone(),
            root: self.root.as_ref().and_then(|root| root.visible_part(shows)),
            title: self.title.clone(),
            unlisted_splits: self.unlisted_splits,
            window_id: self.window_id,
        })
    }
}

impl LayoutNode {
    fn visible_part(&self, shows: &impl Fn(u64) -> bool) -> Option<Self> {
        match self {
            Self::Pane { pane_id, .. } => shows(pane_id.0).then(|| self.clone()),
            Self::Split {
                first,
                orientation,
                ratio,
                second,
            } => match (first.visible_part(shows), second.visible_part(shows)) {
                (Some(first), Some(second)) => Some(Self::Split {
                    first: Box::new(first),
                    orientation: *orientation,
                    ratio: *ratio,
                    second: Box::new(second),
                }),
                (first, second) => first.or(second),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowsListResult {
    pub windows: Vec<WindowLayout>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutParams {
    #[serde(default)]
    pub dropped: bool,
    #[serde(default)]
    pub removed_window_group_ids: Vec<WireId>,
    pub windows: Vec<WindowLayout>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyLayoutParams {
    pub window_group_id: WireId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    pub change: LayoutChange,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum LayoutChange {
    SetRatio {
        window_id: WireId,
        #[serde(deserialize_with = "split_path")]
        path: Vec<SplitChild>,
        ratio: f64,
    },
    Equalize {
        window_id: WireId,
    },
    MoveTab {
        window_id: WireId,
        by: i64,
    },
    MoveTabToNewWindow {
        window_id: WireId,
    },
    MovePane {
        pane_id: WireId,
        target_pane_id: WireId,
        #[serde(deserialize_with = "variant_name")]
        edge: PaneSide,
    },
    SwapPanes {
        pane_id: WireId,
        target_pane_id: WireId,
    },
    SetTitle {
        window_id: WireId,
        #[serde(deserialize_with = "Option::deserialize")]
        title: Option<String>,
    },
    SetAutoApprove {
        window_id: WireId,
        on: bool,
    },
    Float {
        pane_id: WireId,
        #[serde(deserialize_with = "variant_name")]
        action: FloatAction,
    },
    NewTab {
        from_pane_id: WireId,
    },
    NewWindow {
        from_pane_id: WireId,
    },
    Split {
        from_pane_id: WireId,
        #[serde(deserialize_with = "variant_name")]
        side: PaneSide,
    },
    ClosePane {
        pane_id: WireId,
        confirmed: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        named: Vec<ClosingPane>,
    },
    CloseTab {
        window_id: WireId,
        confirmed: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        named: Vec<ClosingPane>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClosingPane {
    #[serde(deserialize_with = "variant_name")]
    pub kind: ClosingPaneKind,
    pub pane_id: WireId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    pub running: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClosingPaneKind {
    Split,
    Float,
    Worker,
}

impl LayoutChange {
    pub(crate) fn needs_input(&self) -> bool {
        match self {
            Self::SetAutoApprove { on, .. } => *on,
            Self::ClosePane { .. }
            | Self::CloseTab { .. }
            | Self::MovePane { .. }
            | Self::SwapPanes { .. }
            | Self::MoveTab { .. }
            | Self::MoveTabToNewWindow { .. }
            | Self::Float { .. } => true,
            Self::SetRatio { .. }
            | Self::Equalize { .. }
            | Self::SetTitle { .. }
            | Self::NewTab { .. }
            | Self::NewWindow { .. }
            | Self::Split { .. } => false,
        }
    }
}

fn split_path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<SplitChild>, D::Error> {
    #[derive(Deserialize)]
    struct Step(#[serde(deserialize_with = "variant_name")] SplitChild);

    let steps = Vec::<Step>::deserialize(deserializer)?;
    Ok(steps.into_iter().map(|Step(child)| child).collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitChild {
    First,
    Second,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PaneSide {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FloatAction {
    #[serde(rename = "float.new")]
    New,
    #[serde(rename = "float.toggle-focus")]
    ToggleFocus,
    #[serde(rename = "float.focus-next")]
    FocusNext,
    #[serde(rename = "float.focus-previous")]
    FocusPrevious,
    #[serde(rename = "float.toggle-collapse")]
    ToggleCollapse,
    #[serde(rename = "float.toggle-maximize")]
    ToggleMaximize,
    #[serde(rename = "float.cycle-anchor")]
    CycleAnchor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutApplied {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<WireId>,
    pub revision: u64,
}

impl ApplyLayoutParams {
    pub(crate) fn validate(&self) -> Result<(), String> {
        match &self.change {
            LayoutChange::SetRatio { path, ratio, .. } => {
                if self.expected_revision.is_none() {
                    return Err("setRatio needs expectedRevision".to_string());
                }
                if path.len() > MAX_SPLIT_PATH_LEN {
                    return Err(format!("path exceeds {MAX_SPLIT_PATH_LEN} steps"));
                }
                if !(0.0..=1.0).contains(ratio) {
                    return Err("ratio must be within 0..1".to_string());
                }
            }
            LayoutChange::SetTitle {
                title: Some(title), ..
            } if title.len() > MAX_TAB_TITLE_BYTES => {
                return Err(format!("title exceeds {MAX_TAB_TITLE_BYTES} bytes"));
            }
            _ => {}
        }
        Ok(())
    }
}
