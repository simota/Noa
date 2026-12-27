use std::io::Cursor;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_ANNOTATED_SIDE, MAX_IMAGE_SIDE};
use crate::model::{FrameMeta, ImageFormat};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

fn unreadable(reason: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::Unavailable,
        format!("画像を読み取れません: {reason}"),
    )
}

fn check_size(width: u32, height: u32, most: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(unreadable(format!("大きさが {width}x{height} です")));
    }
    if width > most || height > most {
        return Err(Error::new(
            ErrorCode::TooLarge,
            format!("画像が大きすぎます: {width}x{height}（一辺 {most} まで）"),
        ));
    }
    Ok(())
}

pub fn decode(format: ImageFormat, bytes: &[u8]) -> Result<Rgba> {
    match format {
        ImageFormat::Jpeg => decode_jpeg(bytes),
        ImageFormat::Png => decode_png(bytes, MAX_IMAGE_SIDE),
    }
}

pub fn jpeg_size(bytes: &[u8]) -> Result<(u16, u16)> {
    let mut decoder = zune_jpeg::JpegDecoder::new(ZCursor::new(bytes));
    decoder.decode_headers().map_err(unreadable)?;
    decoder
        .info()
        .map(|info| (info.width, info.height))
        .ok_or_else(|| unreadable("JPEG の見出しがありません"))
}

fn decode_jpeg(bytes: &[u8]) -> Result<Rgba> {
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(unreadable)?;
    let (width, height) = decoder
        .dimensions()
        .and_then(|(width, height)| Some((width.try_into().ok()?, height.try_into().ok()?)))
        .ok_or_else(|| unreadable("JPEG の見出しがありません"))?;
    check_size(width, height, MAX_IMAGE_SIDE)?;
    let pixels = decoder.decode().map_err(unreadable)?;
    Ok(Rgba {
        width,
        height,
        pixels,
    })
}

pub fn decode_annotated_png(bytes: &[u8]) -> Result<Rgba> {
    decode_png(bytes, MAX_ANNOTATED_SIDE)
}

pub fn png_size(bytes: &[u8]) -> Result<(u32, u32)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    let header = decoder.read_header_info().map_err(unreadable)?;
    Ok((header.width, header.height))
}

fn decode_png(bytes: &[u8], most: u32) -> Result<Rgba> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let header = decoder.read_header_info().map_err(unreadable)?;
    let (width, height) = (header.width, header.height);
    check_size(width, height, most)?;
    let mut reader = decoder.read_info().map_err(unreadable)?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| unreadable("PNG の大きさを計算できません"))?;
    let mut samples = vec![0; size];
    let frame = reader.next_frame(&mut samples).map_err(unreadable)?;
    samples.truncate(frame.buffer_size());
    let pixels = match frame.color_type {
        png::ColorType::Rgba => samples,
        png::ColorType::Rgb => expand(&samples, |&[r, g, b]| [r, g, b, u8::MAX]),
        png::ColorType::Grayscale => expand(&samples, |&[v]| [v, v, v, u8::MAX]),
        png::ColorType::GrayscaleAlpha => expand(&samples, |&[v, a]| [v, v, v, a]),
        png::ColorType::Indexed => return Err(unreadable("PNG の色を展開できません")),
    };
    Ok(Rgba {
        width,
        height,
        pixels,
    })
}

fn expand<const CHANNELS: usize>(
    samples: &[u8],
    pixel: impl Fn(&[u8; CHANNELS]) -> [u8; 4],
) -> Vec<u8> {
    samples.as_chunks().0.iter().flat_map(pixel).collect()
}

pub fn encode_png(image: &Rgba) -> Result<Vec<u8>> {
    let unwritable = |error: png::EncodingError| {
        Error::new(
            ErrorCode::Unavailable,
            format!("PNG を作成できません: {error}"),
        )
    };
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(unwritable)?;
    writer.write_image_data(&image.pixels).map_err(unwritable)?;
    writer.finish().map_err(unwritable)?;
    Ok(bytes)
}

type Decoded = Result<(FrameMeta, Rgba)>;

#[derive(Default)]
struct Desk {
    waiting: Option<(FrameMeta, Vec<u8>)>,
    newest: Option<Decoded>,
    closed: bool,
}

#[derive(Default)]
struct Shared {
    desk: Mutex<Desk>,
    changed: Condvar,
}

