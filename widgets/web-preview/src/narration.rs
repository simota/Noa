use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::thread;

use crate::error::{Error, ErrorCode, Result};
use crate::feedback::annotate::{self, Overlay};
use crate::frame::{self, Rgba};
use crate::model::{Annotation, Click, CssRect, ImageFormat, Mark, Note, Scene, Story, Viewport};
use crate::movie::Movie;
use crate::{caption, jpeg};

const CLICK_IS_SHOWN_FOR_MS: u32 = 700;
const GAP: u32 = 16;
const MEMORY_FOR_FRAMES: usize = 512 * 1024 * 1024;
const MOST_BYTES_OF_A_PICTURE: u64 = 128 * 1024 * 1024;
const MOST_PIXELS_OF_A_PICTURE: u64 = 8_192 * 8_192;
const BYTES_WITH_THE_HEADER: u64 = 1024 * 1024;
const PICTURES_OF_A_FRAME: usize = 3;
const LEAST_LABEL_WIDTH: f32 = 80.0;

fn lines(notes: &[Note]) -> Vec<String> {
    let numbered = (1..).zip(notes);
    numbered
        .map(|(number, note)| format!("{number}  {}", note.text))
        .collect()
}

fn draw_boxes(image: &mut Rgba, css_width: f64, notes: &[Note]) {
    let nowhere = CssRect {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };
    let annotations: Vec<Annotation> = notes
        .iter()
        .map(|note| Annotation {
            id: 0,
            frame: 0,
            mark: Mark::Region(note.rect.unwrap_or(nowhere)),
            comment: String::new(),
            review: Default::default(),
        })
        .collect();
    let overlay = Overlay {
        annotations: &annotations,
        hover: None,
        drag: None,
    };
    annotate::draw(image, css_width, &overlay);
}

fn put_below(image: &mut Rgba, strip: Option<&Rgba>, height: u32) {
    let row = image.width as usize * 4;
    let end = image.pixels.len() + height as usize * row;
    if let Some(strip) = strip {
        image.pixels.extend(&strip.pixels);
    }
    let bare = (end - image.pixels.len()) / 4;
    image.pixels.extend(caption::BACKGROUND.repeat(bare));
    image.height += height;
}

pub fn picture(mut image: Rgba, css_width: f64, dots: f32, notes: &[Note]) -> Result<Rgba> {
    draw_boxes(&mut image, css_width, notes);
    let strip = caption::strip(&lines(notes), image.width, dots)?;
    put_below(&mut image, Some(&strip), strip.height);
    Ok(image)
}

fn scene_at(story: &Story, at_ms: u32) -> Option<usize> {
    let begun = story.scenes.partition_point(|scene| scene.at_ms <= at_ms);
    begun.checked_sub(1)
}

fn clicks_at(story: &Story, at_ms: u32) -> Vec<usize> {
    let clicks = story.clicks.iter().enumerate();
    clicks
        .filter(|(_, click)| (click.at_ms..click.at_ms + CLICK_IS_SHOWN_FOR_MS).contains(&at_ms))
        .map(|(number, _)| number)
        .collect()
}

pub fn drawn_at(story: &Story, at_ms: u32) -> (Option<usize>, Vec<usize>) {
    (scene_at(story, at_ms), clicks_at(story, at_ms))
}

struct Strip {
    png: Vec<u8>,
    height: u32,
}

pub struct Narration<'a> {
    story: &'a Story,
    strips: Vec<Option<Arc<Strip>>>,
    strip_height: u32,
}

