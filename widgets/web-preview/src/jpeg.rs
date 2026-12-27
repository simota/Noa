use std::f32::consts::PI;
use std::sync::LazyLock;

use crate::frame::Rgba;

const SIDE: usize = 8;
const CELLS: usize = SIDE * SIDE;
const ZIGZAG: [u8; CELLS] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];
// ITU-T T.81 (09/92), Table K.1
const QUANTIZATION_AT_QUALITY_50: [u32; CELLS] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const PERCENT_OF_QUALITY_50: u32 = 20;
// ITU-T T.81 (09/92), Table K.3
const DC_LENGTHS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_SYMBOLS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
// ITU-T T.81 (09/92), Table K.5
const AC_LENGTHS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_SYMBOLS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];
const SIXTEEN_ZEROES: u8 = 0xf0;
const END_OF_BLOCK: u8 = 0;

type Codes = [(u16, u8); 256];

struct Tables {
    quantization: [u8; CELLS],
    cosines: [[f32; SIDE]; SIDE],
    dc: Codes,
    ac: Codes,
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| Tables {
    quantization: QUANTIZATION_AT_QUALITY_50
        .map(|step| (step * PERCENT_OF_QUALITY_50).div_ceil(100) as u8),
    cosines: std::array::from_fn(|wave| {
        let weight = if wave == 0 { 0.125f32 } else { 0.25 }.sqrt();
        std::array::from_fn(|at| {
            weight * ((2 * at + 1) as f32 * wave as f32 * PI / (2 * SIDE) as f32).cos()
        })
    }),
    dc: codes(&DC_LENGTHS, &DC_SYMBOLS),
    ac: codes(&AC_LENGTHS, &AC_SYMBOLS),
});

fn codes(lengths: &[u8; 16], symbols: &[u8]) -> Codes {
    let mut codes = [(0, 0); 256];
    let mut symbols = symbols.iter();
    let mut code = 0;
    for (length, count) in (1..).zip(lengths) {
        for &symbol in symbols.by_ref().take(usize::from(*count)) {
            codes[usize::from(symbol)] = (code, length);
            code += 1;
        }
        code <<= 1;
    }
    codes
}

struct Bits {
    bytes: Vec<u8>,
    pending: u32,
    count: u8,
}

impl Bits {
    fn put(&mut self, (value, length): (u16, u8)) {
        self.pending = self.pending << length | u32::from(value);
        self.count += length;
        while self.count >= 8 {
            self.count -= 8;
            let byte = (self.pending >> self.count) as u8;
            self.bytes.push(byte);
            if byte == 0xff {
                self.bytes.push(0);
            }
        }
        self.pending &= (1 << self.count) - 1;
    }

    fn put_number(&mut self, codes: &Codes, zeroes_before: u8, number: i32) {
        let length = (i32::BITS - number.unsigned_abs().leading_zeros()) as u8;
        self.put(codes[usize::from(zeroes_before << 4 | length)]);
        let value = if number < 0 {
            number + (1 << length) - 1
        } else {
            number
        };
        self.put((value as u16, length));
    }

    fn put_block(&mut self, tables: &Tables, numbers: &[i32; CELLS], previous: i32) {
        self.put_number(&tables.dc, 0, numbers[0] - previous);
        let mut zeroes = 0;
        for &number in &numbers[1..] {
            if number == 0 {
                zeroes += 1;
                continue;
            }
            while zeroes >= 16 {
                self.put(tables.ac[usize::from(SIXTEEN_ZEROES)]);
                zeroes -= 16;
            }
            self.put_number(&tables.ac, zeroes, number);
            zeroes = 0;
        }
        if zeroes > 0 {
            self.put(tables.ac[usize::from(END_OF_BLOCK)]);
        }
    }
}

fn transformed(tables: &Tables, samples: &[f32; CELLS]) -> [i32; CELLS] {
    let across = |from: &[f32; CELLS]| -> [f32; CELLS] {
        std::array::from_fn(|cell| {
            let row = &from[cell % SIDE * SIDE..][..SIDE];
            let waves = &tables.cosines[cell / SIDE];
            row.iter()
                .zip(waves)
                .map(|(sample, wave)| sample * wave)
                .sum()
        })
    };
    let waves = across(&across(samples));
    ZIGZAG.map(|cell| {
        let cell = usize::from(cell);
        (waves[cell] / f32::from(tables.quantization[cell])).round() as i32
    })
}

