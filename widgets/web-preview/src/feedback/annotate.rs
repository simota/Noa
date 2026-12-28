use crate::frame::Rgba;
use crate::model::{Annotation, CssRect};

#[derive(Clone, Copy, Debug)]
pub struct Overlay<'a> {
    pub annotations: &'a [Annotation],
    pub hover: Option<CssRect>,
    pub drag: Option<CssRect>,
}

type Color = [u8; 3];

const LIGHT: Color = [255, 255, 255];
const NOTED: Color = [190, 18, 60];
const RAISED: Color = [15, 118, 110];
const PICKING: Color = [29, 78, 216];

const EDGE_CSS: f64 = 2.0;
const EDGE_PIXELS: (f64, f64) = (2.0, 8.0);
const DOT_CSS: f64 = 2.5;
const DOT_PIXELS: (f64, f64) = (3.0, 10.0);

pub const CLICK_RADIUS_CSS: f64 = 16.0;

const DIGIT_WIDTH: u32 = 3;
const DIGIT_HEIGHT: u32 = 5;
const DIGITS: [[u8; DIGIT_HEIGHT as usize]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl Area {
    fn sized(left: u32, top: u32, width: u32, height: u32) -> Self {
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    fn grown(self, by: u32, image: &Rgba) -> Self {
        Self {
            left: self.left.saturating_sub(by),
            top: self.top.saturating_sub(by),
            right: (self.right + by).min(image.width),
            bottom: (self.bottom + by).min(image.height),
        }
    }

    fn shrunk(self, by: u32) -> Self {
        Self {
            left: self.left + by,
            top: self.top + by,
            right: self.right.saturating_sub(by),
            bottom: self.bottom.saturating_sub(by),
        }
    }

    fn meets(&self, other: &Area) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }
}

fn color_of(annotation: &Annotation) -> Color {
    match annotation.review.is_raised_by_the_agent() {
        true => RAISED,
        false => NOTED,
    }
}

pub fn draw(image: &mut Rgba, css_width: f64, overlay: &Overlay<'_>) {
    let scale = f64::from(image.width) / css_width;
    let pixels = |css: f64, (least, most): (f64, f64)| (css * scale).round().clamp(least, most);
    let edge = pixels(EDGE_CSS, EDGE_PIXELS) as u32;
    let dot = pixels(DOT_CSS, DOT_PIXELS) as u32;

    let mut numbered = Vec::new();
    for (annotation, number) in overlay.annotations.iter().zip(1..) {
        if let Some(area) = on_image(image, scale, annotation.mark.rect()) {
            let color = color_of(annotation);
            numbered.push((outline(image, area, edge, color), number, color));
        }
    }
    for rect in [overlay.hover, overlay.drag].into_iter().flatten() {
        if let Some(area) = on_image(image, scale, rect) {
            outline(image, area, edge, PICKING);
        }
    }
    let mut badges = Vec::new();
    for (outlined, number, color) in numbered {
        let area = free_place(image, outlined, badge_size(number, dot), &badges);
        badge(image, area, number, dot, color);
        badges.push(area);
    }
}

pub fn draw_click(image: &mut Rgba, css_width: f64, (x, y): (f64, f64), rings_inside: usize) {
    let scale = f64::from(image.width) / css_width;
    let edge = (EDGE_CSS * scale)
        .round()
        .clamp(EDGE_PIXELS.0, EDGE_PIXELS.1);
    let (x, y, radius) = (x * scale, y * scale, CLICK_RADIUS_CSS * scale);
    let radius = radius * (1.0 + rings_inside as f64 / 2.0);
    let reach = radius + 2.0 * edge;
    let within = |from: f64, most: u32| from.clamp(0.0, f64::from(most)) as u32;
    for row in within(y - reach, image.height)..within(y + reach + 1.0, image.height) {
        for column in within(x - reach, image.width)..within(x + reach + 1.0, image.width) {
            let away = (f64::from(column) - x).hypot(f64::from(row) - y);
            let from_the_ring = (away - radius).abs();
            let color = if from_the_ring <= edge / 2.0 || away <= edge {
                NOTED
            } else if from_the_ring <= 1.5 * edge {
                LIGHT
            } else {
                continue;
            };
            fill(image, Area::sized(column, row, 1, 1), color);
        }
    }
}

pub fn shows(image: &Rgba, css_width: f64, rect: CssRect) -> bool {
    on_image(image, f64::from(image.width) / css_width, rect).is_some()
}

fn on_image(image: &Rgba, scale: f64, rect: CssRect) -> Option<Area> {
    let pixel = |css: f64, most: u32| (css * scale).round().clamp(0.0, f64::from(most)) as u32;
    let area = Area {
        left: pixel(rect.x, image.width),
        top: pixel(rect.y, image.height),
        right: pixel(rect.x + rect.width, image.width),
        bottom: pixel(rect.y + rect.height, image.height),
    };
    (area.left < area.right && area.top < area.bottom).then_some(area)
}

fn outline(image: &mut Rgba, area: Area, edge: u32, dark: Color) -> Area {
    let outer = area.grown(edge, image);
    ring(image, outer, edge, LIGHT);
    ring(image, outer.shrunk(edge), edge, dark);
    outer
}

fn ring(image: &mut Rgba, area: Area, edge: u32, color: Color) {
    let inner = area.shrunk(edge);
    let sides = [
        Area {
            bottom: inner.top,
            ..area
        },
        Area {
            top: inner.bottom.max(area.top),
            ..area
        },
        Area {
            right: inner.left,
            ..area
        },
        Area {
            left: inner.right.max(area.left),
            ..area
        },
    ];
    for side in sides {
        let within = Area {
            right: side.right.min(area.right),
            bottom: side.bottom.min(area.bottom),
            ..side
        };
        fill(image, within, color);
    }
}

fn fill(image: &mut Rgba, area: Area, [red, green, blue]: Color) {
    let right = area.right.min(image.width) as usize;
    let left = (area.left as usize).min(right);
    for y in area.top..area.bottom.min(image.height) {
        let row = y as usize * image.width as usize;
        let row = &mut image.pixels[(row + left) * 4..(row + right) * 4];
        for pixel in row.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[red, green, blue, u8::MAX]);
        }
    }
}