impl<'a> Narration<'a> {
    pub fn new(story: &'a Story, width: u32) -> Result<Narration<'a>> {
        let mut drawn: HashMap<Vec<String>, Arc<Strip>> = HashMap::new();
        let mut strip_of = |scene: &Scene| {
            let texts = lines(&scene.notes);
            if texts.is_empty() {
                return Ok(None);
            }
            if let Some(strip) = drawn.get(&texts) {
                return Ok(Some(strip.clone()));
            }
            let image = caption::strip(&texts, width, 1.0)?;
            let strip = Arc::new(Strip {
                height: image.height,
                png: frame::encode_png(&image)?,
            });
            drawn.insert(texts, strip.clone());
            Ok(Some(strip))
        };
        let strips = story
            .scenes
            .iter()
            .map(&mut strip_of)
            .collect::<Result<Vec<_>>>()?;
        let highest = strips.iter().flatten().map(|strip| strip.height).max();
        Ok(Narration {
            story,
            strip_height: highest.unwrap_or(0),
            strips,
        })
    }

    pub fn at(&self, at_ms: u32, jpeg: &[u8]) -> Result<Rgba> {
        self.drawn_on(frame::decode(ImageFormat::Jpeg, jpeg)?, at_ms)
    }

    fn drawn_on(&self, mut image: Rgba, at_ms: u32) -> Result<Rgba> {
        let (number, clicks) = drawn_at(self.story, at_ms);
        if let Some(scene) = number.map(|number| &self.story.scenes[number]) {
            draw_boxes(&mut image, scene.css_width, &scene.notes);
        }
        let clicks: Vec<Click> = clicks
            .into_iter()
            .map(|number| self.story.clicks[number])
            .collect();
        for (number, click) in clicks.iter().enumerate() {
            let is_at_the_same_place = |earlier: &&Click| {
                (earlier.x - click.x).hypot(earlier.y - click.y) < annotate::CLICK_RADIUS_CSS
            };
            let rings_inside = clicks[..number].iter().filter(is_at_the_same_place).count();
            let place = (click.x, click.y);
            annotate::draw_click(&mut image, click.css_width, place, rings_inside);
        }
        let strip = number.and_then(|number| self.strips[number].as_deref());
        let strip = strip
            .map(|strip| frame::decode(ImageFormat::Png, &strip.png))
            .transpose()?;
        put_below(&mut image, strip.as_ref(), self.strip_height);
        Ok(image)
    }

    fn moments(&self, movie: &Movie) -> Vec<u32> {
        let clicks = self
            .story
            .clicks
            .iter()
            .flat_map(|click| [click.at_ms, click.at_ms + CLICK_IS_SHOWN_FOR_MS]);
        let scenes = self.story.scenes.iter().map(|scene| scene.at_ms);
        let moments: BTreeSet<u32> = movie.starts().chain(scenes).chain(clicks).collect();
        moments
            .into_iter()
            .filter(|&at| at < movie.end_ms())
            .collect()
    }

    pub fn write_movie(&self, from: &Path, to: &Path) -> Result<(u32, u32)> {
        let source = open(from)?;
        let (width, height) = source.size();
        let size = (width, height + self.strip_height as u16);
        let moments = self.moments(&source);
        write_frames(to, size, &moments, source.end_ms(), |at_ms| {
            self.drawn_on(shown(&source, from, at_ms)?, at_ms)
        })?;
        Ok((size.0.into(), size.1.into()))
    }
}

fn unreadable(path: &Path, error: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::Storage,
        format!("ファイルを読めません: {}: {error}", path.display()),
    )
}

fn open(path: &Path) -> Result<Movie> {
    Movie::open(path).map_err(|error| unreadable(path, error))
}

fn shown(movie: &Movie, path: &Path, at_ms: u32) -> Result<Rgba> {
    let number = movie.frame_shown_at(at_ms).unwrap_or(0);
    let (_, jpeg) = movie
        .frame(number)
        .map_err(|error| unreadable(path, error))?;
    if frame::jpeg_size(&jpeg)? != movie.size() {
        return Err(unreadable(path, "画像の大きさが録画の大きさと違います"));
    }
    frame::decode(ImageFormat::Jpeg, &jpeg)
}

fn frames_at_once((width, height): (u16, u16), processors: usize) -> usize {
    let picture = usize::from(width) * usize::from(height) * 4;
    let fitting = MEMORY_FOR_FRAMES / (picture * PICTURES_OF_A_FRAME).max(1);
    fitting.clamp(1, processors)
}

fn write_frames(
    to: &Path,
    size: (u16, u16),
    moments: &[u32],
    end_ms: u32,
    draw: impl Fn(u32) -> Result<Rgba> + Sync,
) -> Result<()> {
    let failed = |error: io::Error| {
        Error::new(
            ErrorCode::Storage,
            format!("動画を作れません: {}: {error}", to.display()),
        )
    };
    let mut movie = Movie::create(to, size).map_err(failed)?;
    let at_once = frames_at_once(size, thread::available_parallelism().map_or(1, usize::from));
    for moments in moments.chunks(at_once) {
        let drawn: Vec<Result<Vec<u8>>> = thread::scope(|scope| {
            let draw = &draw;
            let workers: Vec<_> = moments
                .iter()
                .map(|&at_ms| scope.spawn(move || draw(at_ms).map(|image| jpeg::encode(&image))))
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("a frame is drawn without a panic"))
                .collect()
        });
        for (&at_ms, jpeg) in moments.iter().zip(drawn) {
            movie.add(at_ms, &jpeg?).map_err(failed)?;
        }
    }
    movie.finish(end_ms).map_err(failed)
}

