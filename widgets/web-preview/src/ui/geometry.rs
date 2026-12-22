use noa_gpui_scene::{Point, Rect};

pub(crate) struct PageMap;

impl PageMap {
    pub fn fit(_area: Rect, _css_width: f64, _css_height: f64) -> Option<PageMap> {
        None
    }

    pub fn rect(&self) -> Rect {
        Rect::new(0.0, 0.0, 0.0, 0.0)
    }

    pub fn to_css(&self, _pos: Point) -> Option<(f64, f64)> {
        None
    }

    pub fn to_css_clamped(&self, _pos: Point) -> (f64, f64) {
        (0.0, 0.0)
    }
}
