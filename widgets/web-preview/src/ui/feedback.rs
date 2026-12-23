use noa_gpui_core::{Message, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use super::panel::{Action, Panel, UiState};

pub(crate) struct FeedbackPanel;

impl Panel for FeedbackPanel {
    fn build(_tree: &mut UiTree, _parent: WidgetId, _state: &UiState) -> Self {
        Self
    }

    fn sync(&mut self, _tree: &mut UiTree, _text: &mut TextStore, _state: &UiState) {}

    fn handle(&mut self, _message: &Message, _tree: &mut UiTree, _state: &UiState) -> Vec<Action> {
        Vec::new()
    }
}
