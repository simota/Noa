use std::path::Path;
use std::sync::{Arc, mpsc};
use std::thread;

use web_preview::error::Result;
use web_preview::frame::{Decoder, Rgba, decode};
use web_preview::host_noa::HostNoa;
use web_preview::model::{CssRect, Feedback, FrameMeta, FrozenFrame, ImageFormat};

use super::panel::{Side, UiState};

const MAX_HELD_BYTES: usize = 128 * 1024 * 1024;

type Wake = Arc<dyn Fn() + Send + Sync>;

pub(super) struct Loaded {
    pub meta: FrameMeta,
    pub image: Rgba,
    pub natural: (f64, f64),
}

#[derive(Clone, Debug, PartialEq)]
struct Wanted {
    frame: FrozenFrame,
    side: Side,
}

#[derive(Default)]
struct PicturesOfTheHost {
    held: Vec<(FrozenFrame, Vec<u8>)>,
    fetched: Vec<(FrozenFrame, mpsc::Receiver<Result<Vec<u8>>>)>,
}

impl PicturesOfTheHost {
    fn of(&self, frame: &FrozenFrame) -> Option<&Vec<u8>> {
        let mut held = self.held.iter();
        held.find_map(|(of, png)| (of == frame).then_some(png))
    }

    fn fetch(&mut self, frame: &FrozenFrame, noa: &HostNoa, wake: &Wake) {
        if self.fetched.iter().any(|(of, _)| of == frame) {
            return;
        }
        let (done, fetched) = mpsc::channel();
        let (noa, path, wake) = (noa.clone(), frame.path.clone(), wake.clone());
        thread::spawn(move || {
            if done.send(noa.picture(&path)).is_ok() {
                wake();
            }
        });
        self.fetched.push((frame.clone(), fetched));
    }

    fn take_what_arrived(&mut self) -> Vec<(FrozenFrame, Result<Vec<u8>>)> {
        let mut arrived = Vec::new();
        self.fetched.retain(|(frame, fetched)| {
            let result = fetched.try_recv();
            let is_awaited = result.is_err();
            arrived.extend(result.map(|result| (frame.clone(), result)));
            is_awaited
        });
        arrived
    }

    fn hold(&mut self, frame: FrozenFrame, png: Vec<u8>) {
        self.held.push((frame, png));
        while self.held.len() > 1 && self.size() > MAX_HELD_BYTES {
            self.held.remove(0);
        }
    }

    fn size(&self) -> usize {
        self.held.iter().map(|(_, png)| png.len()).sum()
    }

    fn keep_what_is_listed(&mut self, feedback: &Feedback) {
        let is_listed = |frame: &FrozenFrame| {
            feedback.frames.contains(frame)
                || feedback.annotations.iter().any(|annotation| {
                    let review = &annotation.review;
                    let chosen = review.choice.as_ref().and_then(|c| c.frame.as_ref());
                    let after = review.after.as_ref().map(|after| &after.frame);
                    chosen == Some(frame) || after == Some(frame)
                })
        };
        self.held.retain(|(frame, _)| is_listed(frame));
        self.fetched.retain(|(frame, _)| is_listed(frame));
    }
}

pub(super) struct Still {
    wanted: Option<Wanted>,
    loaded: Option<Loaded>,
    trouble: Option<String>,
    decoder: Option<Decoder>,
    of_the_host: PicturesOfTheHost,
    wake: Wake,
    is_demo: bool,
}

impl Still {
    pub fn new(wake: Wake, is_demo: bool) -> Self {
        Self {
            wanted: None,
            loaded: None,
            trouble: None,
            decoder: None,
            of_the_host: PicturesOfTheHost::default(),
            wake,
            is_demo,
        }
    }

