use noa_gpui_core::style::{
    AlignItems, FlexDirection, JustifyContent, Size as LayoutSize, length, percent,
};
use noa_gpui_core::theme::{MARK_CONTRAST, TEXT_CONTRAST, over, readable};
use noa_gpui_core::widgets::{Container, Image, ImageScaling, Label};
use noa_gpui_core::{Appearance, Length, Role, Style, StylePatch, Theme, UiTree, WidgetId};
use noa_gpui_scene::{Color, Size};

use super::avatar::Avatar;

pub(super) fn fill() -> Style {
    Style {
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        ..Default::default()
    }
}

pub(super) fn column() -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        ..fill()
    }
}

pub(super) fn root() -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        size: LayoutSize {
            width: percent(1.0),
            height: percent(1.0),
        },
        ..Default::default()
    }
}

pub(super) fn wide(tree: &mut UiTree, id: WidgetId) {
    tree.set_inline_style(id, wide_patch());
}

pub(super) fn wide_patch() -> StylePatch {
    let mut patch = StylePatch::default();
    patch.width = Some(Length::Percent(1.0));
    patch.min_width = Some(Length::Px(0.0));
    patch.max_width = Some(Length::Percent(1.0));
    patch
}

/// An editor's own look, with the focus ring's colour as its edge while it has
/// focus: the toolkit draws a focused field's edge in the accent, which on Ember's
/// light grounds is under 3:1.
pub(super) fn editor_patch(base: &StylePatch, focused: bool) -> StylePatch {
    let mut patch = base.clone();
    if focused {
        patch.border_color = Some(Role::FocusRing.into());
        patch.border_width = Some(2.0);
    }
    patch
}

pub(super) fn reading_width(tree: &mut UiTree, id: WidgetId, max: f32) {
    tree.set_inline_style(id, reading_patch(max));
}

pub(super) fn reading_patch(max: f32) -> StylePatch {
    let mut patch = StylePatch::default();
    patch.width = Some(Length::Percent(1.0));
    patch.min_width = Some(Length::Px(0.0));
    patch.max_width = Some(Length::Px(max));
    patch.margin[1] = Some(Length::Auto);
    patch.margin[3] = Some(Length::Auto);
    patch
}

pub(super) fn pill(tree: &mut UiTree, id: WidgetId, primary: bool) {
    let mut patch = StylePatch::default();
    patch.border_radius = Some(18.0);
    patch.min_height = Some(Length::Px(32.0));
    patch.font_size = Some(crate::appearance::font(13.0));
    if primary {
        // A filled action without Button::default_button: plain Enter must
        // continue to insert a newline in the native text editor.
        patch.background_color = Some(Role::Accent.into());
        patch.color = Some(Role::OnAccent.into());
        patch.border_width = Some(0.0);
    }
    tree.set_inline_style(id, patch);
}

pub(super) fn avatar(tree: &mut UiTree, parent: WidgetId, size: f32, avatar: Option<Avatar>) {
    const NAME: &str = "エンバー";
    if let Some(avatar) = avatar {
        let id = tree.insert(
            Some(parent),
            Image::new(avatar.image, Size::new(size, size))
                .natural_size(avatar.natural_size)
                .scaling(ImageScaling::Fit),
        );
        tree.set_accessible_label(id, NAME);
    } else {
        let placeholder = tree.insert(
            Some(parent),
            Container::new(Style {
                size: LayoutSize {
                    width: length(size),
                    height: length(size),
                },
                flex_shrink: 0.0,
                ..Default::default()
            })
            .align_items(AlignItems::CENTER)
            .justify_content(JustifyContent::CENTER),
        );
        let label = tree.insert(Some(placeholder), Label::new(NAME).font_size(10.0));
        tree.set_accessible_label(label, NAME);
    }
}

pub(super) fn theme() -> Theme {
    let mut theme = Theme::for_appearance(Appearance::Light);
    theme.background = Color::hex(0xfaf9f6);
    theme.surface = Color::hex(0xf0eeea);
    theme.surface_alt = Color::hex(0xe8e5df);
    theme.text = Color::hex(0x292b2e);
    theme.muted = Color::hex(0x716e68);
    theme.accent = Color::hex(0xedaa50);
    theme.accent_hover = Color::hex(0xf3bb71);
    theme.accent_pressed = Color::hex(0xdf9840);
    theme.on_accent = Color::hex(0x30220d);
    theme.separator = Color::hex(0xe3e0d9);
    theme.outline = Color::hex(0xb8b4ac);
    theme.selection = Color::hex(0xf6dfbe);
    theme.focus_ring = theme.accent_pressed;
    readable_roles(theme)
}

/// Ember's muted text and focus ring, carried to 4.5:1 and 3:1 on every ground a
/// control sits on (the toolkit's own ring is checked on two of the three). The
/// ring stays the accent's darker kin, apart from the amber fill of a selection.
/// Applied again whenever the appearance changes the palette.
pub(super) fn readable_roles(mut theme: Theme) -> Theme {
    let grounds = [
        theme.background,
        over(theme.surface, theme.background),
        over(theme.surface_alt, theme.background),
    ];
    theme.muted = readable(theme.muted, theme.text, &grounds, TEXT_CONTRAST);
    theme.focus_ring = readable(theme.focus_ring, theme.text, &grounds, MARK_CONTRAST);
    theme
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::theme::contrast;

    #[test]
    fn muted_text_and_the_focus_ring_read_on_every_ground_in_both_appearances() {
        for theme in [
            theme(),
            readable_roles(theme().with_appearance(Appearance::Dark)),
        ] {
            let grounds = [theme.background, theme.surface, theme.surface_alt];
            for ground in grounds {
                let ground = over(ground, theme.background);
                let muted = contrast(over(theme.muted, ground), ground);
                let ring = contrast(over(theme.focus_ring, ground), ground);
                assert!(
                    muted >= TEXT_CONTRAST,
                    "{:?} muted {muted:.2}",
                    theme.appearance
                );
                assert!(
                    ring >= MARK_CONTRAST,
                    "{:?} ring {ring:.2}",
                    theme.appearance
                );
            }
            if theme.appearance == Appearance::Light {
                assert_ne!(
                    theme.focus_ring, theme.accent,
                    "focus differs from the selected fill"
                );
            }
        }
    }
}
