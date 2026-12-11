use noa_gpui_core::widgets::Toast;
use noa_gpui_core::{UiTree, WidgetId, WindowCorner};

pub const CORNER: WindowCorner = WindowCorner::BottomLeft;

pub fn show(tree: &mut UiTree, message: impl Into<String>) -> WidgetId {
    Toast::new(message.into()).show_at(tree, CORNER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use noa_gpui_core::widgets::Container;
    use noa_gpui_scene::Size;
    use noa_gpui_text::TextStore;

    #[test]
    fn a_toast_stays_clear_of_the_status_bars_trailing_controls() {
        let window = Size::new(1280.0, 800.0);
        let mut tree = UiTree::new();
        tree.insert(None, Container::column());
        let toast = show(&mut tree, "デモ表示では操作を送信できません");
        let mut text = TextStore::new(Default::default());
        tree.prepare(window, &mut text);
        let rect = tree.window_rect(toast).unwrap();
        assert!(
            rect.x + rect.width <= window.width / 2.0,
            "the toast reaches into the trailing half: {rect:?}"
        );
        assert!(rect.y + rect.height <= window.height, "{rect:?}");
    }
}