fn digits(number: u32) -> Vec<usize> {
    number
        .to_string()
        .bytes()
        .map(|digit| usize::from(digit - b'0'))
        .collect()
}

fn badge_size(number: u32, dot: u32) -> (u32, u32) {
    let count = digits(number).len() as u32;
    let across = count * (DIGIT_WIDTH + 1) + 3;
    (across * dot, (DIGIT_HEIGHT + 4) * dot)
}

fn free_place(image: &Rgba, outlined: Area, (width, height): (u32, u32), taken: &[Area]) -> Area {
    let first = Area::sized(
        outlined.left.min(image.width.saturating_sub(width)),
        outlined.top.saturating_sub(height),
        width,
        height,
    );
    let lefts = [first.left, 0].into_iter().chain(
        taken
            .iter()
            .flat_map(|badge| [Some(badge.right), badge.left.checked_sub(width)])
            .flatten(),
    );
    let tops = [first.top, 0].into_iter().chain(
        taken
            .iter()
            .flat_map(|badge| [Some(badge.bottom), badge.top.checked_sub(height)])
            .flatten(),
    );
    tops.flat_map(|top| {
        lefts
            .clone()
            .map(move |left| Area::sized(left, top, width, height))
    })
    .filter(|place| place.right <= image.width && place.bottom <= image.height)
    .filter(|place| !taken.iter().any(|badge| badge.meets(place)))
    .min_by_key(|place| {
        (
            place.top.abs_diff(first.top),
            place.left.abs_diff(first.left),
        )
    })
    .unwrap_or(first)
}

