use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::page::{Answers, plain, reply};
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_RECORDING, MAX_RECORDING_BYTES};
use crate::model::{
    Click, Note, Recording, RecordingEnd, RecordingState, Scene, Still, Story, Viewport,
};
use crate::movie::Movie;
use crate::recordings::{self, FINISHED, STORY, UNFINISHED};
use crate::wire::Reply;
use crate::{frame, narration, paths};

const TIME_FOR_THE_FIRST_PICTURE: Duration = Duration::from_secs(10);
const LEAST_SCROLL: f64 = 1.0;
const LAST_ANNOTATION_IS_SHOWN_FOR_MS: u32 = 100;
const LEAST_BETWEEN_FRAMES: u32 = 33;

fn unwritable(path: &Path, error: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::Storage,
        format!("録画を保存できません: {}: {error}", path.display()),
    )
}

fn is_as_large(one: Viewport, other: Viewport) -> bool {
    (one.width, one.height, one.mobile) == (other.width, other.height, other.mobile)
}

fn millis(time: Duration) -> u32 {
    time.min(MAX_RECORDING).as_millis() as u32
}

struct Reel {
    movie: Movie,
    began: Instant,
    held_at_ms: u32,
    held: Arc<Vec<u8>>,
}

enum Progress {
    Awaiting { answer: Answers, until: Instant },
    Running(Reel),
    Ended(Reel, u32, RecordingEnd),
    Failed(Error),
    NeverBegan,
}

pub(super) struct Film {
    directory: PathBuf,
    progress: Progress,
    most_bytes: u64,
    shown: Option<Shown>,
    awaits_another_document: bool,
    is_annotated_since_the_picture: bool,
    began: Option<Instant>,
    notes: Vec<PlacedNote>,
    story: Story,
}

#[derive(Clone, Copy)]
pub(super) struct Shown {
    pub css_width: f64,
    pub scroll: (f64, f64),
    pub viewport: Viewport,
}

#[derive(Clone)]
pub(super) struct PlacedNote {
    pub note: Note,
    pub scroll: (f64, f64),
    pub node: Option<i64>,
    pub sight: Sight,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Sight {
    Unseen,
    Here,
    Away { back_since: Option<Instant> },
}

impl PlacedNote {
    pub(super) fn is_scrolled_from(&self, scroll: (f64, f64)) -> bool {
        let is_moved = |now: f64, noted: f64| (now - noted).abs() >= LEAST_SCROLL;
        is_moved(scroll.0, self.scroll.0) || is_moved(scroll.1, self.scroll.1)
    }

    fn on(&self, shown: &Shown) -> Note {
        let has_its_box = match self.sight {
            Sight::Unseen => !self.is_scrolled_from(shown.scroll),
            Sight::Here => true,
            Sight::Away { .. } => false,
        };
        let mut note = self.note.clone();
        note.rect = note.rect.filter(|_| has_its_box);
        note
    }
}

impl Film {
    pub(super) fn begin(
        state: &Path,
        id: u64,
        tab: u64,
        answer: Answers,
        now: Instant,
    ) -> Result<Film> {
        let recordings = recordings::directory(state);
        paths::private_dir(&recordings)?;
        let directory = recordings::directory_of(state, id);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .map_err(|error| unwritable(&directory, error))?;
        Ok(Film {
            directory,
            progress: Progress::Awaiting {
                answer,
                until: now + TIME_FOR_THE_FIRST_PICTURE,
            },
            most_bytes: MAX_RECORDING_BYTES,
            shown: None,
            awaits_another_document: false,
            is_annotated_since_the_picture: false,
            began: None,
            notes: Vec::new(),
            story: Story {
                tab,
                ..Story::default()
            },
        })
    }

    pub(super) fn wants_pictures(&self) -> bool {
        matches!(
            self.progress,
            Progress::Awaiting { .. } | Progress::Running(_)
        )
    }

    pub(super) fn never_began(&self) -> bool {
        matches!(self.progress, Progress::NeverBegan)
    }

    pub(super) fn state(&self) -> RecordingState {
        if self.wants_pictures() {
            RecordingState::Running
        } else {
            RecordingState::Ended
        }
    }

    fn at_ms(&self, now: Instant) -> u32 {
        self.began
            .map_or(0, |began| millis(now.duration_since(began)))
    }

