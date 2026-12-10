use noa_gpui_core::style::{AlignItems, Size as LayoutSize, auto, length, percent};
use noa_gpui_core::widgets::{
    Container, ControlSize, Label, SegmentMode, SegmentedControl, Tone, Truncation,
};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use crate::live::Link;

pub(super) const SCREEN_NAME: &str = "Review";

pub(super) fn header(tree: &mut UiTree, host: WidgetId, context: Option<&str>) -> WidgetId {
    let row = tree.insert(
        Some(host),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(10.0))
            .padding(crate::appearance::space(10.0))
            .grow(1.0),
    );
    tree.insert(
        Some(row),
        Label::new(SCREEN_NAME)
            .font_size(crate::appearance::font(15.0))
            .weight(600),
    );
    let title = tree.insert(
        Some(row),
        Container::new(Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    if let Some(context) = context {
        let label = tree.insert(
            Some(title),
            Label::new(context)
                .font_size(crate::appearance::font(13.0))
                .color(Role::Muted)
                .truncation(Truncation::Tail),
        );
        tree.set_accessible_label(label, context);
    }
    tree.insert(
        Some(row),
        Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Badge {
    pub label: &'static str,
    pub tone: Tone,
    pub note: Option<String>,
}

pub(super) fn badge(demo: bool, link: &Link, read_only: bool) -> Option<Badge> {
    if demo {
        return Some(Badge {
            label: "デモ",
            tone: Tone::Neutral,
            note: Some("組み込みのデータです。実エージェントは起動しません".into()),
        });
    }
    if read_only {
        return None;
    }
    Some(match link {
        Link::Live => Badge {
            label: "Noa 接続中",
            tone: Tone::Neutral,
            note: None,
        },
        Link::Connecting => Badge {
            label: "Noa 接続待ち…",
            tone: Tone::Warning,
            note: None,
        },
        Link::Down(why) => Badge {
            label: "Noa 未接続",
            tone: Tone::Critical,
            note: Some(why.clone()),
        },
    })
}

pub(super) fn insert_badge(tree: &mut UiTree, host: WidgetId, badge: &Badge) {
    super::tag(tree, host, badge.label, badge.tone);
    if let Some(note) = &badge.note {
        super::note(tree, host, note.clone());
    }
}

pub(super) fn segment_size(base: ControlSize) -> ControlSize {
    const SIZES: [ControlSize; 4] = [
        ControlSize::Mini,
        ControlSize::Small,
        ControlSize::Regular,
        ControlSize::Large,
    ];
    let scale = crate::appearance::font(1.0);
    let steps = if scale >= 1.3 {
        2
    } else if scale >= 1.15 {
        1
    } else {
        0
    };
    let at = match base {
        ControlSize::Mini => 0,
        ControlSize::Small => 1,
        ControlSize::Regular => 2,
        ControlSize::Large => 3,
    };
    SIZES[(at + steps).min(SIZES.len() - 1)]
}

pub(super) fn view_switch<S: Into<String>>(
    tree: &mut UiTree,
    parent: WidgetId,
    labels: impl IntoIterator<Item = S>,
    selected: usize,
) -> WidgetId {
    tree.insert(
        Some(parent),
        SegmentedControl::new(labels, SegmentMode::SelectOne)
            .control_size(segment_size(ControlSize::Small))
            .with_selected(&[selected]),
    )
}

pub(super) fn band_host() -> Container {
    Container::new(Style {
        flex_shrink: 0.0,
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        ..Default::default()
    })
    .background(Role::Surface)
}
