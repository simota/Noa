use std::sync::Arc;

use crate::error::{Error, ErrorCode, Result};
use crate::model::{FrameMeta, ImageFormat};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

fn unavailable() -> Error {
    Error::new(ErrorCode::Unavailable, "画像の変換は利用できません")
}

pub fn decode(_format: ImageFormat, _bytes: &[u8]) -> Result<Rgba> {
    Err(unavailable())
}

pub fn encode_png(_image: &Rgba) -> Result<Vec<u8>> {
    Err(unavailable())
}

pub struct Decoder;

impl Decoder {
    pub fn start(_wake: Arc<dyn Fn() + Send + Sync>) -> Decoder {
        Decoder
    }

    pub fn put(&self, _meta: FrameMeta, _bytes: Vec<u8>) {}

    pub fn take(&self) -> Option<Result<(FrameMeta, Rgba)>> {
        None
    }
}