    pub(super) fn take_a_box_away(&mut self, gone: &Note, from_ms: u32) {
        let scenes = &mut self.story.scenes;
        let first = scenes.partition_point(|scene| scene.at_ms < from_ms);
        if first > 0 && scenes.get(first).is_none_or(|next| next.at_ms > from_ms) {
            let before = Scene {
                at_ms: from_ms,
                ..scenes[first - 1].clone()
            };
            scenes.insert(first, before);
        }
        for note in scenes[first..]
            .iter_mut()
            .flat_map(|scene| &mut scene.notes)
        {
            if note == gone {
                note.rect = None;
            }
        }
        scenes.dedup_by(|scene, before| {
            (scene.css_width, &scene.notes) == (before.css_width, &before.notes)
        });
    }

    pub(super) fn stop(&mut self, now: Instant) {
        self.tick(now);
        let at_ms = self.at_ms(now);
        self.progress = match std::mem::replace(&mut self.progress, Progress::NeverBegan) {
            Progress::Running(reel) => Progress::Ended(reel, at_ms, RecordingEnd::Stopped),
            progress => progress,
        };
    }

    pub(super) fn has_ended(&self) -> bool {
        matches!(self.progress, Progress::Ended(..))
    }

    pub(super) fn on_notes(&mut self, notes: &[PlacedNote], now: Instant) {
        if self.wants_pictures() {
            self.notes = notes.to_vec();
            self.tell_the_scene(self.at_ms(now));
        }
    }

    fn tell_the_scene(&mut self, at_ms: u32) {
        let Some(shown) = &self.shown else {
            return;
        };
        let note_on_the_picture = |placed: &PlacedNote| {
            let mut note = placed.on(shown);
            note.rect = note.rect.filter(|_| !self.awaits_another_document);
            note
        };
        let last = self.story.scenes.last();
        let scene = Scene {
            at_ms: last.map_or(0, |last| at_ms.max(last.at_ms)),
            css_width: shown.css_width,
            notes: self.notes.iter().map(note_on_the_picture).collect(),
        };
        let is_the_same =
            |last: &Scene| (last.css_width, &last.notes) == (scene.css_width, &scene.notes);
        if !last.is_some_and(is_the_same) {
            self.story.scenes.push(scene);
            self.is_annotated_since_the_picture = true;
        }
    }

    pub(super) fn on_another_document(&mut self) {
        self.awaits_another_document = true;
    }

    fn annotated_at(&self) -> u32 {
        let click = self.story.clicks.last().map(|click| click.at_ms);
        let scene = self.story.scenes.last().map(|scene| scene.at_ms);
        click.max(scene).unwrap_or(0)
    }

    pub(super) fn on_click(&mut self, (x, y): (f64, f64), now: Instant) {
        if let (Progress::Running(_), Some(shown)) = (&self.progress, &self.shown) {
            self.is_annotated_since_the_picture = true;
            self.story.clicks.push(Click {
                at_ms: self.at_ms(now),
                css_width: shown.css_width,
                x,
                y,
            });
        }
    }

    pub(super) fn on_resize(&mut self, viewport: Viewport, now: Instant) {
        if self
            .shown
            .is_none_or(|shown| is_as_large(shown.viewport, viewport))
        {
            return;
        }
        let at_ms = self.at_ms(now);
        self.progress = match std::mem::replace(&mut self.progress, Progress::NeverBegan) {
            Progress::Running(reel) => Progress::Ended(reel, at_ms, RecordingEnd::Resized),
            progress => progress,
        };
    }

    pub(super) fn on_picture(
        &mut self,
        jpeg: &Arc<Vec<u8>>,
        shown: Shown,
        now: Instant,
    ) -> Option<u32> {
        self.tick(now);
        if !self.wants_pictures() {
            return None;
        }
        let Ok(size) = frame::jpeg_size(jpeg) else {
            return None;
        };
        let is_resized = self
            .shown
            .is_some_and(|before| !is_as_large(before.viewport, shown.viewport));
        let is_awaiting = matches!(self.progress, Progress::Awaiting { .. });
        if is_awaiting && !shown.viewport.is_filled_by(size) {
            return None;
        }
        let is_annotated = self.is_annotated_since_the_picture;
        self.progress = match std::mem::replace(&mut self.progress, Progress::NeverBegan) {
            Progress::Awaiting { answer, .. } => self.first_picture(answer, size, jpeg, now),
            Progress::Running(reel) if is_resized || size != reel.movie.size() => {
                let at_ms = millis(now.duration_since(reel.began));
                Progress::Ended(reel, at_ms, RecordingEnd::Resized)
            }
            Progress::Running(reel) => {
                reel.next_picture(self.most_bytes, is_annotated, &self.directory, jpeg, now)
            }
            progress => progress,
        };
        let Progress::Running(reel) = &self.progress else {
            return None;
        };
        let at_ms = reel.held_at_ms;
        self.began = Some(reel.began);
        self.shown = Some(shown);
        self.awaits_another_document = false;
        self.tell_the_scene(at_ms);
        self.is_annotated_since_the_picture = false;
        Some(at_ms)
    }

