use crate::error::Result;
use crate::frame::Rgba;

pub const BACKGROUND: [u8; 4] = [24, 24, 27, u8::MAX];

#[cfg(not(feature = "native"))]
pub fn strip(_lines: &[String], _width: u32, _dots: f32) -> Result<Rgba> {
    use crate::error::{Error, ErrorCode};
    Err(Error::new(
        ErrorCode::Unavailable,
        "このビルドは注釈の文字を描けません",
    ))
}

#[cfg(feature = "native")]
pub fn strip(lines: &[String], width: u32, dots: f32) -> Result<Rgba> {
    use std::cell::RefCell;

    use noa_gpui_text::cosmic_text::{Color, SwashCache};
    use noa_gpui_text::{TextStore, TextStyle};

    const FONT_SIZE: f32 = 16.0;
    const PADDING: f32 = 12.0;
    const INK: Color = Color::rgb(250, 250, 250);

    thread_local! {
        static STORE: RefCell<TextStore> = RefCell::new(TextStore::new(Default::default()));
    }
    let padding = (PADDING * dots).round();
    STORE.with_borrow_mut(|store| {
        let text = store.create(
            &lines.join("\n"),
            TextStyle::new(FONT_SIZE * dots),
            Some(width as f32 - 2.0 * padding),
        );
        let height = (store.size(text).height + 2.0 * padding).ceil() as u32;
        let mut image = Rgba {
            width,
            height,
            pixels: BACKGROUND.repeat(width as usize * height as usize),
        };
        let (fonts, layouts) = store.split_mut();
        let mut buffer = layouts.buffer(text).clone();
        buffer.draw(fonts, &mut SwashCache::new(), INK, |x, y, w, h, ink| {
            for y in (y..y + h as i32).map(|y| y + padding as i32) {
                for x in (x..x + w as i32).map(|x| x + padding as i32) {
                    if (0..width as i32).contains(&x) && (0..height as i32).contains(&y) {
                        let at = (y as usize * width as usize + x as usize) * 4;
                        let under = &mut image.pixels[at..at + 3];
                        for (under, over) in under.iter_mut().zip([ink.r(), ink.g(), ink.b()]) {
                            let (alpha, clear) = (u32::from(ink.a()), 255 - u32::from(ink.a()));
                            let mixed = u32::from(over) * alpha + u32::from(*under) * clear;
                            *under = (mixed / 255) as u8;
                        }
                    }
                }
            }
        });
        store.remove(text);
        Ok(image)
    })
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    fn inked(strip: &Rgba) -> usize {
        let pixels = strip.pixels.chunks(4);
        pixels.filter(|pixel| **pixel != BACKGROUND).count()
    }

    #[test]
    fn a_strip_shows_its_text_and_grows_with_the_lines_it_needs() {
        let one = strip(&["1  保存を押す".into()], 390, 1.0).unwrap();
        assert_eq!(one.width, 390);
        assert!(inked(&one) > 100);
        let long = strip(&["長い説明".repeat(30)], 390, 1.0).unwrap();
        assert!(long.height > 2 * one.height - 24);
        let sharp = strip(&["1  保存を押す".into()], 780, 2.0).unwrap();
        assert!(sharp.height.abs_diff(2 * one.height) <= 2);
    }
}
