//! The emphasis of an action that cannot be taken back (ending a pane or a
//! session, closing many at once, deleting).
//!
//! Its label names the consequence ("ペインを終了", not "閉じる"). It acts only after
//! an explicit confirmation: a Critical alert, or a second press while [`set_armed`]
//! shows it armed. It is never the Return default nor the Escape cancel, and it never
//! looks selected: at rest it is a bordered button with critical text and edge; armed,
//! it is filled with the critical colour.

use noa_gpui_core::styling::StylePatch;
use noa_gpui_core::theme::{MARK_CONTRAST, on_fill, readable};
use noa_gpui_core::widgets::{Button, Tone};
use noa_gpui_core::{Theme, UiTree, WidgetId};

/// A destructive button; insert it, then give it its look with [`set_armed`].
pub fn button(label: impl Into<String>) -> Button {
    Button::new(label)
        .default_button(false)
        .cancel_button(false)
}

/// Shows the destructive button `id` at rest, or `armed` (waiting for the press that
/// confirms it).
pub fn set_armed(tree: &mut UiTree, id: WidgetId, armed: bool) {
    let look = look(tree.theme(), armed);
    tree.set_inline_style(id, look);
}

fn look(theme: &Theme, armed: bool) -> StylePatch {
    let mut look = StylePatch::default();
    if armed {
        look.background_color = Some(theme.critical.into());
        look.border_color = Some(theme.critical.into());
        look.color = Some(on_fill(theme.critical).into());
    } else {
        let edge = readable(
            theme.critical,
            theme.text,
            &super::tag::grounds(theme),
            MARK_CONTRAST,
        );
        look.border_color = Some(edge.into());
        look.color = Some(super::tag::tone_ink(theme, Tone::Critical).into());
    }
    look
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::theme::{Design, TEXT_CONTRAST, contrast, over};
    use noa_gpui_core::widgets::Container;
    use noa_gpui_core::{Appearance, Paint, Widget};
    use noa_gpui_scene::Color;

    fn fixed(paint: Option<Paint>) -> Color {
        match paint {
            Some(Paint::Fixed(color)) => color,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn it_takes_no_key_and_never_looks_selected() {
        let mut tree = UiTree::new();
        let root = tree.insert(None, Container::row());
        let id = tree.insert(Some(root), button("ペインを終了"));
        for armed in [false, true, false] {
            set_armed(&mut tree, id, armed);
            let button = tree.get::<Button>(id).unwrap();
            assert!(button.key_equivalent().is_none());
            assert!(!button.is_selected());
            let shown = tree.computed_style(id).unwrap().background_color;
            assert_eq!(shown, look(tree.theme(), armed).background_color);
        }
    }

    #[test]
    fn it_reads_on_every_ground_in_both_appearances() {
        for design in Design::ALL {
            for appearance in [Appearance::Light, Appearance::Dark] {
                let theme = Theme::new(design, appearance);
                let at = format!("{design:?} {appearance:?}");
                let rest = look(&theme, false);
                let surface = over(theme.surface, theme.background);
                assert!(
                    contrast(fixed(rest.color), surface) >= TEXT_CONTRAST,
                    "{at}"
                );
                for ground in super::super::tag::grounds(&theme) {
                    let edge = fixed(rest.border_color);
                    assert!(contrast(edge, ground) >= MARK_CONTRAST, "{at} edge");
                }
                let armed = look(&theme, true);
                let fill = fixed(armed.background_color);
                let ink = contrast(fixed(armed.color), fill);
                assert!(ink >= TEXT_CONTRAST, "{at} armed {ink:.2}");
                assert_ne!(fill, theme.accent, "{at}: armed is not the selected accent");
            }
        }
    }
}