    fn first_picture(
        &self,
        answer: Answers,
        size: (u16, u16),
        jpeg: &Arc<Vec<u8>>,
        now: Instant,
    ) -> Progress {
        let path = self.directory.join(UNFINISHED);
        match Movie::create(&path, size) {
            Ok(movie) => {
                reply(answer, Ok(plain(Reply::Done)));
                Progress::Running(Reel {
                    movie,
                    began: now,
                    held_at_ms: 0,
                    held: jpeg.clone(),
                })
            }
            Err(error) => {
                reply(answer, Err(unwritable(&path, error)));
                Progress::NeverBegan
            }
        }
    }

    pub(super) fn tick(&mut self, now: Instant) {
        self.progress = match std::mem::replace(&mut self.progress, Progress::NeverBegan) {
            Progress::Awaiting { answer, until } if now >= until => {
                let error = Error::new(
                    ErrorCode::Timeout,
                    "ページの画像を受け取れないため、録画を始められませんでした",
                );
                reply(answer, Err(error));
                Progress::NeverBegan
            }
            Progress::Running(reel) if now.duration_since(reel.began) >= MAX_RECORDING => {
                Progress::Ended(reel, millis(MAX_RECORDING), RecordingEnd::TimeLimit)
            }
            progress => progress,
        };
    }

    pub(super) fn finish(
        mut self,
        stills: u32,
        annotated: bool,
        now: Instant,
    ) -> Result<Recording> {
        let (movie, ended) =
            self.wound_up(now)
                .map_err(|error| match std::fs::remove_dir_all(&self.directory) {
                    Ok(()) => error,
                    Err(left) => Error::new(
                        error.code,
                        format!(
                            "{error}（{} が残りました: {left}）",
                            self.directory.display()
                        ),
                    ),
                })?;
        let path = self.directory.join(FINISHED);
        let beside_the_movie = |error: Error| {
            let is_there = format!("{error}。録画は {} にあります", path.display());
            Error::new(error.code, is_there)
        };
        let story = self.directory.join(STORY);
        let told = serde_json::to_vec(&self.story).map_err(|error| unwritable(&story, error))?;
        paths::write_private(&story, &told).map_err(beside_the_movie)?;
        let stills = self
            .write_stills(&movie, stills, annotated)
            .map_err(beside_the_movie)?;
        let (width, height) = movie.size();
        Ok(Recording {
            stills,
            path,
            width: width.into(),
            height: height.into(),
            duration_ms: movie.end_ms(),
            frames: movie.frames(),
            ended,
            story,
        })
    }

    fn wound_up(&mut self, now: Instant) -> Result<(Movie, RecordingEnd)> {
        self.tick(now);
        let (mut reel, end_ms, ended) =
            match std::mem::replace(&mut self.progress, Progress::NeverBegan) {
                Progress::Running(reel) => {
                    let end_ms = millis(now.duration_since(reel.began));
                    (reel, end_ms, RecordingEnd::Stopped)
                }
                Progress::Ended(reel, end_ms, ended) => (reel, end_ms, ended),
                Progress::Failed(error) => return Err(error),
                Progress::Awaiting { answer, .. } => {
                    let error = no_picture_yet();
                    reply(answer, Err(error.clone()));
                    return Err(error);
                }
                Progress::NeverBegan => return Err(no_picture_yet()),
            };
        let end_ms = end_ms
            .max(reel.held_at_ms + 1)
            .max(self.annotated_at() + LAST_ANNOTATION_IS_SHOWN_FOR_MS);
        let (unfinished, finished) = (
            self.directory.join(UNFINISHED),
            self.directory.join(FINISHED),
        );
        reel.keep_what_is_held()
            .and_then(|()| reel.movie.finish(end_ms))
            .and_then(|()| std::fs::rename(&unfinished, &finished))
            .map_err(|error| unwritable(&finished, error))?;
        Ok((reel.movie, ended))
    }

