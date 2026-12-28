use std::path::Path;
use std::sync::Arc;

use web_preview::error::Result;
use web_preview::frame::{Decoder, Rgba, decode};
use web_preview::model::{CssRect, FrameMeta, FrozenFrame, ImageFormat};

use super::panel::{Side, UiState};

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

pub(super) struct Still {
    wanted: Option<Wanted>,
    loaded: Option<Loaded>,
    trouble: Option<String>,
    decoder: Option<Decoder>,
    wake: Arc<dyn Fn() + Send + Sync>,
    is_demo: bool,
}

impl Still {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>, is_demo: bool) -> Self {
        Self {
            wanted: None,
            loaded: None,
            trouble: None,
            decoder: None,
            wake,
            is_demo,
        }
    }

    pub fn follow(&mut self, state: &UiState) -> bool {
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
            let meta = FrameMeta {
                seq: frame.id,
                format: ImageFormat::Png,
                css_width: frame.css_width,
                css_height: frame.css_height,
                frozen: Some(frame.id),
                live: 0,
            };
            if self.is_demo {
                let png = super::canned::still(*side);
                let decoded = decode(meta.format, &png).map(|image| (meta, image));
                self.receive(decoded);
                return true;
            }
            match read(&frame.path) {
                Ok(png) => {
                    let decoder = Decoder::start(self.wake.clone());
                    decoder.put(meta, png);
                    self.decoder = Some(decoder);
                }
                Err(reason) => self.trouble = Some(reason),
            }
        }
        true
    }

    pub fn take_what_was_decoded(&mut self) {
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
