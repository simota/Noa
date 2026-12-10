use noa_gpui_core::style::{AlignItems, Size as LayoutSize, length};
use noa_gpui_core::widgets::{Button, Container, Label, SegmentMode, SegmentedControl, Tag, Tone};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;

pub(super) const SCREEN_NAME: &str = "Workflow";

pub(super) struct Header {
    pub nav: WidgetId,
    pub context: WidgetId,
    pub state: WidgetId,
    pub views: WidgetId,
    pub toolbar: WidgetId,
    pub prepare: WidgetId,
    pub validate: WidgetId,
    pub save: WidgetId,
}

pub(super) struct StatusBar {
    pub presence: WidgetId,
    pub sentence: WidgetId,
    pub message: WidgetId,
}

pub(super) struct Presence {
    pub label: &'static str,
    pub tone: Tone,
    pub sentence: &'static str,
}

pub(super) fn header(tree: &mut UiTree, root: WidgetId) -> Header {
    let top = tree.insert(
        Some(root),
        Container::wrapping_row(16.0, 8.0)
            .padding(crate::appearance::space(12.0))
            .align_items(AlignItems::CENTER),
    );
    let identity = tree.insert(
        Some(top),
        Container::wrapping_row(10.0, 4.0)
            .grow(1.0)
            .align_items(AlignItems::CENTER),
    );
    tree.insert(
        Some(identity),
        Label::new(SCREEN_NAME)
            .font_size(crate::appearance::font(17.0))
            .weight(650),
    );
    let context = tree.insert(
        Some(identity),
        Label::new("")
            .font_size(crate::appearance::font(12.0))
            .color(Role::Muted),
    );
    let state = tree.insert(Some(identity), Tag::new(""));
    let buttons = tree.insert(
        Some(top),
        Container::row()
            .gap(crate::appearance::space(8.0))
            .align_items(AlignItems::CENTER),
    );
    let prepare = tree.insert(Some(buttons), Button::new("新しい実行を準備"));
    let validate = tree.insert(
        Some(buttons),
        Button::new("フローを検査").tooltip("型・接続・到達性・承認条件・上限を確認します"),
    );
    let save = tree.insert(Some(buttons), Button::new("保存"));
    let nav = tree.insert(
        Some(root),
        Container::wrapping_row(14.0, 6.0)
            .padding(crate::appearance::space(8.0))
            .align_items(AlignItems::CENTER)
            .background(Role::Surface),
    );
    let views = tree.insert(Some(nav), Container::row());
    let toolbar = tree.insert(
        Some(nav),
        Container::wrapping_row(6.0, 6.0).align_items(AlignItems::CENTER),
    );
    Header {
        nav,
        context,
        state,
        views,
        toolbar,
        prepare,
        validate,
        save,
    }
}

pub(super) fn views(
    tree: &mut UiTree,
    host: WidgetId,
    labels: &[&str],
    selected: usize,
    text: &mut TextStore,
) -> WidgetId {
    for child in tree.children(host).to_vec() {
        tree.remove(child, text);
    }
    let id = tree.insert(
        Some(host),
        SegmentedControl::new(labels.iter().copied(), SegmentMode::SelectOne)
            .with_selected(&[selected]),
    );
    tree.set_accessible_label(id, "表示");
    id
}

pub(super) fn status_bar(tree: &mut UiTree, root: WidgetId) -> StatusBar {
    let bottom = tree.insert(
        Some(root),
        Container::row()
            .padding(crate::appearance::space(8.0))
            .gap(crate::appearance::space(10.0))
            .align_items(AlignItems::CENTER)
            .background(Role::Surface),
    );
    let presence = tree.insert(Some(bottom), Tag::new(""));
    let sentence = tree.insert(
        Some(bottom),
        Label::new("")
            .font_size(crate::appearance::font(11.0))
            .color(Role::Muted),
    );
    let host = tree.insert(
        Some(bottom),
        Container::new(Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            min_size: LayoutSize {
                width: length(0.0),
                height: length(0.0),
            },
            ..Default::default()
        }),
    );
    let message = tree.insert(
        Some(host),
        Label::new("")
            .font_size(crate::appearance::font(11.0))
            .wrap(true)
            .max_lines(3),
    );
    StatusBar {
        presence,
        sentence,
        message,
    }
}

pub(super) fn set_presence(tree: &mut UiTree, bar: &StatusBar, presence: Presence) {
    tree.update::<Tag, _>(bar.presence, |tag, cx| {
        tag.set_text(cx, presence.label);
        tag.set_tone(cx, presence.tone);
    });
    tree.update::<Label, _>(bar.sentence, |label, cx| {
        label.set_text(cx, presence.sentence)
    });
}

pub(super) fn set_state(tree: &mut UiTree, header: &Header, label: String, tone: Tone) {
    tree.update::<Tag, _>(header.state, |tag, cx| {
        tag.set_text(cx, label);
        tag.set_tone(cx, tone);
    });
}
