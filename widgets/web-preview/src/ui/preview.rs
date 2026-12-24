use std::sync::Arc;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, JustifyContent, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, TextChanged, TextField, TextSubmitted,
    Truncation,
};
use noa_gpui_core::{
    Cursor, Event, EventCx, Key, Message, Modifiers, PaintCx, PointerButton, Role, Style, UiTree,
    Widget, WidgetId, accesskit,
};
use noa_gpui_scene::{Border, Color, ImageId, Point, Rect, Size};
use noa_gpui_text::TextStore;
use web_preview::error::Result;
use web_preview::feedback::annotate::{Overlay, draw};
use web_preview::frame::{Decoder, Rgba, decode};
use web_preview::limits::{MAX_ANNOTATIONS, MAX_COMMENT_CHARS};
use web_preview::model::{
    Annotation, CssRect, ElementInfo, FrameMeta, Load, Mark, Phase, SessionView, Target,
};
use web_preview::wire::{
    Button as MouseButton, HistoryStep, InputEvent, MarkRequest, Mods, Request,
};

use super::geometry::PageMap;
use super::panel::{Action, Mode, Panel, UiState};
use super::surface::Surface;
use super::toolbar::{full_width_field, reopen};
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::text::Text;

const PAGE_MARGIN: f32 = 6.0;
const FOCUS_RING: f32 = 2.0;
const CARET_HEIGHT: f32 = 20.0;
const DRAG_THRESHOLD: f32 = 4.0;
const HOVER_INTERVAL: f64 = 0.08;
const CARD_WIDTH: f32 = 460.0;
const CARD_LINES: u32 = 8;
const HINT_HEIGHT: f32 = 22.0;
const LEAST_REGION_SIDE: f64 = 1.0;
const SAME_POSITION: f64 = 0.01;

const PICTURE_CHANGED: &str =
    "画面が変わりました。コメントは残っています。今の画面でもう一度選んでください";

#[derive(Clone, Copy, Debug, PartialEq)]
struct WheelTurn {
    pos: Point,
    delta: Point,
    mods: Mods,
}

#[derive(Clone, Debug, PartialEq)]
enum PageInput {
    Pressed {
        pos: Point,
        button: MouseButton,
        count: u32,
        mods: Mods,
    },
    Released {
        pos: Point,
        button: MouseButton,
        mods: Mods,
    },
    Moved {
        pos: Point,
        mods: Mods,
    },
    Wheeled(Vec<WheelTurn>),
    Typed(InputEvent),
    Composed(String),
    Rested,
    Left,
    CaptureLost,
    FocusMoved,
    FocusLeaves,
}

fn mods(held: Modifiers) -> Mods {
    Mods {
        shift: held.shift,
        ctrl: held.ctrl,
        alt: held.alt,
        meta: held.meta,
    }
}

fn mouse_button(button: PointerButton) -> MouseButton {
    match button {
        PointerButton::Primary => MouseButton::Left,
        PointerButton::Secondary => MouseButton::Right,
        PointerButton::Middle => MouseButton::Middle,
    }
}

const KEY_ENTER: u32 = 13;
const KEY_F1: u32 = 112;

fn named(key: Key) -> Option<(String, String, u32)> {
    let (name, code) = match key {
        Key::Tab => ("Tab", 9),
        Key::Enter => ("Enter", KEY_ENTER),
        Key::Escape => ("Escape", 27),
        Key::PageUp => ("PageUp", 33),
        Key::PageDown => ("PageDown", 34),
        Key::End => ("End", 35),
        Key::Home => ("Home", 36),
        Key::ArrowLeft => ("ArrowLeft", 37),
        Key::ArrowUp => ("ArrowUp", 38),
        Key::ArrowRight => ("ArrowRight", 39),
        Key::ArrowDown => ("ArrowDown", 40),
        Key::Backspace => ("Backspace", 8),
        Key::Delete => ("Delete", 46),
        Key::ContextMenu => ("ContextMenu", 93),
        Key::Space => return character(' '),
        Key::Char(typed) => return character(typed),
        _ => {
            let number = u32::from(key.function_number()?);
            let name = format!("F{number}");
            return Some((name.clone(), name, KEY_F1 + number - 1));
        }
    };
    Some((name.into(), name.into(), code))
}

const SYMBOL_KEYS: [(&str, &str, u32); 22] = [
    (" ", "Space", 32),
    ("0)", "Digit0", 48),
    ("1!", "Digit1", 49),
    ("2@", "Digit2", 50),
    ("3#", "Digit3", 51),
    ("4$", "Digit4", 52),
    ("5%", "Digit5", 53),
    ("6^", "Digit6", 54),
    ("7&", "Digit7", 55),
    ("8*", "Digit8", 56),
    ("9(", "Digit9", 57),
    (";:", "Semicolon", 186),
    ("=+", "Equal", 187),
    (",<", "Comma", 188),
    ("-_", "Minus", 189),
    (".>", "Period", 190),
    ("/?", "Slash", 191),
    ("`~", "Backquote", 192),
    ("[{", "BracketLeft", 219),
    ("\\|", "Backslash", 220),
    ("]}", "BracketRight", 221),
    ("'\"", "Quote", 222),
];

fn character(typed: char) -> Option<(String, String, u32)> {
    if typed.is_ascii_alphabetic() {
        let upper = typed.to_ascii_uppercase();
        return Some((typed.into(), format!("Key{upper}"), upper.into()));
    }
    SYMBOL_KEYS
        .iter()
        .find(|(characters, _, _)| characters.contains(typed))
        .map(|(_, code, number)| (typed.into(), (*code).into(), *number))
}