fn luma_and_chroma(pixel: &[u8]) -> [f32; 3] {
    let [red, green, blue] = [pixel[0], pixel[1], pixel[2]].map(f32::from);
    [
        0.299 * red + 0.587 * green + 0.114 * blue - 128.0,
        -0.168_736 * red - 0.331_264 * green + 0.5 * blue,
        0.5 * red - 0.418_688 * green - 0.081_312 * blue,
    ]
}

fn segment(bytes: &mut Vec<u8>, marker: u8, parts: &[&[u8]]) {
    let length = 2 + parts.iter().map(|part| part.len()).sum::<usize>();
    bytes.extend([0xff, marker]);
    bytes.extend((length as u16).to_be_bytes());
    parts.iter().for_each(|part| bytes.extend(*part));
}

pub fn encode(image: &Rgba) -> Vec<u8> {
    let tables = &*TABLES;
    let (width, height) = (image.width as usize, image.height as usize);
    let mut bytes = vec![0xff, 0xd8];
    segment(&mut bytes, 0xe0, &[b"JFIF\0", &[1, 1, 0, 0, 1, 0, 1, 0, 0]]);
    let steps = ZIGZAG.map(|cell| tables.quantization[usize::from(cell)]);
    segment(&mut bytes, 0xdb, &[&[0], &steps]);
    let sides = [(height as u16).to_be_bytes(), (width as u16).to_be_bytes()].concat();
    let components = [3, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0];
    segment(&mut bytes, 0xc0, &[&[8], &sides, &components]);
    segment(&mut bytes, 0xc4, &[&[0x00], &DC_LENGTHS, &DC_SYMBOLS]);
    segment(&mut bytes, 0xc4, &[&[0x10], &AC_LENGTHS, &AC_SYMBOLS]);
    segment(&mut bytes, 0xda, &[&[3, 1, 0, 2, 0, 3, 0, 0, 63, 0]]);

    let mut bits = Bits {
        bytes,
        pending: 0,
        count: 0,
    };
    let mut previous = [0; 3];
    for top in (0..height).step_by(SIDE) {
        for left in (0..width).step_by(SIDE) {
            let mut samples = [[0.0; CELLS]; 3];
            for cell in 0..CELLS {
                let x = (left + cell % SIDE).min(width - 1);
                let y = (top + cell / SIDE).min(height - 1);
                let colour = luma_and_chroma(&image.pixels[(y * width + x) * 4..][..4]);
                for (samples, value) in samples.iter_mut().zip(colour) {
                    samples[cell] = value;
                }
            }
            for (samples, previous) in samples.iter().zip(&mut previous) {
                let numbers = transformed(tables, samples);
                bits.put_block(tables, &numbers, *previous);
                *previous = numbers[0];
            }
        }
    }
    bits.put((0x7f, 7));
    bits.bytes.extend([0xff, 0xd9]);
    bits.bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame;
    use crate::model::ImageFormat;

    #[test]
    fn a_picture_survives_the_encoder_at_every_size() {
        for (width, height) in [(1, 1), (8, 8), (17, 9), (200, 133)] {
            let pixels = (0..width * height).flat_map(|at| {
                let (x, y) = (at % width, at / width);
                let in_a_box = x > width / 2 && y > height / 3;
                if in_a_box {
                    [200, 30, 30, 255]
                } else {
                    [(x * 255 / width) as u8, (y * 255 / height) as u8, 90, 255]
                }
            });
            let picture = Rgba {
                width,
                height,
                pixels: pixels.collect(),
            };
            let read = frame::decode(ImageFormat::Jpeg, &encode(&picture)).unwrap();
            assert_eq!((read.width, read.height), (width, height));
            let off: u64 = picture
                .pixels
                .iter()
                .zip(&read.pixels)
                .map(|(&was, &is)| u64::from(was.abs_diff(is)))
                .sum();
            let mean = off as f64 / picture.pixels.len() as f64;
            assert!(mean < 3.0, "{width}x{height}: {mean}");
        }
    }
}