struct Sides {
    labels: [Rgba; 2],
    height: u32,
}

impl Sides {
    fn of([before, after]: [(u32, u32); 2], dots: f32) -> Result<Sides> {
        let least = (LEAST_LABEL_WIDTH * dots) as u32;
        let label =
            |text: &str, width: u32| caption::strip(&[text.to_owned()], width.max(least), dots);
        Ok(Sides {
            labels: [label("Before", before.0)?, label("After", after.0)?],
            height: before.1.max(after.1),
        })
    }

    fn size(&self) -> (u32, u32) {
        let [before, after] = &self.labels;
        let label = before.height.max(after.height);
        (before.width + GAP + after.width, label + self.height)
    }

    fn beside(&self, pictures: [&Rgba; 2]) -> Rgba {
        let mut both = self.labelled();
        for (side, picture) in pictures.into_iter().enumerate() {
            self.put_picture(&mut both, side, picture);
        }
        both
    }

    fn left_of(&self, side: usize) -> u32 {
        [0, self.labels[0].width + GAP][side]
    }

    fn put_picture(&self, both: &mut Rgba, side: usize, picture: &Rgba) {
        let below_the_labels = both.height - self.height;
        put(both, picture, (self.left_of(side), below_the_labels));
    }

    fn labelled(&self) -> Rgba {
        let (width, height) = self.size();
        let mut both = Rgba {
            width,
            height,
            pixels: caption::BACKGROUND.repeat(width as usize * height as usize),
        };
        for (side, label) in self.labels.iter().enumerate() {
            put(&mut both, label, (self.left_of(side), 0));
        }
        both
    }
}

fn put(onto: &mut Rgba, picture: &Rgba, (left, top): (u32, u32)) {
    let row = picture.width as usize * 4;
    for (y, pixels) in picture.pixels.chunks(row).enumerate() {
        let at = ((top as usize + y) * onto.width as usize + left as usize) * 4;
        onto.pixels[at..at + row].copy_from_slice(pixels);
    }
}

struct PictureFile<'a> {
    path: &'a Path,
    is_a_still: bool,
    size: (u32, u32),
}

impl PictureFile<'_> {
    fn open(path: &Path) -> Result<PictureFile<'_>> {
        let failed = |error: io::Error| unreadable(path, error);
        let too_large = |what: String| {
            let message = format!("画像が大きすぎます: {}: {what}", path.display());
            Error::new(ErrorCode::TooLarge, message)
        };
        let file = File::open(path).map_err(failed)?;
        let length = file.metadata().map_err(failed)?.len();
        if length > MOST_BYTES_OF_A_PICTURE {
            return Err(too_large(format!("{length} バイト")));
        }
        let mut head = Vec::new();
        file.take(BYTES_WITH_THE_HEADER)
            .read_to_end(&mut head)
            .map_err(failed)?;
        let is_a_still = path.extension().is_some_and(|kind| kind == "jpg");
        let size = if is_a_still {
            let (width, height) = frame::jpeg_size(&head)?;
            (width.into(), height.into())
        } else {
            frame::png_size(&head)?
        };
        if u64::from(size.0) * u64::from(size.1) > MOST_PIXELS_OF_A_PICTURE {
            return Err(too_large(format!("{}x{}", size.0, size.1)));
        }
        Ok(PictureFile {
            path,
            is_a_still,
            size,
        })
    }

    fn read(&self) -> Result<Rgba> {
        let bytes = std::fs::read(self.path).map_err(|error| unreadable(self.path, error))?;
        let picture = if self.is_a_still {
            frame::decode(ImageFormat::Jpeg, &bytes)?
        } else {
            frame::decode_annotated_png(&bytes)?
        };
        if (picture.width, picture.height) == self.size {
            Ok(picture)
        } else {
            Err(unreadable(self.path, "読み取り中に画像が替わりました"))
        }
    }
}

pub fn compare_pictures(paths: [&Path; 2]) -> Result<Rgba> {
    let files = [PictureFile::open(paths[0])?, PictureFile::open(paths[1])?];
    let dots = if files.iter().all(|file| file.is_a_still) {
        1.0
    } else {
        Viewport::SCALE as f32
    };
    let sides = Sides::of([files[0].size, files[1].size], dots)?;
    let mut both = sides.labelled();
    for (side, file) in files.iter().enumerate() {
        sides.put_picture(&mut both, side, &file.read()?);
    }
    Ok(both)
}