fn editing_command(key: Key, held: Modifiers) -> Option<&'static str> {
    if held.shift || held.alt || held.control() {
        return None;
    }
    match key {
        Key::Char('a') => Some("selectAll"),
        Key::Char('c') => Some("copy"),
        Key::Char('v') => Some("paste"),
        Key::Char('x') => Some("cut"),
        Key::Char('z') => Some("undo"),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
enum KeyUse {
    Page(InputEvent),
    TextFollows,
    LeavesPage,
    Window,
}

fn key_use(key: Key, held: Modifiers) -> KeyUse {
    if key == Key::Escape && held.shift {
        return KeyUse::LeavesPage;
    }
    let command = editing_command(key, held).filter(|_| held.command);
    if held.command && command.is_none() {
        return KeyUse::Window;
    }
    if matches!(key, Key::Space | Key::Char(_)) && !held.ctrl && !held.command {
        return KeyUse::TextFollows;
    }
    match named(key) {
        Some((key, code, key_code)) => KeyUse::Page(InputEvent::Key {
            key,
            code,
            key_code,
            text: (key_code == KEY_ENTER).then(|| "\r".into()),
            command: command.map(Into::into),
            mods: mods(held),
        }),
        None => KeyUse::Window,
    }
}

fn typed(text: &str, held: Modifiers) -> InputEvent {
    let mut characters = text.chars();
    if let (Some(only), None) = (characters.next(), characters.next())
        && let Some((key, code, key_code)) = character(only)
    {
        return InputEvent::Key {
            key,
            code,
            key_code,
            text: Some(text.into()),
            command: None,
            mods: mods(held),
        };
    }
    InputEvent::Insert { text: text.into() }
}

fn wheel_over_the_page(map: PageMap, turns: &[WheelTurn]) -> Option<InputEvent> {
    let mut sum = Point::default();
    let mut newest = None;
    for turn in turns {
        if let Some(css) = map.to_css(turn.pos) {
            sum = Point::new(sum.x + turn.delta.x, sum.y + turn.delta.y);
            newest = Some((css, turn.mods));
        }
    }
    let ((x, y), mods) = newest?;
    let scrolled = |delta: f32| -f64::from(delta) * map.css_per_point();
    Some(InputEvent::Wheel {
        x,
        y,
        dx: scrolled(sum.x),
        dy: scrolled(sum.y),
        mods,
    })
}

#[derive(Default)]
struct Begun {
    moved: Option<(Point, Mods)>,
    wheeled: Vec<WheelTurn>,
    hover_is_due: bool,
    pressed_at: Point,
    pressed: Vec<PointerButton>,
    pressed_earlier: Vec<PointerButton>,
    outlasts_a_release: bool,
}

impl Begun {
    fn let_go(&mut self) {
        let mut pressed_earlier = std::mem::take(&mut self.pressed_earlier);
        pressed_earlier.append(&mut self.pressed);
        *self = Self {
            pressed_earlier,
            ..Self::default()
        };
    }

    fn release(&mut self, button: PointerButton) {
        for pressed in [&mut self.pressed, &mut self.pressed_earlier] {
            pressed.retain(|pressed| *pressed != button);
        }
    }

    fn has_a_button_down(&self) -> bool {
        !(self.pressed.is_empty() && self.pressed_earlier.is_empty())
    }
}

#[derive(Default)]
struct PageArea {
    annotating: bool,
    takes: Takes,
    turn: u64,
    uploaded: Option<(ImageId, Rect)>,
    begun: Begun,
}

impl PageArea {
    fn serve(&mut self, display: &Display) -> bool {
        self.annotating = display.annotating;
        self.takes = display.takes;
        let has_ended = self.turn != display.turn;
        if has_ended {
            self.turn = display.turn;
            self.begun.let_go();
        }
        has_ended
    }

    fn flush(&mut self, cx: &mut EventCx) {
        if let Some((pos, mods)) = self.begun.moved.take() {
            cx.emit(PageInput::Moved { pos, mods });
        }
        if !self.begun.wheeled.is_empty() {
            let turns = std::mem::take(&mut self.begun.wheeled);
            cx.emit(PageInput::Wheeled(turns));
        }
    }

    fn key(&mut self, cx: &mut EventCx, key: Key, held: Modifiers) {
        let input = match key_use(key, held) {
            KeyUse::Window => return,
            KeyUse::TextFollows => None,
            KeyUse::LeavesPage => Some(PageInput::FocusLeaves),
            KeyUse::Page(event) => Some(PageInput::Typed(event)),
        };
        cx.set_handled();
        if let Some(input) = input {
            self.flush(cx);
            cx.emit(input);
        }
    }
}

impl Widget for PageArea {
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
        let bounds = cx.bounds();
        let ring = Border {
            width: if cx.is_focused() { FOCUS_RING } else { 0.0 },
            color: cx.color(Role::Accent),
        };
        let ground = cx.color(Role::SurfaceAlt);
        cx.rounded_rect(bounds, 0.0, ground, ring);
        if let Some((picture, page)) = self.uploaded {
            cx.image(page, picture);
            let edge = Border {
                width: 1.0,
                color: cx.color(Role::Separator),
            };
            cx.rounded_rect(page, 0.0, Color::TRANSPARENT, edge);
        }
    }

    fn event(&mut self, cx: &mut EventCx, event: &Event) {
        match event {
            Event::PointerMove { .. }
                if self.takes == Takes::Nothing || !self.begun.pressed_earlier.is_empty() =>
            {
                cx.set_handled();
            }
            Event::PointerMove { pos } => {
                self.begun.moved = Some((*pos, mods(cx.modifiers())));
                cx.request_animation_frame();
                if self.takes == Takes::Marks && !self.begun.hover_is_due {
                    self.begun.hover_is_due = true;
                    cx.request_timer(HOVER_INTERVAL);
                }
                cx.set_handled();
            }
            Event::PointerDown { pos, button } => {
                self.flush(cx);
                self.begun.release(*button);
                self.begun.pressed.push(*button);
                self.begun.pressed_at = cx.local(*pos);
                cx.capture_pointer();
                cx.emit(PageInput::Pressed {
                    pos: *pos,
                    button: mouse_button(*button),
                    count: cx.click_count().into(),
                    mods: mods(cx.modifiers()),
                });
                cx.set_handled();
            }
            Event::PointerUp { pos, button } => {
                self.flush(cx);
                self.begun.release(*button);
                self.begun.outlasts_a_release = self.begun.has_a_button_down();
                cx.emit(PageInput::Released {
                    pos: *pos,
                    button: mouse_button(*button),
                    mods: mods(cx.modifiers()),
                });
                cx.set_handled();
            }
            Event::CaptureLost => {
                if std::mem::take(&mut self.begun.outlasts_a_release) {
                    cx.capture_pointer();
                    return;
                }
                self.flush(cx);
                self.begun.pressed.clear();
                if !self.begun.pressed_earlier.is_empty() {
                    cx.capture_pointer();
                }
                cx.emit(PageInput::CaptureLost);
            }
            Event::HoverChanged(false) => {
                self.flush(cx);
                cx.emit(PageInput::Left);
            }
            Event::Wheel { .. } if self.takes != Takes::Input => cx.set_handled(),
            Event::Wheel { pos, delta } => {
                self.begun.wheeled.push(WheelTurn {
                    pos: *pos,
                    delta: *delta,
                    mods: mods(cx.modifiers()),
                });
                cx.request_animation_frame();
                cx.set_handled();
            }
            Event::AnimationFrame { .. } => self.flush(cx),
            Event::Timer { .. } => {
                self.begun.hover_is_due = false;
                self.flush(cx);
                cx.emit(PageInput::Rested);
            }
            Event::KeyDown { key, modifiers } if !self.annotating => self.key(cx, *key, *modifiers),
            Event::Text(text) if !self.annotating => {
                self.flush(cx);
                cx.emit(PageInput::Composed(String::new()));
                cx.emit(PageInput::Typed(typed(text, cx.modifiers())));
                cx.set_handled();
            }
            Event::Composition { text, .. } if !self.annotating => {
                cx.emit(PageInput::Composed(text.clone()));
                cx.set_handled();
            }
            Event::FocusChanged(focused) => {
                if !focused {
                    cx.emit(PageInput::Composed(String::new()));
                }
                cx.emit(PageInput::FocusMoved);
            }
            _ => {}
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    fn cursor(&self, _local: Point, _size: Size) -> Option<Cursor> {
        self.annotating.then_some(Cursor::Crosshair)
    }

    fn text_input_area(&self) -> Option<Rect> {
        let Point { x, y } = self.begun.pressed_at;
        (self.takes == Takes::Input).then(|| Rect::new(x, y, 1.0, CARET_HEIGHT))
    }

    fn accessibility_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::WebView)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Takes {
    Input,
    Marks,
    #[default]
    Nothing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    Live,
    Frozen,
    #[default]
    Gone,
}

impl Page {
    fn of(state: &UiState) -> Self {
        let has_a_page = |view: &&SessionView| {
            state.lost.is_none()
                && view.phase == Phase::Ready
                && matches!(view.load, Load::Loading | Load::Loaded)
        };
        match state.view.as_ref().filter(has_a_page) {
            Some(view) if view.frozen.is_some() => Page::Frozen,
            Some(_) => Page::Live,
            None => Page::Gone,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shows {
    Live,
    PastLive,
    Frozen(u64),
}

impl Shows {
    fn of(meta: &FrameMeta) -> Self {
        meta.frozen.map_or(Shows::Live, Shows::Frozen)
    }

    fn once_ended(self) -> Self {
        match self {
            Shows::Live | Shows::PastLive => Shows::PastLive,
            Shows::Frozen(id) => Shows::Frozen(id),
        }
    }
}

struct Undecoded {
    seq: u64,
    shows: Shows,
}

struct Picture {
    meta: FrameMeta,
    shows: Shows,
    size: (u32, u32),
    natural: (f64, f64),
    image: Option<Rgba>,
    shown: Option<Marks>,
}

impl Picture {
    fn has_the_scale_of(&self, other: &Picture) -> bool {
        let scale = |of: &Picture| (of.size, of.meta.css_width, of.meta.css_height);
        scale(self) == scale(other)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Marks {
    annotations: Vec<Annotation>,
    hover: Option<CssRect>,
    drag: Option<CssRect>,
}

impl Marks {
    fn drawn_on(&self, image: &Rgba, css_width: f64) -> Option<Rgba> {
        if *self == Marks::default() {
            return None;
        }
        let mut image = image.clone();
        let overlay = Overlay {
            annotations: &self.annotations,
            hover: self.hover,
            drag: self.drag,
        };
        draw(&mut image, css_width, &overlay);
        Some(image)
    }
}

struct Marking {
    frame: u64,
    from: Point,
    from_css: (f64, f64),
    to_css: (f64, f64),
    is_region: bool,
}

struct Draft {
    frame: u64,
    mark: MarkRequest,
    outline: Option<CssRect>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Click {
    at: f64,
    counted: u32,
    sent: u32,
}

#[derive(Default)]
struct Touch {
    composition: String,
    last_click: Option<Click>,
    held: Vec<(MouseButton, u32)>,
    last_css: (f64, f64),
    pointer: Option<(f64, f64)>,
    asked: Option<(f64, f64)>,
    marking: Option<Marking>,
}

#[derive(Default)]
struct Display {
    page: Page,
    annotating: bool,
    undecoded: Option<Undecoded>,
    picture: Option<Picture>,
    takes: Takes,
    turn: u64,
    touch: Touch,
    draft: Option<Draft>,
    map: Option<PageMap>,
}

impl Display {
    fn look(&mut self, state: &UiState) {
        self.page = Page::of(state);
        self.annotating = state.mode == Mode::Annotate;
        match self.page {
            Page::Live => {}
            Page::Frozen => self.end_live(),
            Page::Gone => {
                self.end_live();
                self.picture = None;
                self.leave();
            }
        }
        self.decide();
    }

    fn next_frame_is_of_a_new_connection(&self) -> bool {
        self.undecoded.is_some()
    }

    fn arrive(&mut self, meta: &FrameMeta) {
        if meta.frozen.is_some() || self.next_frame_is_of_a_new_connection() {
            self.end_live();
        }
        self.undecoded = Some(Undecoded {
            seq: meta.seq,
            shows: Shows::of(meta),
        });
        self.decide();
    }

    fn adopt(&mut self, meta: FrameMeta, image: Rgba) {
        let shows = match self.undecoded.take() {
            Some(frame) => frame.shows,
            None => Shows::of(&meta),
        };
        let size = (image.width, image.height);
        let next = Picture {
            meta,
            shows,
            size,
            natural: (size.0.into(), size.1.into()),
            image: Some(image),
            shown: None,
        };
        match &self.picture {
            Some(last) if last.shows == shows => {
                if !last.has_the_scale_of(&next) {
                    self.let_go();
                    self.map = None;
                }
            }
            _ => self.leave(),
        }
        self.picture = Some(next);
        self.decide();
    }

    fn end_live(&mut self) {
        if let Some(frame) = &mut self.undecoded {
            frame.shows = frame.shows.once_ended();
        }
        if let Some(picture) = &mut self.picture
            && picture.shows == Shows::Live
        {
            picture.shows = Shows::PastLive;
            self.leave();
        }
    }

    fn decide(&mut self) {
        let shows = self.picture.as_ref().map(|picture| picture.shows);
        let takes = match (shows, self.page) {
            (Some(Shows::Live), Page::Live) if !self.annotating => Takes::Input,
            (Some(Shows::Frozen(_)), Page::Frozen) if self.annotating => Takes::Marks,
            _ => Takes::Nothing,
        };
        if self.takes != takes {
            self.takes = takes;
            self.let_go();
        }
    }

    fn let_go(&mut self) {
        self.touch = Touch::default();
        self.turn += 1;
    }

    fn count_click(&mut self, at: f64, counted: u32, longest_pause: f64) -> u32 {
        let goes_on = |last: &Click| last.counted + 1 == counted && at - last.at <= longest_pause;
        let last = self.touch.last_click.filter(goes_on);
        let sent = last.map_or(1, |last| last.sent + 1);
        self.touch.last_click = Some(Click { at, counted, sent });
        sent
    }

    fn leave(&mut self) {
        self.let_go();
        self.draft = None;
        self.map = None;
    }

    fn frozen_frame(&self) -> Option<u64> {
        match self.picture.as_ref()?.shows {
            Shows::Frozen(id) => Some(id),
            Shows::Live | Shows::PastLive => None,
        }
    }
}

struct SentMark {
    frame: u64,
    mark: MarkRequest,
    comment: String,
}

impl SentMark {
    fn resembles(&self, annotation: &Annotation) -> bool {
        self.frame == annotation.frame
            && self.comment == annotation.comment
            && match (&self.mark, &annotation.mark) {
                (MarkRequest::Region(sent), Mark::Region(listed)) => is_same_place(sent, listed),
                (MarkRequest::Element(_), Mark::Element(_)) => true,
                _ => false,
            }
    }

    fn lies_on(&self, annotation: &Annotation) -> bool {
        match self.mark {
            MarkRequest::Element(Target::Point { x, y }) => covers(&annotation.mark.rect(), (x, y)),
            MarkRequest::Element(Target::Selector(_)) | MarkRequest::Region(_) => true,
        }
    }
}

struct Submitted {
    sent: SentMark,
    selected_before: Option<u64>,
    listed_before: u64,
    replaced: bool,
    rewritten: bool,
}

fn between(a: (f64, f64), b: (f64, f64)) -> CssRect {
    CssRect {
        x: a.0.min(b.0),
        y: a.1.min(b.1),
        width: (a.0 - b.0).abs().max(LEAST_REGION_SIDE),
        height: (a.1 - b.1).abs().max(LEAST_REGION_SIDE),
    }
}

fn is_same_place(a: &CssRect, b: &CssRect) -> bool {
    [
        (a.x, b.x),
        (a.y, b.y),
        (a.width, b.width),
        (a.height, b.height),
    ]
    .iter()
    .all(|(a, b)| (a - b).abs() < SAME_POSITION)
}

fn covers(rect: &CssRect, (x, y): (f64, f64)) -> bool {
    (rect.x..=rect.x + rect.width).contains(&x) && (rect.y..=rect.y + rect.height).contains(&y)
}

fn centred(area: Rect, (width, height): (f64, f64)) -> Rect {
    let (width, height) = (area.width.min(width as f32), area.height.min(height as f32));
    Rect::new(
        area.x + ((area.width - width) / 2.0).floor(),
        area.y + ((area.height - height) / 2.0).floor(),
        width,
        height,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WayOn {
    Search,
    Restart,
    Reopen,
    Back,
    Reconnect,
}

#[derive(Clone, Debug, PartialEq)]
struct Card {
    title: &'static str,
    cause: String,
    ways: [Option<(&'static str, WayOn)>; 2],
}

impl Card {
    fn waiting(title: &'static str) -> Self {
        Self::stopped(title, "", [None, None])
    }

    fn stopped(
        title: &'static str,
        cause: impl Into<String>,
        ways: [Option<(&'static str, WayOn)>; 2],
    ) -> Self {
        Self {
            title,
            cause: cause.into(),
            ways,
        }
    }

    fn of(state: &UiState, has_picture: bool) -> Option<Card> {
        if let Some(reason) = &state.lost {
            let ways = [Some(("再接続", WayOn::Reconnect)), None];
            return Some(Card::stopped("接続が切れました", reason, ways));
        }
        let Some(view) = &state.view else {
            return Some(Card::waiting("接続しています"));
        };
        let has_address = !view.url.is_empty();
        match (&view.phase, &view.load) {
            (Phase::Starting, _) => Some(Card::waiting("ブラウザを起動しています")),
            (Phase::NoBrowser { searched }, _) => Some(Card::stopped(
                "ブラウザが見つかりません",
                format!(
                    "Chrome、Chromium、Edge、Brave のどれかが必要です。\n探した場所: {}",
                    searched.join("、")
                ),
                [Some(("再試行", WayOn::Search)), None],
            )),
            (Phase::Crashed { reason }, _) => Some(Card::stopped(
                "異常終了しました",
                reason,
                [
                    Some(("再起動", WayOn::Restart)),
                    has_address.then_some(("再読み込み", WayOn::Reopen)),
                ],
            )),
            (Phase::Closed { reason }, _) => Some(Card::stopped(
                "プレビューを終了しました",
                reason,
                [Some(("再接続", WayOn::Reconnect)), None],
            )),
            (Phase::Ready, Load::Failed { reason }) => Some(Card::stopped(
                "ページを表示できません",
                if has_address {
                    format!("{reason}\n{}", view.url)
                } else {
                    reason.clone()
                },
                [
                    has_address.then_some(("再試行", WayOn::Reopen)),
                    view.can_go_back.then_some(("戻る", WayOn::Back)),
                ],
            )),
            (Phase::Ready, Load::Blank) => Some(Card::stopped(
                "表示するページがありません",
                "上のアドレス欄に入力して Return を押すと、ここに表示します。",
                [None, None],
            )),
            (Phase::Ready, _) if !cfg!(target_os = "macos") && !state.demo => {
                Some(Card::waiting("ページの表示は macOS だけで利用できます"))
            }
            (Phase::Ready, Load::Loading | Load::Loaded) => {
                (!has_picture).then(|| Card::waiting("ページの表示を待っています"))
            }
        }
    }
}

struct CardWidgets {
    panel: WidgetId,
    title: WidgetId,
    cause: WidgetId,
    browser: WidgetId,
    ways: [WidgetId; 2],
}

struct Editor {
    row: WidgetId,
    subject: WidgetId,
    comment: WidgetId,
    add: WidgetId,
    cancel: WidgetId,
}

pub(crate) struct Preview {
    stage: WidgetId,
    area: WidgetId,
    hint: WidgetId,
    editor: Editor,
    card_widgets: CardWidgets,
    card: Option<Card>,
    surface: Surface,
    wake: Arc<dyn Fn() + Send + Sync>,
    decoder: Option<Decoder>,
    trouble: Option<String>,
    display: Display,
    marks: Marks,
    outdated_element: Option<ElementInfo>,
    submitted: Option<Submitted>,
    sent_earlier: Vec<SentMark>,
    newest_listed: u64,
}

fn input(event: InputEvent) -> Action {
    Action::Request(Request::Input { event })
}

fn say(tree: &mut UiTree, label: WidgetId, text: &str) {
    tree.update::<Label, _>(label, |label, cx| label.set_text(cx, text));
}

impl Preview {
    pub fn picture(&self) -> Option<Rgba> {
        let picture = self.display.picture.as_ref()?;
        let image = picture.image.as_ref()?;
        let marked = self.marks.drawn_on(image, picture.meta.css_width);
        Some(marked.unwrap_or_else(|| image.clone()))
    }

    pub fn show_uploaded(&mut self, tree: &mut UiTree, picture: ImageId) {
        let (Some(map), Some(origin)) = (self.display.map, tree.window_origin(self.area)) else {
            return;
        };
        let page = map.rect().translate(-origin.x, -origin.y);
        tree.update::<PageArea, _>(self.area, |area, cx| {
            area.uploaded = Some((picture, page));
            cx.request_paint();
        });
    }

    fn forget_what_is_being_decoded(&mut self) {
        self.decoder = Some(Decoder::start(self.wake.clone()));
    }

    fn drop_undecoded(&mut self, state: &UiState) -> Option<Action> {
        let seq = self.display.undecoded.take()?.seq;
        self.forget_what_is_being_decoded();
        let is_still_connected = state.view.is_some();
        is_still_connected.then_some(Action::FrameTaken(seq))
    }

    fn receive(&mut self, decoded: Result<(FrameMeta, Rgba)>) -> Option<u64> {
        match decoded {
            Ok((meta, image)) => {
                let seq = meta.seq;
                self.trouble = None;
                self.display.adopt(meta, image);
                Some(seq)
            }
            Err(error) => {
                self.trouble = Some(error.message);
                Some(self.display.undecoded.take()?.seq)
            }
        }
    }

    fn natural_size(picture: &Picture, state: &UiState) -> (f64, f64) {
        let pixels = (picture.size.0.into(), picture.size.1.into());
        let Some((id, view)) = picture.meta.frozen.zip(state.view.as_ref()) else {
            return pixels;
        };
        let viewport = match &view.frozen {
            Some(frozen) if frozen.id == id => frozen.viewport,
            _ => view.viewport,
        };
        (viewport.width.into(), viewport.height.into())
    }

    fn page_is_the_picture(&self, state: &UiState) -> bool {
        let frozen = state.view.as_ref().and_then(|view| view.frozen.as_ref());
        frozen.map(|frozen| frozen.id) == self.display.frozen_frame()
    }

    fn element_under(&self, state: &UiState, point: (f64, f64)) -> Option<CssRect> {
        self.display.touch.asked?;
        if self.outdated_element.is_some() || !self.page_is_the_picture(state) {
            return None;
        }
        let rect = state.element.as_ref()?.rect;
        covers(&rect, point).then_some(rect)
    }

    fn update_marks(&mut self, state: &UiState) {
        if self.outdated_element != state.element {
            self.outdated_element = None;
        }
        let Some(frame) = self.display.frozen_frame() else {
            self.marks = Marks::default();
            return;
        };
        let picked = match &self.display.draft {
            Some(Draft {
                mark: MarkRequest::Element(Target::Point { x, y }),
                ..
            }) if self.display.touch.asked == Some((*x, *y)) => self.element_under(state, (*x, *y)),
            _ => None,
        };
        if let (Some(draft), Some(rect)) = (&mut self.display.draft, picked) {
            draft.outline = Some(rect);
        }
        let annotating = state.mode == Mode::Annotate;
        let hovered = self
            .display
            .touch
            .pointer
            .filter(|_| annotating && self.display.touch.marking.is_none())
            .and_then(|point| self.element_under(state, point));
        let draft = self.display.draft.as_ref().filter(|_| annotating);
        let dragged = self
            .display
            .touch
            .marking
            .as_ref()
            .filter(|marking| annotating && marking.is_region)
            .map(|marking| between(marking.from_css, marking.to_css));
        self.marks = Marks {
            annotations: state
                .feedback
                .annotations
                .iter()
                .filter(|annotation| annotation.frame == frame)
                .cloned()
                .collect(),
            hover: hovered.or_else(|| draft?.outline),
            drag: dragged.or_else(|| match draft?.mark {
                MarkRequest::Region(rect) => Some(rect),
                MarkRequest::Element(_) => None,
            }),
        };
    }

    fn show(&mut self, state: &UiState) {
        self.update_marks(state);
        let Some(picture) = &mut self.display.picture else {
            return;
        };
        let Some(image) = &picture.image else {
            return;
        };
        if picture.shown.as_ref() == Some(&self.marks) {
            return;
        }
        let marked = self.marks.drawn_on(image, picture.meta.css_width);
        match self.surface.show(marked.as_ref().unwrap_or(image)) {
            Ok(()) => {
                picture.shown = Some(self.marks.clone());
                if picture.meta.frozen.is_none() && !state.demo {
                    picture.image = None;
                }
            }
            Err(error) if !state.demo => self.trouble = Some(error.message),
            Err(_) => {}
        }
    }

    fn page_map(&self, tree: &UiTree) -> Option<PageMap> {
        let picture = self.display.picture.as_ref()?;
        if tree.is_hidden(self.area) {
            return None;
        }
        let area = tree.visible_rect(self.area)?;
        let inner = Rect::new(
            area.x + PAGE_MARGIN,
            area.y + PAGE_MARGIN,
            area.width - 2.0 * PAGE_MARGIN,
            area.height - 2.0 * PAGE_MARGIN,
        );
        if inner.is_empty() {
            return None;
        }
        let meta = &picture.meta;
        PageMap::fit(
            centred(inner, picture.natural),
            meta.css_width,
            meta.css_height,
        )
    }

    fn page_input(
        &mut self,
        page_input: &PageInput,
        tree: &mut UiTree,
        state: &UiState,
    ) -> Vec<Action> {
        match page_input {
            PageInput::FocusMoved => Vec::new(),
            PageInput::FocusLeaves => {
                tree.focus_next(false);
                Vec::new()
            }
            _ => match self.display.takes {
                Takes::Input => self.forward(page_input, tree),
                Takes::Marks => self.mark(page_input, tree, state),
                Takes::Nothing => Vec::new(),
            },
        }
    }

    fn forward(&mut self, page_input: &PageInput, tree: &UiTree) -> Vec<Action> {
        let map = self.display.map;
        match page_input {
            PageInput::Pressed {
                pos,
                button,
                count,
                mods,
            } => {
                let Some((x, y)) = map.and_then(|map| map.to_css(*pos)) else {
                    return Vec::new();
                };
                let (longest_pause, _) = tree.multi_click();
                let count = self.display.count_click(tree.now(), *count, longest_pause);
                self.display.touch.last_css = (x, y);
                self.display.touch.held.push((*button, count));
                vec![input(InputEvent::Press {
                    x,
                    y,
                    button: *button,
                    count,
                    mods: *mods,
                })]
            }
            PageInput::Moved { pos, mods } => {
                let held = self.display.touch.held.last().map(|(button, _)| *button);
                let at = map.and_then(|map| match held {
                    Some(_) => Some(map.to_css_clamped(*pos)),
                    None => map.to_css(*pos),
                });
                let Some((x, y)) = at else {
                    return Vec::new();
                };
                self.display.touch.last_css = (x, y);
                vec![input(InputEvent::Move {
                    x,
                    y,
                    held,
                    mods: *mods,
                })]
            }
            PageInput::Released { pos, button, mods } => {
                let Some(at) = self
                    .display
                    .touch
                    .held
                    .iter()
                    .position(|(held, _)| held == button)
                else {
                    self.display.touch.last_click = None;
                    return Vec::new();
                };
                if let Some(map) = map {
                    self.display.touch.last_css = map.to_css_clamped(*pos);
                }
                let (button, count) = self.display.touch.held.remove(at);
                vec![self.release(button, count, *mods)]
            }
            PageInput::CaptureLost => self.release_all(Mods::default()),
            PageInput::Wheeled(turns) => map
                .and_then(|map| wheel_over_the_page(map, turns))
                .map(input)
                .into_iter()
                .collect(),
            PageInput::Typed(event) => vec![input(event.clone())],
            PageInput::Composed(text) => {
                self.display.touch.composition.clone_from(text);
                Vec::new()
            }
            PageInput::Rested
            | PageInput::Left
            | PageInput::FocusMoved
            | PageInput::FocusLeaves => Vec::new(),
        }
    }

    fn release(&self, button: MouseButton, count: u32, mods: Mods) -> Action {
        let (x, y) = self.display.touch.last_css;
        input(InputEvent::Release {
            x,
            y,
            button,
            count,
            mods,
        })
    }

    fn release_all(&mut self, mods: Mods) -> Vec<Action> {
        std::mem::take(&mut self.display.touch.held)
            .into_iter()
            .map(|(button, count)| self.release(button, count, mods))
            .collect()
    }

    fn mark(&mut self, page_input: &PageInput, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let (Some(map), Some(frame)) = (self.display.map, self.display.frozen_frame()) else {
            return Vec::new();
        };
        match page_input {
            PageInput::Pressed {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                self.display.touch.marking = map.to_css(*pos).map(|css| Marking {
                    frame,
                    from: *pos,
                    from_css: css,
                    to_css: css,
                    is_region: false,
                });
                Vec::new()
            }
            PageInput::Moved { pos, .. } => {
                self.display.touch.pointer = map.to_css(*pos);
                self.drag_to(*pos, map);
                Vec::new()
            }
            PageInput::Released {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                self.drag_to(*pos, map);
                match self.display.touch.marking.take() {
                    Some(marking) => self.pick(marking, tree, state),
                    None => Vec::new(),
                }
            }
            PageInput::Rested => match self.display.touch.pointer {
                Some(point)
                    if self.display.touch.marking.is_none()
                        && self.display.touch.asked != Some(point)
                        && !self.awaits_an_add() =>
                {
                    self.inspect(point, state)
                }
                _ => Vec::new(),
            },
            PageInput::Left => {
                self.display.touch.pointer = None;
                Vec::new()
            }
            PageInput::CaptureLost => {
                self.display.touch.marking = None;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn drag_to(&mut self, pos: Point, map: PageMap) {
        if let Some(marking) = &mut self.display.touch.marking {
            let moved = (pos.x - marking.from.x).hypot(pos.y - marking.from.y);
            marking.is_region |= moved > DRAG_THRESHOLD;
            marking.to_css = map.to_css_clamped(pos);
        }
    }

    fn inspect(&mut self, (x, y): (f64, f64), state: &UiState) -> Vec<Action> {
        if state.demo || !self.page_is_the_picture(state) {
            return Vec::new();
        }
        if self.display.touch.asked.is_none() {
            self.outdated_element.clone_from(&state.element);
        }
        self.display.touch.asked = Some((x, y));
        vec![Action::Request(Request::Inspect {
            target: Target::Point { x, y },
        })]
    }

    fn pick(&mut self, marking: Marking, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let (x, y) = marking.from_css;
        let mark = if marking.is_region {
            MarkRequest::Region(between(marking.from_css, marking.to_css))
        } else {
            MarkRequest::Element(Target::Point { x, y })
        };
        let looks_up = !marking.is_region && self.display.touch.asked != Some((x, y));
        self.display.draft = Some(Draft {
            frame: marking.frame,
            mark,
            outline: None,
        });
        if let Some(submitted) = &mut self.submitted {
            submitted.replaced = true;
        }
        tree.set_hidden(self.editor.row, false);
        tree.set_focus(Some(self.editor.comment));
        if looks_up {
            self.inspect((x, y), state)
        } else {
            Vec::new()
        }
    }

    fn awaits_an_add(&self) -> bool {
        self.submitted
            .as_ref()
            .is_some_and(|submitted| !submitted.replaced)
    }

    fn comment<'a>(&self, tree: &'a UiTree) -> &'a str {
        tree.get::<TextField>(self.editor.comment)
            .map_or("", |field| field.text().trim())
    }

    fn can_add(&self, tree: &UiTree) -> bool {
        let written = self.comment(tree).chars().count();
        self.display.draft.is_some()
            && (1..=MAX_COMMENT_CHARS).contains(&written)
            && !self.awaits_an_add()
    }

    fn add(&mut self, tree: &UiTree, state: &UiState) -> Vec<Action> {
        if !self.can_add(tree) {
            return Vec::new();
        }
        let Some(draft) = &self.display.draft else {
            return Vec::new();
        };
        let (frame, mark) = (draft.frame, draft.mark.clone());
        let comment = self.comment(tree).to_owned();
        self.let_go_of_the_sent_mark();
        self.submitted = Some(Submitted {
            sent: SentMark {
                frame,
                mark: mark.clone(),
                comment: comment.clone(),
            },
            selected_before: state.selected,
            listed_before: self.newest_listed,
            replaced: false,
            rewritten: false,
        });
        vec![Action::Request(Request::FeedbackAdd {
            frame,
            mark,
            comment,
        })]
    }

    fn let_go_of_the_sent_mark(&mut self) {
        let sent = self.submitted.take().map(|submitted| submitted.sent);
        self.sent_earlier.extend(sent);
    }

    fn clear_comment(&self, tree: &mut UiTree) {
        tree.update::<TextField, _>(self.editor.comment, |field, cx| field.set_text(cx, ""));
    }

    fn leave_comment(&self, tree: &mut UiTree) {
        if tree.focused() == Some(self.editor.comment) {
            tree.set_focus(Some(self.area));
        }
    }

    fn finish_listed_adds(&mut self, tree: &mut UiTree, state: &UiState) {
        let annotations = &state.feedback.annotations;
        let answer = annotations
            .iter()
            .find(|annotation| self.answer_selected(annotation, state.selected))
            .map(|annotation| annotation.id);
        if answer.is_some() {
            self.finish_submitted(tree);
        }
        let listed_before = self.newest_listed;
        for annotation in annotations.iter().filter(|a| a.id > listed_before) {
            self.newest_listed = self.newest_listed.max(annotation.id);
            if answer == Some(annotation.id) {
                continue;
            }
            let earlier = self
                .sent_earlier
                .iter()
                .position(|sent| sent.resembles(annotation));
            match earlier {
                Some(place) if self.sent_earlier[place].lies_on(annotation) => {
                    self.sent_earlier.remove(place);
                }
                Some(_) => {}
                None if self.submitted_is(annotation) => self.finish_submitted(tree),
                None => {}
            }
        }
        self.forget_old_sends();
    }

    fn forget_old_sends(&mut self) {
        let shown = self.display.frozen_frame();
        let awaited = self
            .submitted
            .as_ref()
            .map(|submitted| submitted.sent.frame);
        self.sent_earlier
            .retain(|sent| [shown, awaited].contains(&Some(sent.frame)));
        let surplus = self.sent_earlier.len().saturating_sub(MAX_ANNOTATIONS);
        self.sent_earlier.drain(..surplus);
    }

    fn answer_selected(&self, annotation: &Annotation, selected: Option<u64>) -> bool {
        self.submitted.as_ref().is_some_and(|submitted| {
            selected == Some(annotation.id)
                && submitted.selected_before != selected
                && annotation.id > submitted.listed_before
                && submitted.sent.resembles(annotation)
        })
    }

    fn submitted_is(&self, annotation: &Annotation) -> bool {
        self.submitted.as_ref().is_some_and(|submitted| {
            submitted.sent.resembles(annotation) && submitted.sent.lies_on(annotation)
        })
    }

    fn finish_submitted(&mut self, tree: &mut UiTree) {
        let Some(submitted) = self.submitted.take() else {
            return;
        };
        if !submitted.rewritten {
            self.clear_comment(tree);
        }
        if !submitted.replaced {
            self.display.draft = None;
            self.leave_comment(tree);
        }
    }

    fn picture_changed_under_the_comment(&self, state: &UiState) -> bool {
        let frozen = state.view.as_ref().and_then(|view| view.frozen.as_ref());
        self.display
            .draft
            .as_ref()
            .is_none_or(|draft| frozen.is_none_or(|frozen| frozen.id != draft.frame))
    }

    fn hint(&self, tree: &UiTree, state: &UiState) -> String {
        let composition = &self.display.touch.composition;
        if !composition.is_empty() {
            return format!("変換中: {composition}");
        }
        self.trouble
            .clone()
            .unwrap_or_else(|| self.guidance(tree, state))
    }

    fn guidance(&self, tree: &UiTree, state: &UiState) -> String {
        if state.mode == Mode::Browse {
            let frozen = state.view.as_ref().is_some_and(|v| v.frozen.is_some());
            return if frozen {
                "ページは注釈のために止まっています"
            } else if self.display.takes != Takes::Input {
                "再開したページの表示を待っています"
            } else if tree.focused() == Some(self.area) {
                "入力はページに届きます。⇧Esc で終えます"
            } else {
                ""
            }
            .into();
        }
        if self.display.takes != Takes::Marks {
            return "ページの停止を待っています".into();
        }
        let written = self.comment(tree).chars().count();
        if self.display.draft.is_none() && written == 0 {
            return "要素をクリックするか、範囲をドラッグして選びます".into();
        }
        if self.picture_changed_under_the_comment(state) {
            return PICTURE_CHANGED.into();
        }
        if written > MAX_COMMENT_CHARS {
            return format!("コメントは {MAX_COMMENT_CHARS} 文字までです（今は {written} 文字）");
        }
        if self.awaits_an_add() {
            return "追加しています。追加されないときは、もう一度選んでください".into();
        }
        "コメントを書いて Return で追加します".into()
    }

    fn serve_area(&self, tree: &mut UiTree) {
        let has_ended = tree.update::<PageArea, _>(self.area, |area, _| area.serve(&self.display));
        if has_ended == Some(true) && tree.focused() == Some(self.area) {
            tree.set_focus(None);
        }
    }

    fn sync_editor(&self, tree: &mut UiTree, state: &UiState) {
        let subject = match self.display.draft.as_ref().map(|draft| &draft.mark) {
            Some(MarkRequest::Element(_)) => "選んだ要素".into(),
            Some(MarkRequest::Region(rect)) => {
                format!("範囲 {:.0} × {:.0}", rect.width, rect.height)
            }
            None => "選び直し待ち".into(),
        };
        say(tree, self.editor.subject, &subject);
        let is_open = state.mode == Mode::Annotate
            && (self.display.draft.is_some() || !self.comment(tree).is_empty());
        tree.set_hidden(self.editor.row, !is_open);
        tree.set_enabled(self.editor.add, self.can_add(tree));
    }

    fn sync_card(&mut self, tree: &mut UiTree, state: &UiState) {
        let card = Card::of(state, self.display.picture.is_some());
        tree.set_hidden(self.stage, card.is_some());
        tree.set_hidden(self.card_widgets.panel, card.is_none());
        if self.card == card {
            return;
        }
        if let Some(card) = &card {
            let widgets = &self.card_widgets;
            say(tree, widgets.title, card.title);
            say(tree, widgets.cause, &card.cause);
            tree.set_hidden(widgets.cause, card.cause.is_empty());
            let searches = card.ways[0].is_some_and(|(_, way)| way == WayOn::Search);
            tree.set_hidden(widgets.browser, !searches);
            for (button, way) in widgets.ways.into_iter().zip(card.ways) {
                tree.set_hidden(button, way.is_none());
                if let Some((label, _)) = way {
                    tree.update::<Button, _>(button, |button, cx| button.set_label(cx, label));
                }
            }
        }
        self.card = card;
    }

    fn take_way(&self, place: usize, tree: &UiTree, state: &UiState) -> Option<Action> {
        let (_, way) = self.card.as_ref()?.ways[place]?;
        let request = match way {
            WayOn::Reconnect => return Some(Action::Reconnect),
            WayOn::Search => {
                let path = tree.get::<TextField>(self.card_widgets.browser)?.text();
                let path = path.trim();
                Request::Restart {
                    browser: (!path.is_empty()).then(|| path.into()),
                }
            }
            WayOn::Restart => Request::Restart { browser: None },
            WayOn::Reopen => reopen(state.view.as_ref()?)?,
            WayOn::Back => Request::History {
                step: HistoryStep::Back,
            },
        };
        Some(Action::Request(request))
    }
}

fn filling_column() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize::length(0.0),
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        ..Default::default()
    })
}

fn build_editor(tree: &mut UiTree, stage: WidgetId) -> Editor {
    let gap = crate::appearance::space(8.0);
    let row = tree.insert(
        Some(stage),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            flex_shrink: 0.0,
            gap: LayoutSize::length(gap),
            padding: noa_gpui_core::style::Rect::length(gap),
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(Role::Surface),
    );
    let subject = tree.insert(Some(row), Text::Note.label("").max_lines(1));
    let slot = tree.insert(
        Some(row),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(0.0),
            min_size: LayoutSize::length(0.0),
            ..Default::default()
        }),
    );
    let comment = full_width_field(tree, slot, "直してほしいこと", "注釈のコメント");
    let add = tree.insert(
        Some(row),
        emphasis::button("追加", Emphasis::Primary).control_size(ControlSize::Small),
    );
    let cancel = tree.insert(
        Some(row),
        Button::new("取消")
            .cancel_button(true)
            .control_size(ControlSize::Small),
    );
    tree.set_hidden(row, true);
    Editor {
        row,
        subject,
        comment,
        add,
        cancel,
    }
}

fn build_card(tree: &mut UiTree, parent: WidgetId) -> CardWidgets {
    let gap = crate::appearance::space(12.0);
    let panel = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::CENTER,
            justify_content: JustifyContent::CENTER,
            flex_grow: 1.0,
            padding: noa_gpui_core::style::Rect::length(gap),
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(Role::SurfaceAlt),
    );
    let content = tree.insert(
        Some(panel),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: LayoutSize::length(gap),
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            max_size: LayoutSize {
                width: length(CARD_WIDTH),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    let title = tree.insert(Some(content), Text::Screen.label(""));
    let cause = tree.insert(
        Some(content),
        Text::Body
            .label("")
            .wrap(true)
            .max_lines(CARD_LINES)
            .selectable(true),
    );
    let browser = full_width_field(
        tree,
        content,
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "ブラウザの実行ファイル",
    );
    let row = tree.insert(Some(content), Container::row().gap(gap));
    let ways = [Emphasis::Primary, Emphasis::Normal]
        .map(|strength| tree.insert(Some(row), emphasis::button("", strength)));
    tree.set_hidden(panel, true);
    CardWidgets {
        panel,
        title,
        cause,
        browser,
        ways,
    }
}

impl Panel for Preview {
    fn build(tree: &mut UiTree, parent: WidgetId, state: &UiState) -> Self {
        let stage = tree.insert(Some(parent), filling_column());
        let area = tree.insert(Some(stage), PageArea::default());
        tree.set_accessible_label(area, "ページ");
        let hint_slot = tree.insert(
            Some(stage),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::CENTER,
                flex_shrink: 0.0,
                padding: noa_gpui_core::style::Rect {
                    left: length(PAGE_MARGIN),
                    right: length(PAGE_MARGIN),
                    top: length(0.0),
                    bottom: length(0.0),
                },
                size: LayoutSize {
                    width: percent(1.0),
                    height: length(crate::appearance::font(HINT_HEIGHT)),
                },
                ..Default::default()
            })
            .background(Role::SurfaceAlt),
        );
        let hint = tree.insert(
            Some(hint_slot),
            Text::Note.label("").truncation(Truncation::Tail),
        );
        let editor = build_editor(tree, stage);
        let card_widgets = build_card(tree, parent);
        Self {
            stage,
            area,
            hint,
            editor,
            card_widgets,
            card: None,
            surface: Surface::new(),
            wake: state.wake.clone(),
            decoder: (!state.demo).then(|| Decoder::start(state.wake.clone())),
            trouble: None,
            display: Display::default(),
            marks: Marks::default(),
            outdated_element: None,
            submitted: None,
            sent_earlier: Vec::new(),
            newest_listed: 0,
        }
    }

    fn sync(&mut self, tree: &mut UiTree, _text: &mut TextStore, state: &UiState) {
        self.display.look(state);
        self.serve_area(tree);
        if let Some(picture) = &mut self.display.picture {
            picture.natural = Self::natural_size(picture, state);
        }
        self.finish_listed_adds(tree, state);
        self.sync_card(tree, state);
        self.sync_editor(tree, state);
        self.show(state);
        let hint = self.hint(tree, state);
        say(tree, self.hint, &hint);
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let source = message.source;
        if let Some(page_input) = message.downcast_ref::<PageInput>() {
            return self.page_input(page_input, tree, state);
        }
        let editor = &self.editor;
        let widgets = &self.card_widgets;
        if message.downcast_ref::<TextSubmitted>().is_some() {
            return if source == editor.comment {
                self.add(tree, state)
            } else if source == widgets.browser {
                self.take_way(0, tree, state).into_iter().collect()
            } else {
                Vec::new()
            };
        }
        if message.downcast_ref::<TextChanged>().is_some() {
            if source == editor.comment
                && let Some(submitted) = &mut self.submitted
            {
                submitted.replaced = true;
                submitted.rewritten = true;
            }
            return Vec::new();
        }
        if message.downcast_ref::<ButtonClicked>().is_none() {
            return Vec::new();
        }
        if source == editor.add {
            return self.add(tree, state);
        }
        if source == editor.cancel {
            self.display.draft = None;
            self.let_go_of_the_sent_mark();
            self.clear_comment(tree);
            self.leave_comment(tree);
            return Vec::new();
        }
        match widgets.ways.iter().position(|way| *way == source) {
            Some(place) => self.take_way(place, tree, state).into_iter().collect(),
            None => Vec::new(),
        }
    }

    fn woken(&mut self, _tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        self.display.look(state);
        if self.display.page == Page::Gone {
            return self.drop_undecoded(state).into_iter().collect();
        }
        let Some(decoded) = self.decoder.as_ref().and_then(Decoder::take) else {
            return Vec::new();
        };
        let taken = self.receive(decoded);
        self.show(state);
        taken.map(Action::FrameTaken).into_iter().collect()
    }

    fn frame(&mut self, meta: FrameMeta, bytes: Vec<u8>) {
        if self.display.next_frame_is_of_a_new_connection() {
            self.forget_what_is_being_decoded();
        }
        self.display.arrive(&meta);
        match &self.decoder {
            Some(decoder) => decoder.put(meta, bytes),
            None => {
                let decoded = decode(meta.format, &bytes).map(|image| (meta, image));
                self.receive(decoded);
            }
        }
    }

    fn placed(&mut self, tree: &UiTree) {
        self.display.map = self.page_map(tree);
        let page = self.display.map.map(|map| map.rect()).filter(|page| {
            !tree
                .overlays()
                .filter_map(|overlay| tree.window_rect(overlay))
                .any(|overlay| overlay.intersects(page))
        });
        self.surface.place(page);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    use noa_gpui_core::{OverlayOptions, Placement};
    use web_preview::frame::encode_png;
    use web_preview::model::{ElementInfo, Feedback, FrozenFrame, ImageFormat, Mark, Viewport};

    use super::super::panel::Asked;
    use super::*;

    const WINDOW: Size = Size::new(900.0, 700.0);
    const LONGEST_WAIT: Duration = Duration::from_secs(20);
    const PRIMARY: PointerButton = PointerButton::Primary;
    const SECONDARY: PointerButton = PointerButton::Secondary;
    const MIDDLE: PointerButton = PointerButton::Middle;
    const NO_MODS: Mods = Mods {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };
    const COMMAND: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        meta: true,
        command: true,
        command_is_meta: true,
    };
    const CONTROL: Modifiers = Modifiers {
        shift: false,
        ctrl: true,
        alt: false,
        meta: false,
        command: false,
        command_is_meta: true,
    };

    struct Bench {
        tree: UiTree,
        text: TextStore,
        preview: Preview,
        state: UiState,
        now: f64,
        freezes: u64,
        last_seq: u64,
        arrived: Option<FrameMeta>,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Step {
        Freeze,
        Thaw,
        Crash,
        Restart,
        Lose,
        Connect,
        FailToLoad,
        LoadAgain,
        Annotate,
        Browse,
        LiveArrives,
        WideArrives,
        FrozenArrives,
        Decoded,
    }

    const STEPS: [Step; 14] = [
        Step::Freeze,
        Step::Thaw,
        Step::Crash,
        Step::Restart,
        Step::Lose,
        Step::Connect,
        Step::FailToLoad,
        Step::LoadAgain,
        Step::Annotate,
        Step::Browse,
        Step::LiveArrives,
        Step::WideArrives,
        Step::FrozenArrives,
        Step::Decoded,
    ];
    const LIVE_SHOWN: &[Step] = &[Step::LiveArrives, Step::Decoded];
    const WIDE_SHOWN: &[Step] = &[Step::WideArrives, Step::Decoded];
    const FROZEN_SHOWN: &[Step] = &[Step::FrozenArrives, Step::Decoded];
    const MARKING: &[Step] = &[
        Step::Annotate,
        Step::Freeze,
        Step::FrozenArrives,
        Step::Decoded,
    ];

    impl Step {
        fn is_an_arrival(self) -> bool {
            matches!(
                self,
                Step::LiveArrives | Step::WideArrives | Step::FrozenArrives
            )
        }
    }

    #[derive(Clone, Copy, Debug)]
    struct Seen {
        step: Step,
        page: Option<bool>,
        annotating: bool,
        is_of_a_new_connection: bool,
        arrived: Option<(Option<u64>, f64)>,
    }

    fn arrival_of_the_picture(log: &[Seen]) -> Option<usize> {
        let gone = log.iter().rposition(|seen| seen.page.is_none());
        let first = gone.map_or(0, |gone| gone + 1);
        let decoded = log.iter().rposition(|seen| seen.step == Step::Decoded)?;
        let arrives = |seen: &Seen| seen.step.is_an_arrival();
        let arrival = log[..decoded].iter().rposition(arrives)?;
        (arrival >= first).then_some(arrival)
    }

    fn what_the_log_allows(log: &[Seen]) -> Takes {
        let Some(arrival) = arrival_of_the_picture(log) else {
            return Takes::Nothing;
        };
        let now = log[log.len() - 1];
        if log[arrival].step == Step::FrozenArrives {
            let is_frozen = now.page == Some(true);
            return if is_frozen && now.annotating {
                Takes::Marks
            } else {
                Takes::Nothing
            };
        }
        let was_live_throughout = log[arrival..]
            .iter()
            .all(|seen| seen.page == Some(false) && seen.step != Step::FrozenArrives);
        let is_connected_as_before = !log[arrival + 1..]
            .iter()
            .any(|seen| seen.is_of_a_new_connection);
        if was_live_throughout && is_connected_as_before && !now.annotating {
            Takes::Input
        } else {
            Takes::Nothing
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum InputEnd {
        Freeze,
        FailedLoad,
        Crash,
        Loss,
        Scale,
    }

    const INPUT_ENDS: [InputEnd; 5] = [
        InputEnd::Freeze,
        InputEnd::FailedLoad,
        InputEnd::Crash,
        InputEnd::Loss,
        InputEnd::Scale,
    ];

    type Act = fn(&mut Bench, Point) -> Vec<Action>;

    impl Bench {
        fn new(demo: bool, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
            let mut tree = UiTree::new();
            let root = tree.insert(
                None,
                Container::new(Style {
                    flex_direction: FlexDirection::Column,
                    size: LayoutSize {
                        width: percent(1.0),
                        height: percent(1.0),
                    },
                    ..Default::default()
                }),
            );
            let state = UiState {
                view: Some(view()),
                lost: None,
                mode: Mode::Browse,
                demo,
                console: Vec::new(),
                network: Vec::new(),
                element: None,
                feedback: Feedback::default(),
                prompt: None,
                selected: None,
                resized: Asked::Never,
                wake,
            };
            let preview = Preview::build(&mut tree, root, &state);
            let mut bench = Self {
                tree,
                text: TextStore::new(Default::default()),
                preview,
                state,
                now: 0.0,
                freezes: 0,
                last_seq: 0,
                arrived: None,
            };
            bench.settle();
            bench
        }

        fn live() -> Self {
            Self::new(false, Arc::new(|| {}))
        }

        fn browsing() -> Self {
            let mut bench = Self::live();
            bench.receive(None);
            bench
        }

        fn annotating(id: u64) -> Self {
            let mut bench = Self::live();
            bench.state.mode = Mode::Annotate;
            bench.name_picture(id);
            bench.receive(Some(id));
            bench
        }

        fn view(&mut self) -> &mut SessionView {
            self.state.view.as_mut().unwrap()
        }

        fn name_picture(&mut self, id: u64) {
            self.view().frozen = Some(frozen(id));
            self.settle();
        }

        fn receive(&mut self, frozen: Option<u64>) {
            self.preview.receive(Ok((meta(1, frozen), picture())));
            self.settle();
        }

        fn start_over(&mut self) {
            self.preview.display = Display::default();
            (self.state.view, self.state.lost) = (Some(view()), None);
            self.state.mode = Mode::Browse;
            self.arrived = None;
        }

        fn take(&mut self, step: Step) -> Seen {
            let is_of_a_new_connection = step.is_an_arrival() && self.arrived.is_some();
            let state = &mut self.state;
            match step {
                Step::Annotate => state.mode = Mode::Annotate,
                Step::Browse => state.mode = Mode::Browse,
                Step::Lose => (state.view, state.lost) = (None, Some("終了しました".into())),
                Step::Connect => (state.view, state.lost) = (Some(view()), None),
                Step::LiveArrives => self.arrive(None, CSS),
                Step::WideArrives => self.arrive(None, WIDE_CSS),
                Step::FrozenArrives => {
                    let named = self.state.view.as_ref().and_then(|v| v.frozen.as_ref());
                    let id = named.map_or(self.freezes + 1, |frozen| frozen.id);
                    self.arrive(Some(id), CSS);
                }
                Step::Decoded => {
                    if let Some(meta) = self.arrived.take() {
                        self.preview.receive(Ok((meta, picture())));
                    }
                }
                Step::Freeze
                | Step::Thaw
                | Step::Crash
                | Step::Restart
                | Step::FailToLoad
                | Step::LoadAgain => {
                    if let Some(view) = &mut state.view {
                        match step {
                            Step::FailToLoad => view.load = refused(),
                            Step::LoadAgain => view.load = Load::Loading,
                            Step::Freeze if view.phase == Phase::Ready => {
                                self.freezes += 1;
                                view.frozen = Some(frozen(self.freezes));
                            }
                            Step::Crash => {
                                view.phase = Phase::Crashed {
                                    reason: "シグナル 9".into(),
                                };
                                view.frozen = None;
                            }
                            Step::Restart => (view.phase, view.frozen) = (Phase::Ready, None),
                            _ => view.frozen = None,
                        }
                    }
                }
            }
            self.woken();
            if self.preview.display.undecoded.is_none() {
                self.arrived = None;
            }
            let view = self.state.view.as_ref();
            let has_a_page = |view: &&SessionView| {
                view.phase == Phase::Ready && [Load::Loading, Load::Loaded].contains(&view.load)
            };
            Seen {
                step,
                page: view.filter(has_a_page).map(|view| view.frozen.is_some()),
                annotating: self.state.mode == Mode::Annotate,
                is_of_a_new_connection,
                arrived: self
                    .arrived
                    .as_ref()
                    .map(|meta| (meta.frozen, meta.css_width)),
            }
        }

        fn arrive(&mut self, frozen: Option<u64>, (css_width, css_height): (f64, f64)) {
            self.last_seq += 1;
            let meta = FrameMeta {
                css_width,
                css_height,
                ..meta(self.last_seq, frozen)
            };
            self.preview.display.arrive(&meta);
            self.arrived = Some(meta);
        }

        fn enter(&mut self, phase: Phase) {
            self.view().phase = phase;
            self.settle();
        }

        fn woken(&mut self) -> Vec<Action> {
            self.preview.woken(&mut self.tree, &self.state)
        }

        fn settle(&mut self) {
            self.preview
                .sync(&mut self.tree, &mut self.text, &self.state);
            self.tree.prepare(WINDOW, &mut self.text);
            self.preview.placed(&self.tree);
        }

        fn take_actions(&mut self) -> Vec<Action> {
            let mut actions = Vec::new();
            for message in self.tree.take_messages() {
                actions.extend(self.preview.handle(&message, &mut self.tree, &self.state));
            }
            self.settle();
            actions
        }

        fn send(&mut self, event: Event) -> Vec<Action> {
            self.tree.dispatch(event, &mut self.text);
            self.take_actions()
        }

        fn wait(&mut self, seconds: f64) -> Vec<Action> {
            self.now += seconds;
            self.tree.animate(self.now, &mut self.text);
            self.take_actions()
        }

        fn page(&self) -> Rect {
            self.preview.display.map.unwrap().rect()
        }

        fn at(&self, css_x: f32, css_y: f32) -> Point {
            let page = self.page();
            Point::new(
                page.x + css_x * page.width / CSS.0 as f32,
                page.y + css_y * page.height / CSS.1 as f32,
            )
        }

        fn press(&mut self, pos: Point) -> Vec<Action> {
            self.hold(PRIMARY, pos)
        }

        fn release(&mut self, pos: Point) -> Vec<Action> {
            self.let_go(PRIMARY, pos)
        }

        fn hold(&mut self, button: PointerButton, pos: Point) -> Vec<Action> {
            self.send(Event::PointerDown { pos, button })
        }

        fn let_go(&mut self, button: PointerButton, pos: Point) -> Vec<Action> {
            self.send(Event::PointerUp { pos, button })
        }

        fn held_in_a_move(&mut self, pos: Point) -> Option<MouseButton> {
            self.move_to(pos);
            let events = inputs(&self.wait(0.02));
            let [InputEvent::Move { held, .. }] = events[..] else {
                panic!("{events:?}");
            };
            held
        }

        fn click(&mut self, pos: Point) -> Vec<Action> {
            let mut actions = self.press(pos);
            actions.extend(self.release(pos));
            actions
        }

        fn click_on(&mut self, target: WidgetId) -> Vec<Action> {
            let rect = self.tree.window_rect(target).unwrap();
            self.click(Point::new(
                rect.x + rect.width / 2.0,
                rect.y + rect.height / 2.0,
            ))
        }

        fn move_to(&mut self, pos: Point) -> Vec<Action> {
            self.send(Event::PointerMove { pos })
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) -> Vec<Action> {
            self.send(Event::KeyDown { key, modifiers })
        }

        fn write(&mut self, text: &str) -> Vec<Action> {
            self.send(Event::Text(text.into()))
        }

        fn focus_page(&mut self) {
            self.tree.set_focus(Some(self.preview.area));
            self.settle();
        }

        fn compose(&mut self, text: &str) -> Vec<Action> {
            self.send(Event::Composition {
                text: text.into(),
                cursor: None,
            })
        }

        fn wheel(&mut self, pos: Point) -> Vec<Action> {
            let delta = Point::new(0.0, 10.0);
            self.send(Event::Wheel { pos, delta })
        }

        fn click_counts(&mut self, pos: Point) -> Vec<u32> {
            inputs(&self.click(pos))
                .iter()
                .map(|event| match event {
                    InputEvent::Press { count, .. } | InputEvent::Release { count, .. } => *count,
                    other => panic!("{other:?}"),
                })
                .collect()
        }

        fn end_input(&mut self, end: InputEnd) {
            match end {
                InputEnd::Freeze => self.view().frozen = Some(frozen(2)),
                InputEnd::FailedLoad => self.view().load = refused(),
                InputEnd::Crash => {
                    self.view().phase = Phase::Crashed {
                        reason: "シグナル 9".into(),
                    };
                }
                InputEnd::Loss => {
                    self.state.view = None;
                    self.state.lost = Some("終了しました".into());
                }
                InputEnd::Scale => {
                    let frozen = self.preview.display.frozen_frame();
                    self.preview.receive(Ok((wide(2, frozen), picture())));
                }
            }
            self.settle();
        }

        fn resume_input(&mut self, end: InputEnd) {
            if end != InputEnd::Scale {
                (self.state.view, self.state.lost) = (Some(view()), None);
                self.settle();
                self.receive(None);
            }
            assert_eq!(self.preview.display.takes, Takes::Input);
        }

        fn comment(&self) -> &str {
            self.preview.comment(&self.tree)
        }

        fn hint(&self) -> &str {
            self.tree.get::<Label>(self.preview.hint).unwrap().text()
        }

        fn guidance(&self) -> String {
            self.preview.guidance(&self.tree, &self.state)
        }

        fn label(&self, id: WidgetId) -> &str {
            self.tree.get::<Label>(id).unwrap().text()
        }

        fn list(&mut self, id: u64, frame: u64, mark: Mark, comment: &str) {
            self.state.feedback.revision += 1;
            self.state.feedback.annotations.push(Annotation {
                id,
                frame,
                mark,
                comment: comment.into(),
            });
            self.settle();
        }

        fn answer(&mut self, rect: CssRect) {
            self.state.element = Some(element(rect));
            self.settle();
        }

        fn add_region(&mut self, comment: &str) {
            self.press(self.at(100.0, 50.0));
            self.release(self.at(300.0, 90.0));
            self.write(comment);
            let added = adds(self.key(Key::Enter, Modifiers::on_apple()));
            assert!(matches!(added[..], [(_, MarkRequest::Region(_), _)]));
        }

        fn add_element(&mut self, css_x: f32, css_y: f32) {
            self.click(self.at(css_x, css_y));
            let added = adds(self.key(Key::Enter, Modifiers::on_apple()));
            assert!(matches!(added[..], [(_, MarkRequest::Element(_), _)]));
        }
    }

    const CSS: (f64, f64) = (780.0, 400.0);
    const WIDE_CSS: (f64, f64) = (1560.0, 800.0);
    const BOX: CssRect = CssRect {
        x: 100.0,
        y: 50.0,
        width: 200.0,
        height: 40.0,
    };

    fn view() -> SessionView {
        SessionView {
            revision: 1,
            identity: "/repo".into(),
            phase: Phase::Ready,
            browser: None,
            url: "http://localhost:3000/".into(),
            title: String::new(),
            load: Load::Loaded,
            can_go_back: true,
            can_go_forward: false,
            viewport: viewport(),
            frozen: None,
            console_seq: 0,
            network_seq: 0,
            feedback_revision: 0,
        }
    }

    fn refused() -> Load {
        Load::Failed {
            reason: "net::ERR_CONNECTION_REFUSED".into(),
        }
    }

    fn viewport() -> Viewport {
        Viewport::custom(390, 200).unwrap()
    }

    fn frozen(id: u64) -> FrozenFrame {
        FrozenFrame {
            id,
            url: String::new(),
            title: String::new(),
            viewport: viewport(),
            css_width: CSS.0,
            css_height: CSS.1,
            path: "/shots/1.png".into(),
        }
    }

    fn wide(seq: u64, frozen: Option<u64>) -> FrameMeta {
        FrameMeta {
            css_width: WIDE_CSS.0,
            css_height: WIDE_CSS.1,
            ..meta(seq, frozen)
        }
    }

    fn meta(seq: u64, frozen: Option<u64>) -> FrameMeta {
        FrameMeta {
            seq,
            format: ImageFormat::Png,
            css_width: CSS.0,
            css_height: CSS.1,
            frozen,
        }
    }

    fn picture() -> Rgba {
        Rgba {
            width: 390,
            height: 200,
            pixels: vec![200; 390 * 200 * 4],
        }
    }

    fn element(rect: CssRect) -> ElementInfo {
        ElementInfo {
            selector: "#buy".into(),
            tag: "button".into(),
            text: String::new(),
            html: String::new(),
            rect,
            styles: Vec::new(),
        }
    }

    fn marked_element(rect: CssRect) -> Mark {
        Mark::Element(Box::new(element(rect)))
    }

    const PAGE: CssRect = CssRect {
        x: 0.0,
        y: 0.0,
        width: CSS.0,
        height: CSS.1,
    };

    fn inputs(actions: &[Action]) -> Vec<InputEvent> {
        actions
            .iter()
            .map(|action| match action {
                Action::Request(Request::Input { event }) => event.clone(),
                other => panic!("not an input: {other:?}"),
            })
            .collect()
    }

    fn key_of(actions: &[Action]) -> (String, String, u32, Option<String>, Option<String>, Mods) {
        match &inputs(actions)[..] {
            [
                InputEvent::Key {
                    key,
                    code,
                    key_code,
                    text,
                    command,
                    mods,
                },
            ] => (
                key.clone(),
                code.clone(),
                *key_code,
                text.clone(),
                command.clone(),
                *mods,
            ),
            other => panic!("not one key: {other:?}"),
        }
    }

    fn near((x, y): (f64, f64), (css_x, css_y): (f64, f64)) {
        assert!(
            (x - css_x).abs() < 0.1 && (y - css_y).abs() < 0.1,
            "({x}, {y}) is not ({css_x}, {css_y})"
        );
    }

    fn adds(actions: Vec<Action>) -> Vec<(u64, MarkRequest, String)> {
        actions
            .into_iter()
            .filter_map(|action| match action {
                Action::Request(Request::FeedbackAdd {
                    frame,
                    mark,
                    comment,
                }) => Some((frame, mark, comment)),
                _ => None,
            })
            .collect()
    }

    fn inspections(actions: &[Action]) -> usize {
        actions
            .iter()
            .filter(|action| matches!(action, Action::Request(Request::Inspect { .. })))
            .count()
    }

    #[test]
    fn a_click_reaches_the_page_at_its_css_point_with_its_count() {
        let mut bench = Bench::browsing();
        for count in 1..=2 {
            let events = inputs(&bench.click(bench.at(600.0, 100.0)));
            let [
                InputEvent::Press {
                    x,
                    y,
                    button,
                    count: pressed,
                    ..
                },
                InputEvent::Release {
                    x: up_x,
                    y: up_y,
                    count: released,
                    ..
                },
            ] = events[..]
            else {
                panic!("{events:?}");
            };
            near((x, y), (600.0, 100.0));
            near((up_x, up_y), (600.0, 100.0));
            assert_eq!(button, MouseButton::Left);
            assert_eq!((pressed, released), (count, count));
        }
    }

    #[test]
    fn a_press_outside_the_page_is_not_sent() {
        let mut bench = Bench::browsing();
        let page = bench.page();
        let outside = Point::new(page.x - 20.0, page.y + 10.0);
        assert!(
            bench
                .tree
                .window_rect(bench.preview.area)
                .unwrap()
                .contains(outside)
        );
        assert_eq!(bench.click(outside), []);
        let wheel = Event::Wheel {
            pos: outside,
            delta: Point::new(0.0, 10.0),
        };
        assert_eq!(bench.send(wheel), []);
        assert_eq!(bench.wait(0.02), []);
    }

    #[test]
    fn a_drag_that_leaves_the_page_is_clamped_to_it() {
        let mut bench = Bench::browsing();
        bench.press(bench.at(700.0, 200.0));
        assert_eq!(bench.move_to(Point::new(5000.0, 5000.0)), []);
        let events = inputs(&bench.wait(0.02));
        let [InputEvent::Move { x, y, held, .. }] = events[..] else {
            panic!("{events:?}");
        };
        near((x, y), CSS);
        assert_eq!(held, Some(MouseButton::Left));
        let events = inputs(&bench.release(Point::new(-50.0, -50.0)));
        let [InputEvent::Release { x, y, .. }] = events[..] else {
            panic!("{events:?}");
        };
        near((x, y), (0.0, 0.0));
    }

    #[test]
    fn a_button_is_released_when_the_page_loses_the_pointer() {
        let mut bench = Bench::browsing();
        bench.press(bench.at(10.0, 10.0));
        bench.tree.set_hidden(bench.preview.area, true);
        let events = inputs(&bench.send(Event::PointerLeave));
        assert!(matches!(events[..], [InputEvent::Release { .. }]));
    }

    #[test]
    fn each_button_is_released_where_it_was_let_go_and_only_then() {
        for order in [
            [PRIMARY, SECONDARY, MIDDLE],
            [SECONDARY, PRIMARY, MIDDLE],
            [MIDDLE, SECONDARY, PRIMARY],
        ] {
            let mut bench = Bench::browsing();
            let start = bench.at(150.0, 60.0);
            for button in [PRIMARY, SECONDARY, MIDDLE] {
                assert_eq!(inputs(&bench.hold(button, start)).len(), 1);
            }
            let mut down = vec![PRIMARY, SECONDARY, MIDDLE];
            for (at, button) in order.into_iter().enumerate() {
                let css = (200.0 + 50.0 * at as f64, 100.0);
                let pos = bench.at(css.0 as f32, css.1 as f32);
                let last = down.last().copied().map(mouse_button);
                assert_eq!(bench.held_in_a_move(pos), last, "{order:?} {button:?}");
                let events = inputs(&bench.let_go(button, pos));
                let [
                    InputEvent::Release {
                        x,
                        y,
                        button: released,
                        ..
                    },
                ] = events[..]
                else {
                    panic!("{order:?} {button:?} {events:?}");
                };
                assert_eq!(released, mouse_button(button), "{order:?}");
                near((x, y), css);
                down.retain(|held| *held != button);
            }
            assert_eq!(bench.held_in_a_move(start), None, "{order:?}");
        }
    }

    #[test]
    fn a_drag_goes_on_beyond_the_window_after_another_button_was_clicked() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.press(pos);
        bench.hold(SECONDARY, pos);
        assert_eq!(inputs(&bench.let_go(SECONDARY, pos)).len(), 1);
        let outside = Point::new(-50.0, pos.y);
        assert_eq!(bench.held_in_a_move(outside), Some(MouseButton::Left));
        let events = inputs(&bench.release(outside));
        let [
            InputEvent::Release {
                x,
                y,
                button: MouseButton::Left,
                ..
            },
        ] = events[..]
        else {
            panic!("{events:?}");
        };
        near((x, y), (0.0, 60.0));
    }

    #[test]
    fn a_button_still_held_is_released_when_the_page_loses_the_pointer_later() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.press(pos);
        bench.hold(SECONDARY, pos);
        bench.let_go(SECONDARY, pos);
        bench.tree.set_hidden(bench.preview.area, true);
        let events = inputs(&bench.send(Event::PointerLeave));
        assert!(
            matches!(
                events[..],
                [InputEvent::Release {
                    button: MouseButton::Left,
                    ..
                }]
            ),
            "{events:?}"
        );
    }

    #[test]
    fn a_region_is_dragged_on_after_another_button_was_clicked() {
        let mut bench = Bench::annotating(1);
        bench.press(bench.at(100.0, 50.0));
        let halfway = bench.at(200.0, 70.0);
        bench.move_to(halfway);
        bench.hold(SECONDARY, halfway);
        bench.let_go(SECONDARY, halfway);
        bench.release(bench.at(300.0, 90.0));
        let drawn = bench
            .preview
            .display
            .draft
            .as_ref()
            .map(|draft| &draft.mark);
        let Some(MarkRequest::Region(rect)) = drawn else {
            panic!("{drawn:?}");
        };
        assert!(is_same_place(rect, &BOX), "{rect:?}");
    }

    #[test]
    fn moves_keep_the_newest_position_and_wheels_add_up_until_the_next_frame() {
        let mut bench = Bench::browsing();
        for css_x in [10.0, 20.0, 30.0] {
            assert_eq!(bench.move_to(bench.at(css_x, 40.0)), []);
        }
        for delta in [Point::new(1.0, 10.0), Point::new(2.0, 20.0)] {
            let pos = bench.at(50.0, 60.0);
            assert_eq!(bench.send(Event::Wheel { pos, delta }), []);
        }
        let events = inputs(&bench.wait(0.02));
        let [
            InputEvent::Move { x, y, held, .. },
            InputEvent::Wheel {
                x: wheel_x,
                y: wheel_y,
                dx,
                dy,
                ..
            },
        ] = events[..]
        else {
            panic!("{events:?}");
        };
        near((x, y), (30.0, 40.0));
        assert_eq!(held, None);
        near((wheel_x, wheel_y), (50.0, 60.0));
        near((dx, dy), (-6.0, -60.0));
        assert_eq!(bench.wait(0.02), []);
    }

    #[test]
    fn a_press_follows_the_move_that_came_before_it() {
        let mut bench = Bench::browsing();
        bench.move_to(bench.at(30.0, 40.0));
        let events = inputs(&bench.press(bench.at(30.0, 40.0)));
        assert!(matches!(
            events[..],
            [InputEvent::Move { .. }, InputEvent::Press { .. }]
        ));
    }

    #[test]
    fn a_typed_character_is_a_key_and_committed_text_is_inserted() {
        let mut bench = Bench::browsing();
        bench.focus_page();
        assert_eq!(bench.key(Key::Char('a'), Modifiers::on_apple()), []);
        let expected = (
            "a".into(),
            "KeyA".into(),
            65,
            Some("a".into()),
            None,
            NO_MODS,
        );
        assert_eq!(key_of(&bench.write("a")), expected);
        for text in ["日本語", "é", "two words"] {
            let inserted = InputEvent::Insert { text: text.into() };
            assert_eq!(inputs(&bench.write(text)), [inserted]);
        }
    }

    #[test]
    fn a_wheel_counts_only_where_it_was_turned_over_the_page() {
        let mut bench = Bench::browsing();
        let (inside, beside) = (bench.at(2.0, 60.0), bench.at(-2.0, 60.0));
        let area = bench.tree.window_rect(bench.preview.area).unwrap();
        assert!(area.contains(beside));
        for turns in [
            &[(inside, 1.0)][..],
            &[(beside, 10.0), (inside, 1.0)],
            &[(inside, 1.0), (beside, 10.0)],
            &[(inside, 3.0), (beside, 10.0), (inside, -2.0)],
        ] {
            for (pos, down) in turns {
                let (pos, delta) = (*pos, Point::new(0.0, *down));
                assert_eq!(bench.send(Event::Wheel { pos, delta }), []);
            }
            let events = inputs(&bench.wait(0.02));
            let [InputEvent::Wheel { x, y, dx, dy, .. }] = events[..] else {
                panic!("{turns:?}: {events:?}");
            };
            near((x, y), (2.0, 60.0));
            near((dx, dy), (0.0, -2.0));
        }
    }

    #[test]
    fn every_printable_ascii_character_has_a_key() {
        for typed_character in ' '..='~' {
            let event = typed(&typed_character.to_string(), Modifiers::on_apple());
            assert!(
                matches!(event, InputEvent::Key { .. }),
                "{typed_character:?}"
            );
        }
    }

    #[test]
    fn space_makes_one_key_with_its_text_and_one_with_control() {
        let mut bench = Bench::browsing();
        bench.focus_page();
        let mut actions = bench.key(Key::Space, Modifiers::on_apple());
        actions.extend(bench.write(" "));
        let expected = (
            " ".into(),
            "Space".into(),
            32,
            Some(" ".into()),
            None,
            NO_MODS,
        );
        assert_eq!(key_of(&actions), expected);
        let (key, code, _, text, _, mods) = key_of(&bench.key(Key::Space, CONTROL));
        assert_eq!((key.as_str(), code.as_str(), text), (" ", "Space", None));
        assert!(mods.ctrl);
    }

    #[test]
    fn named_keys_and_control_chords_are_sent_at_once() {
        let mut bench = Bench::browsing();
        bench.focus_page();
        for (key, held, name, code, number, text) in [
            (Key::Enter, false, "Enter", "Enter", 13, Some("\r")),
            (Key::Tab, false, "Tab", "Tab", 9, None),
            (Key::Escape, false, "Escape", "Escape", 27, None),
            (Key::ArrowDown, false, "ArrowDown", "ArrowDown", 40, None),
            (Key::F5, false, "F5", "F5", 116, None),
            (Key::Char('c'), true, "c", "KeyC", 67, None),
        ] {
            let modifiers = if held { CONTROL } else { Modifiers::on_apple() };
            let sent = key_of(&bench.key(key, modifiers));
            assert_eq!(
                (sent.0.as_str(), sent.1.as_str(), sent.2),
                (name, code, number)
            );
            assert_eq!(sent.3.as_deref(), text, "{key:?}");
        }
        assert_eq!(bench.tree.focused(), Some(bench.preview.area));
    }

    #[test]
    fn command_keys_edit_the_page_or_stay_with_the_window() {
        let mut bench = Bench::browsing();
        bench.focus_page();
        for (key, command) in [
            ('a', "selectAll"),
            ('c', "copy"),
            ('v', "paste"),
            ('x', "cut"),
            ('z', "undo"),
        ] {
            let sent = key_of(&bench.key(Key::Char(key), COMMAND));
            assert_eq!(sent.4.as_deref(), Some(command));
            assert_eq!(sent.3, None);
            assert!(sent.5.meta);
        }
        for key in [Key::Char('r'), Key::Char('l'), Key::Enter] {
            assert_eq!(bench.key(key, COMMAND), []);
        }
    }

    #[test]
    fn a_composition_sends_nothing_and_shows_under_the_page() {
        let mut bench = Bench::browsing();
        bench.focus_page();
        let compose = |text: &str| Event::Composition {
            text: text.into(),
            cursor: None,
        };
        assert_eq!(bench.send(compose("にほんご")), []);
        assert_eq!(bench.hint(), "変換中: にほんご");
        assert_eq!(bench.send(compose("")), []);
        assert!(!bench.hint().contains("変換中"));
        bench.send(compose("にほ"));
        let inserted = InputEvent::Insert {
            text: "日本".into(),
        };
        assert_eq!(inputs(&bench.write("日本")), [inserted]);
        assert!(!bench.hint().contains("変換中"));
    }

    #[test]
    fn the_input_method_is_placed_at_the_last_click_and_off_while_annotating() {
        let mut bench = Bench::browsing();
        let pos = bench.at(200.0, 100.0);
        bench.click(pos);
        let area = bench.tree.text_input_area().unwrap();
        assert!((area.x - pos.x).abs() < 0.1 && (area.y - pos.y).abs() < 0.1);
        bench.state.mode = Mode::Annotate;
        bench.settle();
        assert_eq!(bench.tree.text_input_area(), None);
    }

    #[test]
    fn shift_escape_leaves_the_page() {
        let mut bench = Bench::browsing();
        let next = bench
            .tree
            .insert(bench.tree.root(), Button::new("次の操作"));
        bench.focus_page();
        let shifted = Modifiers {
            shift: true,
            ..Modifiers::on_apple()
        };
        assert_eq!(bench.key(Key::Escape, shifted), []);
        assert_eq!(bench.tree.focused(), Some(next));
    }

    #[test]
    fn a_page_frozen_by_someone_else_gets_no_input() {
        let mut bench = Bench::browsing();
        bench.name_picture(1);
        assert_eq!(bench.click(bench.at(10.0, 10.0)), []);
        assert_eq!(bench.write("a"), []);
        assert!(bench.guidance().contains("止まっています"));
    }

    #[test]
    fn a_page_that_goes_on_gets_input_only_once_its_live_picture_is_shown() {
        let mut bench = Bench::annotating(1);
        bench.state.mode = Mode::Browse;
        bench.view().frozen = None;
        bench.view().viewport = Viewport::DESKTOP;
        bench.settle();
        bench.focus_page();
        assert_eq!(bench.click(bench.at(600.0, 100.0)), []);
        assert_eq!(bench.write("a"), []);
        assert_eq!(bench.key(Key::Enter, Modifiers::on_apple()), []);
        let wheel = Event::Wheel {
            pos: bench.at(50.0, 60.0),
            delta: Point::new(0.0, 10.0),
        };
        bench.send(wheel);
        assert_eq!(bench.wait(0.02), []);
        assert!(bench.guidance().contains("待っています"));

        bench.receive(None);
        let events = inputs(&bench.click(bench.at(600.0, 100.0)));
        assert!(matches!(
            events[..],
            [InputEvent::Press { .. }, InputEvent::Release { .. }]
        ));
        assert!(bench.guidance().contains("届きます"));
    }

    #[test]
    fn only_a_picture_of_the_page_as_it_is_now_takes_anything_in_every_order() {
        let mut bench = Bench::live();
        for start in [&[], LIVE_SHOWN, MARKING] {
            for order in 0..STEPS.len().pow(4) {
                let next = |place: u32| STEPS[order / STEPS.len().pow(place) % STEPS.len()];
                bench.start_over();
                let mut log = Vec::new();
                for step in start.iter().copied().chain((0..4).map(next)) {
                    if step == Step::Decoded && bench.arrived.is_none() {
                        break;
                    }
                    log.push(bench.take(step));
                    let takes = bench.preview.display.takes;
                    assert_eq!(takes, what_the_log_allows(&log), "{log:?}");
                }
            }
        }
    }

    #[test]
    fn what_was_held_back_goes_with_its_picture_in_every_order_of_two_events() {
        let events = STEPS
            .iter()
            .map(std::slice::from_ref)
            .filter(|event| *event != [Step::Decoded])
            .chain([LIVE_SHOWN, WIDE_SHOWN, FROZEN_SHOWN]);
        let orders = events
            .clone()
            .flat_map(|first| events.clone().map(move |second| [first, second]));
        let mut bench = Bench::live();
        for (start, order) in [LIVE_SHOWN, MARKING]
            .into_iter()
            .flat_map(|start| orders.clone().map(move |order| (start, order)))
        {
            bench.start_over();
            let mut log = Vec::new();
            let mut take = |bench: &mut Bench, event: &[Step]| {
                let mut seen = Vec::new();
                for step in event {
                    log.push(bench.take(*step));
                    let picture = arrival_of_the_picture(&log).map(|at| log[at].arrived);
                    seen.push((what_the_log_allows(&log), picture));
                }
                bench.settle();
                seen
            };
            let before = *take(&mut bench, start).last().unwrap();
            let pos = bench.at(150.0, 60.0);
            let wheel = Event::Wheel {
                pos,
                delta: Point::new(0.0, 10.0),
            };
            bench.press(pos);
            bench.move_to(bench.at(300.0, 200.0));
            bench.send(wheel);
            let after = order.map(|event| take(&mut bench, event)).concat();

            let is_the_same_picture = after.iter().all(|seen| *seen == before);
            let held_back = bench.wait(0.1);
            let is_dragging = bench.preview.marks.drag.is_some();
            let expected = match before.0 {
                _ if !is_the_same_picture => (0, false),
                Takes::Input => (2, false),
                _ => (0, true),
            };
            assert_eq!((held_back.len(), is_dragging), expected, "{order:?}");
            let is_released = is_the_same_picture && before.0 == Takes::Input;
            let released = bench.release(pos).len();
            assert_eq!(released, usize::from(is_released), "{order:?}");

            bench.click_on(bench.preview.editor.cancel);
            bench.focus_page();
            let mut actions = bench.click(pos);
            let picks = usize::from(bench.preview.display.draft.is_some());
            bench.focus_page();
            actions.extend(bench.write("a"));
            let is_input = |a: &&Action| matches!(a, Action::Request(Request::Input { .. }));
            let sent = actions.iter().filter(is_input).count();
            let expected = match after[after.len() - 1].0 {
                Takes::Input => (3, 0),
                Takes::Marks => (0, 1),
                Takes::Nothing => (0, 0),
            };
            assert_eq!((sent, picks), expected, "{order:?}");
        }
    }

    #[test]
    fn a_frame_that_comes_before_the_last_was_taken_is_of_a_new_connection() {
        let mut newer = picture();
        newer.pixels.fill(100);
        let new_png = encode_png(&newer).unwrap();
        let old_png = encode_png(&picture()).unwrap();
        for (old_seq, old_bytes, freezes_meanwhile) in [
            (1, old_png.clone(), false),
            (1, old_png, true),
            (9, b"broken".to_vec(), false),
            (9, b"broken".to_vec(), true),
        ] {
            let (woken, wakes) = mpsc::channel();
            let (release, held) = mpsc::channel::<()>();
            let held = Mutex::new(held);
            let mut bench = Bench::new(
                false,
                Arc::new(move || {
                    let _ = woken.send(());
                    let _ = held.lock().unwrap().recv();
                }),
            );
            bench.receive(None);
            let pos = bench.at(150.0, 60.0);
            let shown = |bench: &Bench| bench.preview.display.picture.as_ref().unwrap().meta.seq;
            bench.preview.display.picture.as_mut().unwrap().meta.seq = 0;

            bench.preview.frame(meta(old_seq, None), old_bytes);
            wakes.recv_timeout(LONGEST_WAIT).unwrap();
            assert_eq!(inputs(&bench.click(pos)).len(), 2);
            bench.preview.frame(meta(1, None), new_png.clone());
            let trouble = bench.preview.trouble.clone();
            bench.settle();
            assert_eq!(bench.click(pos), []);
            assert_eq!(shown(&bench), 0);
            if freezes_meanwhile {
                bench.name_picture(2);
                bench.view().frozen = None;
                bench.settle();
            }

            let mut taken = bench.woken();
            wakes.recv_timeout(LONGEST_WAIT).unwrap();
            taken.extend(bench.woken());
            assert_eq!(taken, [Action::FrameTaken(1)]);
            assert_eq!(bench.preview.trouble, trouble);
            assert_eq!(shown(&bench), 1);
            assert_eq!(bench.preview.picture(), Some(newer.clone()));
            bench.settle();
            let clicks = if freezes_meanwhile { 0 } else { 2 };
            assert_eq!(bench.click(pos).len(), clicks, "{old_seq}");
            drop(release);
            assert_eq!(bench.woken(), []);
        }
    }

    #[test]
    fn a_frame_of_a_lost_connection_is_not_taken_from_the_next_one() {
        let mut bench = Bench::live();
        let png = encode_png(&picture()).unwrap();
        for lost in [Some("終了しました".to_owned()), None] {
            bench.preview.frame(meta(7, None), png.clone());
            (bench.state.view, bench.state.lost) = (None, lost);
            assert_eq!(bench.woken(), []);
            assert!(bench.preview.display.undecoded.is_none());
            (bench.state.view, bench.state.lost) = (Some(view()), None);
            assert_eq!(bench.woken(), []);
            assert!(bench.preview.display.picture.is_none());
        }
    }

    #[test]
    fn what_was_held_back_at_one_scale_of_the_page_is_not_sent_at_the_next() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.click(pos);
        bench.press(pos);
        bench.move_to(pos);
        bench.wheel(pos);
        bench.preview.receive(Ok((wide(2, None), picture())));
        bench.settle();
        assert_eq!(bench.wait(0.02), []);
        bench.move_to(pos);
        assert_eq!(bench.wait(0.02), []);
        assert_eq!(bench.release(pos), []);
        assert_eq!(bench.write("a"), []);

        bench.move_to(pos);
        bench.wheel(pos);
        bench.preview.receive(Ok((wide(3, None), picture())));
        bench.settle();
        let events = inputs(&bench.wait(0.02));
        let [
            InputEvent::Move { x, y, held, .. },
            InputEvent::Wheel {
                x: wheel_x,
                y: wheel_y,
                dy,
                ..
            },
        ] = events[..]
        else {
            panic!("{events:?}");
        };
        near((x, y), (300.0, 120.0));
        near((wheel_x, wheel_y), (300.0, 120.0));
        near((0.0, dy), (0.0, -40.0));
        assert_eq!(held, None);
        let events = inputs(&bench.click(pos));
        let [
            InputEvent::Press { count: 1, .. },
            InputEvent::Release { x, y, count: 1, .. },
        ] = events[..]
        else {
            panic!("{events:?}");
        };
        near((x, y), (300.0, 120.0));
        assert_eq!(inputs(&bench.write("a")).len(), 1);
    }

    #[test]
    fn a_picture_with_more_pixels_or_more_of_the_page_gets_nothing_held_on_the_last_one() {
        for ((css_width, css_height), (width, height)) in
            [(CSS, (780, 400)), (WIDE_CSS, (390, 200)), (CSS, (390, 200))]
        {
            let mut bench = Bench::browsing();
            let pos = bench.at(150.0, 60.0);
            bench.move_to(pos);
            let delta = Point::new(0.0, 10.0);
            bench.send(Event::Wheel { pos, delta });
            let next = FrameMeta {
                css_width,
                css_height,
                ..meta(2, None)
            };
            let image = Rgba {
                width,
                height,
                pixels: vec![200; (width * height * 4) as usize],
            };
            bench.preview.receive(Ok((next, image)));
            bench.settle();
            let is_alike = (css_width, width) == (CSS.0, 390);
            let sent = if is_alike { 2 } else { 0 };
            assert_eq!(bench.wait(0.02).len(), sent, "{css_width} {width}");
        }
    }

    #[test]
    fn a_button_is_not_released_at_the_next_scale_even_before_it_is_placed() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.press(pos);
        bench.preview.receive(Ok((wide(2, None), picture())));
        assert_eq!(bench.release(pos), []);
        assert_eq!(bench.click_counts(pos), [1, 1]);
    }

    #[test]
    fn clicks_on_an_earlier_picture_do_not_count_on_the_next_one() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        let counts = |bench: &mut Bench| -> Vec<u32> {
            inputs(&bench.click(pos))
                .iter()
                .map(|event| match event {
                    InputEvent::Press { count, .. } | InputEvent::Release { count, .. } => *count,
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        assert_eq!(counts(&mut bench), [1, 1]);
        for clicks_while_frozen in 0..3 {
            bench.name_picture(2);
            for _ in 0..clicks_while_frozen {
                assert!(counts(&mut bench).is_empty());
            }
            bench.view().frozen = None;
            bench.settle();
            bench.receive(None);
            assert_eq!(counts(&mut bench), [1, 1]);
            assert_eq!(counts(&mut bench), [2, 2]);
        }
        bench.now += 60.0;
        bench.tree.set_now(bench.now);
        assert_eq!(counts(&mut bench), [1, 1]);
    }

    #[test]
    fn a_press_that_the_page_did_not_get_does_not_count_on_the_next_one() {
        for (clicked_before, pause) in [
            (None, 0.0),
            (Some(1.0), 0.0),
            (Some(1.0), 0.1),
            (Some(1.0), 1.0),
            (Some(4.0), 0.1),
            (Some(12.0), 0.1),
        ] {
            let mut bench = Bench::browsing();
            let page = bench.page();
            let from_the_edge = |x: f32| Point::new(page.x + x, page.y + 60.0);
            if let Some(x) = clicked_before {
                assert_eq!(bench.click_counts(from_the_edge(x)), [1, 1]);
                bench.wait(pause);
            }
            assert_eq!(bench.click(from_the_edge(-1.0)), []);
            bench.wait(pause.min(0.1));
            for count in 1..=3 {
                let counted = bench.click_counts(from_the_edge(1.0));
                assert_eq!(counted, [count, count], "{clicked_before:?} {pause}");
            }
        }
    }

    #[test]
    fn a_press_that_closed_a_menu_does_not_count_on_the_page() {
        for (pointer_left_for_the_menu, moved, pause) in [
            (true, 0.0, 1.0),
            (false, 0.0, 1.0),
            (false, 0.0, 0.1),
            (false, 40.0, 0.1),
        ] {
            let mut bench = Bench::browsing();
            let pos = bench.at(150.0, 60.0);
            let clicked_before = Point::new(pos.x + moved, pos.y);
            assert_eq!(bench.click_counts(clicked_before), [1, 1]);
            bench.wait(pause);
            if pointer_left_for_the_menu {
                bench.send(Event::PointerLeave);
            }
            let menu = Container::column().width(60.0).height(60.0);
            let corner = Placement::At(Point::new(0.0, 0.0));
            bench.tree.open_overlay(menu, corner, OverlayOptions::MENU);
            bench.settle();
            assert_eq!(bench.click(pos), []);
            assert_eq!(bench.tree.overlays().count(), 0);
            for count in 1..=2 {
                let counted = bench.click_counts(pos);
                assert_eq!(counted, [count, count], "{moved} {pause}");
            }
        }
    }

    #[test]
    fn what_was_begun_before_input_ended_does_not_reach_the_page_that_takes_it_again() {
        let begin_text: Act = |bench, _| {
            bench.focus_page();
            bench.compose("にほん")
        };
        let press: Act = |bench, pos| bench.press(pos);
        let next_frame: Act = |bench, _| bench.wait(0.1);
        let acts: [(&str, Act, Act); 9] = [
            ("click", |bench, pos| bench.click(pos), |_, _| Vec::new()),
            ("commit", begin_text, |bench, _| bench.write("日本")),
            ("end and commit", begin_text, |bench, _| {
                let mut actions = bench.compose("");
                actions.extend(bench.write("日本"));
                actions
            }),
            ("move", |bench, pos| bench.move_to(pos), next_frame),
            ("wheel", |bench, pos| bench.wheel(pos), next_frame),
            ("press", press, |bench, pos| bench.release(pos)),
            (
                "drag",
                |bench, pos| {
                    bench.press(pos);
                    bench.move_to(Point::new(pos.x + 20.0, pos.y))
                },
                |bench, pos| {
                    bench.move_to(Point::new(pos.x + 40.0, pos.y));
                    let mut actions = bench.wait(0.02);
                    bench.move_to(Point::new(pos.x + 60.0, pos.y));
                    actions.extend(bench.release(pos));
                    actions
                },
            ),
            ("capture", press, |bench, _| {
                bench.tree.set_hidden(bench.preview.area, true);
                let actions = bench.send(Event::PointerLeave);
                bench.tree.set_hidden(bench.preview.area, false);
                bench.settle();
                actions
            }),
            (
                "focus",
                |bench, _| {
                    bench.focus_page();
                    Vec::new()
                },
                |bench, _| {
                    let mut actions = bench.write("a");
                    actions.extend(bench.key(Key::Enter, Modifiers::on_apple()));
                    actions
                },
            ),
        ];
        for end in INPUT_ENDS {
            for (name, begin, finish) in acts {
                let mut bench = Bench::browsing();
                let pos = bench.at(150.0, 60.0);
                begin(&mut bench, pos);
                bench.end_input(end);
                bench.resume_input(end);
                assert_eq!(finish(&mut bench, pos), [], "{end:?} {name}");
                assert_eq!(bench.click_counts(pos), [1, 1], "{end:?} {name}");
            }
        }
    }

    #[test]
    fn a_pointer_pressed_before_input_ended_moves_over_the_page_once_it_is_released() {
        for end in INPUT_ENDS {
            for pressed in [&[PRIMARY][..], &[PRIMARY, SECONDARY]] {
                for released_meanwhile in [false, true] {
                    let mut bench = Bench::browsing();
                    let pos = bench.at(150.0, 60.0);
                    let release_all = |bench: &mut Bench| {
                        for button in pressed.iter().copied() {
                            bench.move_to(pos);
                            assert_eq!(bench.wait(0.02), [], "{end:?} {pressed:?}");
                            let released = bench.let_go(button, pos);
                            assert_eq!(released, [], "{end:?} {pressed:?}");
                        }
                    };
                    for button in pressed.iter().copied() {
                        bench.hold(button, pos);
                    }
                    bench.end_input(end);
                    if released_meanwhile {
                        release_all(&mut bench);
                    }
                    bench.resume_input(end);
                    if !released_meanwhile {
                        release_all(&mut bench);
                    }
                    bench.move_to(pos);
                    let events = inputs(&bench.wait(0.02));
                    assert!(
                        matches!(events[..], [InputEvent::Move { held: None, .. }]),
                        "{end:?} {pressed:?} {released_meanwhile} {events:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_button_pressed_anew_drags_on_the_picture_it_was_pressed_on() {
        for end in INPUT_ENDS {
            let mut bench = Bench::browsing();
            let pos = bench.at(150.0, 60.0);
            bench.press(pos);
            bench.end_input(end);
            bench.resume_input(end);
            assert_eq!(inputs(&bench.press(pos)).len(), 1, "{end:?}");
            bench.move_to(pos);
            let events = inputs(&bench.wait(0.02));
            let left = Some(MouseButton::Left);
            assert!(
                matches!(events[..], [InputEvent::Move { held, .. }] if held == left),
                "{end:?} {events:?}"
            );
            assert_eq!(inputs(&bench.release(pos)).len(), 1, "{end:?}");
        }
    }

    #[test]
    fn a_button_pressed_anew_stays_down_when_the_one_held_since_before_is_released() {
        for end in INPUT_ENDS {
            let mut bench = Bench::browsing();
            let pos = bench.at(150.0, 60.0);
            bench.press(pos);
            bench.end_input(end);
            bench.resume_input(end);
            assert_eq!(inputs(&bench.hold(SECONDARY, pos)).len(), 1, "{end:?}");
            assert_eq!(bench.release(pos), [], "{end:?}");
            assert_eq!(
                bench.held_in_a_move(pos),
                Some(MouseButton::Right),
                "{end:?}"
            );
            assert_eq!(inputs(&bench.let_go(SECONDARY, pos)).len(), 1, "{end:?}");
            assert_eq!(bench.held_in_a_move(pos), None, "{end:?}");
        }
    }

    #[test]
    fn a_button_released_while_the_page_was_out_of_sight_holds_nothing_back() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.press(pos);
        bench.tree.set_hidden(bench.preview.area, true);
        assert_eq!(inputs(&bench.release(pos)).len(), 1);
        bench.tree.set_hidden(bench.preview.area, false);
        bench.settle();
        bench.end_input(InputEnd::Freeze);
        bench.resume_input(InputEnd::Freeze);
        bench.move_to(pos);
        let events = inputs(&bench.wait(0.02));
        assert!(matches!(events[..], [InputEvent::Move { held: None, .. }]));
    }

    #[test]
    fn a_card_takes_clicks_after_the_button_held_since_before_it_is_released() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.press(pos);
        bench.end_input(InputEnd::Crash);
        assert_eq!(bench.release(pos), []);
        let restart = bench.preview.card_widgets.ways[0];
        assert_eq!(
            bench.click_on(restart),
            [Action::Request(Request::Restart { browser: None })]
        );
    }

    #[test]
    fn what_was_begun_on_a_frozen_picture_marks_nothing_on_the_next_one() {
        let acts: [(&str, Act, Act); 4] = [
            (
                "pick",
                |bench, pos| bench.press(pos),
                |bench, pos| bench.release(pos),
            ),
            (
                "region",
                |bench, pos| {
                    bench.press(pos);
                    bench.move_to(Point::new(pos.x + 40.0, pos.y));
                    bench.wait(0.02)
                },
                |bench, pos| {
                    bench.move_to(Point::new(pos.x + 60.0, pos.y));
                    let mut actions = bench.wait(0.1);
                    actions.extend(bench.release(pos));
                    actions
                },
            ),
            (
                "move",
                |bench, pos| bench.move_to(pos),
                |bench, _| bench.wait(0.1),
            ),
            (
                "hover",
                |bench, pos| {
                    bench.move_to(pos);
                    bench.wait(0.02)
                },
                |bench, _| bench.wait(0.1),
            ),
        ];
        for end in INPUT_ENDS {
            for (name, begin, finish) in acts {
                let mut bench = Bench::annotating(1);
                let pos = bench.at(150.0, 60.0);
                begin(&mut bench, pos);
                bench.end_input(end);
                if end != InputEnd::Scale {
                    (bench.state.view, bench.state.lost) = (Some(view()), None);
                    bench.name_picture(2);
                    bench.receive(Some(2));
                }
                assert_eq!(bench.preview.display.takes, Takes::Marks);
                assert_eq!(finish(&mut bench, pos), [], "{end:?} {name}");
                assert_eq!(bench.preview.marks, Marks::default(), "{end:?} {name}");
                assert!(bench.preview.display.draft.is_none(), "{end:?} {name}");
                bench.click(pos);
                assert!(bench.preview.display.draft.is_some(), "{end:?} {name}");
            }
        }
    }

    #[test]
    fn the_input_method_is_on_only_while_the_page_takes_input() {
        for end in INPUT_ENDS {
            let mut bench = Bench::browsing();
            let pos = bench.at(200.0, 100.0);
            bench.click(pos);
            bench.compose("にほん");
            assert_eq!(bench.hint(), "変換中: にほん");
            assert!(bench.tree.text_input_area().is_some());

            bench.end_input(end);
            assert_eq!(bench.tree.text_input_area(), None, "{end:?}");
            assert!(!bench.hint().contains("変換中"), "{end:?}");
            if end != InputEnd::Scale {
                bench.focus_page();
                assert_eq!(bench.tree.text_input_area(), None, "{end:?}");
                bench.compose("あ");
                assert!(!bench.hint().contains("変換中"), "{end:?}");
                assert_eq!(bench.write("亜"), [], "{end:?}");
            }

            bench.resume_input(end);
            assert!(!bench.hint().contains("変換中"), "{end:?}");
            bench.focus_page();
            let origin = bench.tree.window_origin(bench.preview.area).unwrap();
            let area = bench.tree.text_input_area().unwrap();
            assert_eq!((area.x, area.y), (origin.x, origin.y), "{end:?}");
            bench.compose("にほ");
            assert_eq!(bench.hint(), "変換中: にほ");
            let inserted = InputEvent::Insert {
                text: "日本".into(),
            };
            assert_eq!(inputs(&bench.write("日本")), [inserted], "{end:?}");
        }
    }

    #[test]
    fn a_new_picture_gets_no_input_before_it_is_placed() {
        let mut bench = Bench::annotating(1);
        let pos = bench.at(390.0, 100.0);
        bench.state.mode = Mode::Browse;
        bench.view().frozen = None;
        bench.settle();
        let wide = FrameMeta {
            css_width: 2.0 * CSS.0,
            ..meta(2, None)
        };
        bench.preview.receive(Ok((wide, picture())));
        assert_eq!(bench.press(pos), []);
        bench.release(pos);
        let events = inputs(&bench.press(pos));
        let [InputEvent::Press { x, .. }] = events[..] else {
            panic!("{events:?}");
        };
        near((x, 0.0), (CSS.0, 0.0));
    }

    #[test]
    fn a_live_picture_from_before_a_freeze_gets_no_input_after_it() {
        let mut bench = Bench::browsing();
        bench.focus_page();
        let pos = bench.at(150.0, 60.0);
        let act = |bench: &mut Bench| {
            let mut actions = bench.click(pos);
            actions.extend(bench.write("a"));
            actions.extend(bench.key(Key::Enter, Modifiers::on_apple()));
            actions.extend(bench.wait(0.02));
            inputs(&actions).len()
        };
        assert_eq!(act(&mut bench), 4);
        bench.name_picture(2);
        assert_eq!(act(&mut bench), 0);
        bench.view().frozen = None;
        bench.view().url = "http://localhost:3000/next".into();
        bench.view().load = Load::Loading;
        bench.settle();
        assert_eq!(act(&mut bench), 0);
        assert!(bench.guidance().contains("待っています"));
        bench.receive(Some(2));
        assert_eq!(act(&mut bench), 0);
        bench.receive(None);
        assert_eq!(act(&mut bench), 4);
    }

    #[test]
    fn what_was_done_on_a_frozen_picture_does_not_reach_the_live_page() {
        let mut bench = Bench::annotating(1);
        let wheel = Event::Wheel {
            pos: bench.at(50.0, 60.0),
            delta: Point::new(0.0, 10.0),
        };
        for mode in [Mode::Annotate, Mode::Browse] {
            bench.state.mode = mode;
            bench.view().frozen = (mode == Mode::Annotate).then(|| frozen(1));
            bench.receive(Some(1));
            bench.move_to(bench.at(40.0, 60.0));
            bench.send(wheel.clone());
            bench.state.mode = Mode::Browse;
            bench.view().frozen = None;
            bench.receive(None);
            assert_eq!(bench.wait(0.02), [], "{mode:?}");
        }
        bench.send(wheel);
        let events = inputs(&bench.wait(0.02));
        let [InputEvent::Wheel { dy, .. }] = events[..] else {
            panic!("{events:?}");
        };
        near((0.0, dy), (0.0, -20.0));
    }

    #[test]
    fn a_browser_started_again_gets_no_input_until_its_own_picture_is_shown() {
        for ended in [
            Phase::Crashed {
                reason: "シグナル 9".into(),
            },
            Phase::Starting,
        ] {
            let mut bench = Bench::browsing();
            bench.focus_page();
            let pos = bench.at(600.0, 100.0);
            bench.press(pos);
            bench.enter(ended);
            bench.view().load = Load::Loading;
            bench.enter(Phase::Ready);
            assert_eq!(bench.preview.surface.placed(), None);
            let title = bench.preview.card_widgets.title;
            assert_eq!(bench.label(title), "ページの表示を待っています");
            bench.focus_page();
            assert_eq!(bench.release(pos), []);
            assert_eq!(bench.click(pos), []);
            assert_eq!(bench.write("a"), []);
            assert_eq!(bench.key(Key::Enter, Modifiers::on_apple()), []);

            bench.receive(None);
            assert_eq!(inputs(&bench.click(pos)).len(), 2);
        }
    }

    #[test]
    fn the_page_is_placed_inside_its_area_at_its_natural_size_or_less() {
        let mut bench = Bench::browsing();
        let area = bench.tree.window_rect(bench.preview.area).unwrap();
        let page = bench.page();
        assert_eq!((page.width, page.height), (390.0, 200.0));
        assert_eq!(bench.preview.surface.placed(), Some(page));
        assert!(area.contains(Point::new(page.x, page.y)));
        bench.tree.prepare(Size::new(200.0, 300.0), &mut bench.text);
        bench.preview.placed(&bench.tree);
        let page = bench.page();
        assert!(page.width <= 200.0 && page.width > 150.0, "{page:?}");
    }

    #[test]
    fn a_frozen_picture_is_as_large_as_the_live_page() {
        let mut bench = Bench::annotating(1);
        let sharp = Rgba {
            width: 780,
            height: 400,
            pixels: vec![200; 780 * 400 * 4],
        };
        bench.preview.receive(Ok((meta(2, Some(1)), sharp)));
        bench.settle();
        assert_eq!((bench.page().width, bench.page().height), (390.0, 200.0));
    }

    #[test]
    fn the_surface_hides_while_a_menu_overlaps_the_page() {
        let mut bench = Bench::browsing();
        let page = bench.page();
        let mut open_at = |x: f32, y: f32| {
            let menu = Container::column().width(60.0).height(60.0);
            let menu = bench.tree.open_overlay(
                menu,
                Placement::At(Point::new(x, y)),
                OverlayOptions::MENU,
            );
            bench.settle();
            let placed = bench.preview.surface.placed();
            bench.tree.close_overlay(menu, &mut bench.text);
            bench.settle();
            placed
        };
        assert_eq!(open_at(page.x + 10.0, page.y + 10.0), None);
        assert_eq!(open_at(0.0, 0.0), Some(page));
        assert_eq!(bench.preview.surface.placed(), Some(page));
    }

    #[test]
    fn the_surface_hides_with_the_page_and_under_a_card() {
        let mut bench = Bench::browsing();
        let root = bench.tree.root().unwrap();
        bench.tree.set_hidden(root, true);
        bench.settle();
        assert_eq!(bench.preview.surface.placed(), None);
        bench.tree.set_hidden(root, false);
        bench.settle();
        assert!(bench.preview.surface.placed().is_some());
        bench.view().load = refused();
        bench.settle();
        assert_eq!(bench.preview.surface.placed(), None);
    }

    #[test]
    fn a_frame_is_taken_once_it_was_decoded_even_if_it_is_broken() {
        let (woken, wakes) = mpsc::channel();
        let mut bench = Bench::new(false, Arc::new(move || woken.send(()).unwrap()));
        for (seq, bytes) in [
            (7, encode_png(&picture()).unwrap()),
            (8, b"broken".to_vec()),
        ] {
            bench.preview.frame(meta(seq, None), bytes);
            wakes.recv_timeout(Duration::from_secs(20)).unwrap();
            let actions = bench.preview.woken(&mut bench.tree, &bench.state);
            assert_eq!(actions, [Action::FrameTaken(seq)]);
            assert_eq!(bench.preview.woken(&mut bench.tree, &bench.state), []);
            assert_eq!(bench.preview.display.picture.as_ref().unwrap().meta.seq, 7);
        }
        bench.settle();
        assert!(bench.page().width > 0.0);
    }

    #[test]
    fn a_frame_of_a_browser_that_ended_is_taken_and_never_shown() {
        let (woken, wakes) = mpsc::channel();
        let mut bench = Bench::new(false, Arc::new(move || woken.send(()).unwrap()));
        let png = encode_png(&picture()).unwrap();
        bench.preview.frame(meta(7, None), png.clone());
        bench.view().phase = Phase::Crashed {
            reason: "シグナル 9".into(),
        };
        assert_eq!(bench.woken(), [Action::FrameTaken(7)]);
        bench.settle();
        assert!(bench.preview.display.picture.is_none());
        bench.enter(Phase::Ready);
        bench.preview.frame(meta(8, None), png);
        let taken = loop {
            wakes.recv_timeout(Duration::from_secs(20)).unwrap();
            let actions = bench.woken();
            if !actions.is_empty() {
                break actions;
            }
        };
        assert_eq!(taken, [Action::FrameTaken(8)]);
        assert_eq!(bench.preview.display.picture.as_ref().unwrap().meta.seq, 8);
    }

    #[test]
    fn a_click_picks_an_element_and_a_drag_a_region() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        assert_eq!(bench.tree.focused(), Some(bench.preview.editor.comment));
        bench.write("大きく");
        let added = adds(bench.key(Key::Enter, Modifiers::on_apple()));
        let [(1, MarkRequest::Element(Target::Point { x, y }), comment)] = &added[..] else {
            panic!("{added:?}");
        };
        near((*x, *y), (150.0, 60.0));
        assert_eq!(comment, "大きく");

        bench.press(bench.at(300.0, 200.0));
        bench.move_to(bench.at(200.0, 100.0));
        bench.release(bench.at(100.0, 50.0));
        let added = adds(bench.click_on(bench.preview.editor.add));
        let [(1, MarkRequest::Region(rect), _)] = &added[..] else {
            panic!("{added:?}");
        };
        near((rect.x, rect.y), (100.0, 50.0));
        near((rect.width, rect.height), (200.0, 150.0));
    }

    #[test]
    fn a_small_movement_is_still_a_click() {
        let mut bench = Bench::annotating(1);
        let from = bench.at(150.0, 60.0);
        bench.press(from);
        bench.release(Point::new(from.x + 3.0, from.y));
        assert!(matches!(
            bench.preview.display.draft.as_ref().unwrap().mark,
            MarkRequest::Element(_)
        ));
    }

    #[test]
    fn nothing_is_marked_on_a_live_picture_or_outside_the_page() {
        let mut bench = Bench::browsing();
        bench.state.mode = Mode::Annotate;
        bench.settle();
        assert_eq!(bench.click(bench.at(10.0, 10.0)), []);
        assert!(bench.preview.display.draft.is_none());
        assert!(bench.guidance().contains("待っています"));
        let mut bench = Bench::annotating(1);
        let page = bench.page();
        bench.click(Point::new(page.x - 20.0, page.y + 10.0));
        assert!(bench.preview.display.draft.is_none());
    }

    #[test]
    fn a_mark_names_the_picture_it_was_made_on_and_not_the_newest_view() {
        let mut bench = Bench::annotating(1);
        bench.name_picture(2);
        let pos = bench.at(150.0, 60.0);
        bench.click(pos);
        bench.write("余白を詰める");
        let added = adds(bench.key(Key::Enter, Modifiers::on_apple()));
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].0, 1);
    }

    #[test]
    fn a_conflict_keeps_the_comment_until_the_mark_is_made_again() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白を詰める");
        let first = adds(bench.key(Key::Enter, Modifiers::on_apple()));
        assert_eq!(first.len(), 1);
        bench.name_picture(2);
        assert_eq!(bench.comment(), "余白を詰める");
        assert_eq!(bench.guidance(), PICTURE_CHANGED);
        bench.receive(Some(2));
        assert_eq!(bench.comment(), "余白を詰める");
        assert_eq!(bench.guidance(), PICTURE_CHANGED);
        assert!(!bench.tree.is_hidden(bench.preview.editor.row));
        assert_eq!(adds(bench.click_on(bench.preview.editor.add)), []);

        bench.click(bench.at(10.0, 10.0));
        let again = adds(bench.click_on(bench.preview.editor.add));
        assert_eq!((again[0].0, again[0].2.as_str()), (2, "余白を詰める"));
    }

    #[test]
    fn a_comment_is_sent_once_and_cleared_when_it_is_listed() {
        let mut bench = Bench::annotating(1);
        bench.list(4, 1, marked_element(BOX), "同じ文");
        bench.click(bench.at(150.0, 60.0));
        bench.write("同じ文");
        assert_eq!(adds(bench.key(Key::Enter, Modifiers::on_apple())).len(), 1);
        assert_eq!(adds(bench.key(Key::Enter, Modifiers::on_apple())), []);
        assert_eq!(bench.comment(), "同じ文");
        bench.list(5, 1, marked_element(BOX), "別の人の注釈");
        assert_eq!(bench.comment(), "同じ文");
        bench.list(6, 1, marked_element(BOX), "同じ文");
        assert_eq!(bench.comment(), "");
        assert!(bench.preview.display.draft.is_none());
        assert!(bench.tree.is_hidden(bench.preview.editor.row));
    }

    #[test]
    fn a_mark_made_while_the_last_one_is_being_added_survives_its_listing() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("一つ目");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.click(bench.at(10.0, 10.0));
        bench.list(1, 1, marked_element(BOX), "一つ目");
        assert_eq!(bench.comment(), "");
        assert!(bench.preview.display.draft.is_some());
        assert_eq!(bench.tree.focused(), Some(bench.preview.editor.comment));
        bench.write("二つ目");
        assert_eq!(bench.comment(), "二つ目");
        let added = adds(bench.key(Key::Enter, Modifiers::on_apple()));
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].2, "二つ目");
    }

    #[test]
    fn a_comment_written_for_the_next_mark_stays_even_if_it_repeats_the_last_one() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.click(bench.at(10.0, 10.0));
        for _ in 0..2 {
            bench.key(Key::Backspace, Modifiers::on_apple());
        }
        bench.write("余白");
        bench.list(1, 1, marked_element(BOX), "余白");
        assert_eq!(bench.comment(), "余白");
        assert_eq!(bench.tree.focused(), Some(bench.preview.editor.comment));
        assert_eq!(adds(bench.key(Key::Enter, Modifiers::on_apple())).len(), 1);
    }

    #[test]
    fn an_earlier_mark_that_is_listed_leaves_the_next_one_with_the_same_comment() {
        let mut bench = Bench::annotating(1);
        bench.add_region("余白");
        bench.add_element(500.0, 200.0);
        bench.list(1, 1, Mark::Region(BOX), "余白");
        assert_eq!(bench.comment(), "余白");
        assert!(bench.preview.display.draft.is_some());
        assert!(!bench.tree.is_hidden(bench.preview.editor.row));

        bench.name_picture(2);
        bench.receive(Some(2));
        assert_eq!(bench.comment(), "余白");
        assert_eq!(bench.guidance(), PICTURE_CHANGED);
        bench.add_element(500.0, 200.0);
        bench.list(2, 2, marked_element(PAGE), "余白");
        assert_eq!(bench.comment(), "");
        assert!(bench.preview.display.draft.is_none());
    }

    #[test]
    fn marks_with_one_comment_on_nested_elements_are_told_apart_by_their_order() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(10.0, 10.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.add_element(150.0, 60.0);
        bench.list(1, 1, marked_element(PAGE), "余白");
        assert_eq!(bench.comment(), "余白");
        bench.list(2, 1, marked_element(BOX), "余白");
        assert_eq!(bench.comment(), "");
        assert!(bench.preview.display.draft.is_none());
    }

    #[test]
    fn a_mark_added_after_a_refused_one_is_known_by_the_answer_that_selects_it() {
        for list_comes_first in [false, true] {
            let mut bench = Bench::annotating(1);
            bench.click(bench.at(150.0, 60.0));
            bench.write("余白");
            bench.key(Key::Enter, Modifiers::on_apple());
            bench.add_element(150.0, 60.0);
            if !list_comes_first {
                bench.state.selected = Some(7);
            }
            bench.list(7, 1, marked_element(BOX), "余白");
            bench.state.selected = Some(7);
            bench.settle();
            assert_eq!(bench.comment(), "", "{list_comes_first}");
            assert!(bench.preview.display.draft.is_none());
            assert!(!bench.preview.awaits_an_add());
        }
    }

    #[test]
    fn an_annotation_listed_before_a_mark_was_sent_does_not_finish_it() {
        let mut bench = Bench::annotating(1);
        bench.list(4, 1, marked_element(BOX), "余白");
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.state.selected = Some(4);
        bench.settle();
        assert_eq!(bench.comment(), "余白");
        assert!(bench.preview.display.draft.is_some());
    }

    #[test]
    fn an_annotation_listed_again_after_a_reconnect_does_not_finish_a_mark() {
        let mut bench = Bench::annotating(1);
        bench.list(4, 1, marked_element(BOX), "余白");
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        let view = bench.state.view.take();
        bench.state.feedback = Feedback::default();
        bench.settle();
        bench.state.view = view;
        bench.list(4, 1, marked_element(BOX), "余白");
        assert_eq!(bench.comment(), "余白");
    }

    #[test]
    fn marks_that_are_never_listed_are_remembered_for_their_picture_only() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        for _ in 0..2 * MAX_ANNOTATIONS {
            bench.add_element(150.0, 60.0);
        }
        assert_eq!(bench.preview.sent_earlier.len(), MAX_ANNOTATIONS);
        bench.name_picture(2);
        bench.receive(Some(2));
        bench.add_element(150.0, 60.0);
        assert_eq!(bench.preview.sent_earlier.len(), 0);
        assert_eq!(bench.comment(), "余白");
    }

    #[test]
    fn an_answer_that_came_before_the_next_mark_was_sent_does_not_finish_it() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(10.0, 10.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.state.selected = Some(7);
        bench.settle();
        bench.add_element(150.0, 60.0);
        bench.list(7, 1, marked_element(PAGE), "余白");
        assert_eq!(bench.comment(), "余白");
        assert!(bench.preview.display.draft.is_some());
    }

    #[test]
    fn a_mark_given_up_after_it_was_sent_does_not_finish_the_next_one() {
        let mut bench = Bench::annotating(1);
        bench.add_region("余白");
        bench.click_on(bench.preview.editor.cancel);
        bench.press(bench.at(100.0, 50.0));
        bench.release(bench.at(300.0, 90.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.list(1, 1, Mark::Region(BOX), "余白");
        assert_eq!(bench.comment(), "余白");
        bench.list(2, 1, Mark::Region(BOX), "余白");
        assert_eq!(bench.comment(), "");
    }

    #[test]
    fn a_comment_has_to_be_written_and_within_its_limit() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("  ");
        assert_eq!(adds(bench.key(Key::Enter, Modifiers::on_apple())), []);
        bench.write(&"あ".repeat(MAX_COMMENT_CHARS + 1));
        assert_eq!(adds(bench.key(Key::Enter, Modifiers::on_apple())), []);
        assert!(bench.guidance().contains("2001"));
        bench.key(Key::Backspace, Modifiers::on_apple());
        assert_eq!(adds(bench.key(Key::Enter, Modifiers::on_apple())).len(), 1);
    }

    #[test]
    fn a_mark_can_be_given_up() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("やめる");
        bench.click_on(bench.preview.editor.cancel);
        assert!(bench.preview.display.draft.is_none());
        assert_eq!(bench.comment(), "");
        assert!(bench.tree.is_hidden(bench.preview.editor.row));
    }

    #[test]
    fn another_picture_ends_a_drag_and_the_hover_and_keeps_the_comment() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("書きかけ");
        bench.state.element = Some(element(BOX));
        bench.move_to(bench.at(150.0, 60.0));
        bench.press(bench.at(150.0, 60.0));
        bench.move_to(bench.at(300.0, 200.0));
        bench.wait(0.02);
        assert!(bench.preview.marks.drag.is_some());
        bench.name_picture(2);
        bench.receive(Some(2));
        assert_eq!(bench.preview.marks, Marks::default());
        bench.release(bench.at(300.0, 200.0));
        assert!(bench.preview.display.draft.is_none());
        assert_eq!(bench.comment(), "書きかけ");
    }

    #[test]
    fn resting_on_the_picture_asks_for_the_element_and_outlines_it() {
        let mut bench = Bench::annotating(1);
        bench.move_to(bench.at(150.0, 60.0));
        bench.move_to(bench.at(160.0, 60.0));
        assert_eq!(bench.preview.marks.hover, None);
        let asked = bench.wait(0.1);
        assert_eq!(inspections(&asked), 1);
        assert_eq!(bench.preview.marks.hover, None);
        bench.answer(BOX);
        assert_eq!(bench.preview.marks.hover, Some(BOX));
        assert_eq!(bench.wait(0.1), []);
        bench.move_to(bench.at(600.0, 300.0));
        bench.wait(0.02);
        assert_eq!(bench.preview.marks.hover, None);
        bench.move_to(bench.at(160.0, 60.0));
        bench.wait(0.02);
        assert_eq!(bench.preview.marks.hover, Some(BOX));
        bench.move_to(Point::new(0.0, 699.0));
        bench.wait(0.02);
        assert_eq!(bench.preview.marks.hover, None);
    }

    #[test]
    fn an_element_of_the_last_picture_is_not_outlined_on_the_next_one() {
        let mut bench = Bench::annotating(1);
        bench.move_to(bench.at(150.0, 60.0));
        bench.wait(0.1);
        bench.answer(BOX);
        assert_eq!(bench.preview.marks.hover, Some(BOX));
        bench.name_picture(2);
        bench.receive(Some(2));
        bench.move_to(bench.at(160.0, 60.0));
        assert_eq!(inspections(&bench.wait(0.1)), 1);
        assert_eq!(bench.preview.marks.hover, None);
        bench.move_to(bench.at(170.0, 60.0));
        assert_eq!(inspections(&bench.wait(0.1)), 1);
        assert_eq!(bench.preview.marks.hover, None);
        bench.click(bench.at(180.0, 60.0));
        assert_eq!(bench.preview.marks.hover, None);
        bench.answer(PAGE);
        assert_eq!(bench.preview.marks.hover, Some(PAGE));
        bench.answer(BOX);
        assert_eq!(bench.preview.marks.hover, Some(BOX));
    }

    #[test]
    fn a_move_held_on_one_picture_asks_nothing_about_the_next_one() {
        let mut bench = Bench::annotating(1);
        bench.move_to(bench.at(150.0, 60.0));
        bench.name_picture(2);
        bench.receive(Some(2));
        assert_eq!(bench.wait(0.1), []);
        bench.answer(BOX);
        assert_eq!(bench.wait(0.1), []);
        assert_eq!(bench.preview.marks.hover, None);
        bench.move_to(bench.at(160.0, 60.0));
        assert_eq!(inspections(&bench.wait(0.1)), 1);
    }

    #[test]
    fn a_late_answer_about_the_last_picture_is_not_outlined_on_the_next_one() {
        let mut bench = Bench::annotating(1);
        bench.move_to(bench.at(150.0, 60.0));
        bench.wait(0.1);
        bench.name_picture(2);
        bench.receive(Some(2));
        bench.answer(BOX);
        bench.move_to(bench.at(160.0, 60.0));
        assert_eq!(inspections(&bench.wait(0.1)), 1);
        assert_eq!(bench.preview.marks.hover, None);
    }

    #[test]
    fn no_element_is_looked_up_or_outlined_while_the_page_is_another_picture() {
        let mut bench = Bench::annotating(1);
        bench.move_to(bench.at(150.0, 60.0));
        bench.wait(0.1);
        bench.name_picture(2);
        bench.answer(BOX);
        assert_eq!(bench.preview.marks.hover, None);
        bench.move_to(bench.at(160.0, 60.0));
        assert_eq!(inspections(&bench.wait(0.1)), 0);
        assert_eq!(inspections(&bench.click(bench.at(170.0, 60.0))), 0);
        assert_eq!(bench.preview.marks.hover, None);
    }

    #[test]
    fn no_element_is_looked_up_while_the_answer_to_an_add_is_shown() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.move_to(bench.at(300.0, 200.0));
        assert_eq!(inspections(&bench.wait(0.1)), 0);
        bench.write("を詰める");
        bench.move_to(bench.at(310.0, 200.0));
        assert_eq!(inspections(&bench.wait(0.1)), 1);
    }

    #[test]
    fn a_picture_shows_only_the_annotations_made_on_it() {
        let mut bench = Bench::annotating(2);
        bench.list(1, 1, Mark::Region(BOX), "前の画面");
        bench.list(2, 2, Mark::Region(BOX), "今の画面");
        let shown: Vec<u64> = bench
            .preview
            .marks
            .annotations
            .iter()
            .map(|annotation| annotation.id)
            .collect();
        assert_eq!(shown, [2]);
    }

    #[test]
    fn a_missing_browser_shows_where_it_was_searched_and_takes_a_path() {
        let mut bench = Bench::browsing();
        bench.view().phase = Phase::NoBrowser {
            searched: vec!["/Applications".into(), "/opt/browsers".into()],
        };
        bench.settle();
        let widgets = &bench.preview.card_widgets;
        let (browser, retry) = (widgets.browser, widgets.ways[0]);
        assert_eq!(bench.label(widgets.title), "ブラウザが見つかりません");
        assert!(bench.label(widgets.cause).contains("/opt/browsers"));
        assert!(bench.tree.is_hidden(widgets.ways[1]));
        let restart = |browser: Option<&str>| {
            Action::Request(Request::Restart {
                browser: browser.map(Into::into),
            })
        };
        assert_eq!(bench.click_on(retry), [restart(None)]);
        bench.tree.set_focus(Some(browser));
        bench.write("/opt/chrome");
        assert_eq!(bench.click_on(retry), [restart(Some("/opt/chrome"))]);
        bench.tree.set_focus(Some(browser));
        let submitted = bench.key(Key::Enter, Modifiers::on_apple());
        assert_eq!(submitted, [restart(Some("/opt/chrome"))]);
    }

    #[test]
    fn a_crash_shows_its_reason_and_offers_a_restart_and_a_reload() {
        let mut bench = Bench::browsing();
        bench.view().phase = Phase::Crashed {
            reason: "シグナル 9".into(),
        };
        bench.settle();
        let widgets = &bench.preview.card_widgets;
        let ways = widgets.ways;
        assert_eq!(bench.label(widgets.cause), "シグナル 9");
        assert!(bench.tree.is_hidden(widgets.browser));
        let restart = Action::Request(Request::Restart { browser: None });
        assert_eq!(bench.click_on(ways[0]), [restart]);
        assert_eq!(bench.click_on(ways[1]), [open_again()]);
    }

    fn open_again() -> Action {
        Action::Request(Request::Open {
            url: "http://localhost:3000/".into(),
            viewport: None,
        })
    }

    #[test]
    fn a_failed_load_shows_its_cause_and_can_be_tried_again_or_left() {
        let mut bench = Bench::browsing();
        bench.view().load = refused();
        bench.settle();
        let widgets = &bench.preview.card_widgets;
        let ways = widgets.ways;
        let cause = bench.label(widgets.cause);
        assert!(cause.contains("net::ERR_CONNECTION_REFUSED"), "{cause}");
        assert_eq!(bench.click_on(ways[0]), [open_again()]);
        let back = Action::Request(Request::History {
            step: HistoryStep::Back,
        });
        assert_eq!(bench.click_on(ways[1]), [back]);
        bench.view().can_go_back = false;
        bench.settle();
        assert!(bench.tree.is_hidden(ways[1]));
        bench.view().load = Load::Loading;
        bench.settle();
        bench.receive(None);
        assert!(bench.tree.is_hidden(bench.preview.card_widgets.panel));
    }

    #[test]
    fn a_picture_that_a_card_took_the_place_of_is_neither_shown_nor_used_again() {
        for covered in [refused(), Load::Blank] {
            let mut bench = Bench::browsing();
            let pos = bench.at(150.0, 60.0);
            let act = |bench: &mut Bench| {
                bench.focus_page();
                let mut actions = bench.click(pos);
                actions.extend(bench.write("a"));
                let delta = Point::new(0.0, 10.0);
                bench.send(Event::Wheel { pos, delta });
                actions.extend(bench.wait(0.02));
                inputs(&actions).len()
            };
            assert_eq!(act(&mut bench), 4);
            bench.preview.frame(meta(2, None), b"broken".to_vec());
            bench.view().url = "http://localhost:3000/next".into();
            bench.view().load = covered;
            assert_eq!(bench.woken(), [Action::FrameTaken(2)]);
            bench.settle();
            bench.preview.frame(meta(3, None), b"broken".to_vec());
            assert_eq!(bench.woken(), [Action::FrameTaken(3)]);
            for load in [Load::Loading, Load::Loaded] {
                bench.view().load = load;
                assert_eq!(bench.woken(), []);
                bench.settle();
                assert_eq!(bench.preview.picture(), None);
                assert_eq!(bench.preview.surface.placed(), None);
                let title = bench.preview.card_widgets.title;
                assert_eq!(bench.label(title), "ページの表示を待っています");
                assert_eq!(act(&mut bench), 0);
            }
            bench.receive(None);
            assert!(bench.preview.surface.placed().is_some());
            let events = inputs(&bench.press(pos));
            assert!(matches!(events[..], [InputEvent::Press { count: 1, .. }]));
            bench.release(pos);
            assert_eq!(act(&mut bench), 4);
        }
    }

    #[test]
    fn a_lost_connection_can_be_opened_again() {
        let mut bench = Bench::browsing();
        bench.state.view = None;
        bench.state.lost = Some("終了しました".into());
        bench.settle();
        let widgets = &bench.preview.card_widgets;
        let ways = widgets.ways;
        assert_eq!(bench.label(widgets.title), "接続が切れました");
        assert_eq!(bench.label(widgets.cause), "終了しました");
        assert_eq!(bench.click_on(ways[0]), [Action::Reconnect]);
        assert!(bench.preview.display.picture.is_none());
    }

    #[test]
    fn a_snapshot_shows_the_picture_where_the_page_is() {
        let mut bench = Bench::new(true, Arc::new(|| {}));
        bench
            .preview
            .frame(meta(1, None), encode_png(&picture()).unwrap());
        bench.settle();
        assert_eq!(bench.preview.picture(), Some(picture()));
        let mut renderer = noa_gpui_platform::Headless::software();
        let uploaded = renderer.create_image(1, 1, &[1, 2, 3, 255]);
        bench.preview.show_uploaded(&mut bench.tree, uploaded);
        bench.tree.prepare(WINDOW, &mut bench.text);
        let area = bench.tree.window_origin(bench.preview.area).unwrap();
        let (_, page) = bench
            .tree
            .get::<PageArea>(bench.preview.area)
            .unwrap()
            .uploaded
            .unwrap();
        assert_eq!(page.translate(area.x, area.y), bench.page());
    }
}
