use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::page::{Answers, plain, reply};
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_RECORDING, MAX_RECORDING_BYTES, MAX_RECORDINGS};
use crate::model::{
    Click, Note, Recording, RecordingEnd, RecordingState, Scene, Still, Story, Viewport,
};
use crate::movie::Movie;
use crate::wire::Reply;
use crate::{frame, narration, paths};

const RECORDINGS: &str = "recordings";
const MOVIE: &str = "recording.mov";
const STORY: &str = "annotations.json";
const TIME_FOR_THE_FIRST_PICTURE: Duration = Duration::from_secs(10);
const LEAST_SCROLL: f64 = 1.0;
const LEAST_BETWEEN_FRAMES: u32 = 33;

fn unwritable(path: &Path, error: impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::Storage,
        format!("録画を保存できません: {}: {error}", path.display()),
    )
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
}

impl PlacedNote {
    fn on(&self, shown: &Shown) -> Note {
        let is_scrolled = |now: f64, noted: f64| (now - noted).abs() >= LEAST_SCROLL;
        let mut note = self.note.clone();
        if is_scrolled(shown.scroll.0, self.scroll.0) || is_scrolled(shown.scroll.1, self.scroll.1)
        {
            note.rect = None;
        }
        note
    }
}

impl Film {
    pub(super) fn begin(state: &Path, id: u64, answer: Answers, now: Instant) -> Result<Film> {
        let recordings = state.join(RECORDINGS);
        paths::private_dir(&recordings)?;
        let directory = recordings.join(format!("{id:020}"));
        paths::private_dir(&directory)?;
        Ok(Film {
            directory,
            progress: Progress::Awaiting {
                answer,
                until: now + TIME_FOR_THE_FIRST_PICTURE,
            },
            most_bytes: MAX_RECORDING_BYTES,
            shown: None,
            notes: Vec::new(),
            story: Story::default(),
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
        match &self.progress {
            Progress::Running(reel) => millis(now.duration_since(reel.began)),
            _ => 0,
        }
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
        let last = self.story.scenes.last();
        let scene = Scene {
            at_ms: last.map_or(0, |last| at_ms.max(last.at_ms)),
            css_width: shown.css_width,
            notes: self.notes.iter().map(|note| note.on(shown)).collect(),
        };
        let is_the_same =
            |last: &Scene| (last.css_width, &last.notes) == (scene.css_width, &scene.notes);
        if !last.is_some_and(is_the_same) {
            self.story.scenes.push(scene);
        }
    }

    pub(super) fn on_click(&mut self, (x, y): (f64, f64), now: Instant) {
        if let (Progress::Running(_), Some(shown)) = (&self.progress, &self.shown) {
            self.story.clicks.push(Click {
                at_ms: self.at_ms(now),
                css_width: shown.css_width,
                x,
                y,
            });
        }
    }

    pub(super) fn on_picture(&mut self, jpeg: &Arc<Vec<u8>>, shown: Shown, now: Instant) {
        self.tick(now);
        if !self.wants_pictures() {
            return;
        }
        let Ok(size) = frame::jpeg_size(jpeg) else {
            return;
        };
        let is_resized = self.shown.is_some_and(|before| {
            let of = |viewport: Viewport| (viewport.width, viewport.height, viewport.mobile);
            of(before.viewport) != of(shown.viewport)
        });
        self.progress = match std::mem::replace(&mut self.progress, Progress::NeverBegan) {
            Progress::Awaiting { answer, .. } => self.first_picture(answer, size, jpeg, now),
            Progress::Running(reel) if is_resized || size != reel.movie.size() => {
                let at_ms = millis(now.duration_since(reel.began));
                Progress::Ended(reel, at_ms, RecordingEnd::Resized)
            }
            Progress::Running(reel) => {
                reel.next_picture(self.most_bytes, &self.directory, jpeg, now)
            }
            progress => progress,
        };
        if let Progress::Running(reel) = &self.progress {
            let at_ms = reel.held_at_ms;
            self.shown = Some(shown);
            self.tell_the_scene(at_ms);
        }
    }

    fn first_picture(
        &self,
        answer: Answers,
        size: (u16, u16),
        jpeg: &Arc<Vec<u8>>,
        now: Instant,
    ) -> Progress {
        let path = self.directory.join(MOVIE);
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
        let story = self.directory.join(STORY);
        let told = serde_json::to_vec(&self.story).map_err(|error| unwritable(&story, error))?;
        paths::write_private(&story, &told)?;
        let (width, height) = movie.size();
        Ok(Recording {
            stills: self.write_stills(&movie, stills, annotated)?,
            path: self.directory.join(MOVIE),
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
        let end_ms = end_ms.max(reel.held_at_ms + 1);
        reel.keep_what_is_held()
            .and_then(|()| reel.movie.finish(end_ms))
            .map_err(|error| unwritable(&self.directory.join(MOVIE), error))?;
        Ok((reel.movie, ended))
    }

    fn write_stills(&self, movie: &Movie, wanted: u32, annotated: bool) -> Result<Vec<Still>> {
        let gaps = u64::from(wanted.saturating_sub(1).max(1));
        let moments =
            (0..wanted).map(|number| (u64::from(movie.end_ms()) * u64::from(number) / gaps) as u32);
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
        directory: &Path,
        jpeg: &Arc<Vec<u8>>,
        now: Instant,
    ) -> Progress {
        let at_ms = millis(now.duration_since(self.began));
        let replaces_the_held_one = at_ms - self.held_at_ms < LEAST_BETWEEN_FRAMES;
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
                return Progress::Failed(unwritable(&directory.join(MOVIE), error));
            }
            self.held_at_ms = at_ms;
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

pub(super) fn keep_the_newest(state: &Path) -> std::io::Result<()> {
    let mut kept = std::fs::read_dir(state.join(RECORDINGS))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    kept.sort_unstable();
    let surplus = kept.len().saturating_sub(MAX_RECORDINGS);
    kept[..surplus].iter().try_for_each(std::fs::remove_dir_all)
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
            viewport: Viewport::DESKTOP,
        }
    }

    fn begun(state: &Path, now: Instant) -> Film {
        let (answer, _) = mpsc::channel();
        Film::begin(state, 1, answer, now).unwrap()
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
            }],
            start + Duration::from_secs(5),
        );
        let late = start + MAX_RECORDING + Duration::from_millis(1);
        film.on_picture(&picture(), scrolled_by(90.0), late);
        assert!(film.story.scenes.is_sorted_by_key(|scene| scene.at_ms));
    }
}
