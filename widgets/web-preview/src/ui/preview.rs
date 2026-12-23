use noa_gpui_core::widgets::{Container, Image, ImageScaling};
use noa_gpui_core::{Message, UiTree, WidgetId};
use noa_gpui_scene::{ImageId, Size};
use noa_gpui_text::TextStore;
use web_preview::frame::{Rgba, decode};
use web_preview::model::FrameMeta;

use super::geometry::PageMap;
use super::panel::{Action, Panel, UiState};
use super::surface::Surface;

pub(crate) struct Preview {
    area: WidgetId,
    surface: Surface,
    frame: Option<(FrameMeta, Vec<u8>)>,
}

impl Preview {
    pub fn picture(&self) -> Option<Rgba> {
        let (meta, bytes) = self.frame.as_ref()?;
        decode(meta.format, bytes).ok()
    }

    pub fn show_uploaded(&mut self, tree: &mut UiTree, picture: ImageId) {
        let Some((meta, _)) = &self.frame else {
            return;
        };
        let size = Size::new(meta.css_width as f32, meta.css_height as f32);
        tree.insert(
            Some(self.area),
            Image::new(picture, size).scaling(ImageScaling::FitDown),
        );
    }
}

impl Panel for Preview {
    fn build(tree: &mut UiTree, parent: WidgetId, _state: &UiState) -> Self {
        Self {
            area: tree.insert(Some(parent), Container::column().grow(1.0).clip(true)),
            surface: Surface::new(),
            frame: None,
        }
    }

    fn sync(&mut self, _tree: &mut UiTree, _text: &mut TextStore, _state: &UiState) {}

    fn handle(&mut self, _message: &Message, _tree: &mut UiTree, _state: &UiState) -> Vec<Action> {
        Vec::new()
    }

    fn frame(&mut self, meta: FrameMeta, bytes: Vec<u8>) {
        self.frame = Some((meta, bytes));
    }

    fn placed(&mut self, tree: &UiTree) {
        let page = self.frame.as_ref().and_then(|(meta, _)| {
            PageMap::fit(
                tree.visible_rect(self.area)?,
                meta.css_width,
                meta.css_height,
            )
        });
        self.surface.place(page.map(|page| page.rect()));
    }
}