    fn write_stills(&self, movie: &Movie, wanted: u32, annotated: bool) -> Result<Vec<Still>> {
        let gaps = u64::from(wanted.saturating_sub(1).max(1));
        let moments = (0..wanted)
            .map(|number| (u64::from(movie.end_ms() - 1) * u64::from(number) / gaps) as u32);
        let mut looks: Vec<_> = moments
            .filter_map(|at_ms| {
                let drawn = annotated.then(|| narration::drawn_at(&self.story, at_ms));
                Some((at_ms, movie.frame_shown_at(at_ms)?, drawn))
            })
            .collect();
        looks.dedup_by(|(_, frame, drawn), (_, last, last_drawn)| {
            (frame, drawn) == (last, last_drawn)
        });
        let write = |(place, (at_ms, number, _)): (usize, (u32, usize, _))| {
            let path = self.directory.join(format!("still-{:02}.jpg", place + 1));
            let (_, jpeg) = movie
                .frame(number)
                .map_err(|error| unwritable(&path, error))?;
            paths::write_private(&path, &jpeg)?;
            Ok(Still { path, at_ms })
        };
        looks.into_iter().enumerate().map(write).collect()
    }

    pub(super) fn discard(self, error: &Error) -> std::io::Result<()> {
        if let Progress::Awaiting { answer, .. } = self.progress {
            reply(answer, Err(error.clone()));
        }
        std::fs::remove_dir_all(&self.directory)
    }
}

impl Reel {
    fn next_picture(
        mut self,
        most_bytes: u64,
        is_annotated: bool,
        directory: &Path,
        jpeg: &Arc<Vec<u8>>,
        now: Instant,
    ) -> Progress {
        let at_ms = millis(now.duration_since(self.began)).max(self.held_at_ms);
        let is_the_first_held = self.movie.frames() == 0;
        let replaces_the_held_one =
            at_ms - self.held_at_ms < LEAST_BETWEEN_FRAMES && !is_the_first_held && !is_annotated;
        let to_keep = if replaces_the_held_one {
            0
        } else {
            self.held.len()
        };
        if self.movie.bytes() + (to_keep + jpeg.len()) as u64 > most_bytes {
            return Progress::Ended(self, at_ms, RecordingEnd::SizeLimit);
        }
        if !replaces_the_held_one {
            if let Err(error) = self.keep_what_is_held() {
                return Progress::Failed(unwritable(&directory.join(UNFINISHED), error));
            }
            self.held_at_ms = at_ms.max(self.held_at_ms + 1);
        }
        self.held = jpeg.clone();
        Progress::Running(self)
    }

    fn keep_what_is_held(&mut self) -> std::io::Result<()> {
        self.movie.add(self.held_at_ms, &self.held)
    }
}

pub(super) fn no_recording() -> Error {
    Error::new(
        ErrorCode::NotFound,
        "録画していません。record start で始めてください",
    )
}

pub(super) fn already_recording() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "前の録画が終わっていません。record stop で終えてから始めてください",
    )
}