    pub fn follow(&mut self, state: &UiState) -> bool {
        self.of_the_host.keep_what_is_listed(&state.feedback);
        let side = state.still.map(|(_, side)| side);
        let wanted = side.and_then(|side| {
            let frame = state.frame_of(side)?.clone();
            Some(Wanted { frame, side })
        });
        if self.wanted == wanted {
            return false;
        }
        self.loaded = None;
        self.trouble = None;
        self.decoder = None;
        self.wanted = wanted;
        if let Some(Wanted { frame, side }) = &self.wanted {
            let meta = meta_of(frame);
            if self.is_demo {
                let png = super::canned::still(*side);
                let decoded = decode(meta.format, &png).map(|image| (meta, image));
                self.receive(decoded);
                return true;
            }
            if let Some(noa) = state.noa_of_the_host() {
                match self.of_the_host.of(frame) {
                    Some(png) => self.decode(meta, png.clone()),
                    None => self.of_the_host.fetch(frame, noa, &self.wake),
                }
                return true;
            }
            match read(&frame.path) {
                Ok(png) => self.decode(meta, png),
                Err(reason) => self.trouble = Some(reason),
            }
        }
        true
    }

    fn decode(&mut self, meta: FrameMeta, png: Vec<u8>) {
        let decoder = Decoder::start(self.wake.clone());
        decoder.put(meta, png);
        self.decoder = Some(decoder);
    }

    fn take_what_the_host_sent(&mut self) {
        for (frame, result) in self.of_the_host.take_what_arrived() {
            let is_wanted = self.wanted.as_ref().is_some_and(|w| w.frame == frame);
            match result {
                Ok(png) => {
                    if is_wanted {
                        self.decode(meta_of(&frame), png.clone());
                    }
                    self.of_the_host.hold(frame, png);
                }
                Err(error) if is_wanted => self.trouble = Some(error.message),
                Err(_) => {}
            }
        }
    }

    pub fn take_what_was_decoded(&mut self) {
        self.take_what_the_host_sent();
        if let Some(decoded) = self.decoder.as_ref().and_then(Decoder::take) {
            self.decoder = None;
            self.receive(decoded);
        }
    }

    fn receive(&mut self, decoded: Result<(FrameMeta, Rgba)>) {
        let Some(wanted) = &self.wanted else {
            return;
        };
        match decoded {
            Ok((meta, image)) => {
                let viewport = wanted.frame.viewport;
                self.loaded = Some(Loaded {
                    meta,
                    image,
                    natural: (viewport.width.into(), viewport.height.into()),
                });
            }
            Err(error) => self.trouble = Some(error.message),
        }
    }

    pub fn is_wanted(&self) -> bool {
        self.wanted.is_some()
    }

    pub fn loaded(&self) -> Option<&Loaded> {
        self.loaded.as_ref()
    }

    pub fn fail(&mut self, reason: String) {
        self.trouble = Some(reason);
    }

    pub fn hint(&self) -> Option<String> {
        let wanted = self.wanted.as_ref()?;
        let what = match wanted.side {
            Side::Before => "修正前（注釈を付けたときの画面）",
            Side::Chosen => "選んだ案（ページで試して決めたときの画面）",
            Side::After => "修正後（エージェントが報告したときの画面）",
        };
        Some(match (&self.trouble, &self.loaded) {
            (Some(reason), _) => format!("{what}を表示できません: {reason}"),
            (None, None) => format!("{what}を読み込んでいます"),
            (None, Some(_)) => format!("{what}です。操作は届きません"),
        })
    }
}

fn meta_of(frame: &FrozenFrame) -> FrameMeta {
    FrameMeta {
        seq: frame.id,
        format: ImageFormat::Png,
        css_width: frame.css_width,
        css_height: frame.css_height,
        frozen: Some(frame.id),
        live: 0,
    }
}

fn read(path: &Path) -> std::result::Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| error.to_string())
}

pub(super) fn place_in_the_report(state: &UiState) -> Option<CssRect> {
    let annotation = state.chosen()?;
    let before = state.frame_of(Side::Before)?.scroll.unwrap_or_default();
    let after = state.frame_of(Side::After)?.scroll.unwrap_or(before);
    let rect = annotation.mark.rect();
    Some(CssRect {
        x: rect.x + before.0 - after.0,
        y: rect.y + before.1 - after.1,
        ..rect
    })
}
