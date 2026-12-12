//! The confirmation an irreversible action waits on, drawn where the action
//! was pressed: what will happen, that it cannot be undone, the destructive
//! button that does it and a cancel (Escape). Neither takes Return.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, percent,
};
use noa_gpui_core::widgets::{Button, Container, ControlSize, Tone};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use competition::model::types::{PartId, Session};

use super::{Action, gap};
use crate::chrome::destructive;
use crate::chrome::text::Text;

/// The irreversible action waiting for its confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Armed {
    /// Choosing this entry as the winner ends the running competition.
    Winner(PartId),
    /// Ending the competition before its round limit.
    Close,
    /// Closing every judge's and contestant's pane in Noa.
    ClosePanes,
}

/// What is left undone when the running competition ends now.
fn rounds_left(session: &Session) -> String {
    let judged = session
        .rounds
        .iter()
        .filter(|r| r.outcome.is_some())
        .count() as u32;
    match session.max_rounds {
        Some(max) if max > judged => format!("残り {} ラウンドは実行しません", max - judged),
        Some(_) => "これ以上ラウンドは実行しません".to_owned(),
        None => "以降のラウンドは実行しません".to_owned(),
    }
}

/// What confirming `armed` does, as the confirmation says it.
pub(super) fn sentence(armed: &Armed, session: &Session) -> String {
    match armed {
        Armed::Winner(part) => format!(
            "{part} を優勝に決めて、コンペを終了します。{}。終了後はラウンドを追加できません。",
            rounds_left(session)
        ),
        Armed::Close => format!(
            "優勝を決めずにコンペを終了します。{}。終了後はラウンドを追加できません。",
            rounds_left(session)
        ),
        Armed::ClosePanes => format!(
            "審判と参加者のペイン {} 個を Noa で閉じます。ペインのエージェントは終了します。",
            session.judges().count() + session.contestants.len()
        ),
    }
}

/// The label of the button that confirms `armed`.
pub(super) fn confirm_label(armed: &Armed) -> String {
    match armed {
        Armed::Winner(_) => "優勝に確定して終了".to_owned(),
        Armed::Close => "優勝なしで終了".to_owned(),
        Armed::ClosePanes => "ペインをすべて閉じる".to_owned(),
    }
}

/// The action that confirms `armed`.
pub(super) fn confirm_action(armed: &Armed) -> Action {
    match armed {
        Armed::Winner(part) => Action::ConfirmWinner(part.clone()),
        Armed::Close => Action::ConfirmClose,
        Armed::ClosePanes => Action::ConfirmClosePanes,
    }
}

/// Draws the confirmation of `armed` into `parent`; returns its cancel
/// button, where focus goes while it is shown.
pub(super) fn insert(
    tree: &mut UiTree,
    parent: WidgetId,
    armed: &Armed,
    session: &Session,
    actions: &mut Vec<(WidgetId, Action)>,
) -> WidgetId {
    let panel = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            gap: gap(6.0),
            padding: LayoutRect::length(crate::appearance::space(10.0)),
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(Role::SurfaceAlt)
        .border(1.0, Role::Outline)
        .radius(8.0),
    );
    let head = tree.insert(
        Some(panel),
        Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
    );
    super::tag(tree, head, "取り消せません", Tone::Critical);
    tree.insert(
        Some(panel),
        Text::Body.label(sentence(armed, session)).wrap(true),
    );
    let row = tree.insert(
        Some(panel),
        Container::wrapping_row(6.0, 6.0).align_items(AlignItems::CENTER),
    );
    let label = confirm_label(armed);
    let confirm = tree.insert(
        Some(row),
        destructive::button(label.clone()).control_size(ControlSize::Small),
    );
    destructive::set_armed(tree, confirm, true);
    let subject = match armed {
        Armed::Winner(part) => format!("{part} を"),
        Armed::Close | Armed::ClosePanes => String::new(),
    };
    tree.set_accessible_label(confirm, format!("{subject}{label}（取り消せません）"));
    actions.push((confirm, confirm_action(armed)));
    let cancel = tree.insert(
        Some(row),
        Button::new("キャンセル")
            .cancel_button(true)
            .control_size(ControlSize::Small),
    );
    tree.set_accessible_label(cancel, format!("{label}をやめる"));
    actions.push((cancel, Action::Disarm));
    cancel
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ending_early_says_how_many_rounds_are_dropped() {
        let session = crate::demo::session();
        let text = sentence(&Armed::Winner(PartId::new("claude")), &session);
        assert!(
            text.contains("claude を優勝に決めて、コンペを終了します"),
            "{text}"
        );
        assert!(text.contains("残り 4 ラウンドは実行しません"), "{text}");
        assert!(sentence(&Armed::Close, &session).contains("優勝を決めずに"));
    }
}
