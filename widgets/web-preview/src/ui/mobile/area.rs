use noa_gpui_core::accesskit;
use noa_gpui_core::style::{Size as LayoutSize, auto, length, percent};
use noa_gpui_core::{
    Cursor, Event, EventCx, Key, Modifiers, PaintCx, PointerButton, Role, Style, Widget,
};
use noa_gpui_scene::{Border, ImageId, Point, Rect, Size};
use web_preview::mobile::{Key as DeviceKey, Touch};

use super::super::geometry::PageMap;

const FOCUS_RING: f32 = 2.0;
pub(super) const RING_GAP: f32 = 2.0 * FOCUS_RING;
const CARET_HEIGHT: f32 = 16.0;
const WHEEL_REST: f64 = 0.12;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum AreaNews {
    Touch(Touch, (f64, f64)),
    Hover(Option<(f64, f64)>),
    Key(DeviceKey),
    Text(String),
}

#[derive(Clone, Copy, Debug)]
struct Pull {
    at: Point,
    turned: f64,
}

#[derive(Default)]
pub(super) struct ScreenArea {
    pub map: Option<PageMap>,
    pub is_annotating: bool,
    pub around_the_picture: Option<Rect>,
    pub uploaded: Option<(ImageId, Rect)>,
    down: Option<Point>,
    pull: Option<Pull>,
}

impl ScreenArea {
    fn touch(&self, cx: &mut EventCx, touch: Touch, pos: Point) {
        if let Some(map) = &self.map {
            cx.emit(AreaNews::Touch(touch, map.to_css_clamped(pos)));
        }
    }

    fn end_the_pull(&mut self, cx: &mut EventCx) {
        if let Some(pull) = self.pull.take() {
            self.touch(cx, Touch::Up, pull.at);
        }
    }

    fn turn(&mut self, cx: &mut EventCx, pos: Point, delta: Point) {
        let Some(map) = self.map else { return };
        if self.down.is_some() || self.is_annotating || map.to_css(pos).is_none() {
            return;
        }
        let from = match self.pull {
            Some(pull) => pull.at,
            None => {
                self.touch(cx, Touch::Down, pos);
                pos
            }
        };
        let to = Point::new(from.x + delta.x, from.y + delta.y);
        let turned = cx.now();
        self.touch(cx, Touch::Move, to);
        self.pull = Some(Pull { at: to, turned });
        if map.to_css(to).is_none() {
            self.end_the_pull(cx);
        }
        cx.request_timer(WHEEL_REST);
    }

    fn key(&self, cx: &mut EventCx, key: Key, held: Modifiers) -> bool {
        if held.command && key == Key::Char('v') {
            let pasted = cx.clipboard().read_text().filter(|text| !text.is_empty());
            pasted.map(|text| cx.emit(AreaNews::Text(text)));
            return true;
        }
        if held.command || held.ctrl || held.alt {
            return false;
        }
        let key = match key {
            Key::Enter => DeviceKey::Enter,
            Key::Backspace => DeviceKey::Backspace,
            Key::Escape => DeviceKey::Escape,
            Key::ArrowLeft => DeviceKey::Left,
            Key::ArrowRight => DeviceKey::Right,
            Key::ArrowUp => DeviceKey::Up,
            Key::ArrowDown => DeviceKey::Down,
            Key::Space | Key::Char(_) => return true,
            _ => return false,
        };
        cx.emit(AreaNews::Key(key));
        true
    }
}

impl Widget for ScreenArea {
    fn style(&self) -> Style {
        Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            min_size: LayoutSize::length(0.0),
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        }
    }

    fn paint(&mut self, cx: &mut PaintCx) {
        let (ground, accent) = (cx.color(Role::SurfaceAlt), cx.color(Role::Accent));
        cx.rounded_rect(cx.bounds(), 0.0, ground, Border::default());
        if let (true, Some(around)) = (cx.is_focused(), self.around_the_picture) {
            let ring = Border {
                width: FOCUS_RING,
                color: accent,
            };
            cx.rounded_rect(around, FOCUS_RING, ground, ring);
        }
        if let Some((picture, page)) = self.uploaded {
            cx.image(page, picture);
        }
    }

    fn event(&mut self, cx: &mut EventCx, event: &Event) {
        match event {
            Event::PointerDown {
                pos,
                button: PointerButton::Primary,
            } => {
                cx.request_focus();
                self.end_the_pull(cx);
                if self.map.is_some_and(|map| map.to_css(*pos).is_some()) {
                    self.down = Some(*pos);
                    cx.capture_pointer();
                    self.touch(cx, Touch::Down, *pos);
                }
                cx.set_handled();
            }
            Event::PointerMove { pos } if self.down.is_some() => {
                self.down = Some(*pos);
                self.touch(cx, Touch::Move, *pos);
                cx.set_handled();
            }
            Event::PointerMove { pos } if self.is_annotating => {
                let at = self.map.and_then(|map| map.to_css(*pos));
                cx.emit(AreaNews::Hover(at));
            }
            Event::PointerUp {
                pos,
                button: PointerButton::Primary,
            } if self.down.take().is_some() => {
                self.touch(cx, Touch::Up, *pos);
                cx.set_handled();
            }
            Event::CaptureLost => {
                if let Some(last) = self.down.take() {
                    self.touch(cx, Touch::Up, last);
                }
            }
            Event::HoverChanged(false) if self.is_annotating => cx.emit(AreaNews::Hover(None)),
            Event::Wheel { pos, delta, .. } => {
                self.turn(cx, *pos, *delta);
                cx.set_handled();
            }
            Event::Timer { now } => {
                let rests = |pull: Pull| now - pull.turned >= WHEEL_REST * 0.9;
                if self.pull.is_some_and(rests) {
                    self.end_the_pull(cx);
                }
            }
            Event::KeyDown { key, modifiers } => {
                if self.key(cx, *key, *modifiers) {
                    cx.set_handled();
                }
            }
            Event::Text(text) => {
                cx.emit(AreaNews::Text(text.clone()));
                cx.set_handled();
            }
            _ => {}
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    fn cursor(&self, _local: Point, _size: Size) -> Option<Cursor> {
        self.is_annotating.then_some(Cursor::Crosshair)
    }

    fn text_input_area(&self) -> Option<Rect> {
        let is_typed_into = self.map.is_some() && !self.is_annotating;
        is_typed_into.then(|| Rect::new(0.0, 0.0, 1.0, CARET_HEIGHT))
    }

    fn accessibility_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::Canvas)
    }
}