fn no_picture_yet() -> Error {
    Error::new(
        ErrorCode::Unavailable,
        "ページの画像が届く前に終えたため、録画はありません",
    )
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;
    use crate::testkit::scratch;

    fn picture() -> Arc<Vec<u8>> {
        let picture = crate::frame::Rgba {
            width: 64,
            height: 48,
            pixels: vec![90; 64 * 48 * 4],
        };
        Arc::new(crate::jpeg::encode(&picture))
    }

    fn scrolled_by(y: f64) -> Shown {
        Shown {
            css_width: 64.0,
            scroll: (0.0, y),
            viewport: Viewport {
                width: 64,
                height: 48,
                ..Viewport::DESKTOP
            },
        }
    }

    fn begun(state: &Path, now: Instant) -> Film {
        let (answer, _) = mpsc::channel();
        Film::begin(state, 1, 1, answer, now).unwrap()
    }

    #[test]
    fn a_recording_never_grows_past_its_limit() {
        let files = scratch();
        let start = Instant::now();
        let mut film = begun(files.path(), start);
        film.most_bytes = crate::movie::INDEX_OF_REPEATS + 5_000;
        for number in 0..60 {
            let now = start + Duration::from_millis(40 * number);
            film.on_picture(&picture(), scrolled_by(0.0), now);
        }
        let recording = film
            .finish(0, false, start + Duration::from_secs(3))
            .unwrap();
        assert_eq!(recording.ended, RecordingEnd::SizeLimit);
        let written = std::fs::metadata(&recording.path).unwrap().len();
        assert!(
            written <= crate::movie::INDEX_OF_REPEATS + 5_000,
            "{written}"
        );
        assert!(recording.frames >= 2);
    }

    #[test]
    fn the_picture_that_meets_the_time_limit_leaves_the_scenes_in_order() {
        let files = scratch();
        let start = Instant::now();
        let mut film = begun(files.path(), start);
        film.on_picture(&picture(), scrolled_by(0.0), start);
        let note = Note {
            text: "a".into(),
            selector: Some("#a".into()),
            wants_a_box: true,
            rect: Some(crate::model::CssRect {
                x: 1.0,
                y: 1.0,
                width: 5.0,
                height: 5.0,
            }),
        };
        film.on_notes(
            &[PlacedNote {
                note,
                scroll: (0.0, 0.0),
                node: None,
                sight: Sight::Unseen,
            }],
            start + Duration::from_secs(5),
        );
        let late = start + MAX_RECORDING + Duration::from_millis(1);
        film.on_picture(&picture(), scrolled_by(90.0), late);
        assert!(film.story.scenes.is_sorted_by_key(|scene| scene.at_ms));
    }

    #[test]
    fn a_click_and_a_note_right_before_the_stop_can_be_seen_in_the_video() {
        let files = scratch();
        let start = Instant::now();
        let mut film = begun(files.path(), start);
        film.on_picture(&picture(), scrolled_by(0.0), start);
        let stop = start + Duration::from_secs(1);
        film.on_click((5.0, 5.0), stop);
        let recording = film.finish(0, false, stop).unwrap();
        assert!(recording.duration_ms >= 1_100, "{recording:?}");
    }

    #[test]
    fn a_finished_movie_is_named_when_what_goes_with_it_cannot_be_written() {
        for obstacle in ["annotations.json", "still-01.jpg"] {
            let files = scratch();
            let start = Instant::now();
            let mut film = begun(files.path(), start);
            film.on_picture(&picture(), scrolled_by(0.0), start);
            std::fs::create_dir(film.directory.join(obstacle)).unwrap();
            let movie = film.directory.join(FINISHED);
            let error = film
                .finish(1, false, start + Duration::from_secs(1))
                .unwrap_err();
            assert!(Movie::open(&movie).is_ok());
            assert!(error.message.contains(movie.to_str().unwrap()), "{error}");
        }
    }

    #[test]
    fn a_picture_keeps_its_time_when_something_happened_since_the_last_one() {
        let files = scratch();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut film = begun(files.path(), start);
        film.on_picture(&picture(), scrolled_by(0.0), start);
        film.on_picture(&picture(), scrolled_by(0.0), after(10));
        film.on_picture(&picture(), scrolled_by(0.0), after(100));
        film.on_click((1.0, 1.0), after(110));
        film.on_picture(&picture(), scrolled_by(0.0), after(120));
        let recording = film.finish(0, false, after(500)).unwrap();
        let starts: Vec<u32> = Movie::open(&recording.path).unwrap().starts().collect();
        assert_eq!(starts, [0, 10, 100, 120]);
    }

    #[test]
    fn a_picture_of_the_same_millisecond_replaces_neither_the_first_nor_an_annotated_one() {
        let files = scratch();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut film = begun(files.path(), start);
        film.on_picture(&picture(), scrolled_by(0.0), start);
        film.on_picture(&picture(), scrolled_by(0.0), start);
        film.on_picture(&picture(), scrolled_by(0.0), after(100));
        film.on_click((1.0, 1.0), after(100));
        film.on_picture(&picture(), scrolled_by(0.0), after(100));
        let recording = film.finish(0, false, after(500)).unwrap();
        let starts: Vec<u32> = Movie::open(&recording.path).unwrap().starts().collect();
        assert_eq!(starts, [0, 1, 100, 101]);
    }

    #[test]
    fn the_last_still_shows_what_the_last_moment_of_the_video_shows() {
        let files = scratch();
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut film = begun(files.path(), start);
        film.on_picture(&picture(), scrolled_by(0.0), start);
        film.on_click((1.0, 1.0), after(300));
        let recording = film.finish(5, true, after(1_000)).unwrap();
        let told = std::fs::read(&recording.story).unwrap();
        let story: Story = serde_json::from_slice(&told).unwrap();
        let last = recording.stills.last().unwrap();
        let moment = recording.duration_ms - 1;
        assert_eq!(
            narration::drawn_at(&story, last.at_ms),
            narration::drawn_at(&story, moment)
        );
    }

    #[test]
    fn a_picture_one_pixel_off_does_not_begin_a_recording() {
        let files = scratch();
        let now = Instant::now();
        let mut film = begun(files.path(), now);
        let mut shown = scrolled_by(0.0);
        shown.viewport.width = 65;
        film.on_picture(&picture(), shown, now);
        assert!(film.finish(0, false, now).is_err());
    }
}
