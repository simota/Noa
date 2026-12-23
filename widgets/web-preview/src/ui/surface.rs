use noa_gpui_scene::Rect;
use web_preview::error::{Error, ErrorCode, Result};
use web_preview::frame::Rgba;

pub(crate) struct Surface;

impl Surface {
    pub fn new() -> Self {
        Self
    }

    pub fn show(&mut self, _image: &Rgba) -> Result<()> {
        Err(Error::new(
            ErrorCode::Unavailable,
            "ページの表示は利用できません",
        ))
    }

    pub fn place(&mut self, _rect: Option<Rect>) {}
}