pub fn compare_movies(paths: [&Path; 2], to: &Path) -> Result<(u32, u32, u32)> {
    let movies = [open(paths[0])?, open(paths[1])?];
    let sizes = [0, 1].map(|side: usize| movies[side].size());
    let sides = Sides::of(sizes.map(|(w, h)| (w.into(), h.into())), 1.0)?;
    let (width, height) = sides.size();
    let too_large = |_| Error::new(ErrorCode::TooLarge, "並べた動画が大きすぎます");
    let size = (
        width.try_into().map_err(too_large)?,
        height.try_into().map_err(too_large)?,
    );
    let moments: BTreeSet<u32> = movies.iter().flat_map(Movie::starts).collect();
    let moments: Vec<u32> = moments.into_iter().collect();
    let end_ms = movies[0].end_ms().max(movies[1].end_ms());
    let picture = |side: usize, at_ms| shown(&movies[side], paths[side], at_ms);
    write_frames(to, size, &moments, end_ms, |at_ms| {
        Ok(sides.beside([&picture(0, at_ms)?, &picture(1, at_ms)?]))
    })?;
    Ok((width, height, end_ms))
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;
    use crate::testkit::scratch;

    const SIZE: (u16, u16) = (200, 120);

    fn white() -> Vec<u8> {
        jpeg::encode(&Rgba {
            width: SIZE.0.into(),
            height: SIZE.1.into(),
            pixels: vec![255; usize::from(SIZE.0) * usize::from(SIZE.1) * 4],
        })
    }

    fn is_marked(image: &Rgba, (x, y): (u32, u32)) -> bool {
        let at = (y * image.width + x) as usize * 4;
        image.pixels[at] > 120 && image.pixels[at + 1] < 90
    }

    #[test]
    fn notes_and_clicks_are_drawn_for_as_long_as_they_last() {
        let files = scratch();
        let [plain, annotated] = ["a.mov", "b.mov"].map(|name| files.path().join(name));
        let mut movie = Movie::create(&plain, SIZE).unwrap();
        movie.add(0, &white()).unwrap();
        movie.add(500, &white()).unwrap();
        movie.finish(3_000).unwrap();
        let note = Note {
            text: "保存を押す".into(),
            selector: Some("#save".into()),
            wants_a_box: true,
            rect: Some(CssRect {
                x: 50.0,
                y: 60.0,
                width: 40.0,
                height: 20.0,
            }),
        };
        let scene = |at_ms, notes| Scene {
            at_ms,
            css_width: 200.0,
            notes,
        };
        let scenes = [
            scene(0, vec![]),
            scene(1_000, vec![note]),
            scene(2_500, vec![]),
        ];
        let clicks = [Click {
            at_ms: 1_200,
            css_width: 200.0,
            x: 150.0,
            y: 60.0,
        }];
        let story = Story {
            tab: 1,
            scenes: scenes.into(),
            clicks: clicks.into(),
        };
        let narration = Narration::new(&story, 200).unwrap();
        let size = narration.write_movie(&plain, &annotated).unwrap();
        assert_eq!(size.0, 200);
        assert!(size.1 > 120);

        let written = Movie::open(&annotated).unwrap();
        let starts: Vec<u32> = written.starts().collect();
        assert_eq!(starts, [0, 500, 1_000, 1_200, 1_900, 2_500]);
        assert_eq!(written.end_ms(), 3_000);
        let marks = starts.iter().map(|&at_ms| {
            let (_, jpeg) = written
                .frame(written.frame_shown_at(at_ms).unwrap())
                .unwrap();
            let image = frame::decode(ImageFormat::Jpeg, &jpeg).unwrap();
            assert_eq!((image.width, image.height), size);
            let circle = 150 - annotate::CLICK_RADIUS_CSS as u32;
            (is_marked(&image, (51, 70)), is_marked(&image, (circle, 60)))
        });
        assert_eq!(
            marks.collect::<Vec<_>>(),
            [
                (false, false),
                (false, false),
                (true, false),
                (true, true),
                (true, false),
                (false, false)
            ]
        );
    }

    #[test]
    fn a_comparison_shows_both_sides_until_the_longer_one_ends() {
        let files = scratch();
        let [before, after, both] =
            ["before.mov", "after.mov", "both.mov"].map(|name| files.path().join(name));
        let plain = |colour: [u8; 4], width: u32, height: u32| Rgba {
            width,
            height,
            pixels: colour.repeat((width * height) as usize),
        };
        let (red, white) = ([200, 30, 30, 255], [255; 4]);
        let write = |path: &Path, size: (u16, u16), pictures: &[(u32, [u8; 4])], end_ms| {
            let mut movie = Movie::create(path, size).unwrap();
            for &(at_ms, colour) in pictures {
                let picture = plain(colour, size.0.into(), size.1.into());
                movie.add(at_ms, &jpeg::encode(&picture)).unwrap();
            }
            movie.finish(end_ms).unwrap();
        };
        write(&before, (100, 80), &[(0, red)], 1_000);
        write(&after, (160, 120), &[(0, white), (1_500, red)], 2_000);
        let (width, height, end_ms) = compare_movies([&before, &after], &both).unwrap();
        assert_eq!((width, end_ms), (100 + GAP + 160, 2_000));
        assert!(height > 120);

        let written = Movie::open(&both).unwrap();
        assert_eq!(written.starts().collect::<Vec<_>>(), [0, 1_500]);
        let sides = |number| {
            let (_, jpeg) = written.frame(number).unwrap();
            let image = frame::decode(ImageFormat::Jpeg, &jpeg).unwrap();
            let middle = height - 60;
            (
                is_marked(&image, (50, middle - 30)),
                is_marked(&image, (200, middle)),
            )
        };
        assert_eq!([sides(0), sides(1)], [(true, false), (true, true)]);
    }

    #[test]
    fn a_movie_whose_pictures_are_not_of_its_size_is_refused() {
        let files = scratch();
        let [wrong, both] = ["wrong.mov", "both.mov"].map(|name| files.path().join(name));
        let mut movie = Movie::create(&wrong, (100, 80)).unwrap();
        movie.add(0, &white()).unwrap();
        movie.finish(500).unwrap();
        assert!(compare_movies([&wrong, &wrong], &both).is_err());
        let story = Story::default();
        let narration = Narration::new(&story, 100).unwrap();
        let annotated = files.path().join("annotated.mov");
        assert!(narration.write_movie(&wrong, &annotated).is_err());
    }

    #[test]
    fn scenes_with_the_same_texts_share_one_strip() {
        let note = |rect| Note {
            text: "保存を押す".into(),
            selector: Some("#save".into()),
            wants_a_box: true,
            rect,
        };
        let boxed = CssRect {
            x: 1.0,
            y: 1.0,
            width: 5.0,
            height: 5.0,
        };
        let story = Story {
            tab: 1,
            scenes: (0..40)
                .map(|number| Scene {
                    at_ms: number,
                    css_width: 200.0,
                    notes: vec![note((number % 2 == 0).then_some(boxed))],
                })
                .collect(),
            clicks: Vec::new(),
        };
        let narration = Narration::new(&story, 200).unwrap();
        let strips = narration.strips.iter().flatten();
        let places: BTreeSet<_> = strips.map(|strip| strip.png.as_ptr()).collect();
        assert_eq!(places.len(), 1);
    }

    #[test]
    fn frames_are_drawn_at_once_only_as_far_as_memory_allows() {
        assert_eq!(frames_at_once((400, 900), 10), 10);
        assert_eq!(frames_at_once((7_696, 2_220), 10), 2);
        assert_eq!(frames_at_once((7_696, 8_192), 10), 1);
    }

    fn bytes_of_the_strips(narration: &Narration<'_>) -> usize {
        let strips = narration.strips.iter().flatten();
        strips.map(|strip| strip.png.len()).sum()
    }

    #[test]
    fn many_different_notes_take_little_memory() {
        let story = Story {
            tab: 1,
            scenes: (0..60)
                .map(|number| Scene {
                    at_ms: number,
                    css_width: 3_840.0,
                    notes: vec![Note {
                        text: format!("説明 {number}"),
                        selector: None,
                        wants_a_box: false,
                        rect: None,
                    }],
                })
                .collect(),
            clicks: Vec::new(),
        };
        let narration = Narration::new(&story, 3_840).unwrap();
        let held = bytes_of_the_strips(&narration);
        assert!(held < 4 << 20, "{held} bytes");
    }

    #[test]
    fn a_second_click_on_the_same_place_can_be_told_from_one() {
        let click = Click {
            at_ms: 0,
            css_width: 200.0,
            x: 100.0,
            y: 60.0,
        };
        let drawn = |clicks: Vec<Click>| {
            let story = Story {
                tab: 1,
                scenes: Vec::new(),
                clicks,
            };
            let narration = Narration::new(&story, 200).unwrap();
            narration.at(10, &white()).unwrap()
        };
        assert_ne!(drawn(vec![click]), drawn(vec![click, click]));
    }
}
