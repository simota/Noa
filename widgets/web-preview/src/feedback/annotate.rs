use crate::frame::Rgba;
use crate::model::{Annotation, CssRect};

#[derive(Clone, Copy, Debug)]
pub struct Overlay<'a> {
    pub annotations: &'a [Annotation],
    pub hover: Option<CssRect>,
    pub drag: Option<CssRect>,
}

pub fn draw(_image: &mut Rgba, _css_width: f64, _overlay: &Overlay<'_>) {}