fn badge(image: &mut Rgba, area: Area, number: u32, dot: u32, color: Color) {
    fill(image, area, LIGHT);
    fill(image, area.shrunk(dot), color);
    let mut left = area.left + 2 * dot;
    for digit in digits(number) {
        for (row, bits) in (0..).zip(DIGITS[digit]) {
            for column in (0..DIGIT_WIDTH).filter(|column| bits >> (2 - column) & 1 == 1) {
                let at = Area::sized(left + column * dot, area.top + (2 + row) * dot, dot, dot);
                fill(image, at, LIGHT);
            }
        }
        left += (DIGIT_WIDTH + 1) * dot;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::MAX_ANNOTATIONS;
    use crate::model::Mark;
    use crate::review::Review;

    const GREY: Color = [128, 128, 128];

    fn image(width: u32, height: u32, color: Color) -> Rgba {
        let [red, green, blue] = color;
        Rgba {
            width,
            height,
            pixels: [red, green, blue, 255].repeat((width * height) as usize),
        }
    }

    fn at(image: &Rgba, x: u32, y: u32) -> Color {
        let start = ((y * image.width + x) * 4) as usize;
        image.pixels[start..start + 3].try_into().unwrap()
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> CssRect {
        CssRect {
            x,
            y,
            width,
            height,
        }
    }

    fn region(area: CssRect) -> Annotation {
        Annotation {
            id: 1_798_000_000_000,
            frame: 1,
            mark: Mark::Region(area),
            comment: String::new(),
            review: Default::default(),
        }
    }

    fn noted(annotations: &[Annotation]) -> Overlay<'_> {
        Overlay {
            annotations,
            hover: None,
            drag: None,
        }
    }

    fn count(image: &Rgba, color: Color) -> usize {
        let [red, green, blue] = color;
        image
            .pixels
            .chunks_exact(4)
            .filter(|pixel| **pixel == [red, green, blue, 255])
            .count()
    }

    #[test]
    fn an_outline_has_a_light_and_a_dark_edge_on_any_page() {
        for page in [[255, 255, 255], [0, 0, 0], GREY] {
            let mut picture = image(200, 200, page);
            draw(
                &mut picture,
                200.0,
                &noted(&[region(rect(50.0, 80.0, 100.0, 60.0))]),
            );
            let across: Vec<Color> = (46..56).map(|x| at(&picture, x, 120)).collect();
            assert_eq!(
                across,
                [
                    page, page, LIGHT, LIGHT, NOTED, NOTED, page, page, page, page
                ]
            );
        }
    }

    #[test]
    fn a_rectangle_is_scaled_by_the_width_of_the_picture() {
        for (width, scale) in [(200, 1), (400, 2), (800, 4)] {
            let mut picture = image(width, width, GREY);
            let overlay = Overlay {
                annotations: &[],
                hover: Some(rect(50.0, 60.0, 80.0, 40.0)),
                drag: None,
            };
            draw(&mut picture, 200.0, &overlay);
            let (x, y) = (50 * scale, 60 * scale);
            let (right, bottom) = (130 * scale - 1, 100 * scale - 1);
            for (x, y) in [(x, y), (right, y), (x, bottom), (right, bottom)] {
                assert_eq!(at(&picture, x, y), PICKING, "{width}: {x}, {y}");
            }
            assert_eq!(at(&picture, x - 1, y), LIGHT);
            assert_eq!(at(&picture, right + 1, bottom), LIGHT);
            assert_eq!(at(&picture, 90 * scale, 80 * scale), GREY);
        }
    }

    #[test]
    fn a_rectangle_is_clipped_to_the_picture() {
        let mut picture = image(100, 100, GREY);
        let overlay = Overlay {
            annotations: &[],
            hover: Some(rect(-50.0, -50.0, 1_000.0, 1_000.0)),
            drag: None,
        };
        draw(&mut picture, 100.0, &overlay);
        for (x, y) in [(0, 0), (99, 0), (0, 99), (99, 99)] {
            assert_eq!(at(&picture, x, y), LIGHT);
        }
        assert_eq!(at(&picture, 2, 50), PICKING);
        assert_eq!(at(&picture, 97, 50), PICKING);
        assert_eq!(at(&picture, 50, 50), GREY);
    }

    #[test]
    fn nothing_is_drawn_for_a_mark_outside_the_picture_or_without_an_area() {
        let untouched = image(100, 100, GREY);
        for outside in [
            rect(100.0, 10.0, 50.0, 50.0),
            rect(-60.0, 10.0, 50.0, 50.0),
            rect(10.0, 400.0, 50.0, 50.0),
            rect(10.0, 10.0, 0.0, 20.0),
            rect(f64::INFINITY, f64::NAN, 5.0, 5.0),
        ] {
            let mut picture = untouched.clone();
            draw(&mut picture, 100.0, &noted(&[region(outside)]));
            assert_eq!(picture, untouched, "{outside:?}");
        }
    }

    fn number_shown(image: &Rgba, area: Area, dot: u32) -> Vec<[u8; 5]> {
        let count = (area.right - area.left) / dot / (DIGIT_WIDTH + 1);
        (0..count)
            .map(|digit| {
                std::array::from_fn(|row| {
                    (0..DIGIT_WIDTH).fold(0, |bits, column| {
                        let x = area.left + (2 + digit * (DIGIT_WIDTH + 1) + column) * dot;
                        let y = area.top + (2 + row as u32) * dot;
                        bits << 1 | u8::from(at(image, x, y) == LIGHT)
                    })
                })
            })
            .collect()
    }

    #[test]
    fn a_badge_shows_the_place_of_the_annotation_in_the_list() {
        let marks: Vec<Annotation> = (0..12)
            .map(|row| region(rect(100.0, 60.0 + 60.0 * f64::from(row), 200.0, 20.0)))
            .collect();
        let mut picture = image(400, 800, GREY);
        draw(&mut picture, 400.0, &noted(&marks));
        let dot = 3;
        for (number, expected) in [(1, vec![1]), (9, vec![9]), (12, vec![1, 2])] {
            let (width, height) = badge_size(number, dot);
            let top = 60 * number - EDGE_CSS as u32 - height;
            let shown = number_shown(
                &picture,
                Area::sized(100 - EDGE_CSS as u32, top, width, height),
                dot,
            );
            let expected: Vec<[u8; 5]> = expected.into_iter().map(|digit| DIGITS[digit]).collect();
            assert_eq!(shown, expected, "{number}");
        }
    }

    #[test]
    fn a_mark_of_an_agent_has_a_colour_of_its_own() {
        for (review, own, other) in [
            (Review::default(), NOTED, RAISED),
            (Review::raised(), RAISED, NOTED),
        ] {
            let mark = Annotation {
                review,
                ..region(rect(100.0, 60.0, 200.0, 40.0))
            };
            let mut picture = image(400, 200, GREY);
            draw(&mut picture, 400.0, &noted(&[mark]));
            assert_eq!(count(&picture, other), 0);
            let edges = 2 * (200 + 40) * EDGE_CSS as usize;
            assert!(count(&picture, own) > edges, "an outline and a badge");
        }
    }

    #[test]
    fn badges_of_marks_on_one_element_do_not_cover_each_other() {
        let same = region(rect(0.0, 0.0, 100.0, 100.0));
        let marks = vec![same; 3];
        let mut together = image(100, 100, GREY);
        draw(&mut together, 100.0, &noted(&marks));
        let (width, height) = badge_size(1, 3);
        for (number, left) in [(1, 0), (2, width), (3, 2 * width)] {
            let shown = number_shown(&together, Area::sized(left, 0, width, height), 3);
            assert_eq!(shown, [DIGITS[number]]);
        }
    }

    #[test]
    fn badges_in_every_corner_of_a_full_size_picture_stay_readable() {
        let (width, height) = (390, 844);
        for (x, y) in [(0.0, 0.0), (370.0, 0.0), (0.0, 824.0), (370.0, 824.0)] {
            let marks = vec![region(rect(x, y, 20.0, 20.0)); MAX_ANNOTATIONS];
            let mut picture = image(width, height, GREY);
            draw(&mut picture, f64::from(width), &noted(&marks));
            let mut places = Vec::new();
            for number in 1..=MAX_ANNOTATIONS as u32 {
                let (across, down) = badge_size(number, 3);
                let expected: Vec<_> = digits(number).into_iter().map(|d| DIGITS[d]).collect();
                let found = (0..=height - down)
                    .flat_map(|top| (0..=width - across).map(move |left| (left, top)))
                    .map(|(left, top)| Area::sized(left, top, across, down))
                    .find(|place| {
                        is_whole_badge(&picture, *place, 3)
                            && number_shown(&picture, *place, 3) == expected
                    });
                places.push(found.unwrap_or_else(|| panic!("{number} at {x}, {y}")));
            }
            while let Some(place) = places.pop() {
                assert!(!places.iter().any(|other| other.meets(&place)));
            }
        }
    }

    fn is_whole_badge(image: &Rgba, area: Area, dot: u32) -> bool {
        let inner = area.shrunk(dot);
        let (right, bottom) = (area.right - 1, area.bottom - 1);
        at(image, area.left, area.top) == LIGHT
            && at(image, right, bottom) == LIGHT
            && (area.left..=right)
                .all(|x| [area.top, bottom].map(|y| at(image, x, y)) == [LIGHT; 2])
            && (area.top..=bottom)
                .all(|y| [area.left, right].map(|x| at(image, x, y)) == [LIGHT; 2])
            && (inner.left..inner.right)
                .all(|x| [inner.top, inner.bottom - 1].map(|y| at(image, x, y)) == [NOTED; 2])
            && (inner.top..inner.bottom)
                .all(|y| [inner.left, inner.right - 1].map(|x| at(image, x, y)) == [NOTED; 2])
    }

    #[test]
    fn a_picture_smaller_than_a_badge_and_a_mark_at_its_corner_stay_in_bounds() {
        for size in [1, 5, 20, 40] {
            let mut picture = image(size, size, GREY);
            let corner = f64::from(size) - 1.0;
            let marks = vec![region(rect(corner, corner, 1.0, 1.0)); 3];
            draw(&mut picture, f64::from(size), &noted(&marks));
            assert_eq!(picture.pixels.len(), (size * size * 4) as usize);
            assert!(count(&picture, LIGHT) + count(&picture, NOTED) > 0);
        }
    }
}