impl Shared {
    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn next_waiting(&self) -> Option<(FrameMeta, Vec<u8>)> {
        let mut desk = self.desk();
        loop {
            if desk.closed {
                return None;
            }
            if let Some(waiting) = desk.waiting.take() {
                return Some(waiting);
            }
            desk = self
                .changed
                .wait(desk)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

pub struct Decoder {
    shared: Arc<Shared>,
}

impl Decoder {
    pub fn start(wake: Arc<dyn Fn() + Send + Sync>) -> Decoder {
        Decoder::decoding_with(wake, decode)
    }

    fn decoding_with(
        wake: Arc<dyn Fn() + Send + Sync>,
        decode: impl Fn(ImageFormat, &[u8]) -> Result<Rgba> + Send + 'static,
    ) -> Decoder {
        let shared = Arc::new(Shared::default());
        let worker = shared.clone();
        thread::spawn(move || {
            while let Some((meta, bytes)) = worker.next_waiting() {
                let decoded = decode(meta.format, &bytes).map(|image| (meta, image));
                worker.desk().newest = Some(decoded);
                wake();
            }
        });
        Decoder { shared }
    }

    pub fn put(&self, meta: FrameMeta, bytes: Vec<u8>) {
        self.shared.desk().waiting = Some((meta, bytes));
        self.shared.changed.notify_one();
    }

    pub fn take(&self) -> Option<Result<(FrameMeta, Rgba)>> {
        self.shared.desk().newest.take()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.shared.desk().closed = true;
        self.shared.changed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use base64::Engine as _;

    use super::*;

    const LONGEST_WAIT: Duration = Duration::from_secs(20);

    fn meta(seq: u64, format: ImageFormat) -> FrameMeta {
        FrameMeta {
            seq,
            format,
            css_width: 390.0,
            css_height: 844.0,
            frozen: None,
            live: 1,
        }
    }

    fn image(width: u32, height: u32) -> Rgba {
        let pixels = (0..width * height)
            .flat_map(|at| [at as u8, (at * 7) as u8, (at * 13) as u8, 255])
            .collect();
        Rgba {
            width,
            height,
            pixels,
        }
    }

    fn png_of(color: png::ColorType, width: u32, height: u32, samples: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(color);
        if color == png::ColorType::Indexed {
            encoder.set_palette(vec![10, 20, 30, 40, 50, 60]);
        }
        encoder
            .write_header()
            .unwrap()
            .write_image_data(samples)
            .unwrap();
        bytes
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        let encoder = png::Encoder::new(&mut bytes, width, height);
        drop(encoder.write_header().unwrap());
        bytes
    }

    fn jpeg() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode(JPEG_16X8_RED)
            .unwrap()
    }

    #[test]
    fn a_png_survives_a_round_trip() {
        let picture = image(5, 3);
        let bytes = encode_png(&picture).unwrap();
        assert_eq!(decode(ImageFormat::Png, &bytes).unwrap(), picture);
    }

    #[test]
    fn every_png_colour_type_becomes_rgba() {
        for (color, samples, pixels) in [
            (
                png::ColorType::Rgb,
                vec![1, 2, 3, 4, 5, 6],
                [1, 2, 3, 255, 4, 5, 6, 255],
            ),
            (
                png::ColorType::Grayscale,
                vec![9, 8],
                [9, 9, 9, 255, 8, 8, 8, 255],
            ),
            (
                png::ColorType::GrayscaleAlpha,
                vec![9, 100, 8, 0],
                [9, 9, 9, 100, 8, 8, 8, 0],
            ),
            (
                png::ColorType::Indexed,
                vec![1, 0],
                [40, 50, 60, 255, 10, 20, 30, 255],
            ),
        ] {
            let decoded = decode(ImageFormat::Png, &png_of(color, 2, 1, &samples)).unwrap();
            assert_eq!(decoded.pixels, pixels, "{color:?}");
        }
    }

    #[test]
    fn a_jpeg_is_decoded_to_opaque_rgba() {
        let decoded = decode(ImageFormat::Jpeg, &jpeg()).unwrap();
        assert_eq!((decoded.width, decoded.height), (16, 8));
        assert_eq!(decoded.pixels.len(), 16 * 8 * 4);
        for pixel in decoded.pixels.chunks_exact(4) {
            assert!(
                pixel[0] > 200 && pixel[1] < 60 && pixel[2] < 60,
                "{pixel:?}"
            );
            assert_eq!(pixel[3], 255);
        }
    }

    #[test]
    fn a_picture_over_the_side_limit_is_refused_from_its_header() {
        for (width, height) in [(MAX_IMAGE_SIDE + 1, 1), (1, MAX_IMAGE_SIDE + 1)] {
            let error = decode(ImageFormat::Png, &png_header(width, height)).unwrap_err();
            assert_eq!(error.code, ErrorCode::TooLarge);
        }
        let mut bytes = jpeg();
        let size = bytes
            .windows(2)
            .position(|marker| marker == [0xff, 0xc0])
            .unwrap()
            + 5;
        bytes[size..size + 2].copy_from_slice(&(MAX_IMAGE_SIDE as u16 + 1).to_be_bytes());
        let error = decode(ImageFormat::Jpeg, &bytes).unwrap_err();
        assert_eq!(error.code, ErrorCode::TooLarge);
    }

    #[test]
    fn broken_bytes_are_an_error() {
        let mut cut = encode_png(&image(40, 40)).unwrap();
        cut.truncate(cut.len() / 2);
        for (format, bytes) in [
            (ImageFormat::Png, &cut[..]),
            (ImageFormat::Png, b"not a picture"),
            (ImageFormat::Jpeg, b"not a picture"),
            (ImageFormat::Jpeg, b""),
        ] {
            let error = decode(format, bytes).unwrap_err();
            assert_eq!(error.code, ErrorCode::Unavailable, "{format:?}");
        }
    }

    #[test]
    fn pixels_that_do_not_fill_the_picture_are_not_encoded() {
        let mut picture = image(4, 4);
        picture.pixels.truncate(10);
        assert!(encode_png(&picture).is_err());
    }

    #[test]
    fn of_ten_frames_put_while_the_decoder_is_busy_two_are_decoded() {
        let (woken, wakes) = mpsc::channel();
        let (started, starts) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let decoder = Decoder::decoding_with(
            Arc::new(move || woken.send(()).unwrap()),
            move |_, bytes| {
                started.send(bytes[0]).unwrap();
                held.recv().unwrap();
                Ok(image(1, 1))
            },
        );
        decoder.put(meta(1, ImageFormat::Png), vec![1]);
        assert_eq!(starts.recv_timeout(LONGEST_WAIT), Ok(1));
        for seq in 2..=10 {
            decoder.put(meta(seq, ImageFormat::Png), vec![seq as u8]);
        }
        release.send(()).unwrap();
        wakes.recv_timeout(LONGEST_WAIT).unwrap();
        assert_eq!(starts.recv_timeout(LONGEST_WAIT), Ok(10));
        release.send(()).unwrap();
        wakes.recv_timeout(LONGEST_WAIT).unwrap();
        assert_eq!(decoder.take().unwrap().unwrap().0.seq, 10);
        assert!(decoder.take().is_none());
        assert!(starts.try_recv().is_err());
    }

    #[test]
    fn a_frame_that_cannot_be_decoded_is_reported_and_the_next_one_is_shown() {
        let (woken, wakes) = mpsc::channel();
        let decoder = Decoder::start(Arc::new(move || woken.send(()).unwrap()));
        decoder.put(meta(1, ImageFormat::Jpeg), b"broken".to_vec());
        wakes.recv_timeout(LONGEST_WAIT).unwrap();
        assert!(decoder.take().unwrap().is_err());
        let picture = image(3, 2);
        decoder.put(meta(2, ImageFormat::Png), encode_png(&picture).unwrap());
        wakes.recv_timeout(LONGEST_WAIT).unwrap();
        let (taken, decoded) = decoder.take().unwrap().unwrap();
        assert_eq!((taken.seq, decoded), (2, picture));
    }

    #[test]
    fn a_dropped_decoder_ends_its_thread() {
        let alive = Arc::new(());
        let held = alive.clone();
        let decoder = Decoder::start(Arc::new(move || {
            let _keeps = &held;
        }));
        drop(decoder);
        let deadline = std::time::Instant::now() + LONGEST_WAIT;
        while Arc::strong_count(&alive) > 1 {
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
    }

    const JPEG_16X8_RED: &str = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDABALDA4MChAODQ4SERATGCgaGBYWGDEjJR0oOjM9PDkzODdASFxOQERXRTc4UG1RV19iZ2hnPk1xeXBkeFxlZ2P/2wBDARESEhgVGC8aGi9jQjhCY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2NjY2P/wAARCAAIABADASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAX/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFQEBAQAAAAAAAAAAAAAAAAAABQb/xAAUEQEAAAAAAAAAAAAAAAAAAAAA/9oADAMBAAIRAxEAPwCQAPWL/9k=";
}
