use noa_gpui_core::style::{
    AlignItems, FlexDirection, JustifyContent, Size as LayoutSize, length, percent,
};
use noa_gpui_core::theme::{MARK_CONTRAST, TEXT_CONTRAST, readable};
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
    let mut patch = StylePatch::default();
    patch.width = Some(Length::Percent(1.0));
    patch.min_width = Some(Length::Px(0.0));
    patch.max_width = Some(Length::Percent(1.0));
    tree.set_inline_style(id, patch);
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
    // Ember's warm greys and amber, carried to the contrast the rules ask: muted
    // text 4.5:1 and the focus ring 3:1 on every ground a control sits on. The
    // ring is the accent's darker kin, so it stays apart from the amber fill that
    // marks a selected tab or filter.
    let grounds = [theme.background, theme.surface, theme.surface_alt];
    theme.muted = readable(theme.muted, theme.text, &grounds, TEXT_CONTRAST);
    theme.focus_ring = readable(theme.accent_pressed, theme.text, &grounds, MARK_CONTRAST);
    theme
}
