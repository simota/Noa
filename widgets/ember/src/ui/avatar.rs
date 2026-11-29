use std::io::Cursor;

use image_webp::WebPDecoder;
use noa_gpui_platform::Setup;
use noa_gpui_scene::{ImageId, Size};

const WEBP: &[u8] = include_bytes!("../../assets/ember.webp");

#[derive(Clone, Copy)]
pub(crate) struct Avatar {
    pub(super) image: ImageId,
    pub(super) natural_size: Size,
}

fn decode() -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = WebPDecoder::new(Cursor::new(WEBP)).ok()?;
    let (width, height) = decoder.dimensions();
    if decoder.is_animated() || width == 0 || height == 0 || width > 512 || height > 512 {
        return None;
    }
    let mut pixels = vec![0; decoder.output_buffer_size()?];
    decoder.read_image(&mut pixels).ok()?;
    if !decoder.has_alpha() {
        pixels = pixels
            .chunks_exact(3)
            .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
            .collect();
    }
    Some((width, height, pixels))
}

impl Avatar {
    pub(crate) fn upload_to_gpu(setup: &mut Setup<'_>) -> Option<Self> {
        Self::upload(|width, height, rgba| {
            let image = setup
                .renderer
                .create_image(setup.device, setup.queue, width, height, rgba);
            Some(image)
        })
    }

    pub(crate) fn upload(
        create_image: impl FnOnce(u32, u32, &[u8]) -> Option<ImageId>,
    ) -> Option<Self> {
        let (width, height, pixels) = decode()?;
        let image = create_image(width, height, &pixels)?;
        Some(Self {
            image,
            natural_size: Size::new(width as f32, height as f32),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_webp_decodes_to_130_by_132_rgba() {
        let (width, height, pixels) = decode().unwrap();
        assert_eq!((width, height), (130, 132));
        assert_eq!(pixels.len(), 130 * 132 * 4);
        assert!(pixels.chunks_exact(4).any(|pixel| pixel[3] == 0));
        assert!(pixels.chunks_exact(4).any(|pixel| pixel[3] == 255));
    }
}
