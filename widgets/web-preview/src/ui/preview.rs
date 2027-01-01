use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, JustifyContent, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, TextChanged, TextField, TextSubmitted,
    Truncation,
};
use noa_gpui_core::{
    Cursor, DragData, Event, EventCx, Key, Message, Modifiers, PaintCx, PointerButton, Role, Style,
    UiTree, Widget, WidgetId, accesskit,
};
use noa_gpui_scene::{Border, Color, ImageId, Point, Rect, Size};
use noa_gpui_text::TextStore;
use web_preview::error::Result;
use web_preview::feedback::annotate::{Overlay, draw};
use web_preview::frame::{Decoder, Rgba, decode};
use web_preview::limits::MAX_COMMENT_CHARS;
use web_preview::model::{Annotation, CssRect, FrameMeta, Load, Phase, SessionView, Target};
use web_preview::wire::{
    Button as MouseButton, HistoryStep, InputEvent, MarkRequest, Mods, Request,
};

use super::geometry::{Outlines, PageMap};
use super::panel::{Action, Asked, Mode, Offered, Panel, Side, UiState};
use super::still::{Still, place_in_the_report};
use super::surface::Surface;
use super::toolbar::{full_width_field, has_an_address, reopen};
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::text::Text;

const PAGE_MARGIN: f32 = 6.0;
const FOCUS_RING: f32 = 2.0;
const CARET_HEIGHT: f32 = 20.0;
const DRAG_THRESHOLD: f32 = 4.0;
const BESIDE_THE_PAGE: (f64, f64) = (-1.0, -1.0);
const HOVER_INTERVAL: f64 = 0.08;
const CARD_WIDTH: f32 = 460.0;
const CARD_LINES: u32 = 8;
const HINT_HEIGHT: f32 = 22.0;

const PICTURE_CHANGED: &str =
    "画面が変わりました。コメントは残っています。今の画面でもう一度選んでください";

#[derive(Clone, Copy, Debug, PartialEq)]
struct WheelTurn {
    pos: Point,
    delta: Point,
    mods: Mods,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AreaNews {
    Told,
    Rested,
    HintChanged,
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
    if held.alt || held.control() {
        return None;
    }
    match key {
        Key::Char('z' | 'Z') if held.shift => Some("redo"),
        _ if held.shift => None,
        Key::Char('a') => Some("selectAll"),
        Key::Char('c') => Some("copy"),
        Key::Char('x') => Some("cut"),
        Key::Char('z') => Some("undo"),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
enum KeyUse {
    Page(InputEvent),
    TextFollows,
    Paste,
    LeavesPage,
    Window,
}

fn key_use(key: Key, held: Modifiers) -> KeyUse {
    if key == Key::Escape && held.shift {
        return KeyUse::LeavesPage;
    }
    let pastes = key == Key::Char('v') && !held.shift && !held.alt && !held.control();
    if pastes && held.command {
        return KeyUse::Paste;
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

struct Turned {
    newest: usize,
    css: (f64, f64),
    event: InputEvent,
}

fn wheel_over_the_page(map: PageMap, turns: &[WheelTurn], held: &[MouseButton]) -> Vec<Turned> {
    let on_the_page = |(_, turn): &(usize, &WheelTurn)| map.to_css(turn.pos).is_some();
    let turns: Vec<(usize, &WheelTurn)> = turns.iter().enumerate().filter(on_the_page).collect();
    let scrolled = |delta: f32| -f64::from(delta) * map.css_per_point();
    let under_the_same_modifiers = turns.chunk_by(|(_, turn), (_, next)| turn.mods == next.mods);
    let summed = under_the_same_modifiers.filter_map(|turns| {
        let (newest, WheelTurn { pos, mods, .. }) = *turns.last()?;
        let css = map.to_css(*pos)?;
        let event = InputEvent::Wheel {
            x: css.0,
            y: css.1,
            dx: scrolled(turns.iter().map(|(_, turn)| turn.delta.x).sum()),
            dy: scrolled(turns.iter().map(|(_, turn)| turn.delta.y).sum()),
            held: held.to_vec(),
            mods: *mods,
        };
        Some(Turned { newest, css, event })
    });
    summed.collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Period {
    Input(u64),
    Marks(u64),
    #[default]
    Nothing,
}

#[derive(Clone, Debug, PartialEq)]
struct Marking {
    frame: u64,
    from: Point,
    from_css: (f64, f64),
    region: Option<CssRect>,
}

impl Marking {
    fn follow(&mut self, pos: Point, map: PageMap) {
        let moved = (pos.x - self.from.x).hypot(pos.y - self.from.y);
        if self.region.is_some() || moved > DRAG_THRESHOLD {
            self.region = Some(map.region(self.from_css, map.to_css_clamped(pos)));
        }
    }
}

enum Right {
    Page { count: u32 },
    Mark(Marking),
    Nothing,
}

struct Down {
    button: MouseButton,
    right: Right,
}

#[derive(Clone, Copy)]
struct Seen {
    at: Point,
    now: f64,
    multi_click: (f64, f32),
    mods: Mods,
}

struct PagePress {
    button: MouseButton,
    seen: Seen,
    count: u32,
}

impl PagePress {
    fn is_continued_by(&self, button: MouseButton, seen: &Seen) -> bool {
        let (longest_pause, distance) = seen.multi_click;
        self.button == button
            && seen.now - self.seen.now <= longest_pause
            && (seen.at.x - self.seen.at.x).abs() <= distance
            && (seen.at.y - self.seen.at.y).abs() <= distance
    }
}

struct PressUnderWay {
    button: MouseButton,
    seen: Seen,
    before: Option<PagePress>,
}

#[derive(Clone, Debug, PartialEq)]
enum Told {
    Page { live: u64, event: InputEvent },
    Dragged,
    Picked(Marking),
    Over(Option<(f64, f64)>),
}

#[derive(Clone, Copy)]
struct Question {
    about: (f64, f64),
    newest_before: Option<u64>,
    number: Option<u64>,
    outline: Option<CssRect>,
}

impl Question {
    fn follow(&mut self, state: &UiState, is_about_this_page: bool) {
        let newest = state.inspected.number();
        if newest != self.newest_before {
            self.number = self.number.or(newest);
        }
        if let (Asked::Done(answered), Some(element)) = (state.inspected, &state.element)
            && self.number == Some(answered)
            && is_about_this_page
        {
            self.outline = Some(element.rect);
        }
    }

    fn stands(&self, inspected: Asked) -> bool {
        let is_open = self
            .number
            .is_none_or(|number| inspected == Asked::Open(number));
        is_open || self.outline.is_some()
    }

    fn gave_way_to_another(&self, inspected: Asked) -> bool {
        !self.stands(inspected) && self.number != inspected.number()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Whereabouts {
    #[default]
    NotToldInThisPeriod,
    OverTheArea(Point),
    Elsewhere,
}

impl Whereabouts {
    fn over_the_area(at: Option<Point>) -> Self {
        at.map_or(Whereabouts::Elsewhere, Whereabouts::OverTheArea)
    }
}

#[derive(Clone, Copy)]
struct Moved {
    at: Point,
    mods: Mods,
    turns_before: usize,
}

#[derive(Default)]
struct Pointer {
    period: Period,
    map: Option<PageMap>,
    is_covered: bool,
    down: Vec<Down>,
    has_just_released: bool,
    under_way: Option<PressUnderWay>,
    last_press: Option<PagePress>,
    last_css: (f64, f64),
    caret: Point,
    moved: Option<Moved>,
    wheeled: Vec<WheelTurn>,
    whereabouts: Whereabouts,
    is_over_another_point: bool,
    question: Option<Question>,
    hover_is_due: bool,
    is_hidden: bool,
    composition: String,
    has_ended_a_composition: bool,
    is_over_the_page: bool,
    told: Vec<Told>,
}

impl Pointer {
    fn begin(&mut self, period: Period) {
        let mut down = std::mem::take(&mut self.down);
        for held in &mut down {
            held.right = Right::Nothing;
        }
        *self = Self {
            period,
            map: self.map,
            is_covered: self.is_covered,
            is_hidden: self.is_hidden,
            down,
            told: std::mem::take(&mut self.told),
            ..Self::default()
        };
    }

    fn place(&mut self, map: Option<PageMap>) {
        let hovered_before = self.hovered();
        self.map = map;
        if map.is_none() {
            self.forget_what_waits();
        }
        self.compare_with(hovered_before);
    }

    fn cover(&mut self, is_covered: bool) {
        let hovered_before = self.hovered();
        self.is_covered = is_covered;
        self.compare_with(hovered_before);
    }

    fn found(&mut self, over_the_area: Option<Point>) {
        let hovered_before = self.hovered();
        if self.has_heard_of_the_pointer() && self.down.is_empty() {
            self.whereabouts = Whereabouts::over_the_area(over_the_area);
        }
        self.compare_with(hovered_before);
    }

    fn compare_with(&mut self, hovered_before: Option<(f64, f64)>) {
        let hovered = self.hovered();
        self.is_over_another_point |= hovered.is_some() && hovered != hovered_before;
    }

    fn has_heard_of_the_pointer(&self) -> bool {
        self.whereabouts != Whereabouts::NotToldInThisPeriod
    }

    fn hear_of_the_pointer(&mut self) {
        if !self.has_heard_of_the_pointer() && matches!(self.period, Period::Marks(_)) {
            self.whereabouts = Whereabouts::Elsewhere;
        }
    }

    fn pressed(&mut self, button: MouseButton, seen: Seen) -> Vec<Told> {
        self.hear_of_the_pointer();
        let mut told = self.flush();
        told.extend(self.end_the_composition());
        match self.let_go_of(button) {
            Some(Right::Page { count }) => told.extend(self.release(button, count, seen.mods)),
            Some(Right::Mark(_)) => told.push(Told::Dragged),
            Some(Right::Nothing) | None => {}
        }
        if self.hovered().is_some() {
            told.push(Told::Over(None));
        }
        self.down.push(Down {
            button,
            right: Right::Nothing,
        });
        self.has_just_released = false;
        self.under_way = Some(PressUnderWay {
            button,
            seen,
            before: self.last_press.take(),
        });
        told
    }

    fn given(&mut self) -> Vec<Told> {
        let Some(PressUnderWay {
            button,
            seen,
            before,
        }) = self.under_way.take()
        else {
            return Vec::new();
        };
        let Some(css) = self.map.and_then(|map| map.to_css(seen.at)) else {
            return Vec::new();
        };
        let (right, told) = match self.period {
            Period::Input(live) => {
                let count = before
                    .filter(|before| before.is_continued_by(button, &seen))
                    .map_or(1, |before| before.count + 1);
                self.last_press = Some(PagePress {
                    button,
                    seen,
                    count,
                });
                self.last_css = css;
                let event = InputEvent::Press {
                    x: css.0,
                    y: css.1,
                    button,
                    count,
                    held: self.held(),
                    mods: seen.mods,
                };
                (Right::Page { count }, Told::Page { live, event })
            }
            Period::Marks(frame) if button == MouseButton::Left => {
                let marking = Marking {
                    frame,
                    from: seen.at,
                    from_css: css,
                    region: None,
                };
                (Right::Mark(marking), Told::Dragged)
            }
            Period::Marks(_) | Period::Nothing => return Vec::new(),
        };
        if let Some(down) = self.down.iter_mut().find(|down| down.button == button) {
            down.right = right;
        }
        vec![told]
    }

    fn released(&mut self, button: MouseButton, seen: Seen) -> Vec<Told> {
        self.hear_of_the_pointer();
        let mut told = self.flush();
        self.has_just_released = true;
        match self.let_go_of(button) {
            Some(Right::Page { count }) => {
                if let Some(map) = self.map {
                    self.last_css = map.to_css_clamped(seen.at);
                }
                told.extend(self.release(button, count, seen.mods));
            }
            Some(Right::Mark(mut marking)) => {
                if let Some(map) = self.map {
                    marking.follow(seen.at, map);
                }
                told.push(Told::Picked(marking));
            }
            Some(Right::Nothing) | None => {}
        }
        if matches!(self.period, Period::Marks(_)) && self.down.is_empty() {
            self.whereabouts = Whereabouts::OverTheArea(seen.at);
            told.push(Told::Over(self.hovered()));
        }
        told
    }

    fn move_to(&mut self, at: Point, mods: Mods) -> bool {
        let waits = self.period != Period::Nothing;
        if waits {
            self.hear_of_the_pointer();
            self.moved = Some(Moved {
                at,
                mods,
                turns_before: self.wheeled.len(),
            });
        }
        waits
    }

    fn capture_lost(&mut self) -> (Vec<Told>, bool) {
        if std::mem::take(&mut self.has_just_released) {
            let is_in_use = |down: &Down| !matches!(down.right, Right::Nothing);
            return (Vec::new(), self.down.iter().any(is_in_use));
        }
        let mut told = self.flush();
        for at in 0..self.down.len() {
            let button = self.down[at].button;
            match std::mem::replace(&mut self.down[at].right, Right::Nothing) {
                Right::Page { count } => {
                    told.extend(self.release(button, count, Mods::default()));
                }
                Right::Mark(_) => told.push(Told::Dragged),
                Right::Nothing => {}
            }
        }
        (told, false)
    }

    fn rest(&mut self) -> Vec<Told> {
        self.has_just_released = false;
        let mut told = std::mem::take(&mut self.told);
        told.extend(self.capture_lost().0);
        told.extend(self.end_the_composition());
        self.begin(Period::Nothing);
        told
    }

    fn wheel(&mut self, turn: WheelTurn) -> bool {
        let waits = matches!(self.period, Period::Input(_));
        if waits {
            self.wheeled.push(turn);
        }
        waits
    }

    fn flush(&mut self) -> Vec<Told> {
        let moved = self.moved.take();
        let wheeled = std::mem::take(&mut self.wheeled);
        let held = self.held();
        let mut before = self
            .map
            .map_or_else(Vec::new, |map| wheel_over_the_page(map, &wheeled, &held));
        let turns_before = moved.map_or(0, |moved| moved.turns_before);
        let after = before.split_off(before.partition_point(|turned| turned.newest < turns_before));
        let mut told = self.turn(before);
        told.extend(moved.and_then(|Moved { at, mods, .. }| self.go(at, mods)));
        told.extend(self.turn(after));
        told
    }

    fn turn(&mut self, turned: Vec<Turned>) -> Vec<Told> {
        if let Some(newest) = turned.last() {
            self.last_css = newest.css;
        }
        let events = turned.into_iter().map(|turned| turned.event);
        events
            .filter_map(|event| self.for_the_page(event))
            .collect()
    }

    fn forget_what_waits(&mut self) {
        self.moved = None;
        self.wheeled.clear();
    }

    fn left(&mut self) -> Vec<Told> {
        if self.is_hidden {
            self.forget_what_waits();
        }
        let mut told = self.flush();
        told.extend(self.leave_the_page(Mods::default()));
        if matches!(self.whereabouts, Whereabouts::OverTheArea(_)) {
            self.whereabouts = Whereabouts::Elsewhere;
            told.push(Told::Over(None));
        }
        told
    }

    fn leave_the_page(&mut self, mods: Mods) -> Option<Told> {
        if !self.is_over_the_page || !self.held().is_empty() {
            return None;
        }
        let (x, y) = BESIDE_THE_PAGE;
        let held = Vec::new();
        let told = self.for_the_page(InputEvent::Move { x, y, held, mods })?;
        self.is_over_the_page = false;
        Some(told)
    }

    fn end_the_composition(&mut self) -> Option<Told> {
        let text = std::mem::take(&mut self.composition);
        if text.is_empty() {
            return None;
        }
        self.has_ended_a_composition = true;
        self.for_the_page(InputEvent::Insert { text })
    }

    fn for_the_page(&self, event: InputEvent) -> Option<Told> {
        match self.period {
            Period::Input(live) => Some(Told::Page { live, event }),
            Period::Marks(_) | Period::Nothing => None,
        }
    }

    fn compose(&mut self, text: &str) {
        if matches!(self.period, Period::Input(_)) {
            text.clone_into(&mut self.composition);
        }
    }

    fn dropped(&mut self, at: Point, files: &[PathBuf]) -> Vec<Told> {
        let mut told = self.flush();
        if let Some((x, y)) = self.map.and_then(|map| map.to_css(at)) {
            told.extend(self.for_the_page(InputEvent::Drop {
                x,
                y,
                files: files.to_vec(),
            }));
        }
        told
    }

    fn starts_to_hover(&mut self) -> bool {
        matches!(self.period, Period::Marks(_)) && !std::mem::replace(&mut self.hover_is_due, true)
    }

    fn hovers_at(&self, at: Point) -> Option<(f64, f64)> {
        self.map?.to_css(at).filter(|_| self.down.is_empty())
    }

    fn rests(&mut self) -> Option<(f64, f64)> {
        self.hover_is_due = false;
        self.hovered()
    }

    fn hovered(&self) -> Option<(f64, f64)> {
        match self.whereabouts {
            Whereabouts::OverTheArea(at) if !self.is_covered => self.hovers_at(at),
            _ => None,
        }
    }

    fn question_about(&self, point: (f64, f64)) -> Option<Question> {
        self.question.filter(|question| question.about == point)
    }

    fn marking(&self) -> Option<&Marking> {
        self.down.iter().find_map(|down| match &down.right {
            Right::Mark(marking) => Some(marking),
            Right::Page { .. } | Right::Nothing => None,
        })
    }

    fn held(&self) -> Vec<MouseButton> {
        let is_of_the_page = |down: &&Down| matches!(down.right, Right::Page { .. });
        let held = self.down.iter().filter(is_of_the_page);
        held.map(|down| down.button).collect()
    }

    fn go(&mut self, at: Point, mods: Mods) -> Option<Told> {
        let map = self.map?;
        match self.period {
            Period::Input(_) => {
                let held = self.held();
                let (x, y) = if !held.is_empty() {
                    map.to_css_clamped(at)
                } else if let Some(css) = self.hovers_at(at) {
                    css
                } else if map.to_css(at).is_none() {
                    return self.leave_the_page(mods);
                } else {
                    return None;
                };
                self.is_over_the_page = true;
                self.last_css = (x, y);
                self.for_the_page(InputEvent::Move { x, y, held, mods })
            }
            Period::Marks(_) => {
                let was = self.whereabouts;
                let hovers_at = Some(at).filter(|_| self.down.is_empty());
                self.whereabouts = Whereabouts::over_the_area(hovers_at);
                let marking = self.down.iter_mut().find_map(|down| match &mut down.right {
                    Right::Mark(marking) => Some(marking),
                    Right::Page { .. } | Right::Nothing => None,
                });
                if let Some(marking) = marking {
                    marking.follow(at, map);
                    return Some(Told::Dragged);
                }
                let hovers = |whereabouts| matches!(whereabouts, Whereabouts::OverTheArea(_));
                (hovers(was) || hovers(self.whereabouts)).then_some(Told::Over(self.hovered()))
            }
            Period::Nothing => None,
        }
    }

    fn let_go_of(&mut self, button: MouseButton) -> Option<Right> {
        let at = self.down.iter().position(|down| down.button == button)?;
        Some(self.down.remove(at).right)
    }

    fn release(&self, button: MouseButton, count: u32, mods: Mods) -> Option<Told> {
        let (x, y) = self.last_css;
        self.for_the_page(InputEvent::Release {
            x,
            y,
            button,
            count,
            held: self.held(),
            mods,
        })
    }
}

#[derive(Default)]
struct PageArea {
    annotating: bool,
    uploaded: Option<(ImageId, Rect)>,
    pointer: Rc<RefCell<Pointer>>,
    cursor_asked_at: Cell<Option<Point>>,
}

fn tell(cx: &mut EventCx, pointer: &mut Pointer, told: impl IntoIterator<Item = Told>) {
    let told_before = pointer.told.len();
    pointer.told.extend(told);
    if pointer.told.len() > told_before {
        cx.emit(AreaNews::Told);
    }
}

impl PageArea {
    fn key(&self, cx: &mut EventCx, key: Key, held: Modifiers) {
        let mut pointer = self.pointer.borrow_mut();
        match key_use(key, held) {
            KeyUse::Window => return,
            KeyUse::TextFollows => {}
            KeyUse::LeavesPage => cx.emit(AreaNews::FocusLeaves),
            KeyUse::Page(event) => match pointer.for_the_page(event) {
                Some(told) => tell(cx, &mut pointer, [told]),
                None => return,
            },
            KeyUse::Paste => {
                let text = cx.clipboard().read_text().filter(|text| !text.is_empty());
                let told = text.and_then(|text| pointer.for_the_page(InputEvent::Insert { text }));
                tell(cx, &mut pointer, told);
            }
        }
        cx.set_handled();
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
            Event::PointerMove { pos } => {
                let mut pointer = self.pointer.borrow_mut();
                if pointer.move_to(*pos, mods(cx.modifiers())) {
                    cx.request_animation_frame();
                    if pointer.starts_to_hover() {
                        cx.request_timer(HOVER_INTERVAL);
                    }
                }
                cx.set_handled();
            }
            Event::PointerDown { pos, .. } => {
                let mut pointer = self.pointer.borrow_mut();
                let given = pointer.given();
                if matches!(given[..], [Told::Page { .. }]) {
                    pointer.caret = cx.local(*pos);
                }
                tell(cx, &mut pointer, given);
                cx.capture_pointer();
                cx.set_handled();
            }
            Event::PointerUp { .. } => cx.set_handled(),
            Event::CaptureLost => {
                let mut pointer = self.pointer.borrow_mut();
                let (told, captures_again) = pointer.capture_lost();
                tell(cx, &mut pointer, told);
                if captures_again {
                    cx.capture_pointer();
                }
            }
            Event::HoverChanged(false) => {
                let mut pointer = self.pointer.borrow_mut();
                let told = pointer.left();
                tell(cx, &mut pointer, told);
            }
            Event::Wheel { pos, delta, .. } => {
                let turn = WheelTurn {
                    pos: *pos,
                    delta: *delta,
                    mods: mods(cx.modifiers()),
                };
                if self.pointer.borrow_mut().wheel(turn) {
                    cx.request_animation_frame();
                }
                cx.set_handled();
            }
            Event::AnimationFrame { .. } => {
                let mut pointer = self.pointer.borrow_mut();
                let told = pointer.flush();
                tell(cx, &mut pointer, told);
            }
            Event::Timer { .. } => {
                let mut pointer = self.pointer.borrow_mut();
                let told = pointer.flush();
                tell(cx, &mut pointer, told);
                cx.emit(AreaNews::Rested);
            }
            Event::DragOver {
                data: DragData::Files(_),
                ..
            } if !self.annotating => cx.accept_drop(),
            Event::Drop {
                pos,
                data: DragData::Files(files),
            } => {
                let mut pointer = self.pointer.borrow_mut();
                let told = pointer.dropped(*pos, files);
                tell(cx, &mut pointer, told);
                cx.set_handled();
            }
            Event::KeyDown { key, modifiers } if !self.annotating => self.key(cx, *key, *modifiers),
            Event::Text(text) if !self.annotating => {
                let mut pointer = self.pointer.borrow_mut();
                pointer.compose("");
                let told = pointer.for_the_page(typed(text, cx.modifiers()));
                tell(cx, &mut pointer, told);
                cx.emit(AreaNews::HintChanged);
                cx.set_handled();
            }
            Event::Composition { text, .. } if !self.annotating => {
                self.pointer.borrow_mut().compose(text);
                cx.emit(AreaNews::HintChanged);
                cx.set_handled();
            }
            Event::FocusChanged(focused) => {
                if !focused {
                    let mut pointer = self.pointer.borrow_mut();
                    let told = pointer.end_the_composition();
                    tell(cx, &mut pointer, told);
                }
                cx.emit(AreaNews::HintChanged);
            }
            _ => {}
        }
    }

    fn focusable(&self) -> bool {
        true
    }

    fn cursor(&self, local: Point, _size: Size) -> Option<Cursor> {
        self.cursor_asked_at.set(Some(local));
        self.annotating.then_some(Cursor::Crosshair)
    }

    fn text_input_area(&self) -> Option<Rect> {
        let pointer = self.pointer.borrow();
        let Point { x, y } = pointer.caret;
        matches!(pointer.period, Period::Input(_)).then(|| Rect::new(x, y, 1.0, CARET_HEIGHT))
    }

    fn accessibility_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::WebView)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    Live,
    Frozen(u64),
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
        let Some(view) = state.view.as_ref().filter(has_a_page) else {
            return Page::Gone;
        };
        let frozen = view.frozen.as_ref();
        frozen.map_or(Page::Live, |frozen| Page::Frozen(frozen.id))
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
    fn is_the_same_as(&self, next: &Picture) -> bool {
        self.shows == next.shows && (self.shows != Shows::Live || self.meta.live == next.meta.live)
    }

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
    fn drawn_on(&self, image: &Rgba, meta: &FrameMeta) -> Option<Rgba> {
        if *self == Marks::default() {
            return None;
        }
        let mut image = image.clone();
        let css = (meta.css_width, meta.css_height);
        let outlines = Outlines::on_a_picture(css, (image.width, image.height));
        let listed = Overlay {
            annotations: &self.annotations,
            hover: None,
            drag: None,
        };
        let in_front = Overlay {
            annotations: &[],
            hover: self.hover.map(|rect| outlines.with_a_line_in_sight(rect)),
            drag: self.drag,
        };
        for overlay in [listed, in_front] {
            draw(&mut image, meta.css_width, &overlay);
        }
        Some(image)
    }
}

struct Draft {
    frame: u64,
    mark: MarkRequest,
}

impl Draft {
    fn point(&self) -> Option<(f64, f64)> {
        match self.mark {
            MarkRequest::Element(Target::Point { x, y }) => Some((x, y)),
            _ => None,
        }
    }

    fn region(&self) -> Option<CssRect> {
        match self.mark {
            MarkRequest::Region(rect) => Some(rect),
            MarkRequest::Element(_) => None,
        }
    }
}

#[derive(Default)]
struct Outline {
    element: Option<CssRect>,
    region: Option<CssRect>,
}

#[derive(Default)]
struct Display {
    page: Page,
    live: u64,
    takes_the_focus: bool,
    annotating: bool,
    is_behind_a_still: bool,
    undecoded: Option<Undecoded>,
    picture: Option<Picture>,
    pointer: Rc<RefCell<Pointer>>,
    draft: Option<Draft>,
}

impl Display {
    fn look(&mut self, state: &UiState) {
        let page = Page::of(state);
        let is_another_page = std::mem::replace(&mut self.page, page) != page;
        let annotating = state.mode == Mode::Annotate;
        let has_switched = std::mem::replace(&mut self.annotating, annotating) != annotating;
        self.is_behind_a_still = state.still.is_some();
        self.live = state.view.as_ref().map_or(0, |view| view.live);
        let is_gone = self.page == Page::Gone && self.drop_the_picture();
        self.decide(is_another_page || has_switched || is_gone);
    }

    fn drop_the_picture(&mut self) -> bool {
        let had_a_picture = self.picture.take().is_some();
        if had_a_picture {
            self.leave();
        }
        had_a_picture
    }

    fn next_frame_is_of_a_new_connection(&self) -> bool {
        self.undecoded.is_some()
    }

    fn arrive(&mut self, meta: &FrameMeta) {
        let has_ended = self.next_frame_is_of_a_new_connection() && self.end_live();
        self.undecoded = Some(Undecoded {
            seq: meta.seq,
            shows: Shows::of(meta),
        });
        self.decide(has_ended);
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
        let last = self.picture.as_ref();
        let is_another_kind = last.is_none_or(|last| last.shows != shows);
        let is_another_scale = last.is_some_and(|last| !last.has_the_scale_of(&next));
        let is_another_picture = last.is_none_or(|last| !last.is_the_same_as(&next));
        if is_another_picture {
            self.leave();
        }
        if is_another_scale {
            self.pointer.borrow_mut().map = None;
        }
        self.picture = Some(next);
        self.decide(is_another_kind || is_another_scale);
    }

    fn end_live(&mut self) -> bool {
        if let Some(frame) = &mut self.undecoded {
            frame.shows = frame.shows.once_ended();
        }
        let live = self.picture.as_mut().filter(|p| p.shows == Shows::Live);
        let Some(picture) = live else {
            return false;
        };
        picture.shows = Shows::PastLive;
        self.leave();
        true
    }

    fn decide(&mut self, has_ended: bool) {
        let shown = self.picture.as_ref();
        let shows = shown.map(|picture| (picture.shows, picture.meta.live));
        let period = match (shows, self.page) {
            _ if self.is_behind_a_still => Period::Nothing,
            (Some((Shows::Live, live)), Page::Live) if !self.annotating && live == self.live => {
                Period::Input(live)
            }
            (Some((Shows::Frozen(shown), _)), Page::Frozen(id))
                if self.annotating && shown == id =>
            {
                Period::Marks(id)
            }
            _ => Period::Nothing,
        };
        let mut pointer = self.pointer.borrow_mut();
        if has_ended || pointer.period != period {
            pointer.begin(period);
        }
        self.takes_the_focus |= has_ended;
    }

    fn leave(&mut self) {
        self.draft = None;
        self.pointer.borrow_mut().map = None;
    }

    fn period(&self) -> Period {
        self.pointer.borrow().period
    }

    fn region_under_way(&self) -> Option<CssRect> {
        self.pointer.borrow().marking()?.region
    }

    fn draft_on_show(&self) -> Option<&Draft> {
        let draft = self.draft.as_ref();
        draft.filter(|_| self.region_under_way().is_none())
    }

    fn outline(&self) -> Outline {
        if !self.annotating || self.frozen_frame().is_none() {
            return Outline::default();
        }
        if let Some(region) = self.region_under_way() {
            return Outline {
                region: Some(region),
                element: None,
            };
        }
        let pointer = self.pointer.borrow();
        let point = match &self.draft {
            Some(draft) => draft.point(),
            None => pointer.hovered(),
        };
        Outline {
            element: point.and_then(|point| pointer.question_about(point)?.outline),
            region: self.draft.as_ref().and_then(Draft::region),
        }
    }

    fn frozen_frame(&self) -> Option<u64> {
        match self.picture.as_ref()?.shows {
            Shows::Frozen(id) => Some(id),
            Shows::Live | Shows::PastLive => None,
        }
    }
}

#[derive(Default)]
struct Submitted {
    replaced: bool,
    rewritten: bool,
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

#[derive(Clone, PartialEq)]
struct Way {
    on: WayOn,
    target: Option<u64>,
    browser_as_written: Option<String>,
    action: Action,
}

fn restart(browser: Option<&str>, target: u64) -> Action {
    let browser = browser.map(Into::into);
    Action::Request(Request::Restart { browser }.at(target))
}

impl Way {
    fn offered(on: WayOn, browser: Option<&str>, state: &UiState) -> Option<Self> {
        let view = state.view.as_ref();
        let step = HistoryStep::Back;
        let action = match on {
            WayOn::Search => restart(browser, view?.target),
            WayOn::Restart => restart(None, view?.target),
            WayOn::Reopen => Action::Request(reopen(view?)?),
            WayOn::Back => Action::Request(Request::History { step }),
            WayOn::Reconnect => Action::Reconnect,
        };
        Some(Self {
            on,
            target: view.map(|view| view.target),
            browser_as_written: browser.filter(|_| on == WayOn::Search).map(Into::into),
            action,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Card {
    title: Cow<'static, str>,
    cause: String,
    ways: [Option<(&'static str, WayOn)>; 2],
}

impl Card {
    fn waiting(title: impl Into<Cow<'static, str>>) -> Self {
        Self::stopped(title, "", [None, None])
    }

    fn stopped(
        title: impl Into<Cow<'static, str>>,
        cause: impl Into<String>,
        ways: [Option<(&'static str, WayOn)>; 2],
    ) -> Self {
        Self {
            title: title.into(),
            cause: cause.into(),
            ways,
        }
    }

    fn of(state: &UiState, has_picture: bool) -> Option<Card> {
        if let Some(told) = state.told_of_the_files_under_way() {
            let cause = format!("{told}。送り終わるまで、ページは操作できません。");
            return Some(Card::stopped("ファイルを送っています", cause, [None, None]));
        }
        if let Some(reason) = &state.lost {
            let ways = [Some(("再接続", WayOn::Reconnect)), None];
            let title = match &state.far_host {
                Some(host) => format!("{host} との接続が切れました").into(),
                None => Cow::from("接続が切れました"),
            };
            return Some(Card::stopped(title, reason, ways));
        }
        let Some(view) = &state.view else {
            return Some(Card::waiting(match &state.far_host {
                Some(host) => format!("{host} に接続しています").into(),
                None => Cow::from("接続しています"),
            }));
        };
        let has_address = has_an_address(view);
        match (&view.phase, &view.load) {
            (Phase::Starting, _) => Some(Card::waiting("ブラウザを起動しています")),
            (Phase::NoBrowser { searched }, _) => Some(Card::stopped(
                "ブラウザが見つかりません",
                format!(
                    "Chrome、Chromium、Edge、Brave のどれかが必要です。\n探した場所: {}{}",
                    searched.join("、"),
                    match &state.far_host {
                        None => String::new(),
                        Some(host) if host.noa.is_none() =>
                            format!("\n{host} のブラウザの場所は、ここではまだ指定できません。"),
                        Some(host) => format!("\n場所は {host} のパスで入力します。"),
                    }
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
            (Phase::Ready, _) if !state.can_show_pages => {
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
    end_the_sending: WidgetId,
}

impl CardWidgets {
    fn entered_browser<'a>(&self, tree: &'a UiTree) -> Option<&'a str> {
        let entered = tree.get::<TextField>(self.browser)?.text().trim();
        (!entered.is_empty()).then_some(entered)
    }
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
    scale: WidgetId,
    editor: Editor,
    card_widgets: CardWidgets,
    card: Option<Card>,
    ways_offered: [Offered<Way>; 2],
    surface: Surface,
    still: Still,
    surface_of_stills: Surface,
    still_on_show: Option<(u64, Marks)>,
    wake: Arc<dyn Fn() + Send + Sync>,
    decoder: Option<Decoder>,
    is_demo: bool,
    trouble: Option<String>,
    display: Display,
    marks: Marks,
    submitted: Option<Submitted>,
    mods: Mods,
    focused_before_the_rest: Option<u64>,
}

fn input(live: u64, event: InputEvent) -> Action {
    Action::Request(Request::Input { live, event })
}

fn page_area(tree: &UiTree, within: WidgetId) -> Option<&PageArea> {
    let mut children = tree.children(within).iter();
    tree.get::<PageArea>(within)
        .or_else(|| children.find_map(|&child| page_area(tree, child)))
}

pub(super) fn take_the_input_that_waits(message: &Message, tree: &UiTree) -> Vec<Action> {
    let is_of_the_area_itself = message.downcast_ref::<AreaNews>().is_some();
    if is_of_the_area_itself {
        return Vec::new();
    }
    let Some(area) = tree.root().and_then(|root| page_area(tree, root)) else {
        return Vec::new();
    };
    for_the_page(area.pointer.borrow_mut().flush())
}

fn for_the_page(told: Vec<Told>) -> Vec<Action> {
    let inputs = told.into_iter().filter_map(|told| match told {
        Told::Page { live, event } => Some(input(live, event)),
        Told::Dragged | Told::Picked(_) | Told::Over(_) => None,
    });
    inputs.collect()
}

pub(super) fn is_something_in_front_of(page: Rect, tree: &UiTree) -> bool {
    tree.overlays()
        .filter_map(|overlay| tree.window_rect(overlay))
        .any(|overlay| overlay.intersects(&page))
}

fn say(tree: &mut UiTree, label: WidgetId, text: &str) {
    tree.update::<Label, _>(label, |label, cx| label.set_text(cx, text));
}

impl Preview {
    pub fn picture(&self) -> Option<Rgba> {
        if self.still.is_wanted() {
            let still = self.still.loaded()?;
            let marked = self.marks.drawn_on(&still.image, &still.meta);
            return Some(marked.unwrap_or_else(|| still.image.clone()));
        }
        let picture = self.display.picture.as_ref()?;
        let image = picture.image.as_ref()?;
        let marked = self.marks.drawn_on(image, &picture.meta);
        Some(marked.unwrap_or_else(|| image.clone()))
    }

    pub fn show_uploaded(&mut self, tree: &mut UiTree, picture: ImageId) {
        let map = self.map_of_the_still(tree);
        let map = map.or(self.display.pointer.borrow().map);
        let (Some(map), Some(origin)) = (map, tree.window_origin(self.area)) else {
            return;
        };
        let page = map.rect().translate(-origin.x, -origin.y);
        tree.update::<PageArea, _>(self.area, |area, cx| {
            area.uploaded = Some((picture, page));
            cx.request_paint();
        });
    }

    pub fn pointer_in_the_window(&self) -> Option<Point> {
        self.surface.pointer_in_the_window()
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

    pub(super) fn drop_the_frame_of_a_page_that_is_gone(
        &mut self,
        state: &UiState,
    ) -> Option<Action> {
        self.display.look(state);
        if self.display.page != Page::Gone {
            return None;
        }
        self.drop_undecoded(state)
    }

    pub(super) fn leave_the_tab(&mut self) -> Option<Action> {
        self.display.drop_the_picture();
        self.trouble = None;
        let composed = std::mem::take(&mut self.display.pointer.borrow_mut().composition);
        if !composed.is_empty() {
            self.end_the_session_of_the_input_method();
        }
        let undecoded = self.display.undecoded.take()?;
        self.forget_what_is_being_decoded();
        Some(Action::FrameTaken(undecoded.seq))
    }

    pub(super) fn rest(&mut self, tree: &UiTree) -> Vec<Action> {
        let has_the_focus = tree.focused() == Some(self.area);
        self.focused_before_the_rest = has_the_focus.then_some(self.display.live);
        let composes = !self.display.pointer.borrow().composition.is_empty();
        let told = self.display.pointer.borrow_mut().rest();
        if composes {
            self.end_the_session_of_the_input_method();
        }
        for_the_page(told)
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

    fn marks_the_page_as_it_is_frozen(&self, state: &UiState) -> bool {
        let frozen = state.view.as_ref().and_then(|view| view.frozen.as_ref());
        frozen.is_some_and(|frozen| self.display.period() == Period::Marks(frozen.id))
    }

    fn follow_the_question(&self, state: &UiState) {
        let is_about_this_page = self.marks_the_page_as_it_is_frozen(state);
        if let Some(question) = &mut self.display.pointer.borrow_mut().question {
            question.follow(state, is_about_this_page);
        }
    }

    fn update_marks(&mut self, state: &UiState) {
        self.follow_the_question(state);
        let still = state.still.map(|(_, side)| side);
        if still == Some(Side::After) {
            self.marks = Marks {
                hover: place_in_the_report(state),
                ..Marks::default()
            };
            return;
        }
        if still.is_some() {
            (self.marks.hover, self.marks.drag) = (None, None);
        }
        let shown = match still {
            Some(_) => state.frame_of(Side::Before).map(|frame| frame.id),
            None => self.display.frozen_frame(),
        };
        self.marks.annotations = state
            .feedback
            .annotations
            .iter()
            .filter(|annotation| shown == Some(annotation.frame))
            .cloned()
            .collect();
        self.update_the_outline();
    }

    fn update_the_outline(&mut self) {
        if self.still.is_wanted() {
            return;
        }
        let Outline { element, region } = self.display.outline();
        (self.marks.hover, self.marks.drag) = (element, region);
    }

    fn show(&mut self, state: &UiState) {
        self.update_marks(state);
        self.draw_the_marks();
    }

    fn draw_the_still(&mut self) {
        let Some(still) = self.still.loaded() else {
            return;
        };
        if self.still_on_show.as_ref() == Some(&(still.meta.seq, self.marks.clone())) {
            return;
        }
        let marked = self.marks.drawn_on(&still.image, &still.meta);
        let now = (still.meta.seq, self.marks.clone());
        let image = marked.as_ref().unwrap_or(&still.image);
        match self.surface_of_stills.show(image) {
            Ok(()) => self.still_on_show = Some(now),
            Err(error) if !self.is_demo => self.still.fail(error.message),
            Err(_) => {}
        }
    }

    fn draw_the_marks(&mut self) {
        if self.still.is_wanted() {
            return self.draw_the_still();
        }
        let Some(picture) = &mut self.display.picture else {
            return;
        };
        let Some(image) = &picture.image else {
            return;
        };
        if picture.shown.as_ref() == Some(&self.marks) {
            return;
        }
        let marked = self.marks.drawn_on(image, &picture.meta);
        match self.surface.show(marked.as_ref().unwrap_or(image)) {
            Ok(()) => {
                picture.shown = Some(self.marks.clone());
                if picture.meta.frozen.is_none() && !self.is_demo {
                    picture.image = None;
                }
            }
            Err(error) if !self.is_demo => self.trouble = Some(error.message),
            Err(_) => {}
        }
    }

    /// Says how large the page is and how much smaller it is drawn; true when that changed.
    pub fn tell_the_scale(&self, tree: &mut UiTree) -> bool {
        let picture = self.display.picture.as_ref();
        let picture = picture.filter(|_| !self.still.is_wanted());
        let told = picture.zip(self.page_map(tree)).map(|(picture, map)| {
            let (width, height) = picture.natural;
            let percent = f64::from(map.rect().width) / width * 100.0;
            match percent.round() {
                100.0 => format!("{width:.0}×{height:.0}"),
                percent => format!("{width:.0}×{height:.0} を {percent:.0}% で表示"),
            }
        });
        let told = told.unwrap_or_default();
        let is_told = |label: &Label| label.text() == told;
        if tree.get::<Label>(self.scale).is_none_or(is_told) {
            return false;
        }
        say(tree, self.scale, &told);
        true
    }

    #[cfg(test)]
    pub fn told_scale<'a>(&self, tree: &'a UiTree) -> &'a str {
        tree.get::<Label>(self.scale).unwrap().text()
    }

    fn page_map(&self, tree: &UiTree) -> Option<PageMap> {
        let picture = self.display.picture.as_ref()?;
        self.map_in_the_area(tree, picture.natural, &picture.meta, picture.size)
    }

    fn map_of_the_still(&self, tree: &UiTree) -> Option<PageMap> {
        let still = self.still.loaded()?;
        let size = (still.image.width, still.image.height);
        self.map_in_the_area(tree, still.natural, &still.meta, size)
    }

    fn map_in_the_area(
        &self,
        tree: &UiTree,
        natural: (f64, f64),
        meta: &FrameMeta,
        size: (u32, u32),
    ) -> Option<PageMap> {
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
        let page = centred(inner, natural);
        let map = PageMap::fit(page, meta.css_width, meta.css_height)?;
        Some(map.drawn_with(size))
    }

    fn pointer_over_the_area(&self, tree: &UiTree) -> Option<Point> {
        let asked_at = &tree.get::<PageArea>(self.area)?.cursor_asked_at;
        asked_at.set(None);
        // noa-gpui-core 0.5.1 tells where a still pointer is to `Widget::cursor` alone.
        tree.cursor();
        let local = asked_at.take()?;
        let origin = tree.window_origin(self.area)?;
        Some(Point::new(origin.x + local.x, origin.y + local.y))
    }

    fn let_the_toolkit_hover_the_area(&self, tree: &mut UiTree, text: &mut TextStore) {
        let is_over_the_area = {
            let pointer = self.display.pointer.borrow();
            pointer.down.is_empty() && matches!(pointer.whereabouts, Whereabouts::OverTheArea(_))
        };
        if !is_over_the_area || tree.hovered().is_some() {
            return;
        }
        if let Some(pos) = self.pointer_over_the_area(tree) {
            // noa-gpui-core 0.5.1 hovers nothing once the hovered widget was hidden, and
            // then tells no widget that the pointer left the window.
            tree.dispatch(Event::PointerMove { pos }, text);
        }
    }

    fn follow(&mut self, told: Told, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        match told {
            Told::Page { live, event } => vec![input(live, event)],
            Told::Picked(marking) => self.pick(&marking, tree, state),
            Told::Dragged | Told::Over(_) => Vec::new(),
        }
    }

    fn hear(&mut self, news: AreaNews, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        match news {
            AreaNews::Told => {
                let told = std::mem::take(&mut self.display.pointer.borrow_mut().told);
                let follow = |told| self.follow(told, tree, state);
                told.into_iter().flat_map(follow).collect()
            }
            AreaNews::Rested => self.ask_where_the_pointer_rests(state),
            AreaNews::HintChanged => Vec::new(),
            AreaNews::FocusLeaves => {
                tree.focus_next(false);
                Vec::new()
            }
        }
    }

    fn seen(&self, at: Point, tree: &UiTree) -> Seen {
        Seen {
            at,
            now: tree.now(),
            multi_click: tree.multi_click(),
            mods: self.mods,
        }
    }

    fn ask_about(&self, point: (f64, f64), state: &UiState) -> Vec<Action> {
        if state.demo || !self.marks_the_page_as_it_is_frozen(state) {
            return Vec::new();
        }
        let mut pointer = self.display.pointer.borrow_mut();
        let asked = pointer.question_about(point);
        if asked.is_some_and(|question| question.stands(state.inspected)) {
            return Vec::new();
        }
        pointer.question = Some(Question {
            about: point,
            newest_before: state.inspected.number(),
            number: None,
            outline: None,
        });
        let (x, y) = point;
        vec![Action::Request(Request::Inspect {
            target: Target::Point { x, y },
        })]
    }

    fn ask_where_the_pointer_rests(&self, state: &UiState) -> Vec<Action> {
        let rests_at = self.display.pointer.borrow_mut().rests();
        match rests_at {
            Some(point) if self.display.draft.is_none() => self.ask_about(point, state),
            _ => Vec::new(),
        }
    }

    fn ask_again_about_the_pick(&self, state: &UiState) -> Vec<Action> {
        let picked = self.display.draft.as_ref().and_then(Draft::point);
        let Some(point) = picked.filter(|_| !matches!(state.inspected, Asked::Open(_))) else {
            return Vec::new();
        };
        let asked = self.display.pointer.borrow().question_about(point);
        if asked.is_none_or(|question| question.gave_way_to_another(state.inspected)) {
            self.ask_about(point, state)
        } else {
            Vec::new()
        }
    }

    fn pick(&mut self, marking: &Marking, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let (x, y) = marking.from_css;
        let mark = match marking.region {
            Some(region) => MarkRequest::Region(region),
            None => MarkRequest::Element(Target::Point { x, y }),
        };
        let draft = Draft {
            frame: marking.frame,
            mark,
        };
        let point = draft.point();
        self.display.draft = Some(draft);
        if let Some(submitted) = &mut self.submitted {
            submitted.replaced = true;
        }
        tree.set_hidden(self.editor.row, false);
        tree.set_focus(Some(self.editor.comment));
        point.map_or_else(Vec::new, |point| self.ask_about(point, state))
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
        self.display.draft_on_show().is_some()
            && (1..=MAX_COMMENT_CHARS).contains(&written)
            && !self.awaits_an_add()
    }

    fn add(&mut self, tree: &UiTree) -> Vec<Action> {
        if !self.can_add(tree) {
            return Vec::new();
        }
        let Some(draft) = self.display.draft_on_show() else {
            return Vec::new();
        };
        let request = Request::FeedbackAdd {
            frame: draft.frame,
            mark: draft.mark.clone(),
            comment: self.comment(tree).to_owned(),
        };
        self.submitted = Some(Submitted::default());
        vec![Action::Request(request)]
    }

    fn go_on_with_another_comment(&mut self) {
        if let Some(submitted) = &mut self.submitted {
            submitted.replaced = true;
            submitted.rewritten = true;
        }
    }

    fn clear_comment(&self, tree: &mut UiTree) {
        tree.update::<TextField, _>(self.editor.comment, |field, cx| field.set_text(cx, ""));
    }

    fn end_the_mark(&mut self, tree: &mut UiTree) {
        self.display.draft = None;
        if tree.focused() == Some(self.editor.comment) {
            tree.set_focus(Some(self.area));
        }
        self.ask_soon_where_the_pointer_rests(tree);
    }

    fn ask_soon_where_the_pointer_rests(&self, tree: &mut UiTree) {
        if self.display.pointer.borrow_mut().starts_to_hover() {
            tree.update::<PageArea, _>(self.area, |_, cx| cx.request_timer(HOVER_INTERVAL));
        }
    }

    fn follow_the_add(&mut self, tree: &mut UiTree, state: &UiState) {
        match state.added {
            Asked::Open(_) => {}
            Asked::Done(_) => self.finish_submitted(tree),
            Asked::Refused(_) | Asked::Never => self.submitted = None,
        }
    }

    fn finish_submitted(&mut self, tree: &mut UiTree) {
        let Some(submitted) = self.submitted.take() else {
            return;
        };
        if !submitted.rewritten {
            self.clear_comment(tree);
        }
        if !submitted.replaced {
            self.end_the_mark(tree);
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
        let composition = &self.display.pointer.borrow().composition;
        if !composition.is_empty() && tree.focused() == Some(self.area) {
            return format!("変換中: {composition}");
        }
        if let Some(hint) = self.still.hint() {
            return hint;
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
            } else if !matches!(self.display.period(), Period::Input(_)) {
                "ページの表示を待っています"
            } else if tree.focused() == Some(self.area) {
                "入力はページに届きます。⇧Esc で終えます"
            } else {
                ""
            }
            .into();
        }
        if !matches!(self.display.period(), Period::Marks(_)) {
            let is_frozen_again = matches!(self.display.page, Page::Frozen(_));
            return if is_frozen_again && self.display.draft.is_some() {
                PICTURE_CHANGED
            } else {
                "ページの停止を待っています"
            }
            .into();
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
            return "追加しています".into();
        }
        "コメントを書いて Return で追加します".into()
    }

    fn sync_area(&mut self, tree: &mut UiTree) {
        tree.update::<PageArea, _>(self.area, |area, _| {
            area.annotating = self.display.annotating;
        });
        let takes_the_focus = std::mem::take(&mut self.display.takes_the_focus);
        if takes_the_focus && tree.focused() == Some(self.area) {
            tree.set_focus(None);
        }
        let is_over_another_point =
            std::mem::take(&mut self.display.pointer.borrow_mut().is_over_another_point);
        if is_over_another_point && self.display.draft.is_none() {
            self.ask_soon_where_the_pointer_rests(tree);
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
        let rests = state.told_of_the_files_under_way().is_some();
        let card = Card::of(state, self.display.picture.is_some())
            .filter(|_| rests || !self.still.is_wanted());
        tree.set_hidden(self.stage, card.is_some());
        tree.set_hidden(self.card_widgets.panel, card.is_none());
        tree.set_hidden(self.card_widgets.end_the_sending, !rests);
        if !rests
            && self.focused_before_the_rest.take() == Some(self.display.live)
            && tree.focused().is_none()
        {
            tree.set_focus(Some(self.area));
        }
        let ways = card.as_ref().map_or([None, None], |card| card.ways);
        for (offered, way) in self.ways_offered.iter_mut().zip(ways) {
            let browser = self.card_widgets.entered_browser(tree);
            offered.follow(way.and_then(|(_, on)| Way::offered(on, browser, state)));
        }
        if self.card == card {
            return;
        }
        if let Some(card) = &card {
            let widgets = &self.card_widgets;
            say(tree, widgets.title, &card.title);
            say(tree, widgets.cause, &card.cause);
            tree.set_hidden(widgets.cause, card.cause.is_empty());
            let searches = card.ways[0].is_some_and(|(_, way)| way == WayOn::Search);
            tree.set_hidden(
                widgets.browser,
                !searches || state.host_without_its_noa().is_some(),
            );
            for (button, way) in widgets.ways.into_iter().zip(card.ways) {
                tree.set_hidden(button, way.is_none());
                if let Some((label, _)) = way {
                    tree.update::<Button, _>(button, |button, cx| button.set_label(cx, label));
                }
            }
        }
        self.card = card;
    }

    fn search_with_the_browser_entered(&mut self, tree: &UiTree) {
        let browser = self.card_widgets.entered_browser(tree);
        for offered in &mut self.ways_offered {
            offered.is_rewritten_on_show(|way| {
                if let (WayOn::Search, Some(target)) = (way.on, way.target) {
                    way.browser_as_written = browser.map(Into::into);
                    way.action = restart(browser, target);
                }
            });
        }
    }

    fn take_way(&self, place: usize) -> Option<Action> {
        let way = self.ways_offered[place].taken()?;
        Some(way.action.clone())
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
        emphasis::button("取消", Emphasis::Quiet)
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
    let end_the_sending = tree.insert(
        Some(row),
        emphasis::button("送信をやめる", Emphasis::Normal).cancel_button(true),
    );
    tree.set_hidden(panel, true);
    CardWidgets {
        panel,
        title,
        cause,
        browser,
        ways,
        end_the_sending,
    }
}

impl Preview {
    pub(super) fn has_ended_a_composition(&self) -> bool {
        let mut pointer = self.display.pointer.borrow_mut();
        std::mem::take(&mut pointer.has_ended_a_composition)
    }

    pub(super) fn end_the_session_of_the_input_method(&self) {
        self.surface.end_the_session_of_the_input_method();
    }
}

impl Panel for Preview {
    fn build(tree: &mut UiTree, parent: WidgetId, state: &UiState) -> Self {
        let stage = tree.insert(Some(parent), filling_column());
        let display = Display::default();
        let area = PageArea {
            pointer: display.pointer.clone(),
            ..PageArea::default()
        };
        let area = tree.insert(Some(stage), area);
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
        tree.insert(Some(hint_slot), Container::row().grow(1.0));
        let scale = tree.insert(Some(hint_slot), Text::Note.label(""));
        let editor = build_editor(tree, stage);
        let card_widgets = build_card(tree, parent);
        Self {
            stage,
            area,
            hint,
            scale,
            editor,
            card_widgets,
            card: None,
            ways_offered: [Offered::new(), Offered::new()],
            surface: Surface::new(),
            still: Still::new(state.wake.clone(), state.demo),
            surface_of_stills: Surface::new(),
            still_on_show: None,
            wake: state.wake.clone(),
            decoder: (!state.demo).then(|| Decoder::start(state.wake.clone())),
            is_demo: state.demo,
            trouble: None,
            display,
            marks: Marks::default(),
            submitted: None,
            mods: Mods::default(),
            focused_before_the_rest: None,
        }
    }

    fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState) {
        if self.still.follow(state) {
            self.still_on_show = None;
        }
        self.display.look(state);
        self.sync_area(tree);
        self.let_the_toolkit_hover_the_area(tree, text);
        if let Some(picture) = &mut self.display.picture {
            picture.natural = Self::natural_size(picture, state);
        }
        self.follow_the_add(tree, state);
        self.sync_card(tree, state);
        self.sync_editor(tree, state);
        self.show(state);
        let hint = self.hint(tree, state);
        say(tree, self.hint, &hint);
    }

    fn before_input(&mut self, event: &Event, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        for offered in &mut self.ways_offered {
            offered.hear(event);
        }
        let composes = matches!(event, Event::Composition { text, .. } if !text.is_empty());
        if composes && tree.focused() == Some(self.editor.comment) {
            self.go_on_with_another_comment();
        }
        if let Event::KeyDown { modifiers, .. } | Event::ModifiersChanged(modifiers) = event {
            self.mods = mods(*modifiers);
        }
        {
            let mut pointer = self.display.pointer.borrow_mut();
            let told = match event {
                Event::ModifiersChanged(_) => return Vec::new(),
                Event::PointerDown { pos, button } => {
                    pointer.pressed(mouse_button(*button), self.seen(*pos, tree))
                }
                Event::PointerUp { pos, button } => {
                    pointer.released(mouse_button(*button), self.seen(*pos, tree))
                }
                _ => pointer.flush(),
            };
            pointer.told.extend(told);
        }
        if matches!(event, Event::PointerUp { .. }) {
            self.ask_soon_where_the_pointer_rests(tree);
        }
        self.hear(AreaNews::Told, tree, state)
    }

    fn handle(&mut self, message: &Message, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let source = message.source;
        if let Some(news) = message.downcast_ref::<AreaNews>() {
            return self.hear(*news, tree, state);
        }
        let editor = &self.editor;
        let widgets = &self.card_widgets;
        if message.downcast_ref::<TextSubmitted>().is_some() {
            return if source == editor.comment {
                self.add(tree)
            } else if source == widgets.browser {
                self.take_way(0).into_iter().collect()
            } else {
                Vec::new()
            };
        }
        if message.downcast_ref::<TextChanged>().is_some() {
            if source == widgets.browser {
                self.search_with_the_browser_entered(tree);
                return Vec::new();
            }
            if source != editor.comment {
                return Vec::new();
            }
            self.go_on_with_another_comment();
            return self.ask_again_about_the_pick(state);
        }
        if message.downcast_ref::<ButtonClicked>().is_none() {
            return Vec::new();
        }
        if source == editor.add {
            return self.add(tree);
        }
        if source == editor.cancel {
            self.submitted = None;
            self.clear_comment(tree);
            self.end_the_mark(tree);
            return Vec::new();
        }
        if source == widgets.end_the_sending {
            return vec![Action::EndTheSending];
        }
        let place = widgets.ways.iter().position(|way| *way == source);
        let action = place.and_then(|place| self.take_way(place));
        action.into_iter().collect()
    }

    fn woken(&mut self, _tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        self.still.take_what_was_decoded();
        let dropped = self.drop_the_frame_of_a_page_that_is_gone(state);
        if self.display.page == Page::Gone {
            return dropped.into_iter().collect();
        }
        let decoded = self.decoder.as_ref().and_then(Decoder::take);
        let taken = decoded.and_then(|decoded| self.receive(decoded));
        self.show(state);
        let taken = taken.map(Action::FrameTaken).into_iter();
        taken.chain(self.ask_again_about_the_pick(state)).collect()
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

    fn before_layout(&mut self, tree: &UiTree) {
        self.display.pointer.borrow_mut().is_hidden = tree.is_hidden(self.area);
    }

    fn placed(&mut self, tree: &UiTree) {
        for offered in &mut self.ways_offered {
            offered.is_drawn();
        }
        let map = self.page_map(tree);
        let still = self.map_of_the_still(tree);
        let map = map.filter(|_| !self.still.is_wanted());
        let page = still.or(map).map(|map| map.rect());
        let is_covered = page.is_some_and(|page| is_something_in_front_of(page, tree));
        let over = self.pointer_over_the_area(tree);
        {
            let mut pointer = self.display.pointer.borrow_mut();
            pointer.found(over);
            pointer.cover(is_covered);
            pointer.place(map);
        }
        let outlined = (self.marks.hover, self.marks.drag);
        self.update_the_outline();
        if (self.marks.hover, self.marks.drag) != outlined {
            self.draw_the_marks();
        }
        let is_over_another_point = self.display.pointer.borrow().is_over_another_point;
        if is_over_another_point && self.display.draft.is_none() {
            (self.wake)();
        }
        let page = page.filter(|_| !is_covered);
        self.surface.place(page.filter(|_| still.is_none()));
        self.surface_of_stills
            .place(page.filter(|_| still.is_some()));
    }
}

#[cfg(test)]
pub(super) mod dice {
    pub(in crate::ui) struct Dice(u64);

    impl Dice {
        pub fn new(seed: u64) -> Self {
            Self(seed)
        }

        pub fn below(&mut self, sides: usize) -> usize {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = self.0;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((mixed ^ (mixed >> 31)) % sides as u64) as usize
        }

        pub fn one_of<T: Copy>(&mut self, choices: &[T]) -> T {
            choices[self.below(choices.len())]
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, OnceLock, mpsc};
    use std::time::Duration;

    use noa_gpui_core::widgets::{
        PopUpButton, SearchField, SegmentMode, SegmentedControl, SelectionChanged, TextArea,
        TextView,
    };
    use noa_gpui_core::{OverlayOptions, Placement, access_id, access_item_id};
    use noa_gpui_platform::Screen;
    use web_preview::error::{Error, ErrorCode};
    use web_preview::frame::encode_png;
    use web_preview::link::{HostLink, LinkEvent};
    use web_preview::model::{
        ConsoleEntry, ConsoleSource, ElementInfo, Feedback, FrozenFrame, ImageFormat, Level, Mark,
        PromptDraft, Viewport,
    };
    use web_preview::outbox::{Outbox, Outgoing};
    use web_preview::wire::Reply;

    use super::super::panel::reaches_the_panels_first;
    use super::super::{FEEDBACK_TAB, Layout, Pane, WebPreview};
    use super::dice::Dice;
    use super::*;

    const WINDOW: Size = Size::new(900.0, 700.0);
    const LOW: f32 = 240.0;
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

    struct Panes {
        switch: WidgetId,
        side: WidgetId,
        shown: Pane,
    }

    struct Bench {
        tree: UiTree,
        text: TextStore,
        page_pane: WidgetId,
        panes: Option<Panes>,
        preview: Preview,
        state: UiState,
        now: f64,
        window: Size,
        freezes: u64,
        live: u64,
        last_seq: u64,
        last_question: u64,
        last_add: u64,
        arrived: Option<FrameMeta>,
        cover: Option<WidgetId>,
        is_called: Arc<AtomicBool>,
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
        NextStretch,
        HearOfTheStretch,
        LiveArrives,
        WideArrives,
        FrozenArrives,
        Decoded,
    }

    const STEPS: [Step; 16] = [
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
        Step::NextStretch,
        Step::HearOfTheStretch,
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

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Takes {
        Input,
        Marks,
        Nothing,
    }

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
        page: Option<Option<u64>>,
        live: Option<u64>,
        annotating: bool,
        is_of_a_new_connection: bool,
        arrived: Option<(Option<u64>, Option<u64>, f64)>,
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
            let shown = log[arrival].arrived.and_then(|(frozen, ..)| frozen);
            let is_frozen_as_shown = shown.is_some() && now.page == Some(shown);
            return if is_frozen_as_shown && now.annotating {
                Takes::Marks
            } else {
                Takes::Nothing
            };
        }
        let shown = log[arrival].arrived.and_then(|(_, live, _)| live);
        let is_of_the_present_stretch = now.page == Some(None) && now.live == shown;
        let is_connected_as_before = !log[arrival + 1..]
            .iter()
            .any(|seen| seen.is_of_a_new_connection);
        if is_of_the_present_stretch && is_connected_as_before && !now.annotating {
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
        Annotation,
        BlankPage,
        Start,
        MissingBrowser,
        End,
        NewConnection,
    }

    const EVERY_END: [InputEnd; 11] = [
        InputEnd::Freeze,
        InputEnd::FailedLoad,
        InputEnd::Crash,
        InputEnd::Loss,
        InputEnd::Scale,
        InputEnd::Annotation,
        InputEnd::BlankPage,
        InputEnd::Start,
        InputEnd::MissingBrowser,
        InputEnd::End,
        InputEnd::NewConnection,
    ];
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
            Self::with(TextStore::new(Default::default()), demo, wake)
        }

        fn with(text: TextStore, demo: bool, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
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
                far_host: None,
                carried: None,
                view: Some(view()),
                lost: None,
                mode: Mode::Browse,
                demo,
                can_show_pages: true,
                console: Vec::new(),
                network: Vec::new(),
                element: None,
                steps: Default::default(),
                feedback: Feedback::default(),
                prompt: None,
                selected: None,
                still: None,
                body: None,
                connecting: None,
                appearing: None,
                wish: None,
                resized: Asked::Never,
                added: Asked::Never,
                inspected: Asked::Never,
                frozen: Asked::Never,
                opened: Asked::Never,
                wake,
            };
            let page_pane = tree.insert(Some(root), filling_column());
            let preview = Preview::build(&mut tree, page_pane, &state);
            let mut bench = Self {
                tree,
                text,
                page_pane,
                panes: None,
                preview,
                state,
                now: 0.0,
                window: WINDOW,
                freezes: 0,
                live: 1,
                last_seq: 0,
                last_question: 0,
                last_add: 0,
                arrived: None,
                cover: None,
                is_called: Arc::default(),
            };
            bench.settle();
            bench
        }

        fn live() -> Self {
            Self::live_with(TextStore::new(Default::default()))
        }

        fn live_with(text: TextStore) -> Self {
            let is_called = Arc::new(AtomicBool::new(false));
            let call = is_called.clone();
            let wake = Arc::new(move || call.store(true, Ordering::Relaxed));
            Self {
                is_called,
                ..Self::with(text, false, wake)
            }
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
            let live = self.live;
            let meta = FrameMeta {
                live,
                ..meta(1, frozen)
            };
            self.preview.receive(Ok((meta, picture())));
            self.settle();
        }

        fn go_on(&mut self) {
            self.live += 1;
            let live = self.live;
            (self.view().frozen, self.view().live) = (None, live);
        }

        fn newest_view(&self) -> SessionView {
            let live = self.live;
            SessionView { live, ..view() }
        }

        fn start_over(&mut self) {
            let pointer = self.preview.display.pointer.clone();
            *pointer.borrow_mut() = Pointer::default();
            self.preview.display = Display {
                pointer,
                ..Display::default()
            };
            self.live = 1;
            (self.state.view, self.state.lost) = (Some(view()), None);
            self.state.mode = Mode::Browse;
            self.state.inspected = Asked::Never;
            self.arrived = None;
        }

        fn take(&mut self, step: Step) -> Seen {
            let is_of_a_new_connection = step.is_an_arrival() && self.arrived.is_some();
            let is_frozen = |view: &SessionView| view.frozen.is_some();
            let goes_on = matches!(step, Step::Thaw | Step::Connect)
                && self.state.view.as_ref().is_some_and(is_frozen);
            self.live += u64::from(goes_on || matches!(step, Step::NextStretch | Step::Restart));
            let newest = self.newest_view();
            let state = &mut self.state;
            match step {
                Step::NextStretch => {}
                Step::Annotate => state.mode = Mode::Annotate,
                Step::Browse => state.mode = Mode::Browse,
                Step::Lose => (state.view, state.lost) = (None, Some("終了しました".into())),
                Step::Connect => (state.view, state.lost) = (Some(newest), None),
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
                Step::HearOfTheStretch
                | Step::Freeze
                | Step::Thaw
                | Step::Crash
                | Step::Restart
                | Step::FailToLoad
                | Step::LoadAgain => {
                    if let Some(view) = &mut state.view {
                        view.live = newest.live;
                        match step {
                            Step::HearOfTheStretch => {}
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
                page: view
                    .filter(has_a_page)
                    .map(|view| view.frozen.as_ref().map(|frozen| frozen.id)),
                live: view.map(|view| view.live),
                annotating: self.state.mode == Mode::Annotate,
                is_of_a_new_connection,
                arrived: self.arrived.as_ref().map(|meta| {
                    let live = meta.frozen.is_none().then_some(meta.live);
                    (meta.frozen, live, meta.css_width)
                }),
            }
        }

        fn arrive(&mut self, frozen: Option<u64>, (css_width, css_height): (f64, f64)) {
            self.last_seq += 1;
            let meta = FrameMeta {
                css_width,
                css_height,
                live: self.live,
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
            let actions = self.preview.woken(&mut self.tree, &self.state);
            self.perform(&actions);
            actions
        }

        fn wake(&mut self) -> Vec<Action> {
            let actions = self.woken();
            self.settle();
            actions
        }

        fn perform(&mut self, actions: &[Action]) {
            for _ in 0..inspections(actions) {
                self.ask();
            }
            for _ in adds(actions.to_vec()) {
                self.last_add += 1;
                self.state.added = Asked::Open(self.last_add);
            }
        }

        fn end_the_add(&mut self, number: u64, end: fn(u64) -> Asked) {
            if self.state.added == Asked::Open(number) {
                self.state.added = end(number);
            }
            self.settle();
        }

        fn ask(&mut self) -> u64 {
            self.last_question += 1;
            self.state.inspected = Asked::Open(self.last_question);
            self.last_question
        }

        fn another_panel_asks(&mut self) -> u64 {
            let number = self.ask();
            self.settle();
            number
        }

        fn settle(&mut self) {
            assert_eq!(self.settled(), []);
        }

        fn settled(&mut self) -> Vec<Action> {
            let mut actions = self.place();
            while self.is_called.swap(false, Ordering::Relaxed) {
                actions.extend(self.woken());
                actions.extend(self.place());
            }
            actions
        }

        fn place(&mut self) -> Vec<Action> {
            self.preview
                .sync(&mut self.tree, &mut self.text, &self.state);
            if let Some(panes) = &self.panes {
                let is_shown = |pane: Pane| panes.shown == pane;
                self.tree.set_hidden(self.page_pane, !is_shown(Pane::Page));
                self.tree.set_hidden(panes.side, !is_shown(Pane::Side));
            }
            self.tree.prepare(self.window, &mut self.text);
            let actions = self.handle_messages();
            self.tree.prepare(self.window, &mut self.text);
            self.preview.placed(&self.tree);
            actions
        }

        fn widen_to(&mut self, width: f32) {
            self.resize_to(Size::new(width, self.window.height));
        }

        fn resize_to(&mut self, window: Size) {
            self.window = window;
            self.settle();
        }

        fn under(&self, pos: Point) -> Option<(f64, f64)> {
            self.preview.display.pointer.borrow().map?.to_css(pos)
        }

        fn show_white(&mut self, pixels_per_css: f64) {
            let (width, height) = (CSS.0 * pixels_per_css, CSS.1 * pixels_per_css);
            let white = white(width as u32, height as u32);
            self.preview.receive(Ok((meta(2, Some(1)), white)));
            self.settle();
        }

        fn has_a_line_on_white(&self) -> bool {
            let shown = self.preview.picture().unwrap();
            shown != white(shown.width, shown.height)
        }

        fn has_its_outline_in_front(&self) -> bool {
            let picture = self.preview.display.picture.as_ref().unwrap();
            let bare = picture.image.as_ref().unwrap();
            let outline = Marks {
                annotations: Vec::new(),
                ..self.preview.marks.clone()
            };
            let Some(alone) = outline.drawn_on(bare, &picture.meta) else {
                return false;
            };
            let shown = self.preview.picture().unwrap();
            let pixels = |image: &Rgba| image.pixels.as_chunks::<4>().0.to_vec();
            let (bare, alone, shown) = (pixels(bare), pixels(&alone), pixels(&shown));
            let of_the_line = |at: &usize| alone[*at] != bare[*at];
            (0..bare.len())
                .filter(of_the_line)
                .all(|at| shown[at] == alone[at])
        }

        fn handle_messages(&mut self) -> Vec<Action> {
            let mut actions = Vec::new();
            for message in self.tree.take_messages() {
                if let Some(panes) = &mut self.panes
                    && message.source == panes.switch
                    && let Some(SelectionChanged(chosen)) = message.downcast_ref()
                {
                    panes.shown = Pane::ALL[*chosen];
                    continue;
                }
                let next = self.preview.handle(&message, &mut self.tree, &self.state);
                self.perform(&next);
                self.preview
                    .sync(&mut self.tree, &mut self.text, &self.state);
                actions.extend(next);
            }
            actions
        }

        fn take_actions(&mut self) -> Vec<Action> {
            let mut actions = self.handle_messages();
            let sent_once_placed = self.settled();
            assert_eq!(inputs(&sent_once_placed).len(), sent_once_placed.len());
            actions.extend(sent_once_placed);
            actions
        }

        fn send(&mut self, event: Event) -> Vec<Action> {
            let mut actions = self.hand_to_the_panel_first(&event);
            self.tree.dispatch(event, &mut self.text);
            actions.extend(self.take_actions());
            actions
        }

        fn hand_to_the_panel_first(&mut self, event: &Event) -> Vec<Action> {
            if !reaches_the_panels_first(event) {
                return Vec::new();
            }
            let preview = &mut self.preview;
            let actions = preview.before_input(event, &mut self.tree, &self.state);
            self.perform(&actions);
            self.preview
                .sync(&mut self.tree, &mut self.text, &self.state);
            actions
        }

        fn wait(&mut self, seconds: f64) -> Vec<Action> {
            self.now += seconds;
            self.tree.animate(self.now, &mut self.text);
            self.take_actions()
        }

        fn page(&self) -> Rect {
            self.preview.display.pointer.borrow().map.unwrap().rect()
        }

        fn takes(&self) -> Takes {
            match self.preview.display.period() {
                Period::Input(_) => Takes::Input,
                Period::Marks(_) => Takes::Marks,
                Period::Nothing => Takes::Nothing,
            }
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

        fn held_in_a_move(&mut self, pos: Point) -> Vec<MouseButton> {
            self.move_to(pos);
            let events = inputs(&self.wait(0.02));
            let [InputEvent::Move { held, .. }] = &events[..] else {
                panic!("{events:?}");
            };
            held.clone()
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

        fn rest(&mut self, pos: Point) -> Vec<Action> {
            let mut actions = self.move_to(pos);
            actions.extend(self.wait(0.1));
            actions
        }

        fn leave_the_page(&mut self) -> Vec<Action> {
            self.rest(Point::new(0.0, WINDOW.height - 1.0))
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
            self.send(Event::Wheel {
                pos,
                delta,
                glide: false,
            })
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
                InputEnd::Annotation => self.state.mode = Mode::Annotate,
                InputEnd::BlankPage => self.view().load = Load::Blank,
                InputEnd::Start => self.view().phase = Phase::Starting,
                InputEnd::MissingBrowser => {
                    self.view().phase = Phase::NoBrowser {
                        searched: Vec::new(),
                    };
                }
                InputEnd::End => {
                    self.view().phase = Phase::Closed {
                        reason: "終了しました".into(),
                    };
                }
                InputEnd::NewConnection => {
                    self.preview.display.arrive(&meta(2, None));
                    self.preview.display.arrive(&meta(1, None));
                }
            }
            self.settle();
        }

        fn resume_input(&mut self, end: InputEnd) {
            if end != InputEnd::Scale {
                self.live += 1;
                (self.state.view, self.state.lost) = (Some(self.newest_view()), None);
                self.state.mode = Mode::Browse;
                self.settle();
                self.receive(None);
            }
            assert_eq!(self.takes(), Takes::Input);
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
                review: Default::default(),
            });
            self.settle();
        }

        fn answer(&mut self, rect: CssRect) {
            if let Asked::Open(number) = self.state.inspected {
                self.state.inspected = Asked::Done(number);
            }
            self.state.element = Some(element(rect));
            self.settle();
        }

        fn refuse(&mut self) {
            if let Asked::Open(number) = self.state.inspected {
                self.state.inspected = Asked::Refused(number);
            }
            self.settle();
        }

        fn insert_the_other_pane(&mut self) {
            let root = self.tree.root();
            let side = self.tree.insert(root, filling_column());
            let labels = Pane::ALL.map(Pane::label);
            let switch = SegmentedControl::new(labels, SegmentMode::SelectOne);
            let switch = self.tree.insert(root, switch.with_selected(&[0]));
            self.panes = Some(Panes {
                switch,
                side,
                shown: Pane::Page,
            });
            self.settle();
        }

        fn switch_by_keys(&mut self, pane: Pane) -> Vec<Action> {
            let switch = self.panes.as_ref().unwrap().switch;
            self.tree.set_focus(Some(switch));
            let towards = match pane {
                Pane::Page => Key::ArrowLeft,
                Pane::Side => Key::ArrowRight,
            };
            let mut actions = self.key(towards, Modifiers::on_apple());
            actions.extend(self.key(Key::Space, Modifiers::on_apple()));
            assert_eq!(self.panes.as_ref().unwrap().shown, pane);
            actions
        }

        fn cover_a_part_of(&mut self, page: Rect) {
            let corner = Point::new(page.x + page.width * 0.5, page.y + page.height * 0.5);
            let cover = Container::column().width(8.0).height(8.0);
            let cover =
                self.tree
                    .open_overlay(cover, Placement::At(corner), OverlayOptions::TOOLTIP);
            self.cover = Some(cover);
            self.settle();
        }

        fn uncover(&mut self) {
            if let Some(cover) = self.cover.take() {
                let focused = self.tree.focused();
                self.tree.close_overlay(cover, &mut self.text);
                self.tree.set_focus(focused);
            }
            self.settle();
        }

        fn covered(&self) -> Option<Rect> {
            self.tree.window_rect(self.cover?)
        }

        fn insert_button(&mut self, label: &str) -> WidgetId {
            let button = self.tree.insert(self.tree.root(), Button::new(label));
            self.settle();
            button
        }

        fn return_key(&mut self) -> Vec<Action> {
            self.key(Key::Enter, Modifiers::on_apple())
        }

        fn act_by_technology(&mut self, action: accesskit::Action, on: WidgetId) -> Vec<Action> {
            let request = accesskit::ActionRequest {
                action,
                target_tree: accesskit::TreeId::ROOT,
                target_node: access_id(on),
                data: None,
            };
            self.tree.accessibility_action(&request, &mut self.text);
            self.take_actions()
        }

        fn click_by_technology(&mut self, target: WidgetId) -> Vec<Action> {
            self.act_by_technology(accesskit::Action::Click, target)
        }

        fn focus_by_technology(&mut self, target: WidgetId) -> Vec<Action> {
            self.act_by_technology(accesskit::Action::Focus, target)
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

    const ICON: CssRect = CssRect {
        x: 140.0,
        y: 50.0,
        width: 40.0,
        height: 40.0,
    };

    fn view() -> SessionView {
        SessionView {
            appearance: Default::default(),
            now: None,
            load_since: None,
            connection: Default::default(),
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
            live: 1,
            target: 1,
            file_chooser: None,
            recording: None,
            tab: 0,
            turn: 0,
            tabs: Vec::new(),
            agent_waits: None,
            steps: None,
            trial: None,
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
            appearance: Default::default(),
            id,
            url: String::new(),
            title: String::new(),
            viewport: viewport(),
            css_width: CSS.0,
            css_height: CSS.1,
            path: "/shots/1.png".into(),
            scroll: None,
            trail: None,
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
            live: 1,
        }
    }

    fn picture() -> Rgba {
        Rgba {
            width: 390,
            height: 200,
            pixels: vec![200; 390 * 200 * 4],
        }
    }

    fn white(width: u32, height: u32) -> Rgba {
        Rgba {
            width,
            height,
            pixels: vec![u8::MAX; (width * height * 4) as usize],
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

    const DESKTOP_PAGE: CssRect = CssRect {
        x: 0.0,
        y: 0.0,
        width: 1280.0,
        height: 800.0,
    };

    fn leaves_the_page(request: &Request) -> bool {
        let Request::Input {
            event: InputEvent::Move { x, y, held, .. },
            ..
        } = request
        else {
            return false;
        };
        (*x, *y) == BESIDE_THE_PAGE && held.is_empty()
    }

    fn inputs(actions: &[Action]) -> Vec<InputEvent> {
        actions
            .iter()
            .map(|action| match action {
                Action::Request(Request::Input { event, .. }) => event.clone(),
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

    fn is_same_place(a: &CssRect, b: &CssRect) -> bool {
        [
            (a.x, b.x),
            (a.y, b.y),
            (a.width, b.width),
            (a.height, b.height),
        ]
        .iter()
        .all(|(a, b)| (a - b).abs() < 0.01)
    }

    fn covers(rect: &CssRect, (x, y): (f64, f64)) -> bool {
        (rect.x..=rect.x + rect.width).contains(&x) && (rect.y..=rect.y + rect.height).contains(&y)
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

    fn questions(actions: &[Action]) -> Vec<(f64, f64)> {
        actions
            .iter()
            .filter_map(|action| match action {
                Action::Request(Request::Inspect {
                    target: Target::Point { x, y },
                }) => Some((*x, *y)),
                _ => None,
            })
            .collect()
    }

    fn inspections(actions: &[Action]) -> usize {
        questions(actions).len()
    }

    fn reviewed_annotation(before: &std::path::Path, after: &std::path::Path) -> Feedback {
        use web_preview::review::{After, Progress, Review};
        let frame = |id, path: &std::path::Path, scroll| FrozenFrame {
            path: path.to_owned(),
            scroll: Some(scroll),
            trail: None,
            ..frozen(id)
        };
        Feedback {
            revision: 1,
            frames: vec![frame(3, before, (0.0, 100.0))],
            annotations: vec![Annotation {
                id: 1,
                frame: 3,
                mark: web_preview::model::Mark::Region(CssRect {
                    x: 10.0,
                    y: 20.0,
                    width: 30.0,
                    height: 40.0,
                }),
                comment: "直す".into(),
                review: Review {
                    progress: Progress::Reported,
                    after: Some(After {
                        frame: frame(4, after, (0.0, 90.0)),
                        errors: 0,
                        failed_requests: 0,
                        comparison: None,
                    }),
                    ..Review::default()
                },
            }],
        }
    }

    fn wait_for_the_still(bench: &mut Bench) {
        let started = std::time::Instant::now();
        while bench.preview.still.loaded().is_none() {
            assert!(started.elapsed().as_secs() < 20, "the still never arrived");
            std::thread::sleep(std::time::Duration::from_millis(5));
            bench.preview.woken(&mut bench.tree, &bench.state);
        }
        bench.settle();
    }

    #[test]
    fn a_still_takes_the_place_of_the_page_and_lets_no_input_through() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("shot.png");
        std::fs::write(&path, super::super::canned::still(Side::After)).unwrap();
        let mut bench = Bench::browsing();
        assert!(matches!(bench.preview.display.period(), Period::Input(_)));
        bench.state.feedback = reviewed_annotation(&path, &path);
        bench.state.selected = Some(1);
        for (side, y) in [(Side::After, 30.0), (Side::Before, 20.0)] {
            bench.state.still = Some((1, side));
            bench.settle();
            wait_for_the_still(&mut bench);
            assert_eq!(bench.preview.display.period(), Period::Nothing);
            assert!(bench.preview.display.pointer.borrow().map.is_none());
            let marks = &bench.preview.marks;
            let drawn = marks
                .hover
                .or_else(|| Some(marks.annotations.first()?.mark.rect()));
            assert_eq!(drawn.unwrap().y, y, "{side:?}");
        }
        bench.state.still = None;
        bench.settle();
        assert!(matches!(bench.preview.display.period(), Period::Input(_)));
        assert!(bench.preview.display.pointer.borrow().map.is_some());
    }

    #[test]
    fn a_still_whose_file_is_gone_says_so_and_the_page_comes_back() {
        let mut bench = Bench::browsing();
        let gone = std::path::Path::new("/nowhere/shot.png");
        bench.state.feedback = reviewed_annotation(gone, gone);
        bench.state.selected = Some(1);
        bench.state.still = Some((1, Side::After));
        bench.settle();
        let hint = bench.preview.hint(&bench.tree, &bench.state);
        assert!(
            hint.contains("修正後") && hint.contains("表示できません"),
            "{hint}"
        );
        assert!(bench.preview.picture().is_none());
        bench.state.still = None;
        bench.settle();
        let hint = bench.preview.hint(&bench.tree, &bench.state);
        assert!(!hint.contains("表示できません"), "{hint}");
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
    fn files_dropped_on_the_page_reach_its_css_point_and_no_other_place_takes_them() {
        let drop = |bench: &mut Bench, pos: Point| {
            let data = DragData::Files(vec!["/a.png".into(), "/b.png".into()]);
            bench.send(Event::DragOver {
                pos,
                data: data.clone(),
            });
            inputs(&bench.send(Event::Drop { pos, data }))
        };
        let mut bench = Bench::browsing();
        let pos = bench.at(600.0, 100.0);
        let events = drop(&mut bench, pos);
        let [InputEvent::Drop { x, y, files }] = &events[..] else {
            panic!("{events:?}");
        };
        near((*x, *y), (600.0, 100.0));
        assert_eq!(files[..], [PathBuf::from("/a.png"), "/b.png".into()]);
        let page = bench.page();
        let outside = Point::new(page.x - 20.0, page.y + 10.0);
        assert_eq!(drop(&mut bench, outside), []);
        let mut frozen = Bench::annotating(1);
        let pos = frozen.at(600.0, 100.0);
        assert_eq!(drop(&mut frozen, pos), []);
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
            glide: false,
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
        let [InputEvent::Move { x, y, held, .. }] = &events[..] else {
            panic!("{events:?}");
        };
        near((*x, *y), CSS);
        assert_eq!(*held, [MouseButton::Left]);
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
                let held: Vec<_> = down.iter().copied().map(mouse_button).collect();
                assert_eq!(bench.held_in_a_move(pos), held, "{order:?} {button:?}");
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
            assert_eq!(bench.held_in_a_move(start), [], "{order:?}");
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
        assert_eq!(bench.held_in_a_move(outside), [MouseButton::Left]);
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
    fn a_button_is_released_where_the_page_was_last_turned_when_it_loses_the_pointer() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.press(pos);
        bench.window.width -= 100.0;
        bench.settle();
        bench.wheel(pos);
        bench.tree.set_hidden(bench.preview.area, true);
        let events = inputs(&bench.send(Event::PointerLeave));
        let [
            InputEvent::Wheel {
                x: turned_x,
                y: turned_y,
                ..
            },
            InputEvent::Release { x, y, .. },
        ] = events[..]
        else {
            panic!("{events:?}");
        };
        near((turned_x, turned_y), (250.0, 60.0));
        near((x, y), (250.0, 60.0));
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
            assert_eq!(
                bench.send(Event::Wheel {
                    pos,
                    delta,
                    glide: false
                }),
                []
            );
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
        ] = &events[..]
        else {
            panic!("{events:?}");
        };
        let (dx, dy) = (*dx, *dy);
        near((*x, *y), (30.0, 40.0));
        assert_eq!(*held, []);
        near((*wheel_x, *wheel_y), (50.0, 60.0));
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
                assert_eq!(
                    bench.send(Event::Wheel {
                        pos,
                        delta,
                        glide: false
                    }),
                    []
                );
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
            ('x', "cut"),
            ('z', "undo"),
        ] {
            let sent = key_of(&bench.key(Key::Char(key), COMMAND));
            assert_eq!(sent.4.as_deref(), Some(command));
            assert_eq!(sent.3, None);
            assert!(sent.5.meta);
        }
        let redo = Modifiers {
            shift: true,
            ..COMMAND
        };
        let sent = key_of(&bench.key(Key::Char('z'), redo));
        assert_eq!(sent.4.as_deref(), Some("redo"));
        for key in [Key::Char('r'), Key::Char('l'), Key::Enter] {
            assert_eq!(bench.key(key, COMMAND), []);
        }
    }

    #[test]
    fn a_key_that_stays_with_the_window_sends_what_waits_first() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.focus_page();
        for (key, modifiers) in [(Key::Char('l'), COMMAND), (Key::Char('['), COMMAND)] {
            bench.move_to(pos);
            bench.wheel(pos);
            let sent = inputs(&bench.key(key, modifiers));
            assert!(
                matches!(
                    sent[..],
                    [InputEvent::Move { .. }, InputEvent::Wheel { .. }]
                ),
                "{sent:?}"
            );
            assert_eq!(bench.wait(0.1), []);
        }
    }

    #[test]
    fn the_page_is_told_once_that_the_pointer_left_it() {
        let beside = |bench: &Bench| Point::new(bench.page().x - 3.0, bench.page().y + 60.0);
        let leaves: [fn(&Bench, Point) -> Event; 2] = [
            |_, pos| Event::PointerMove { pos },
            |_, _| Event::PointerLeave,
        ];
        for leave in leaves {
            let mut bench = Bench::browsing();
            bench.move_to(bench.at(150.0, 60.0));
            assert_eq!(inputs(&bench.wait(0.02)).len(), 1);
            let event = leave(&bench, beside(&bench));
            let mut told = bench.send(event.clone());
            told.extend(bench.wait(0.02));
            let [Action::Request(request)] = &told[..] else {
                panic!("{told:?}");
            };
            assert!(leaves_the_page(request), "{request:?}");
            assert_eq!(bench.send(event), []);
            assert_eq!(bench.wait(0.02), []);
        }
    }

    #[test]
    fn a_tab_that_is_left_takes_its_composition_and_its_trouble_along() {
        let mut bench = Bench::browsing();
        bench.focus_page();
        bench.compose("にほ");
        bench.preview.trouble = Some("壊れた画像".into());
        let before = bench.preview.surface.sessions_ended();
        bench.preview.leave_the_tab();
        assert_eq!(bench.preview.surface.sessions_ended(), before + 1);
        assert_eq!(bench.preview.trouble, None);
        assert!(
            bench
                .preview
                .display
                .pointer
                .borrow()
                .composition
                .is_empty()
        );
        bench.preview.leave_the_tab();
        assert_eq!(bench.preview.surface.sessions_ended(), before + 1);
    }

    #[test]
    fn a_composition_is_entered_where_it_was_begun() {
        let entered = InputEvent::Insert {
            text: "にほ".into(),
        };
        let mut bench = Bench::browsing();
        bench.focus_page();
        bench.compose("にほ");
        let pressed = inputs(&bench.press(bench.at(150.0, 60.0)));
        assert_eq!(pressed[0], entered);
        assert!(matches!(pressed[1..], [InputEvent::Press { .. }]));
        assert!(bench.preview.has_ended_a_composition());
        assert!(!bench.preview.has_ended_a_composition());

        bench.compose("にほ");
        let shifted = Modifiers {
            shift: true,
            ..Modifiers::on_apple()
        };
        bench
            .tree
            .insert(bench.tree.root(), Button::new("次の操作"));
        assert_eq!(inputs(&bench.key(Key::Escape, shifted)), [entered]);
    }

    #[test]
    fn paste_enters_the_text_of_the_system_clipboard() {
        let mut bench = Bench::browsing();
        bench.focus_page();
        assert_eq!(bench.key(Key::Char('v'), COMMAND), []);
        bench.tree.clipboard().write_text("他のアプリ\nから");
        let text = "他のアプリ\nから".into();
        let pasted = inputs(&bench.key(Key::Char('v'), COMMAND));
        assert_eq!(pasted, [InputEvent::Insert { text }]);
    }

    #[test]
    fn tab_leaves_a_page_that_takes_no_input() {
        let mut bench = Bench::browsing();
        bench
            .tree
            .insert(bench.tree.root(), Button::new("次の操作"));
        bench.view().frozen = Some(frozen(3));
        bench.settle();
        bench.focus_page();
        assert_eq!(bench.takes(), Takes::Nothing);
        bench.key(Key::Tab, Modifiers::on_apple());
        assert_ne!(bench.tree.focused(), Some(bench.preview.area));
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
        bench.go_on();
        bench.view().viewport = Viewport::DESKTOP;
        bench.settle();
        bench.focus_page();
        assert_eq!(bench.click(bench.at(600.0, 100.0)), []);
        assert_eq!(bench.write("a"), []);
        assert_eq!(bench.key(Key::Enter, Modifiers::on_apple()), []);
        let wheel = Event::Wheel {
            pos: bench.at(50.0, 60.0),
            delta: Point::new(0.0, 10.0),
            glide: false,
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
                    let takes = bench.takes();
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
                glide: false,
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
                bench.go_on();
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
        ] = &events[..]
        else {
            panic!("{events:?}");
        };
        near((*x, *y), (300.0, 120.0));
        near((*wheel_x, *wheel_y), (300.0, 120.0));
        near((0.0, *dy), (0.0, -40.0));
        assert_eq!(*held, []);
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
            bench.send(Event::Wheel {
                pos,
                delta,
                glide: false,
            });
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
            bench.go_on();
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
                        matches!(&events[..], [InputEvent::Move { held, .. }] if held.is_empty()),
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
            let left = [MouseButton::Left];
            assert!(
                matches!(&events[..], [InputEvent::Move { held, .. }] if *held == left),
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
            assert_eq!(bench.held_in_a_move(pos), [MouseButton::Right], "{end:?}");
            assert_eq!(inputs(&bench.let_go(SECONDARY, pos)).len(), 1, "{end:?}");
            assert_eq!(bench.held_in_a_move(pos), [], "{end:?}");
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
        assert!(matches!(&events[..], [InputEvent::Move { held, .. }] if held.is_empty()));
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
            [Action::Request(Request::Restart { browser: None }.at(1))]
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
                assert_eq!(bench.takes(), Takes::Marks);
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
        bench.go_on();
        bench.settle();
        let wide = FrameMeta {
            css_width: 2.0 * CSS.0,
            live: bench.live,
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
        bench.go_on();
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
            glide: false,
        };
        for mode in [Mode::Annotate, Mode::Browse] {
            bench.state.mode = mode;
            bench.view().frozen = (mode == Mode::Annotate).then(|| frozen(1));
            bench.receive(Some(1));
            bench.move_to(bench.at(40.0, 60.0));
            bench.send(wheel.clone());
            bench.state.mode = Mode::Browse;
            bench.go_on();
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
    fn a_region_dragged_over_an_edge_lies_on_the_picture_as_it_is_drawn_and_sent() {
        const BEYOND: f32 = 12.0;
        for (from, to) in [
            ((390.0, 30.0), (390.0 + BEYOND, 100.0)),
            ((30.0, 200.0), (100.0, 200.0 + BEYOND)),
            ((0.0, 30.0), (-BEYOND, 100.0)),
            ((30.0, 0.0), (100.0, -BEYOND)),
            ((388.5, 30.0), (390.0 + BEYOND, 100.0)),
            ((390.0, 200.0), (390.0 + BEYOND, 200.0 + BEYOND)),
            ((200.0, 100.0), (390.0 + BEYOND, 200.0 + BEYOND)),
        ] {
            for pixels_per_css in [0.5, 1.0, 2.0] {
                let mut bench = Bench::annotating(1);
                bench.show_white(pixels_per_css);
                assert!(!bench.has_a_line_on_white());
                let page = bench.page();
                let on_the_page = |(x, y): (f32, f32)| Point::new(page.x + x, page.y + y);
                bench.press(on_the_page(from));
                bench.move_to(on_the_page(to));
                bench.wait(0.02);
                assert!(bench.has_a_line_on_white(), "{from:?} {pixels_per_css}");
                let dragged = bench.preview.marks.drag;
                bench.release(on_the_page(to));
                assert_eq!(bench.preview.marks.drag, dragged, "{from:?}");
                assert!(bench.has_a_line_on_white(), "{from:?} {pixels_per_css}");
                bench.write("余白");
                let added = adds(bench.key(Key::Enter, Modifiers::on_apple()));
                let [(1, MarkRequest::Region(sent), _)] = &added[..] else {
                    panic!("{added:?}");
                };
                assert_eq!(Some(*sent), dragged, "{from:?}");
                assert!(sent.x >= 0.0 && sent.x + sent.width <= CSS.0, "{sent:?}");
                assert!(sent.y >= 0.0 && sent.y + sent.height <= CSS.1, "{sent:?}");
            }
        }
    }

    #[test]
    fn a_thin_element_along_an_edge_is_outlined_on_a_white_picture() {
        let along_the_left = CssRect { width: 2.0, ..PAGE };
        let along_the_top = CssRect {
            height: 2.0,
            ..PAGE
        };
        for thin in [
            along_the_left,
            CssRect {
                x: CSS.0 - 2.0,
                ..along_the_left
            },
            along_the_top,
            CssRect {
                y: CSS.1 - 2.0,
                ..along_the_top
            },
        ] {
            for pixels_per_css in [0.5, 1.0, 2.0] {
                let mut bench = Bench::annotating(1);
                bench.show_white(pixels_per_css);
                let (x, y) = (thin.x + thin.width / 2.0, thin.y + thin.height / 2.0);
                bench.click(bench.at(x as f32, y as f32));
                assert!(!bench.has_a_line_on_white());
                bench.answer(thin);
                assert_eq!(bench.preview.marks.hover, Some(thin));
                assert!(bench.has_a_line_on_white(), "{thin:?} {pixels_per_css}");
            }
        }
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
        let pos = bench.at(150.0, 60.0);
        bench.click(pos);
        bench.write("余白を詰める");
        bench.name_picture(2);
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
    fn a_comment_is_sent_once_and_cleared_when_it_is_answered() {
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
        assert_eq!(bench.comment(), "同じ文");
        bench.end_the_add(1, Asked::Done);
        assert_eq!(bench.comment(), "");
        assert!(bench.preview.display.draft.is_none());
        assert!(bench.tree.is_hidden(bench.preview.editor.row));
    }

    #[test]
    fn a_mark_made_while_the_last_one_is_being_added_survives_its_answer() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("一つ目");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.click(bench.at(10.0, 10.0));
        bench.end_the_add(1, Asked::Done);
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
        bench.end_the_add(1, Asked::Done);
        assert_eq!(bench.comment(), "余白");
        assert_eq!(bench.tree.focused(), Some(bench.preview.editor.comment));
        assert_eq!(adds(bench.key(Key::Enter, Modifiers::on_apple())).len(), 1);
    }

    #[test]
    fn an_earlier_mark_that_is_answered_leaves_the_next_one_with_the_same_comment() {
        let mut bench = Bench::annotating(1);
        bench.add_region("余白");
        bench.add_element(500.0, 200.0);
        bench.end_the_add(1, Asked::Done);
        bench.list(1, 1, Mark::Region(BOX), "余白");
        assert_eq!(bench.comment(), "余白");
        assert!(bench.preview.display.draft.is_some());
        assert!(!bench.tree.is_hidden(bench.preview.editor.row));

        bench.name_picture(2);
        bench.receive(Some(2));
        assert_eq!(bench.comment(), "余白");
        assert_eq!(bench.guidance(), PICTURE_CHANGED);
        bench.add_element(500.0, 200.0);
        bench.end_the_add(2, Asked::Refused);
        assert_eq!(bench.comment(), "余白");
        bench.end_the_add(3, Asked::Done);
        assert_eq!(bench.comment(), "");
        assert!(bench.preview.display.draft.is_none());
    }

    #[test]
    fn marks_with_one_comment_on_nested_elements_are_told_apart_by_their_answers() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(10.0, 10.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.add_element(150.0, 60.0);
        bench.end_the_add(1, Asked::Done);
        bench.list(1, 1, marked_element(PAGE), "余白");
        assert_eq!(bench.comment(), "余白");
        bench.list(2, 1, marked_element(BOX), "余白");
        assert_eq!(bench.comment(), "余白");
        bench.end_the_add(2, Asked::Done);
        assert_eq!(bench.comment(), "");
        assert!(bench.preview.display.draft.is_none());
    }

    #[test]
    fn a_mark_added_after_a_refused_one_is_known_by_its_answer() {
        for list_comes_first in [false, true] {
            let mut bench = Bench::annotating(1);
            bench.click(bench.at(150.0, 60.0));
            bench.write("余白");
            bench.key(Key::Enter, Modifiers::on_apple());
            bench.add_element(150.0, 60.0);
            bench.end_the_add(1, Asked::Refused);
            assert_eq!(bench.comment(), "余白");
            assert!(bench.preview.awaits_an_add());
            if !list_comes_first {
                bench.end_the_add(2, Asked::Done);
            }
            bench.list(7, 1, marked_element(BOX), "余白");
            bench.end_the_add(2, Asked::Done);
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
        bench.end_the_add(1, Asked::Done);
        assert_eq!(bench.comment(), "");
    }

    #[test]
    fn an_annotation_listed_again_after_a_reconnect_does_not_finish_a_mark() {
        let mut bench = Bench::annotating(1);
        bench.list(4, 1, marked_element(BOX), "余白");
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        let view = bench.state.view.take();
        bench.state.added = Asked::Never;
        bench.state.feedback = Feedback::default();
        bench.settle();
        bench.state.view = view;
        bench.list(4, 1, marked_element(BOX), "余白");
        assert_eq!(bench.comment(), "余白");
    }

    #[test]
    fn marks_that_are_never_answered_do_not_keep_the_newest_from_its_answer() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        for _ in 0..40 {
            bench.add_element(150.0, 60.0);
        }
        bench.name_picture(2);
        bench.receive(Some(2));
        bench.add_element(150.0, 60.0);
        assert_eq!(bench.comment(), "余白");
        for earlier in 1..=40 {
            bench.end_the_add(earlier, Asked::Done);
        }
        assert_eq!(bench.comment(), "余白");
        bench.end_the_add(41, Asked::Done);
        assert_eq!(bench.comment(), "");
    }

    #[test]
    fn an_answer_that_came_before_the_next_mark_was_sent_does_not_finish_it() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(10.0, 10.0));
        bench.write("余白");
        bench.key(Key::Enter, Modifiers::on_apple());
        bench.state.selected = Some(7);
        bench.end_the_add(1, Asked::Done);
        assert_eq!(bench.comment(), "");
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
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
        bench.end_the_add(1, Asked::Done);
        assert_eq!(bench.comment(), "余白");
        bench.end_the_add(2, Asked::Done);
        assert_eq!(bench.comment(), "");
    }

    #[test]
    fn a_refused_mark_keeps_its_comment_and_its_outline_and_can_be_sent_again() {
        let pick = |bench: &mut Bench| {
            bench.click(bench.at(150.0, 60.0));
            bench.answer(ICON);
        };
        let drag = |bench: &mut Bench| {
            bench.press(bench.at(100.0, 50.0));
            bench.release(bench.at(300.0, 90.0));
        };
        for mark in [pick as fn(&mut Bench), drag as fn(&mut Bench)] {
            let mut bench = Bench::annotating(1);
            mark(&mut bench);
            bench.write("余白");
            let sent = adds(bench.return_key());
            assert_eq!(sent.len(), 1);
            let outlined = bench.preview.marks.clone();
            assert_ne!(outlined, Marks::default());
            assert!(bench.guidance().contains("追加しています"));
            assert!(!bench.tree.is_enabled(bench.preview.editor.add));

            bench.end_the_add(1, Asked::Refused);
            assert_eq!(bench.comment(), "余白");
            assert_eq!(bench.preview.marks, outlined);
            assert!(bench.guidance().contains("Return で追加します"));
            assert!(bench.tree.is_enabled(bench.preview.editor.add));
            assert_eq!(adds(bench.click_on(bench.preview.editor.add)), sent);
            bench.end_the_add(1, Asked::Done);
            assert_eq!(bench.comment(), "余白");
            bench.end_the_add(2, Asked::Done);
            assert_eq!(bench.comment(), "");
            assert!(bench.preview.display.draft.is_none());
        }
    }

    #[test]
    fn a_mark_whose_connection_is_lost_keeps_its_comment_for_the_next_picture() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        assert_eq!(adds(bench.return_key()).len(), 1);
        bench.end_input(InputEnd::Loss);
        bench.end_the_add(1, |_| Asked::Never);
        bench.state.added = Asked::Never;
        bench.settle();
        assert_eq!(bench.comment(), "余白");
        assert!(!bench.preview.awaits_an_add());

        (bench.state.view, bench.state.lost) = (Some(view()), None);
        bench.name_picture(2);
        bench.receive(Some(2));
        assert_eq!(bench.guidance(), PICTURE_CHANGED);
        assert_eq!(adds(bench.return_key()), []);
        bench.click(bench.at(150.0, 60.0));
        let again = adds(bench.click_on(bench.preview.editor.add));
        assert_eq!((again[0].0, again[0].2.as_str()), (2, "余白"));
    }

    #[test]
    fn a_comment_being_composed_for_the_next_mark_outlives_the_answer_to_the_last_one() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.write("余白");
        assert_eq!(adds(bench.return_key()).len(), 1);
        bench.click(bench.at(10.0, 10.0));
        bench.compose("にほん");
        bench.end_the_add(1, Asked::Done);
        let comment = bench.preview.editor.comment;
        let field = bench.tree.get::<TextField>(comment).unwrap();
        assert_eq!(field.composition().len(), "にほん".len());
        bench.compose("");
        bench.write("日本");
        assert_eq!(bench.comment(), "余白日本");
        assert!(bench.preview.display.draft.is_some());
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
    fn the_view_of_another_freeze_alone_ends_what_was_begun_on_the_last_picture() {
        for is_dragged in [false, true] {
            let mut bench = Bench::annotating(1);
            bench.state.element = Some(element(BOX));
            bench.press(bench.at(150.0, 60.0));
            if is_dragged {
                bench.move_to(bench.at(300.0, 200.0));
                bench.wait(0.02);
                assert!(bench.preview.marks.drag.is_some());
            }
            bench.go_on();
            bench.name_picture(2);
            assert_eq!(bench.preview.display.period(), Period::Nothing);
            assert_eq!(bench.preview.marks, Marks::default());
            assert_eq!(bench.guidance(), "ページの停止を待っています");
            bench.move_to(bench.at(310.0, 210.0));
            assert_eq!(bench.wait(0.1), []);
            assert_eq!(bench.release(bench.at(310.0, 210.0)), []);
            assert_eq!(bench.click(bench.at(150.0, 60.0)), []);
            assert!(bench.preview.display.draft.is_none());
            assert_ne!(bench.tree.focused(), Some(bench.preview.editor.comment));

            bench.receive(Some(2));
            bench.press(bench.at(150.0, 60.0));
            bench.move_to(bench.at(300.0, 200.0));
            bench.release(bench.at(300.0, 200.0));
            let draft = bench.preview.display.draft.as_ref().unwrap();
            assert_eq!(draft.frame, 2);
            assert!(draft.region().is_some());
        }
    }

    #[test]
    fn a_picture_that_overtakes_the_view_of_its_freeze_takes_marks_once_the_view_is_there() {
        let mut bench = Bench::annotating(1);
        bench.press(bench.at(150.0, 60.0));
        bench.move_to(bench.at(300.0, 200.0));
        bench.receive(Some(2));
        assert_eq!(bench.release(bench.at(300.0, 200.0)), []);
        bench.click(bench.at(150.0, 60.0));
        assert!(bench.preview.display.draft.is_none());
        bench.go_on();
        bench.name_picture(2);
        bench.click(bench.at(150.0, 60.0));
        assert_eq!(bench.preview.display.draft.as_ref().unwrap().frame, 2);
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
    fn a_picked_element_keeps_its_own_outline_when_a_hover_took_the_place_of_its_question() {
        let mut bench = Bench::annotating(1);
        bench.rest(bench.at(10.0, 10.0));
        bench.answer(PAGE);
        let asked = questions(&bench.click(bench.at(150.0, 60.0)));
        let [picked] = asked[..] else {
            panic!("{asked:?}");
        };
        near(picked, (150.0, 60.0));
        assert_eq!(questions(&bench.rest(bench.at(280.0, 60.0))), []);
        assert_eq!(bench.preview.marks.hover, None);

        assert_eq!(questions(&bench.leave_the_page()), []);
        bench.answer(ICON);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
        assert_eq!(questions(&bench.rest(bench.at(280.0, 60.0))), []);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
        assert_eq!(questions(&bench.leave_the_page()), []);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
    }

    #[test]
    fn a_picked_element_is_asked_about_again_once_its_comment_is_changed_after_a_refusal() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        assert_eq!(questions(&bench.rest(bench.at(280.0, 60.0))), []);
        bench.another_panel_asks();
        assert_eq!(questions(&bench.write("余白")), []);
        bench.key(Key::Enter, Modifiers::on_apple());
        assert_eq!(questions(&bench.leave_the_page()), []);
        bench.refuse();
        assert_eq!(questions(&bench.write("を詰める")).len(), 1);
        assert_eq!(questions(&bench.write("。")), []);
        bench.answer(ICON);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
    }

    #[test]
    fn a_picked_element_is_outlined_only_once_the_question_about_it_is_answered() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(280.0, 60.0));
        bench.answer(BOX);
        bench.write("余白");
        assert_eq!(bench.preview.marks.hover, Some(BOX));

        assert_eq!(questions(&bench.click(bench.at(150.0, 60.0))).len(), 1);
        assert_eq!(bench.preview.marks.hover, None);
        bench.move_to(bench.at(152.0, 60.0));
        bench.wait(0.02);
        assert_eq!(bench.preview.marks.hover, None);
        let added = adds(bench.key(Key::Enter, Modifiers::on_apple()));
        let [(1, MarkRequest::Element(Target::Point { x, y }), _)] = added[..] else {
            panic!("{added:?}");
        };
        near((x, y), (150.0, 60.0));
        assert_eq!(bench.preview.marks.hover, None);
        bench.answer(ICON);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
    }

    #[test]
    fn an_element_picked_at_another_of_its_points_is_outlined_again_once_that_is_answered() {
        let mut bench = Bench::annotating(1);
        bench.rest(bench.at(280.0, 60.0));
        bench.answer(BOX);
        assert_eq!(questions(&bench.click(bench.at(285.0, 60.0))).len(), 1);
        assert_eq!(bench.preview.marks.hover, None);
        bench.answer(BOX);
        assert_eq!(bench.preview.marks.hover, Some(BOX));
    }

    #[test]
    fn an_element_is_outlined_on_every_side_where_the_host_rounds_the_point_onto_it() {
        let found_at = |(x, y): (f64, f64)| {
            let is_on_the_icon = covers(&ICON, (x.round(), y.round()));
            if is_on_the_icon { ICON } else { DESKTOP_PAGE }
        };
        for act in [Bench::rest as Act, Bench::click as Act] {
            let mut bench = Bench::annotating(1);
            let desktop = FrozenFrame {
                viewport: Viewport::DESKTOP,
                css_width: DESKTOP_PAGE.width,
                css_height: DESKTOP_PAGE.height,
                ..frozen(1)
            };
            bench.view().frozen = Some(desktop);
            let meta = FrameMeta {
                css_width: DESKTOP_PAGE.width,
                css_height: DESKTOP_PAGE.height,
                ..meta(1, Some(1))
            };
            bench.preview.receive(Ok((meta, picture())));
            bench.settle();
            let corner = bench.page();
            act(&mut bench, Point::new(corner.x + 1.0, corner.y + 1.0));
            let page = bench.page();
            let per_css = page.width / DESKTOP_PAGE.width as f32;
            assert!(per_css < 1.0);

            let mut rounded_onto = [0; 4];
            for step in -8..=8 {
                let along = step as f32 / 4.0;
                let (across, down) = (ICON.x as f32 + 20.0, ICON.y as f32 + 20.0);
                let sides = [
                    (ICON.x as f32 + along, down),
                    ((ICON.x + ICON.width) as f32 + along, down),
                    (across, ICON.y as f32 + along),
                    (across, (ICON.y + ICON.height) as f32 + along),
                ];
                for (side, (css_x, css_y)) in sides.into_iter().enumerate() {
                    let pos = Point::new(page.x + css_x * per_css, page.y + css_y * per_css);
                    let asked = questions(&act(&mut bench, pos));
                    let [point] = asked[..] else {
                        panic!("{asked:?}");
                    };
                    let found = found_at(point);
                    rounded_onto[side] += usize::from(found == ICON && !covers(&ICON, point));
                    bench.answer(found);
                    assert_eq!(bench.preview.marks.hover, Some(found), "{point:?}");
                }
            }
            assert!(
                rounded_onto.iter().all(|&count| count > 0),
                "{rounded_onto:?}"
            );
        }
    }

    #[test]
    fn an_element_whose_content_runs_out_of_its_box_is_outlined_where_it_was_pointed_at() {
        for act in [Bench::rest as Act, Bench::click as Act] {
            let mut bench = Bench::annotating(1);
            let below = bench.at(150.0, 120.0);
            assert_eq!(questions(&act(&mut bench, below)).len(), 1);
            bench.answer(BOX);
            assert_eq!(bench.preview.marks.hover, Some(BOX));
        }
    }

    #[test]
    fn an_element_looked_up_in_another_panel_is_not_outlined_as_the_picked_one() {
        let by_button = |bench: &mut Bench| {
            let look_up = bench.tree.insert(bench.tree.root(), Button::new("調べる"));
            bench.settle();
            bench.click_on(look_up);
        };
        let by_return = |bench: &mut Bench| {
            let selector = TextField::new("CSS セレクター", 200.0);
            let selector = bench.tree.insert(bench.tree.root(), selector);
            bench.tree.set_focus(Some(selector));
            bench.key(Key::Enter, Modifiers::on_apple());
        };
        for look_up in [by_button as fn(&mut Bench), by_return as fn(&mut Bench)] {
            for is_answered_before in [false, true] {
                let mut bench = Bench::annotating(1);
                bench.click(bench.at(150.0, 60.0));
                if is_answered_before {
                    bench.answer(ICON);
                }
                let outline = bench.preview.marks.hover;
                look_up(&mut bench);
                bench.another_panel_asks();
                bench.answer(BOX);
                assert_eq!(bench.preview.marks.hover, outline);
                bench.tree.set_focus(Some(bench.preview.editor.comment));
                let asked = questions(&bench.write("余白"));
                assert_eq!(asked.is_empty(), is_answered_before);
                if !is_answered_before {
                    bench.answer(ICON);
                }
                assert_eq!(bench.preview.marks.hover, Some(ICON));
            }
        }
    }

    #[test]
    fn the_same_element_is_outlined_again_on_the_next_picture_once_it_is_answered() {
        let mut bench = Bench::annotating(1);
        bench.rest(bench.at(150.0, 60.0));
        bench.answer(BOX);
        bench.name_picture(2);
        bench.receive(Some(2));
        assert_eq!(inspections(&bench.rest(bench.at(150.0, 60.0))), 1);
        assert_eq!(bench.preview.marks.hover, None);
        bench.answer(BOX);
        assert_eq!(bench.preview.marks.hover, Some(BOX));
    }

    #[test]
    fn the_outline_is_of_the_hovered_or_the_picked_element_in_every_order() {
        #[derive(Clone, Copy, Debug)]
        enum Look {
            Rest(f32),
            Click(f32),
            Leave,
            Answer,
        }
        const LOOKS: [Look; 10] = [
            Look::Rest(10.0),
            Look::Rest(150.0),
            Look::Rest(155.0),
            Look::Rest(280.0),
            Look::Click(10.0),
            Look::Click(150.0),
            Look::Click(155.0),
            Look::Click(280.0),
            Look::Leave,
            Look::Answer,
        ];
        let element_at = |x: f64| {
            let is_under = |rect: &CssRect| covers(rect, (x, 60.0));
            [ICON, BOX, PAGE].into_iter().find(is_under).unwrap()
        };
        let mut bench = Bench::live();
        for order in 0..LOOKS.len().pow(4) {
            bench.start_over();
            bench.state.element = None;
            bench.state.mode = Mode::Annotate;
            bench.name_picture(1);
            bench.receive(Some(1));
            let looks = (0..4).map(|place| LOOKS[order / LOOKS.len().pow(place) % LOOKS.len()]);
            let looks: Vec<Look> = looks.collect();
            let (mut hovered, mut picked, mut question) = (None, None, None);
            let mut answered = None;
            let after = [Look::Answer, Look::Leave, Look::Answer];
            for (place, look) in looks.iter().copied().chain(after).enumerate() {
                let actions = match look {
                    Look::Rest(x) => {
                        hovered = Some(f64::from(x));
                        let actions = bench.rest(bench.at(x, 60.0));
                        assert!(actions.is_empty() || picked.is_none(), "{looks:?}");
                        actions
                    }
                    Look::Click(x) => {
                        (hovered, picked) = (None, Some(f64::from(x)));
                        bench.click(bench.at(x, 60.0))
                    }
                    Look::Leave => {
                        hovered = None;
                        bench.leave_the_page()
                    }
                    Look::Answer => {
                        if let Some((x, _)) = question.take() {
                            bench.answer(element_at(x));
                            answered = Some(x.round());
                        }
                        Vec::new()
                    }
                };
                if let Some(asked) = questions(&actions).last() {
                    (question, answered) = (Some(*asked), None);
                }
                let pointed_at = picked.or(hovered);
                let expected = pointed_at.filter(|_| answered == pointed_at);
                let expected = expected.map(element_at);
                assert_eq!(bench.preview.marks.hover, expected, "{looks:?} at {place}");
                if place >= looks.len() && question.is_none() {
                    assert_eq!(expected, pointed_at.map(element_at), "{looks:?}");
                }
            }
        }
    }

    #[test]
    fn the_pointer_leaves_the_outline_with_the_picked_element_wherever_it_goes() {
        let mut bench = Bench::annotating(1);
        let icon = bench.at(150.0, 60.0);
        let picked = questions(&bench.click(icon));
        bench.answer(ICON);
        bench.write("余白");
        assert_eq!(bench.preview.marks.hover, Some(ICON));

        for (css_x, css_y) in [(280.0, 60.0), (150.0, 60.0), (10.0, 10.0), (150.0, 60.0)] {
            let asked = questions(&bench.rest(bench.at(css_x, css_y)));
            assert_eq!(asked, [], "{css_x}");
            assert_eq!(bench.preview.marks.hover, Some(ICON), "{css_x}");
        }
        let added = adds(bench.return_key());
        let [(1, MarkRequest::Element(Target::Point { x, y }), _)] = added[..] else {
            panic!("{added:?}");
        };
        assert_eq!(picked, [(x, y)]);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
    }

    #[test]
    fn a_button_of_another_panel_that_asks_nothing_leaves_the_question_about_the_pick() {
        let mut bench = Bench::annotating(1);
        let choose_a_pane = bench.insert_button("ペインを選ぶ");
        assert_eq!(questions(&bench.click(bench.at(150.0, 60.0))).len(), 1);
        bench.click_on(choose_a_pane);
        assert_eq!(bench.preview.marks.hover, None);
        bench.answer(ICON);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
        assert_eq!(questions(&bench.wait(1.0)), []);
    }

    #[test]
    fn a_pick_is_asked_about_again_once_the_question_of_another_panel_is_settled() {
        for is_refused in [false, true] {
            for is_being_added in [false, true] {
                let mut bench = Bench::annotating(1);
                let picked = questions(&bench.click(bench.at(150.0, 60.0)));
                if is_being_added {
                    bench.write("余白");
                    assert_eq!(adds(bench.return_key()).len(), 1);
                }
                bench.another_panel_asks();
                assert_eq!(questions(&bench.wake()), []);
                if is_refused {
                    bench.refuse();
                } else {
                    bench.answer(BOX);
                }
                assert_eq!(bench.preview.marks.hover, None);
                assert_eq!(questions(&bench.wake()), picked);
                assert_eq!(questions(&bench.wake()), []);
                bench.answer(ICON);
                assert_eq!(bench.preview.marks.hover, Some(ICON));
                bench.another_panel_asks();
                bench.answer(BOX);
                assert_eq!(questions(&bench.wake()), []);
                assert_eq!(bench.preview.marks.hover, Some(ICON));
            }
        }
    }

    #[derive(Default)]
    struct Peer {
        requests: RefCell<Vec<Request>>,
        taken: RefCell<Vec<u64>>,
        events: RefCell<Vec<LinkEvent>>,
    }

    struct PeerLink(Rc<Peer>);

    impl HostLink for PeerLink {
        fn request(&self, request: Request) -> u64 {
            let mut requests = self.0.requests.borrow_mut();
            requests.push(request);
            requests.len() as u64
        }

        fn frame_taken(&self, seq: u64) {
            self.0.taken.borrow_mut().push(seq);
        }

        fn poll(&self) -> Vec<LinkEvent> {
            self.0.events.take()
        }

        fn reconnect(&self) {}
    }

    #[test]
    fn the_window_tells_the_answer_about_a_pick_from_that_of_another_panel() {
        let peer = Rc::new(Peer::default());
        let link = Box::new(PeerLink(peer.clone()));
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::live(Path::new("/repo"), link, true, Arc::new(|| {}));
        let mut receive = |screen: &mut WebPreview, events: Vec<LinkEvent>| {
            peer.events.borrow_mut().extend(events);
            screen.woken(&mut text);
            screen.prepare(Size::new(1280.0, 860.0), &mut text);
        };
        let session = SessionView {
            frozen: Some(frozen(1)),
            ..view()
        };
        let session = LinkEvent::Session(Box::new(session));
        receive(&mut screen, vec![LinkEvent::Connected, session]);
        screen.state.mode = Mode::Annotate;
        let shown = Ok((meta(1, Some(1)), picture()));
        screen.panels.preview.receive(shown);
        receive(&mut screen, Vec::new());

        let page = screen.panels.preview.display.pointer.borrow().map.unwrap();
        let pos = Point::new(page.rect().x + 75.0, page.rect().y + 30.0);
        let button = PRIMARY;
        for event in [
            Event::PointerDown { pos, button },
            Event::PointerUp { pos, button },
        ] {
            screen.dispatch(event, &mut TextStore::new(Default::default()));
        }
        let asked = |peer: &Peer| -> Vec<Target> {
            let requests = peer.requests.borrow();
            let targets = requests.iter().filter_map(|request| match request {
                Request::Inspect { target } => Some(target.clone()),
                _ => None,
            });
            targets.collect()
        };
        let newest = |peer: &Peer| peer.requests.borrow().len() as u64;
        let answer = |id: u64, rect: CssRect| {
            let result = Ok(Reply::Element(Box::new(element(rect))));
            vec![LinkEvent::Reply { id, result }]
        };
        let (x, y) = page.to_css(pos).unwrap();
        let picked = Target::Point { x, y };
        assert_eq!(asked(&peer), [picked.clone()]);
        let own = newest(&peer);

        let selector = Target::Selector("#buy".into());
        let target = selector.clone();
        screen.perform(Action::Request(Request::Inspect { target }));
        let of_another_panel = newest(&peer);
        receive(&mut screen, answer(own, ICON));
        assert_eq!(screen.panels.preview.marks.hover, None);
        receive(&mut screen, answer(of_another_panel, BOX));
        assert_eq!(screen.panels.preview.marks.hover, None);
        assert_eq!(asked(&peer), [picked.clone(), selector, picked]);
        receive(&mut screen, answer(newest(&peer), ICON));
        assert_eq!(screen.panels.preview.marks.hover, Some(ICON));
        assert_eq!(asked(&peer).len(), 3);
    }

    #[test]
    fn the_window_asks_about_the_element_that_a_new_size_brings_under_the_pointer() {
        let peer = Rc::new(Peer::default());
        let link = Box::new(PeerLink(peer.clone()));
        let mut text = TextStore::new(Default::default());
        let is_called = Arc::new(AtomicBool::new(false));
        let call = is_called.clone();
        let wake = Arc::new(move || call.store(true, Ordering::Relaxed));
        let mut screen = WebPreview::live(Path::new("/repo"), link, true, wake);
        let session = SessionView {
            frozen: Some(frozen(1)),
            ..view()
        };
        let session = LinkEvent::Session(Box::new(session));
        peer.events
            .borrow_mut()
            .extend([LinkEvent::Connected, session]);
        screen.woken(&mut text);
        screen.state.mode = Mode::Annotate;
        let shown = Ok((meta(1, Some(1)), picture()));
        screen.panels.preview.receive(shown);
        screen.woken(&mut text);
        screen.prepare(Size::new(1280.0, 860.0), &mut text);

        let map = |screen: &WebPreview| screen.panels.preview.display.pointer.borrow().map;
        let page = map(&screen).unwrap().rect();
        let pos = Point::new(page.x + 150.0, page.y + 30.0);
        let hear = |screen: &mut WebPreview, text: &mut TextStore| {
            for message in screen.tree.take_messages() {
                screen.handle(message, text);
            }
        };
        let asked = |peer: &Peer| -> Vec<Target> {
            let requests = peer.requests.borrow();
            let targets = requests.iter().filter_map(|request| match request {
                Request::Inspect { target } => Some(target.clone()),
                _ => None,
            });
            targets.collect()
        };
        let target = |screen: &WebPreview| {
            let (x, y) = map(screen).unwrap().to_css(pos).unwrap();
            Target::Point { x, y }
        };
        screen.tree.dispatch(Event::PointerMove { pos }, &mut text);
        hear(&mut screen, &mut text);
        screen.tree.animate(0.1, &mut text);
        hear(&mut screen, &mut text);
        let first = target(&screen);
        assert_eq!(asked(&peer), [first.clone()]);
        let id = peer.requests.borrow().len() as u64;
        let result = Ok(Reply::Element(Box::new(element(BOX))));
        peer.events
            .borrow_mut()
            .push(LinkEvent::Reply { id, result });
        screen.woken(&mut text);
        assert_eq!(screen.panels.preview.marks.hover, Some(BOX));

        is_called.store(false, Ordering::Relaxed);
        screen.prepare(Size::new(1180.0, 860.0), &mut text);
        assert_ne!(target(&screen), first);
        assert_eq!(screen.panels.preview.marks.hover, None);
        assert!(is_called.swap(false, Ordering::Relaxed));
        screen.woken(&mut text);
        screen.prepare(Size::new(1180.0, 860.0), &mut text);
        assert!(!is_called.load(Ordering::Relaxed));
        screen.tree.animate(0.2, &mut text);
        hear(&mut screen, &mut text);
        assert_eq!(asked(&peer), [first, target(&screen)]);
    }

    #[test]
    fn a_refused_question_about_a_pick_is_not_repeated_by_itself() {
        let mut bench = Bench::annotating(1);
        let picked = questions(&bench.click(bench.at(150.0, 60.0)));
        bench.refuse();
        assert_eq!(questions(&bench.wake()), []);
        assert_eq!(questions(&bench.write("余白")), []);
        assert_eq!(bench.preview.marks.hover, None);
        assert_eq!(questions(&bench.click(bench.at(150.0, 60.0))), picked);
        bench.answer(ICON);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
    }

    #[test]
    fn the_element_under_the_pointer_is_outlined_once_the_mark_is_given_up_or_added() {
        let give_up = |bench: &mut Bench| {
            bench.key(Key::Escape, Modifiers::on_apple());
        };
        let add = |bench: &mut Bench| {
            bench.write("余白");
            assert_eq!(adds(bench.return_key()).len(), 1);
            let id = bench.state.feedback.annotations.len() as u64 + 1;
            bench.end_the_add(bench.last_add, Asked::Done);
            bench.list(id, 1, marked_element(ICON), "余白");
        };
        for end in [give_up as fn(&mut Bench), add as fn(&mut Bench)] {
            let mut bench = Bench::annotating(1);
            bench.click(bench.at(150.0, 60.0));
            bench.answer(ICON);
            end(&mut bench);
            assert!(bench.preview.display.draft.is_none());
            assert_eq!(bench.preview.marks.hover, Some(ICON));
            assert_eq!(questions(&bench.wait(0.1)), []);

            bench.click(bench.at(150.0, 60.0));
            let rests_at = bench.at(280.0, 60.0);
            assert_eq!(questions(&bench.rest(rests_at)), []);
            end(&mut bench);
            assert_eq!(bench.preview.marks.hover, None);
            let asked = questions(&bench.wait(0.1));
            let under_the_pointer = bench.preview.display.pointer.borrow().map.unwrap();
            assert_eq!(asked, [under_the_pointer.to_css(rests_at).unwrap()]);
            bench.answer(BOX);
            assert_eq!(bench.preview.marks.hover, Some(BOX));
            assert_eq!(questions(&bench.wait(0.1)), []);
        }
    }

    #[test]
    fn an_element_is_outlined_again_when_the_page_is_back_under_the_pointer() {
        let mut bench = Bench::annotating(1);
        let near_the_edge = bench.at(150.0, 390.0);
        bench.move_to(near_the_edge);
        assert_eq!(questions(&bench.click(near_the_edge)).len(), 1);
        bench.answer(PAGE);
        assert!(!bench.page().contains(near_the_edge));
        assert_eq!(questions(&bench.wait(0.1)), []);
        bench.key(Key::Escape, Modifiers::on_apple());
        assert!(bench.page().contains(near_the_edge));
        assert_eq!(questions(&bench.wait(0.1)), []);
        assert_eq!(bench.preview.marks.hover, Some(PAGE));
    }

    #[test]
    fn the_element_that_comes_under_a_still_pointer_is_outlined_when_the_page_is_placed_anew() {
        let hovering = || {
            let mut bench = Bench::annotating(1);
            let pointer = bench.at(150.0, 60.0);
            bench.rest(pointer);
            bench.answer(ICON);
            assert_eq!(bench.preview.marks.hover, Some(ICON));
            (bench, pointer)
        };

        for (width, found) in [(770.0, BOX), (380.0, PAGE)] {
            let (mut bench, pointer) = hovering();
            bench.widen_to(width - 10.0);
            bench.widen_to(width);
            assert_eq!(bench.preview.marks.hover, None, "{width}");
            let asked = questions(&bench.wait(0.1));
            assert_eq!(asked, [bench.under(pointer).unwrap()], "{width}");
            assert_eq!(bench.preview.marks.hover, None, "{width}");
            bench.answer(found);
            assert_eq!(bench.preview.marks.hover, Some(found), "{width}");
            assert_eq!(questions(&bench.wait(1.0)), [], "{width}");
        }

        let (mut bench, pointer) = hovering();
        bench.widen_to(1100.0);
        assert_eq!(bench.under(pointer), None);
        assert_eq!(bench.preview.marks.hover, None);
        assert_eq!(questions(&bench.wait(1.0)), []);
        bench.widen_to(WINDOW.width);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
        assert_eq!(questions(&bench.wait(1.0)), []);
    }

    #[test]
    fn the_page_that_comes_under_a_pointer_resting_beside_it_is_asked_about() {
        let mut bench = Bench::annotating(1);
        let beside = Point::new(bench.page().x - 20.0, bench.at(0.0, 60.0).y);
        assert_eq!(questions(&bench.rest(beside)), []);
        bench.widen_to(770.0);
        let asked = questions(&bench.wait(0.1));
        assert_eq!(asked, [bench.under(beside).unwrap()]);
        bench.answer(PAGE);
        assert_eq!(bench.preview.marks.hover, Some(PAGE));
    }

    #[test]
    fn the_mark_being_written_is_outlined_in_front_of_the_number_of_another() {
        for left in [102.0, 122.0] {
            let mut bench = Bench::annotating(1);
            bench.show_white(2.0);
            bench.list(1, 1, Mark::Region(BOX), "余白");
            let (from, to) = (bench.at(left, 30.0), bench.at(left + 10.0, 42.0));
            bench.press(from);
            bench.move_to(to);
            bench.wait(0.02);
            assert!(bench.has_its_outline_in_front(), "{left}");
            bench.release(to);
            bench.write("間隔");
            assert!(bench.has_its_outline_in_front(), "{left}");
            let drawn = bench.preview.marks.drag.unwrap();
            let sent = adds(bench.return_key());
            assert_eq!(sent, [(1, MarkRequest::Region(drawn), "間隔".into())]);
        }
    }

    #[test]
    fn a_hovered_or_picked_element_is_outlined_in_front_of_the_number_of_another() {
        let behind_the_number = CssRect {
            x: 102.0,
            y: 30.0,
            width: 10.0,
            height: 12.0,
        };
        let mut bench = Bench::annotating(1);
        bench.show_white(2.0);
        bench.list(1, 1, Mark::Region(BOX), "余白");
        let pointer = bench.at(107.0, 36.0);
        bench.rest(pointer);
        bench.answer(behind_the_number);
        assert_eq!(bench.preview.marks.hover, Some(behind_the_number));
        assert!(bench.has_its_outline_in_front());
        bench.click(pointer);
        assert_eq!(bench.preview.marks.hover, Some(behind_the_number));
        assert!(bench.has_its_outline_in_front());
    }

    #[test]
    fn the_element_under_a_pointer_released_beside_the_page_is_outlined_after_the_region() {
        let over_the_lower_edge = |bench: &Bench| {
            let page = bench.page();
            Point::new(page.x + 150.0, page.bottom() + 4.0)
        };
        let over_the_hint = |bench: &Bench| {
            let hint = bench.tree.window_rect(bench.preview.hint).unwrap();
            Point::new(bench.page().x + 150.0, hint.y + 2.0)
        };
        let over_the_comment = |bench: &Bench| {
            let row = bench.tree.window_rect(bench.preview.editor.row).unwrap();
            Point::new(bench.page().x + 150.0, row.y + 2.0)
        };
        let cases: [(f32, fn(&Bench) -> Point); 3] = [
            (WINDOW.height, over_the_lower_edge),
            (LOW, over_the_hint),
            (LOW, over_the_comment),
        ];
        for (height, end) in cases {
            let mut bench = Bench::annotating(1);
            bench.resize_to(Size::new(WINDOW.width, height));
            bench.click(bench.at(150.0, 60.0));
            bench.answer(ICON);
            let to = end(&bench);
            assert_eq!(bench.under(to), None, "{to:?}");
            bench.press(bench.at(300.0, 200.0));
            bench.move_to(to);
            bench.wait(0.02);
            bench.release(to);
            assert!(bench.preview.marks.drag.is_some(), "{to:?}");
            assert_eq!(questions(&bench.wait(0.2)), [], "{to:?}");
            bench.key(Key::Escape, Modifiers::on_apple());
            let under_the_pointer = bench.under(to).unwrap();
            assert_eq!(questions(&bench.wait(0.1)), [under_the_pointer], "{to:?}");
            bench.answer(PAGE);
            assert_eq!(bench.preview.marks.hover, Some(PAGE), "{to:?}");
            assert_eq!(questions(&bench.wait(1.0)), [], "{to:?}");
        }
    }

    #[test]
    fn the_page_that_comes_under_a_pointer_released_beside_it_is_asked_about() {
        let mut bench = Bench::annotating(1);
        let from = bench.at(300.0, 200.0);
        let to = Point::new(bench.page().right() + 10.0, from.y);
        bench.press(from);
        bench.move_to(to);
        bench.release(to);
        bench.wait(0.2);
        bench.key(Key::Escape, Modifiers::on_apple());
        assert_eq!(questions(&bench.wait(0.2)), []);
        bench.widen_to(1030.0);
        let asked = questions(&bench.wait(0.1));
        assert_eq!(asked, [bench.under(to).unwrap()]);
        bench.answer(PAGE);
        assert_eq!(bench.preview.marks.hover, Some(PAGE));
    }

    #[test]
    fn the_element_that_comes_under_a_pointer_left_on_the_comment_is_outlined() {
        let give_up = |bench: &mut Bench| {
            bench.key(Key::Escape, Modifiers::on_apple());
        };
        let add = |bench: &mut Bench| {
            bench.write("余白");
            assert_eq!(adds(bench.return_key()).len(), 1);
            bench.end_the_add(1, Asked::Done);
            bench.list(1, 1, marked_element(ICON), "余白");
        };
        for end in [give_up as fn(&mut Bench), add as fn(&mut Bench)] {
            let mut bench = Bench::annotating(1);
            bench.resize_to(Size::new(WINDOW.width, LOW));
            bench.click(bench.at(150.0, 60.0));
            bench.answer(ICON);
            let field = bench.tree.window_rect(bench.preview.editor.comment);
            let pointer = Point::new(bench.page().x + 150.0, field.unwrap().y + 2.0);
            bench.rest(pointer);
            bench.click(pointer);
            end(&mut bench);
            assert!(bench.preview.display.draft.is_none());
            let asked = questions(&bench.wait(0.1));
            assert_eq!(asked, [bench.under(pointer).unwrap()]);
            bench.answer(PAGE);
            assert_eq!(bench.preview.marks.hover, Some(PAGE));

            bench.move_to(Point::new(pointer.x, LOW - 1.0));
            assert_eq!(bench.preview.marks.hover, None);
        }
    }

    #[test]
    fn the_element_under_the_pointer_is_outlined_once_a_button_that_marks_nothing_is_released() {
        let mut bench = Bench::annotating(1);
        let (first, last) = (bench.at(150.0, 60.0), bench.at(280.0, 60.0));
        bench.rest(first);
        bench.answer(ICON);
        bench.hold(SECONDARY, first);
        bench.rest(last);
        assert_eq!(bench.preview.marks.hover, None);
        assert_eq!(questions(&bench.let_go(SECONDARY, last)), []);
        assert_eq!(questions(&bench.wait(0.1)), [bench.under(last).unwrap()]);
        bench.answer(BOX);
        assert_eq!(bench.preview.marks.hover, Some(BOX));

        bench.hold(SECONDARY, last);
        bench.rest(first);
        assert_eq!(bench.preview.marks.hover, None);
        let (pos, button) = (last, SECONDARY);
        let up = Event::PointerUp { pos, button };
        assert_eq!(bench.hand_to_the_panel_first(&up), []);
        bench.tree.dispatch(up, &mut bench.text);
        assert_eq!(bench.handle_messages(), []);
        assert_eq!(bench.preview.marks.hover, Some(BOX));
        assert_eq!(questions(&bench.wait(0.1)), []);
    }

    #[test]
    fn a_page_placed_anew_leaves_the_mark_being_written_outlined_and_asks_nothing() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.answer(ICON);
        bench.write("余白");
        bench.widen_to(770.0);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
        assert_eq!(questions(&bench.wait(1.0)), []);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
        let added = adds(bench.return_key());
        let [(1, MarkRequest::Element(Target::Point { x, y }), _)] = added[..] else {
            panic!("{added:?}");
        };
        near((x, y), (150.0, 60.0));
    }

    #[test]
    fn a_region_being_dragged_is_outlined_alone_and_return_adds_no_other_mark() {
        let mut bench = Bench::annotating(1);
        bench.click(bench.at(150.0, 60.0));
        bench.answer(ICON);
        bench.write("余白");
        bench.press(bench.at(300.0, 200.0));
        assert_eq!(bench.preview.marks.hover, Some(ICON));
        bench.move_to(bench.at(400.0, 300.0));
        bench.wait(0.02);
        assert_eq!(bench.preview.marks.hover, None);
        let dragged = bench.preview.marks.drag;
        assert!(dragged.is_some());
        bench.tree.set_focus(Some(bench.preview.editor.comment));
        assert_eq!(adds(bench.return_key()), []);
        bench.release(bench.at(400.0, 300.0));
        assert_eq!(bench.preview.marks.drag, dragged);
        let added = adds(bench.return_key());
        assert_eq!(added[0].1, MarkRequest::Region(dragged.unwrap()));
    }

    #[test]
    fn a_pick_is_asked_about_again_in_the_next_period_on_its_picture() {
        let mut bench = Bench::annotating(1);
        let picked = questions(&bench.click(bench.at(150.0, 60.0)));
        bench.answer(ICON);
        for (mode, asked) in [(Mode::Browse, Vec::new()), (Mode::Annotate, picked)] {
            bench.state.mode = mode;
            bench.settle();
            assert_eq!(bench.preview.marks.hover, None);
            assert_eq!(questions(&bench.wake()), asked);
        }
        assert_eq!(bench.preview.marks.hover, None);
        bench.answer(ICON);
        assert_eq!(bench.preview.marks.hover, Some(ICON));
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
        assert_eq!(inspections(&bench.wait(0.1)), 0);
        bench.click_on(bench.preview.editor.cancel);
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
            let browser = browser.map(Into::into);
            Action::Request(Request::Restart { browser }.at(1))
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
        let restart = Action::Request(Request::Restart { browser: None }.at(1));
        assert_eq!(bench.click_on(ways[0]), [restart]);
        assert_eq!(bench.click_on(ways[1]), [open_again()]);
    }

    #[test]
    fn a_blank_popup_without_a_picture_offers_no_retry_that_would_be_refused() {
        let mut bench = Bench::browsing();
        bench.view().url = "about:blank".into();
        bench.view().load = Load::Failed {
            reason: "no picture".into(),
        };
        bench.settle();
        let widgets = &bench.preview.card_widgets;
        assert_eq!(bench.label(widgets.cause), "no picture");
        assert!(bench.tree.is_hidden(widgets.ways[0]));
    }

    #[test]
    fn a_card_names_what_crashed_in_the_words_of_the_host() {
        for reason in [
            "ページがクラッシュしました",
            "ブラウザが終了しました（終了コード 1）: Trace/BPT trap",
            "ブラウザを起動できません（終了コード 1）: Failed to create a ProcessSingleton",
        ] {
            let mut bench = Bench::browsing();
            let reason = reason.to_owned();
            bench.enter(Phase::Crashed {
                reason: reason.clone(),
            });
            let widgets = &bench.preview.card_widgets;
            assert_eq!(bench.label(widgets.title), "異常終了しました");
            assert_eq!(bench.label(widgets.cause), reason);
        }
    }

    #[test]
    fn a_window_that_cannot_show_pages_says_so_and_sends_no_input() {
        let mut bench = Bench::browsing();
        assert!(bench.preview.surface.placed().is_some());
        bench.state.can_show_pages = false;
        bench.settle();
        let title = bench.label(bench.preview.card_widgets.title);
        assert!(title.contains("macOS だけ"), "{title}");
        assert_eq!(bench.preview.surface.placed(), None);
        assert!(bench.preview.display.pointer.borrow().map.is_none());
        bench.view().load = refused();
        bench.settle();
        let title = bench.label(bench.preview.card_widgets.title);
        assert_eq!(title, "ページを表示できません");
    }

    fn open_again() -> Action {
        let open = Request::Open {
            url: "http://localhost:3000/".into(),
            viewport: None,
        };
        Action::Request(open.at(1))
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
                bench.send(Event::Wheel {
                    pos,
                    delta,
                    glide: false,
                });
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
    #[test]
    fn a_new_drag_goes_on_while_an_old_button_is_still_down() {
        for end in EVERY_END {
            for the_old_one_goes_first in [true, false] {
                let mut bench = Bench::browsing();
                let pos = bench.at(150.0, 60.0);
                bench.hold(SECONDARY, pos);
                bench.end_input(end);
                bench.resume_input(end);
                assert_eq!(inputs(&bench.press(pos)).len(), 1, "{end:?}");
                let left = [MouseButton::Left];
                for further in [10.0, 20.0, 30.0] {
                    let pos = Point::new(pos.x + further, pos.y);
                    assert_eq!(bench.held_in_a_move(pos), left, "{end:?}");
                }
                if the_old_one_goes_first {
                    assert_eq!(bench.let_go(SECONDARY, pos), [], "{end:?}");
                    assert_eq!(bench.held_in_a_move(pos), left, "{end:?}");
                }
                let released = inputs(&bench.release(pos));
                assert!(
                    matches!(
                        released[..],
                        [InputEvent::Release {
                            button: MouseButton::Left,
                            count: 1,
                            ..
                        }]
                    ),
                    "{end:?} {released:?}"
                );
                if !the_old_one_goes_first {
                    bench.move_to(pos);
                    assert_eq!(bench.wait(0.1), [], "{end:?}");
                    assert_eq!(bench.let_go(SECONDARY, pos), [], "{end:?}");
                }
                assert_eq!(bench.held_in_a_move(pos), [], "{end:?}");
            }
        }
    }

    #[test]
    fn a_release_that_never_came_holds_back_only_the_hover_after_a_freeze() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.hold(SECONDARY, pos);
        bench.end_input(InputEnd::Freeze);
        bench.resume_input(InputEnd::Freeze);
        bench.move_to(pos);
        assert_eq!(bench.wait(0.1), []);
        assert_eq!(bench.click_counts(pos), [1, 1]);
        bench.move_to(pos);
        bench.wheel(pos);
        let turned = inputs(&bench.wait(0.1));
        assert!(matches!(turned[..], [InputEvent::Wheel { .. }]));

        let pressed = inputs(&bench.hold(SECONDARY, pos));
        assert!(
            matches!(
                pressed[..],
                [InputEvent::Press {
                    button: MouseButton::Right,
                    count: 1,
                    ..
                }]
            ),
            "{pressed:?}"
        );
        assert_eq!(inputs(&bench.let_go(SECONDARY, pos)).len(), 1);
        assert_eq!(bench.held_in_a_move(pos), []);
    }

    #[test]
    fn a_release_seen_while_the_page_was_frozen_lets_the_pointer_hover_after_it() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.hold(SECONDARY, pos);
        bench.end_input(InputEnd::Freeze);
        assert_eq!(bench.let_go(SECONDARY, pos), []);
        bench.resume_input(InputEnd::Freeze);
        assert_eq!(bench.held_in_a_move(pos), []);
    }

    #[test]
    fn the_next_press_of_a_button_first_sends_the_release_that_never_came() {
        let mut bench = Bench::browsing();
        let (first, last) = (bench.at(150.0, 60.0), bench.at(300.0, 100.0));
        bench.hold(SECONDARY, first);
        assert_eq!(bench.held_in_a_move(last), [MouseButton::Right]);
        let events = inputs(&bench.hold(SECONDARY, first));
        let [
            InputEvent::Release {
                x: released_x,
                y: released_y,
                button: MouseButton::Right,
                count: 1,
                ..
            },
            InputEvent::Press {
                x,
                y,
                button: MouseButton::Right,
                ..
            },
        ] = events[..]
        else {
            panic!("{events:?}");
        };
        near((released_x, released_y), (300.0, 100.0));
        near((x, y), (150.0, 60.0));
        assert_eq!(inputs(&bench.let_go(SECONDARY, first)).len(), 1);
        assert_eq!(bench.held_in_a_move(first), []);
    }

    #[test]
    fn a_press_beside_the_page_holds_back_the_hover_until_it_is_released() {
        for annotates in [false, true] {
            let mut bench = if annotates {
                Bench::annotating(1)
            } else {
                Bench::browsing()
            };
            let page = bench.page();
            let beside = Point::new(page.x - 20.0, page.y + 10.0);
            let pos = bench.at(150.0, 60.0);
            assert_eq!(bench.press(beside), []);
            bench.move_to(pos);
            assert_eq!(bench.wait(0.1), []);
            assert_eq!(bench.release(pos), []);
            bench.move_to(pos);
            let sent = bench.wait(0.1);
            if annotates {
                assert_eq!(inspections(&sent), 1);
            } else {
                let events = inputs(&sent);
                assert!(matches!(&events[..], [InputEvent::Move { held, .. }] if held.is_empty()));
            }
        }
    }

    #[test]
    fn what_waits_when_the_page_is_frozen_is_not_sent_after_it() {
        for this_window_asks in [false, true] {
            for a_frame_is_drawn_meanwhile in [false, true] {
                let mut bench = Bench::browsing();
                let pos = bench.at(150.0, 60.0);
                bench.move_to(pos);
                bench.wheel(pos);
                if this_window_asks {
                    bench.state.mode = Mode::Annotate;
                    bench.settle();
                }
                if a_frame_is_drawn_meanwhile {
                    if !this_window_asks {
                        bench.name_picture(2);
                    }
                    assert_eq!(bench.wait(0.02), []);
                }
                bench.name_picture(2);
                bench.receive(Some(2));
                bench.state.mode = Mode::Browse;
                bench.resume_input(InputEnd::Freeze);
                assert_eq!(bench.wait(0.1), [], "{this_window_asks}");
                assert_eq!(bench.held_in_a_move(pos), []);
            }
        }
    }

    #[test]
    fn an_old_button_does_not_take_the_pointer_from_another_widget() {
        for end in EVERY_END {
            let mut bench = Bench::browsing();
            let elsewhere = bench.tree.insert(bench.tree.root(), Button::new("再開"));
            bench.settle();
            let pos = bench.at(150.0, 60.0);
            bench.hold(SECONDARY, pos);
            bench.end_input(end);
            let rect = bench.tree.window_rect(elsewhere).unwrap();
            let pos = Point::new(rect.x + 5.0, rect.y + 5.0);
            let button = PRIMARY;
            for event in [
                Event::PointerDown { pos, button },
                Event::PointerUp { pos, button },
            ] {
                bench.tree.dispatch(event, &mut bench.text);
            }
            let messages = bench.tree.take_messages();
            let is_a_click = |message: &Message| {
                message.source == elsewhere && message.downcast_ref::<ButtonClicked>().is_some()
            };
            assert!(messages.iter().any(is_a_click), "{end:?}");
        }
    }

    #[derive(Clone, Copy, Debug)]
    enum Unseen {
        Freeze,
        Stop,
        CrashAndLaunch,
    }

    struct SmallHost {
        view: SessionView,
        last_frame: u64,
        outboxes: Vec<Arc<Outbox>>,
    }

    impl SmallHost {
        fn attach(&mut self) -> Arc<Outbox> {
            let outbox = Outbox::new();
            outbox.put_session(self.view.clone());
            self.outboxes.push(outbox.clone());
            outbox
        }

        fn publish(&mut self, change: impl FnOnce(&mut SessionView)) {
            let shown = |view: &SessionView| (view.live, view.frozen.is_some());
            let before = shown(&self.view);
            change(&mut self.view);
            self.view.target += u64::from(shown(&self.view) != before);
            self.view.revision += 1;
            for outbox in &self.outboxes {
                outbox.put_session(self.view.clone());
            }
        }

        fn show_a_frame(&mut self) {
            self.last_frame += 1;
            let shown = FrameMeta {
                live: self.view.live,
                ..meta(
                    self.last_frame,
                    self.view.frozen.as_ref().map(|frozen| frozen.id),
                )
            };
            for outbox in &self.outboxes {
                outbox.put_frame(shown.clone(), Arc::new(Vec::new()));
            }
        }

        fn go_through(&mut self, unseen: Unseen) {
            match unseen {
                Unseen::Freeze => {
                    self.publish(|view| view.frozen = Some(frozen(7)));
                    self.show_a_frame();
                    self.publish(|view| (view.frozen, view.live) = (None, view.live + 1));
                }
                Unseen::Stop => self.publish(|view| view.live += 1),
                Unseen::CrashAndLaunch => {
                    let reason = "ブラウザが終了しました".into();
                    self.publish(|view| view.phase = Phase::Crashed { reason });
                    self.publish(|view| view.phase = Phase::Starting);
                    self.publish(|view| (view.phase, view.live) = (Phase::Ready, view.live + 1));
                }
            }
            self.show_a_frame();
        }
    }

    fn take_out(outbox: &Outbox) -> Vec<Outgoing> {
        let mut taken = Vec::new();
        while let Some(outgoing) = outbox.next(Duration::ZERO) {
            if let Outgoing::Frame(meta, _) = &outgoing {
                outbox.frame_taken(meta.seq);
            }
            taken.push(outgoing);
        }
        taken
    }

    impl Bench {
        fn hear(&mut self, outgoing: Outgoing) {
            match outgoing {
                Outgoing::Session(view) => self.state.view = Some(*view),
                Outgoing::Frame(meta, _) => {
                    self.preview.receive(Ok((meta, picture())));
                }
                Outgoing::Ended { reason } => panic!("{reason}"),
            }
            self.settle();
        }
    }

    fn stretches_named(actions: &[Action]) -> Vec<u64> {
        let live = |action: &Action| match action {
            Action::Request(Request::Input { live, .. }) => *live,
            other => panic!("not an input: {other:?}"),
        };
        actions.iter().map(live).collect()
    }

    #[test]
    fn a_window_that_never_saw_the_end_of_a_stretch_goes_on_with_nothing_begun_before_it() {
        for unseen in [Unseen::Freeze, Unseen::Stop, Unseen::CrashAndLaunch] {
            for frame_comes_first in [false, true] {
                let mut host = SmallHost {
                    view: view(),
                    last_frame: 0,
                    outboxes: Vec::new(),
                };
                let outboxes = [host.attach(), host.attach()];
                host.show_a_frame();
                let [mut first, mut second] = [Bench::live(), Bench::live()];
                for (window, outbox) in [&mut first, &mut second].into_iter().zip(&outboxes) {
                    for outgoing in take_out(outbox) {
                        window.hear(outgoing);
                    }
                    assert_eq!(window.takes(), Takes::Input);
                }
                let pos = second.at(150.0, 60.0);
                assert_eq!(stretches_named(&second.hold(SECONDARY, pos)), [1]);

                host.go_through(unseen);
                for outgoing in take_out(&outboxes[0]) {
                    first.hear(outgoing);
                }
                assert_eq!(first.takes(), Takes::Input);
                let mut left = take_out(&outboxes[1]);
                assert_eq!(left.len(), 2, "{unseen:?}");
                if frame_comes_first {
                    left.reverse();
                }
                for outgoing in left {
                    second.hear(outgoing);
                    second.move_to(second.at(200.0, 60.0));
                    assert_eq!(second.wait(0.1), [], "{unseen:?} {frame_comes_first}");
                }
                let pressed = second.press(pos);
                assert_eq!(stretches_named(&pressed), [2]);
                let left = [MouseButton::Left];
                assert_eq!(second.held_in_a_move(second.at(210.0, 60.0)), left);
                assert_eq!(second.let_go(SECONDARY, pos), []);
                assert_eq!(second.held_in_a_move(second.at(220.0, 60.0)), left);
                assert_eq!(inputs(&second.release(pos)).len(), 1);
                assert_eq!(second.held_in_a_move(pos), []);
            }
        }
    }

    #[test]
    fn a_press_that_the_host_refused_is_followed_by_nothing_in_the_next_stretch() {
        let mut bench = Bench::browsing();
        let (first, last) = (bench.at(150.0, 60.0), bench.at(300.0, 60.0));
        assert_eq!(stretches_named(&bench.press(first)), [1]);
        bench.go_on();
        bench.settle();
        bench.receive(None);
        bench.move_to(last);
        assert_eq!(bench.wait(0.1), []);
        assert_eq!(bench.release(last), []);

        let mut drag = bench.hold(SECONDARY, first);
        bench.move_to(last);
        drag.extend(bench.wait(0.1));
        drag.extend(bench.let_go(SECONDARY, last));
        assert_eq!(stretches_named(&drag), [2, 2, 2]);
        let events = inputs(&drag);
        assert!(
            matches!(
                &events[..],
                [
                    InputEvent::Press { button: MouseButton::Right, held: before, .. },
                    InputEvent::Move { held, .. },
                    InputEvent::Release { button: MouseButton::Right, held: after, .. },
                ] if *held == [MouseButton::Right] && before.is_empty() && after.is_empty()
            ),
            "{events:?}"
        );
    }

    #[test]
    fn a_view_that_merges_a_crash_with_the_next_launch_ends_the_picture_before_it() {
        let mut bench = Bench::browsing();
        let pos = bench.at(150.0, 60.0);
        bench.press(pos);
        bench.move_to(pos);
        bench.state.view = Some(SessionView {
            live: 2,
            revision: 9,
            ..view()
        });
        bench.settle();
        assert_eq!(bench.takes(), Takes::Nothing);
        assert_eq!(bench.wait(0.1), []);
        assert_eq!(bench.release(pos), []);
        assert_eq!(bench.click(pos), []);
        bench.live = 2;
        bench.receive(None);
        assert_eq!(stretches_named(&bench.click(pos)), [2, 2]);
    }

    fn region_with_a_line_on_the_picture(css: (f64, f64), a: (f64, f64), b: (f64, f64)) -> CssRect {
        const PIXELS_OF_THE_LINE: f64 = 2.0;
        let pixel = css.0 / f64::from(picture().width);
        let line = PIXELS_OF_THE_LINE * pixel;
        let ends = |a: f64, b: f64, length: f64| {
            let start = a.min(b).min(length - line - pixel);
            (start, a.max(b).max(start + pixel).max(line + pixel))
        };
        let (left, right) = ends(a.0, b.0, css.0);
        let (top, bottom) = ends(a.1, b.1, css.1);
        CssRect {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }

    mod still_pointer {
        use super::*;

        pub(super) const ONE_PANE: Size = Size::new(800.0, 860.0);
        const TWO_PANES: Size = Size::new(1000.0, 860.0);
        const A_MOMENT: f64 = 0.1;

        pub(super) struct Window {
            pub(super) screen: WebPreview,
            peer: Rc<Peer>,
            pub(super) text: TextStore,
            is_called: Arc<AtomicBool>,
            size: Size,
            pub(super) now: f64,
        }

        impl Window {
            fn connected(size: Size, session: SessionView) -> Self {
                Self::connected_with(TextStore::new(Default::default()), size, session)
            }

            fn connected_with(text: TextStore, size: Size, session: SessionView) -> Self {
                let peer = Rc::new(Peer::default());
                let link = Box::new(PeerLink(peer.clone()));
                let is_called = Arc::new(AtomicBool::new(false));
                let call = is_called.clone();
                let wake = Arc::new(move || call.store(true, Ordering::Relaxed));
                let mut window = Self {
                    screen: WebPreview::live(Path::new("/repo"), link, true, wake),
                    peer,
                    text,
                    is_called,
                    size,
                    now: 0.0,
                };
                let session = LinkEvent::Session(Box::new(session));
                window.receive(vec![LinkEvent::Connected, session]);
                window
            }

            fn marking(size: Size) -> Self {
                Self::marking_with(TextStore::new(Default::default()), size)
            }

            fn marking_with(text: TextStore, size: Size) -> Self {
                let session = SessionView {
                    frozen: Some(frozen(1)),
                    ..view()
                };
                let mut window = Self::connected_with(text, size, session);
                window.screen.state.mode = Mode::Annotate;
                window.show_picture(1);
                window
            }

            fn browsing(size: Size) -> Self {
                Self::browsing_with(TextStore::new(Default::default()), size)
            }

            pub(super) fn browsing_with(text: TextStore, size: Size) -> Self {
                let session = SessionView {
                    can_go_forward: true,
                    ..view()
                };
                let mut window = Self::connected_with(text, size, session);
                window.show(None);
                window
            }

            fn resting_on_the_icon(size: Size) -> (Self, Point) {
                let mut window = Self::marking(size);
                let pointer = window.at(150.0, 60.0);
                window.rest(pointer);
                assert_eq!(window.asked(), [window.under(pointer).unwrap()]);
                window.answer(ICON);
                assert_eq!(window.outline(), Some(ICON));
                (window, pointer)
            }

            fn show_picture(&mut self, id: u64) {
                self.show(Some(id));
            }

            pub(super) fn show(&mut self, frozen: Option<u64>) {
                let live = self.screen.state.view.as_ref().map_or(1, |view| view.live);
                self.show_of_the_stretch(frozen, live);
            }

            pub(super) fn show_of_the_stretch(&mut self, frozen: Option<u64>, live: u64) {
                let meta = FrameMeta {
                    live,
                    ..meta(1, frozen)
                };
                let shown = Ok((meta, picture()));
                self.screen.panels.preview.receive(shown);
                self.receive(Vec::new());
            }

            pub(super) fn receive(&mut self, events: Vec<LinkEvent>) {
                self.receive_without_a_frame(events);
                self.draw();
            }

            fn receive_without_a_frame(&mut self, events: Vec<LinkEvent>) {
                self.peer.events.borrow_mut().extend(events);
                self.screen.woken(&mut self.text);
            }

            pub(super) fn settle(&mut self) {
                self.screen.sync(&mut self.text);
                self.draw();
            }

            pub(super) fn draw(&mut self) {
                self.screen.prepare(self.size, &mut self.text);
                while self.is_called.swap(false, Ordering::Relaxed) {
                    self.screen.woken(&mut self.text);
                    self.screen.prepare(self.size, &mut self.text);
                }
                let left_for_the_next_input = self.screen.tree.take_messages().len();
                assert_eq!(left_for_the_next_input, 0);
            }

            pub(super) fn send(&mut self, event: Event) {
                self.screen.dispatch(event, &mut self.text);
                if self.screen.needs_update(self.size) {
                    self.draw();
                }
            }

            pub(super) fn wait(&mut self, seconds: f64) {
                self.now += seconds;
                self.screen.animate(self.now, &mut self.text);
                self.draw();
            }

            fn rest(&mut self, pos: Point) {
                self.send(Event::PointerMove { pos });
                self.wait(A_MOMENT);
            }

            fn click(&mut self, pos: Point) {
                let button = PRIMARY;
                self.send(Event::PointerDown { pos, button });
                self.send(Event::PointerUp { pos, button });
            }

            pub(super) fn hold(&mut self, button: PointerButton, pos: Point) {
                self.send(Event::PointerDown { pos, button });
            }

            pub(super) fn let_go(&mut self, button: PointerButton, pos: Point) {
                self.send(Event::PointerUp { pos, button });
            }

            pub(super) fn press_key(&mut self, key: Key) {
                let modifiers = Modifiers::on_apple();
                self.send(Event::KeyDown { key, modifiers });
            }

            fn turn_the_wheel(&mut self, pos: Point) {
                let delta = Point::new(0.0, 10.0);
                self.send(Event::Wheel {
                    pos,
                    delta,
                    glide: false,
                });
            }

            fn press_command(&mut self, key: char) {
                let (key, modifiers) = (Key::Char(key), COMMAND);
                self.send(Event::KeyDown { key, modifiers });
            }

            pub(super) fn find(&self, is_it: impl Fn(&UiTree, WidgetId) -> bool) -> WidgetId {
                let tree = &self.screen.tree;
                let mut left: Vec<WidgetId> = tree.root().into_iter().collect();
                while let Some(id) = left.pop() {
                    if is_it(tree, id) {
                        return id;
                    }
                    left.extend(tree.children(id));
                }
                panic!("no such widget");
            }

            fn focus(&mut self, label: &str) {
                let widget = self.find(|tree, id| tree.accessible_label(id) == Some(label));
                self.screen.tree.set_focus(Some(widget));
                assert_eq!(self.screen.tree.focused(), Some(widget), "{label}");
            }

            fn fill_the_side_panel(&mut self) {
                let entry = |seq: u64| ConsoleEntry {
                    seq,
                    level: Level::Info,
                    source: ConsoleSource::Console,
                    text: format!("行 {seq}"),
                    url: None,
                    line: None,
                    column: None,
                    at_ms: 0,
                };
                let state = &mut self.screen.state;
                state.console = (1..=3).map(entry).collect();
                state.feedback.annotations.push(Annotation {
                    id: 1,
                    frame: 1,
                    mark: Mark::Region(BOX),
                    comment: "余白".into(),
                    review: Default::default(),
                });
                state.prompt = Some(Ok(PromptDraft {
                    revision: 0,
                    text: "本文".into(),
                    screenshots: Vec::new(),
                    shortened: false,
                }));
                self.settle();
            }

            fn open_a_sheet_with_a_field(&mut self) {
                let tree = &mut self.screen.tree;
                let sheet = Container::column().width(200.0).height(60.0);
                let corner = Placement::At(Point::new(700.0, 200.0));
                let sheet = tree.open_overlay(sheet, corner, OverlayOptions::MODAL);
                let field = tree.insert(Some(sheet), TextField::new("", 120.0));
                tree.set_focus(Some(field));
                tree.update::<TextField, _>(field, |field, cx| {
                    field.set_text(cx, "本文");
                    field.select(cx, 2 * "本".len()..2 * "本".len());
                });
            }

            fn close_the_sheet(&mut self) {
                let sheet = self.screen.tree.overlays().last().unwrap();
                self.uncover(sheet);
            }

            fn take_without_a_frame(&mut self, event: &Event) {
                self.screen.dispatch(event.clone(), &mut self.text);
            }

            fn turn_at_the_next_place(&mut self) {
                let pos = self.at(170.0, 60.0);
                self.send(Event::PointerMove { pos });
                self.turn_the_wheel(pos);
                self.wait(A_MOMENT);
            }

            fn act_by_assistive_technology(
                &mut self,
                action: accesskit::Action,
                target_node: accesskit::NodeId,
            ) {
                let request = accesskit::ActionRequest {
                    action,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node,
                    data: None,
                };
                let tree = &mut self.screen.tree;
                tree.accessibility_action(&request, &mut self.text);
                for message in tree.take_messages() {
                    self.screen.handle(message, &mut self.text);
                }
            }

            pub(super) fn click_by_assistive_technology(&mut self, target: accesskit::NodeId) {
                self.act_by_assistive_technology(accesskit::Action::Click, target);
                self.draw();
            }

            pub(super) fn focus_by_assistive_technology(&mut self, target: WidgetId) {
                self.act_by_assistive_technology(accesskit::Action::Focus, access_id(target));
                self.draw();
            }

            pub(super) fn button(&self, label: &str) -> WidgetId {
                let has_the_label = |button: &Button| button.label() == label;
                self.find(|tree, id| {
                    !tree.is_hidden(id) && tree.get::<Button>(id).is_some_and(has_the_label)
                })
            }

            fn press_by_assistive_technology(&mut self, label: &str) {
                self.click_by_assistive_technology(access_id(self.button(label)));
            }

            fn focus_the_button(&mut self, label: &str) {
                let button = self.button(label);
                self.screen.tree.set_focus(Some(button));
            }

            pub(super) fn requests(&self) -> std::cell::Ref<'_, Vec<Request>> {
                self.peer.requests.borrow()
            }

            fn sent_while(&mut self, act: impl FnOnce(&mut Self)) -> Vec<Request> {
                let earlier = self.peer.requests.borrow().len();
                act(self);
                self.peer.requests.borrow()[earlier..].to_vec()
            }

            fn show_at_the_scale_of(&mut self, meta: &FrameMeta) {
                let shown = Ok((meta.clone(), picture()));
                self.screen.panels.preview.receive(shown);
                self.receive(Vec::new());
            }

            fn choose_the_side_panel_without_a_frame(&mut self) {
                self.screen.tree.set_focus(Some(self.screen.pane_switch));
                self.press_key(Key::ArrowRight);
                self.take_without_a_frame(&key(Key::Space));
            }

            fn hide_the_page_and_stay_asleep(&mut self) {
                self.choose_the_side_panel_without_a_frame();
                self.screen.prepare(self.size, &mut self.text);
                assert!(self.map().is_none());
            }

            pub(super) fn cover(&mut self, corner: Point, options: OverlayOptions) -> WidgetId {
                let cover = Container::column().width(60.0).height(60.0);
                let tree = &mut self.screen.tree;
                let cover = tree.open_overlay(cover, Placement::At(corner), options);
                self.draw();
                cover
            }

            pub(super) fn uncover(&mut self, cover: WidgetId) {
                self.screen.tree.close_overlay(cover, &mut self.text);
                self.draw();
            }

            fn is_page_in_sight(&self) -> bool {
                self.screen.panels.preview.surface.placed().is_some()
            }

            fn switch_by_keys(&mut self, pane: Pane) {
                let switch = self.screen.pane_switch;
                self.screen.tree.set_focus(Some(switch));
                self.press_key(match pane {
                    Pane::Page => Key::ArrowLeft,
                    Pane::Side => Key::ArrowRight,
                });
                self.press_key(Key::Space);
                assert_eq!(self.map().is_some(), pane == Pane::Page);
            }

            fn switch_by_pointer(&mut self, pane: Pane) {
                let switch = self.screen.tree.window_rect(self.screen.pane_switch);
                let Rect {
                    x,
                    y,
                    width,
                    height,
                } = switch.unwrap();
                let share = match pane {
                    Pane::Page => 0.25,
                    Pane::Side => 0.75,
                };
                let pos = Point::new(x + width * share, y + height / 2.0);
                self.send(Event::PointerMove { pos });
                self.click(pos);
                assert_eq!(self.map().is_some(), pane == Pane::Page);
            }

            fn resize_to(&mut self, size: Size) {
                self.size = size;
                self.draw();
            }

            fn answer_with(&mut self, result: Result<Reply>) {
                let is_a_question = |request: &Request| matches!(request, Request::Inspect { .. });
                let newest = self.peer.requests.borrow().iter().rposition(is_a_question);
                let id = newest.unwrap() as u64 + 1;
                self.receive(vec![LinkEvent::Reply { id, result }]);
            }

            fn answer(&mut self, rect: CssRect) {
                self.answer_with(Ok(Reply::Element(Box::new(element(rect)))));
            }

            fn comment(&self) -> &str {
                self.screen.panels.preview.comment(&self.screen.tree)
            }

            fn refuse_the_newest(&mut self, reason: &str) {
                let id = self.requests().len() as u64;
                let result = Err(Error::new(ErrorCode::Conflict, reason));
                self.receive(vec![LinkEvent::Reply { id, result }]);
            }

            fn shown_notice(&self) -> &str {
                let label = self.screen.status.notice;
                self.screen.tree.accessible_label(label).unwrap_or_default()
            }

            fn asked(&self) -> Vec<(f64, f64)> {
                let requests = self.peer.requests.borrow().clone();
                questions(
                    &requests
                        .into_iter()
                        .map(Action::Request)
                        .collect::<Vec<_>>(),
                )
            }

            pub(super) fn map(&self) -> Option<PageMap> {
                self.screen.panels.preview.display.pointer.borrow().map
            }

            fn under(&self, pos: Point) -> Option<(f64, f64)> {
                self.map()?.to_css(pos)
            }

            fn at(&self, css_x: f32, css_y: f32) -> Point {
                let page = self.map().unwrap().rect();
                let points_per_css = page.width / CSS.0 as f32;
                Point::new(
                    page.x + css_x * points_per_css,
                    page.y + css_y * points_per_css,
                )
            }

            fn outline(&self) -> Option<CssRect> {
                self.screen.panels.preview.marks.hover
            }

            fn shows_nothing_and_asks_nothing(&mut self) {
                let asked = self.asked();
                assert_eq!(self.outline(), None);
                self.wait(1.0);
                assert_eq!(self.outline(), None);
                assert_eq!(self.asked(), asked);
            }

            fn shows_the_icon_and_asks_nothing(&mut self) {
                let asked = self.asked();
                assert_eq!(self.outline(), Some(ICON));
                self.wait(1.0);
                assert_eq!(self.outline(), Some(ICON));
                assert_eq!(self.asked(), asked);
            }

            fn asks_once_about(&mut self, pointer: Point, found: CssRect) {
                let mut expected = self.asked();
                expected.push(self.under(pointer).unwrap());
                assert_eq!(self.outline(), None);
                self.wait(A_MOMENT);
                assert_eq!(self.asked(), expected);
                assert_eq!(self.outline(), None);
                self.answer(found);
                assert_eq!(self.outline(), Some(found));
                self.wait(1.0);
                assert_eq!(self.asked(), expected);
            }
        }

        #[test]
        fn files_go_to_the_place_of_the_drop_and_not_to_that_of_the_entry() {
            let mut window = Window::browsing(TWO_PANES);
            let data = DragData::Files(vec!["/a.png".into()]);
            let pos = window.at(150.0, 60.0);
            let sent = window.sent_while(|window| {
                let entry = Point::default();
                window.send(Event::DragOver {
                    pos: entry,
                    data: data.clone(),
                });
                window.send(Event::Drop { pos, data });
            });
            let [
                Request::Input {
                    event: InputEvent::Drop { x, y, files },
                    ..
                },
            ] = &sent[..]
            else {
                panic!("{sent:?}");
            };
            near((*x, *y), (150.0, 60.0));
            assert_eq!(files[..], [PathBuf::from("/a.png")]);
        }

        #[test]
        fn a_page_is_placed_and_taken_away_under_a_pointer_that_stays() {
            let on_a_page_at = |x: f32| {
                let area = Rect::new(x, 20.0, 390.0, 200.0);
                PageMap::fit(area, CSS.0, CSS.1).unwrap()
            };
            let hovered = |pointer: &Pointer| pointer.hovered();
            let mut pointer = Pointer::default();
            pointer.place(None);
            assert_eq!(hovered(&pointer), None);
            pointer.begin(Period::Marks(1));
            pointer.place(Some(on_a_page_at(10.0)));
            assert_eq!(hovered(&pointer), None);

            assert!(pointer.move_to(Point::new(85.0, 50.0), NO_MODS));
            assert_eq!(pointer.flush(), [Told::Over(Some((150.0, 60.0)))]);
            pointer.place(None);
            assert_eq!(hovered(&pointer), None);
            pointer.place(Some(on_a_page_at(10.0)));
            assert_eq!(hovered(&pointer), Some((150.0, 60.0)));
            pointer.place(Some(on_a_page_at(60.0)));
            near(hovered(&pointer).unwrap(), (50.0, 60.0));

            pointer.begin(Period::Marks(2));
            pointer.place(Some(on_a_page_at(10.0)));
            assert_eq!(hovered(&pointer), None);
        }

        #[test]
        fn a_press_or_something_in_front_of_the_page_ends_the_hover_until_it_is_gone() {
            let area = Rect::new(10.0, 20.0, 390.0, 200.0);
            let at = Point::new(85.0, 50.0);
            let on_the_icon = Some((150.0, 60.0));
            let seen = super::super::Seen {
                at,
                now: 0.0,
                multi_click: (0.4, 4.0),
                mods: NO_MODS,
            };
            let mut pointer = Pointer::default();
            pointer.begin(Period::Marks(1));
            pointer.place(PageMap::fit(area, CSS.0, CSS.1));
            pointer.move_to(at, NO_MODS);
            assert_eq!(
                pointer.pressed(MouseButton::Right, seen),
                [Told::Over(on_the_icon), Told::Over(None)]
            );
            assert_eq!(pointer.given(), []);
            assert_eq!(pointer.hovered(), None);
            assert_eq!(
                pointer.released(MouseButton::Right, seen),
                [Told::Over(on_the_icon)]
            );

            pointer.cover(true);
            assert_eq!(pointer.hovered(), None);
            pointer.begin(Period::Marks(2));
            pointer.move_to(at, NO_MODS);
            assert_eq!(pointer.flush(), [Told::Over(None)]);
            pointer.cover(false);
            assert_eq!(pointer.hovered(), on_the_icon);
        }

        fn refuse_an_address(window: &mut Window) {
            let open = Request::Open {
                url: "file:///etc/hosts".into(),
                viewport: None,
            };
            window.screen.carry_out(vec![Action::Request(open)]);
            window.refuse_the_newest("開けません");
            assert_eq!(window.shown_notice(), "開けません");
        }

        #[test]
        fn the_reason_of_a_refused_address_outlasts_the_pointer_over_a_live_page() {
            let mut window = Window::browsing(ONE_PANE);
            refuse_an_address(&mut window);
            let pos = window.at(150.0, 60.0);
            let moved = window.sent_while(|window| window.rest(pos));
            assert!(matches!(
                moved[..],
                [Request::Input {
                    event: InputEvent::Move { .. },
                    ..
                }]
            ));
            window.refuse_the_newest("動きは届きません");
            assert_eq!(window.shown_notice(), "開けません");
            let turned = window.sent_while(|window| window.turn_at_the_next_place());
            assert!(!turned.is_empty());
            assert_eq!(window.shown_notice(), "開けません");

            window.hold(PRIMARY, pos);
            assert_ne!(window.shown_notice(), "開けません");
            window.refuse_the_newest("押せません");
            assert_eq!(window.shown_notice(), "押せません");
            let released = window.sent_while(|window| window.let_go(PRIMARY, pos));
            assert_eq!(released.len(), 1);
            assert_eq!(window.shown_notice(), "押せません");
            window.press_key(Key::Enter);
            assert_ne!(window.shown_notice(), "押せません");
        }

        #[test]
        fn the_reason_of_a_refused_address_outlasts_the_question_of_a_still_pointer() {
            let mut window = Window::marking(ONE_PANE);
            refuse_an_address(&mut window);
            let pos = window.at(150.0, 60.0);
            let asked = window.sent_while(|window| window.rest(pos));
            assert!(matches!(asked[..], [Request::Inspect { .. }]));
            assert_eq!(window.shown_notice(), "開けません");
            window.answer(ICON);
            assert_eq!(window.shown_notice(), "開けません");
            let next = window.at(20.0, 20.0);
            window.rest(next);
            window.refuse_the_newest("要素がありません");
            assert_eq!(window.shown_notice(), "開けません");
        }

        #[test]
        fn the_reason_of_a_refused_address_outlasts_the_question_about_a_selector() {
            let mut window = Window::browsing(TWO_PANES);
            refuse_an_address(&mut window);
            let views = window.find(|tree, id| {
                let views = tree.get::<SegmentedControl>(id);
                id != window.screen.pane_switch && views.is_some() && tree.is_visible(id)
            });
            window.screen.tree.set_focus(Some(views));
            for key in [Key::ArrowRight, Key::ArrowRight, Key::Space] {
                window.press_key(key);
            }
            window.focus("調べる要素の CSS セレクター");
            window.send(Event::Text("#icon".into()));
            let asked = window.sent_while(|window| window.press_key(Key::Enter));
            assert!(matches!(asked[..], [Request::Inspect { .. }]));
            assert_eq!(window.shown_notice(), "開けません");
            window.refuse_the_newest("要素がありません");
            assert_eq!(window.shown_notice(), "要素がありません");
            window.press_key(Key::Enter);
            window.answer(ICON);
            assert_ne!(window.shown_notice(), "要素がありません");
        }

        #[test]
        fn a_mark_added_by_the_keyboard_ends_the_prompt_that_lacks_it() {
            let mut window = Window::marking(Size::new(1280.0, 1250.0));
            window.screen.show_tab(FEEDBACK_TAB);
            window.fill_the_side_panel();
            window.settle();
            let copy = window.button("コピー");
            assert!(window.screen.tree.is_enabled(copy));
            window.click(window.at(150.0, 60.0));
            window.answer(ICON);
            window.send(Event::Text("2件目".into()));
            let sent = window.sent_while(|window| window.press_key(Key::Enter));
            assert!(matches!(sent[..], [Request::FeedbackAdd { .. }]));
            assert!(window.screen.tree.is_enabled(copy));
            let id = window.requests().len() as u64;
            let annotation = Box::new(Annotation {
                id: 3,
                frame: 1,
                mark: marked_element(ICON),
                comment: "2件目".into(),
                review: Default::default(),
            });
            let result = Ok(Reply::Annotation(annotation));
            window.receive(vec![LinkEvent::Reply { id, result }]);
            assert_eq!(window.comment(), "");
            assert!(!window.screen.tree.is_enabled(copy));
        }

        #[test]
        fn a_stored_mark_ends_the_prompt_of_another_window_before_its_own_notice() {
            let mut window = Window::marking(Size::new(1280.0, 1250.0));
            let notice = |revision| {
                LinkEvent::Session(Box::new(SessionView {
                    revision: revision + 1,
                    feedback_revision: revision,
                    frozen: Some(frozen(1)),
                    ..view()
                }))
            };
            let listed = |revision| {
                Reply::Feedback(Feedback {
                    revision,
                    frames: vec![frozen(1)],
                    annotations: vec![Annotation {
                        id: 2,
                        frame: 1,
                        mark: Mark::Region(BOX),
                        comment: format!("版 {revision}"),
                        review: Default::default(),
                    }],
                })
            };
            let composed = |revision, text: &str| {
                Reply::Prompt(PromptDraft {
                    revision,
                    text: text.into(),
                    screenshots: Vec::new(),
                    shortened: false,
                })
            };
            let reply = |window: &mut Window, id, reply| {
                let result = Ok(reply);
                window.receive(vec![LinkEvent::Reply { id, result }]);
            };
            let offered = |window: &Window| {
                let copy = window.button("コピー");
                let is_shown =
                    |tree: &UiTree, id| tree.accessible_label(id) == Some("送信するプロンプト");
                let prompt = window.find(is_shown);
                let prompt = window.screen.tree.get::<TextView>(prompt).unwrap();
                (
                    window.screen.tree.is_enabled(copy),
                    prompt.text().to_owned(),
                )
            };
            window.screen.show_tab(FEEDBACK_TAB);
            window.settle();
            window.click(window.at(150.0, 60.0));
            window.answer(ICON);
            window.send(Event::Text("Aの追加".into()));
            window.receive(vec![notice(2)]);
            let list = window.requests().len() as u64;
            reply(&mut window, list, listed(2));
            let prompt = window.requests().len() as u64;
            assert_eq!(window.requests().last(), Some(&Request::FeedbackPrompt));
            let sent = window.sent_while(|window| window.press_key(Key::Enter));
            assert!(matches!(sent[..], [Request::FeedbackAdd { .. }]));
            let add = window.requests().len() as u64;
            window.receive(vec![notice(3)]);
            let list = window.requests().len() as u64;
            reply(&mut window, prompt, composed(3, "Bの編集のみ"));
            reply(&mut window, list, listed(3));
            assert_eq!(offered(&window), (true, "Bの編集のみ".into()));

            let annotation = Box::new(Annotation {
                id: 3,
                frame: 1,
                mark: marked_element(ICON),
                comment: "Aの追加".into(),
                review: Default::default(),
            });
            reply(&mut window, add, Reply::Annotation(annotation));
            assert_eq!(window.comment(), "");
            assert_eq!(offered(&window), (false, String::new()));

            let is_a_prompt = |request: &Request| *request == Request::FeedbackPrompt;
            let newest = window.requests().iter().rposition(is_a_prompt);
            let newest = newest.unwrap() as u64 + 1;
            assert!(newest > add);
            reply(&mut window, newest, composed(4, "AとB"));
            window.receive(vec![notice(4)]);
            assert_eq!(offered(&window), (true, "AとB".into()));
        }

        #[test]
        fn the_reason_of_a_refused_mark_stays_with_its_comment_until_it_is_sent_again() {
            let mut window = Window::marking(TWO_PANES);
            let pos = window.at(150.0, 60.0);
            window.rest(pos);
            window.click(pos);
            window.answer(ICON);
            window.send(Event::Text("余白".into()));
            let sent = window.sent_while(|window| window.press_key(Key::Enter));
            assert!(matches!(sent[..], [Request::FeedbackAdd { .. }]));
            window.refuse_the_newest("注釈は 20 件までです");
            let next = window.at(20.0, 20.0);
            window.rest(next);
            window.rest(pos);
            assert_eq!(window.shown_notice(), "注釈は 20 件までです");
            assert_eq!(window.outline(), Some(ICON));
            assert_eq!(window.comment(), "余白");

            let again = window.sent_while(|window| window.press_key(Key::Enter));
            assert_eq!(again, sent);
            assert_ne!(window.shown_notice(), "注釈は 20 件までです");
            let id = window.requests().len() as u64;
            let annotation = Box::new(Annotation {
                id: 2,
                frame: 1,
                mark: marked_element(ICON),
                comment: "余白".into(),
                review: Default::default(),
            });
            let result = Ok(Reply::Annotation(annotation));
            window.receive(vec![LinkEvent::Reply { id, result }]);
            assert_eq!(window.comment(), "");
            assert!(window.screen.panels.preview.display.draft.is_none());
        }

        #[test]
        fn a_mark_that_was_under_way_when_the_connection_was_lost_can_be_made_again() {
            for reconnects_at_once in [false, true] {
                let mut window = Window::marking(TWO_PANES);
                let pos = window.at(150.0, 60.0);
                window.click(pos);
                window.send(Event::Text("余白".into()));
                window.press_key(Key::Enter);
                let id = window.requests().len() as u64;
                let lost = LinkEvent::Lost {
                    reason: "切れました".into(),
                };
                let session = SessionView {
                    frozen: Some(frozen(2)),
                    ..view()
                };
                let mut next = vec![
                    LinkEvent::Connected,
                    LinkEvent::Session(Box::new(session)),
                    LinkEvent::Reply {
                        id,
                        result: Err(Error::new(ErrorCode::Conflict, "古い回答")),
                    },
                ];
                if reconnects_at_once {
                    next.insert(0, lost);
                } else {
                    window.receive(vec![lost]);
                }
                window.receive(next);
                assert_eq!(window.comment(), "余白");
                window.screen.state.mode = Mode::Annotate;
                window.show_picture(2);
                let pos = window.at(150.0, 60.0);
                window.click(pos);
                let again = window.sent_while(|window| window.press_key(Key::Enter));
                let [
                    Request::FeedbackAdd {
                        frame: 2, comment, ..
                    },
                ] = &again[..]
                else {
                    panic!("{again:?}");
                };
                assert_eq!(comment, "余白");
            }
        }

        #[test]
        fn the_outline_is_back_with_the_page_when_the_pane_is_switched_by_keys() {
            let (mut window, pointer) = Window::resting_on_the_icon(ONE_PANE);
            for _ in 0..2 {
                let before = window.under(pointer);
                window.switch_by_keys(Pane::Side);
                window.shows_nothing_and_asks_nothing();
                window.switch_by_keys(Pane::Page);
                assert_eq!(window.under(pointer), before);
                window.shows_the_icon_and_asks_nothing();
            }
        }

        #[test]
        fn a_page_that_is_back_at_another_place_is_asked_about_under_the_pointer() {
            for (width, found) in [(740.0, BOX), (700.0, PAGE)] {
                let (mut window, pointer) = Window::resting_on_the_icon(ONE_PANE);
                let before = window.under(pointer);
                window.switch_by_keys(Pane::Side);
                window.resize_to(Size::new(width, ONE_PANE.height));
                window.shows_nothing_and_asks_nothing();
                window.switch_by_keys(Pane::Page);
                assert_ne!(window.under(pointer), before);
                window.asks_once_about(pointer, found);
            }
        }

        #[test]
        fn a_question_that_is_settled_while_the_page_is_away_counts_when_it_is_back() {
            let asking = || {
                let mut window = Window::marking(ONE_PANE);
                let pointer = window.at(150.0, 60.0);
                window.rest(pointer);
                assert_eq!(window.asked().len(), 1);
                window.switch_by_keys(Pane::Side);
                (window, pointer)
            };
            let (mut window, _) = asking();
            window.answer(ICON);
            window.shows_nothing_and_asks_nothing();
            window.switch_by_keys(Pane::Page);
            window.shows_the_icon_and_asks_nothing();

            let (mut window, pointer) = asking();
            window.answer_with(Err(Error::new(ErrorCode::NotFound, "理由")));
            window.shows_nothing_and_asks_nothing();
            window.switch_by_keys(Pane::Page);
            window.asks_once_about(pointer, ICON);
        }

        #[test]
        fn a_pointer_whose_first_move_still_waits_when_the_pane_is_switched_is_followed() {
            let mut window = Window::marking(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            window.send(Event::PointerMove { pos: pointer });
            window.switch_by_keys(Pane::Side);
            window.shows_nothing_and_asks_nothing();
            window.switch_by_keys(Pane::Page);
            window.asks_once_about(pointer, ICON);
        }

        #[test]
        fn a_pointer_on_the_switch_of_the_panes_outlines_nothing() {
            let (mut window, _) = Window::resting_on_the_icon(ONE_PANE);
            window.switch_by_pointer(Pane::Side);
            window.shows_nothing_and_asks_nothing();
            window.switch_by_pointer(Pane::Page);
            window.shows_nothing_and_asks_nothing();
        }

        #[test]
        fn a_window_that_crosses_the_width_of_two_panes_moves_the_page_under_the_pointer() {
            let mut window = Window::marking(TWO_PANES);
            let pointer = window.at(480.0, 60.0);
            window.rest(pointer);
            window.answer(PAGE);
            assert_eq!(window.outline(), Some(PAGE));
            let first = window.under(pointer);
            window.resize_to(ONE_PANE);
            assert!(!window.screen.tree.is_hidden(window.screen.pane_switch));
            assert_ne!(window.under(pointer), first);
            window.asks_once_about(pointer, BOX);
            window.resize_to(TWO_PANES);
            assert_eq!(window.under(pointer), first);
            window.asks_once_about(pointer, PAGE);
        }

        #[test]
        fn a_window_that_crosses_the_width_of_two_panes_hides_and_shows_the_page() {
            let mut window = Window::marking(ONE_PANE);
            window.switch_by_keys(Pane::Side);
            window.resize_to(TWO_PANES);
            let pointer = window.at(150.0, 60.0);
            window.rest(pointer);
            window.answer(ICON);
            window.resize_to(ONE_PANE);
            assert_eq!(window.map(), None);
            window.shows_nothing_and_asks_nothing();
            window.resize_to(TWO_PANES);
            window.shows_the_icon_and_asks_nothing();
        }

        #[test]
        fn a_popup_or_a_sheet_over_the_pointer_leaves_the_outline_to_what_is_below() {
            for options in [OverlayOptions::MENU, OverlayOptions::MODAL] {
                let (mut window, pointer) = Window::resting_on_the_icon(TWO_PANES);
                let tree = &mut window.screen.tree;
                let cover = Container::column().width(60.0).height(60.0);
                let corner = Point::new(pointer.x - 30.0, pointer.y - 30.0);
                let cover = tree.open_overlay(cover, Placement::At(corner), options);
                window.draw();
                window.shows_nothing_and_asks_nothing();
                window.screen.tree.close_overlay(cover, &mut window.text);
                window.draw();
                window.shows_the_icon_and_asks_nothing();
            }
        }

        #[test]
        fn the_page_moves_under_the_pointer_when_the_last_of_a_comment_without_a_mark_is_deleted() {
            let mut window = Window::marking(ONE_PANE);
            window.click(window.at(150.0, 60.0));
            window.send(Event::Text("余".into()));
            let next = SessionView {
                revision: 2,
                frozen: Some(frozen(2)),
                ..view()
            };
            window.receive(vec![LinkEvent::Session(Box::new(next))]);
            window.show_picture(2);
            let row = window.screen.panels.preview.editor.row;
            assert!(!window.screen.tree.is_hidden(row));

            let pointer = window.at(150.0, 60.0);
            window.rest(pointer);
            window.answer(ICON);
            assert_eq!(window.outline(), Some(ICON));
            window.press_key(Key::Backspace);
            assert!(window.screen.tree.is_hidden(row));
            window.asks_once_about(pointer, BOX);
        }

        #[test]
        fn the_side_panel_is_dragged_without_a_question_until_the_pointer_lies_on_the_page() {
            let (mut window, _) = Window::resting_on_the_icon(TWO_PANES);
            let split = |window: &Window| {
                let pane = window.screen.tree.window_rect(window.screen.side_pane);
                let y = window.at(0.0, 60.0).y;
                Point::new(pane.unwrap().x - 2.0, y)
            };
            let on_the_divider = split(&window);
            let button = PRIMARY;
            window.send(Event::PointerMove {
                pos: on_the_divider,
            });
            window.send(Event::PointerDown {
                pos: on_the_divider,
                button,
            });
            let further = Point::new(on_the_divider.x - 60.0, on_the_divider.y);
            window.send(Event::PointerMove { pos: further });
            assert_ne!(split(&window), on_the_divider);
            window.shows_nothing_and_asks_nothing();
            window.send(Event::PointerUp {
                pos: further,
                button,
            });
            window.shows_nothing_and_asks_nothing();

            let on_the_divider = split(&window);
            window.send(Event::PointerDown {
                pos: on_the_divider,
                button,
            });
            let far = Point::new(150.0, on_the_divider.y);
            window.send(Event::PointerMove { pos: far });
            window.shows_nothing_and_asks_nothing();
            window.send(Event::PointerUp { pos: far, button });
            window.asks_once_about(far, PAGE);
        }

        #[test]
        fn a_window_without_the_focus_keeps_the_outline() {
            let (mut window, _) = Window::resting_on_the_icon(TWO_PANES);
            for held in [COMMAND, Modifiers::default()] {
                window.send(Event::ModifiersChanged(held));
                window.shows_the_icon_and_asks_nothing();
            }
        }

        #[test]
        fn a_press_or_a_release_alone_tells_where_the_pointer_is() {
            let press = |bench: &mut Bench, pos: Point| bench.hold(SECONDARY, pos);
            let release = |bench: &mut Bench, pos: Point| bench.let_go(SECONDARY, pos);
            let acts: [Act; 2] = [press, release];
            for (place, act) in acts.into_iter().enumerate() {
                let mut bench = Bench::annotating(1);
                bench.insert_the_other_pane();
                let pointer = bench.at(150.0, 60.0);
                bench.hold(SECONDARY, pointer);
                bench.hold(MIDDLE, pointer);
                bench.name_picture(2);
                bench.receive(Some(2));
                act(&mut bench, pointer);
                bench.switch_by_keys(Pane::Side);
                for button in [SECONDARY, MIDDLE] {
                    bench.let_go(button, pointer);
                }
                bench.switch_by_keys(Pane::Page);
                let asked = questions(&bench.wait(0.1));
                assert_eq!(asked, [bench.under(pointer).unwrap()], "{place}");
            }
        }

        #[test]
        fn a_pointer_that_left_the_window_is_not_followed() {
            let (mut window, pointer) = Window::resting_on_the_icon(ONE_PANE);
            window.send(Event::PointerLeave);
            window.shows_nothing_and_asks_nothing();
            for pane in [Pane::Side, Pane::Page] {
                window.switch_by_keys(pane);
                window.shows_nothing_and_asks_nothing();
            }
            window.send(Event::PointerMove { pos: pointer });
            window.wait(A_MOMENT);
            window.shows_the_icon_and_asks_nothing();

            for pane in [Pane::Side, Pane::Page] {
                window.switch_by_keys(pane);
            }
            window.send(Event::PointerLeave);
            window.shows_nothing_and_asks_nothing();
        }

        #[test]
        fn a_pointer_that_is_not_heard_of_since_the_next_picture_is_not_followed() {
            let (mut window, pointer) = Window::resting_on_the_icon(ONE_PANE);
            let next = SessionView {
                revision: 2,
                frozen: Some(frozen(2)),
                ..view()
            };
            window.receive(vec![LinkEvent::Session(Box::new(next))]);
            window.show_picture(2);
            for pane in [Pane::Side, Pane::Page] {
                window.switch_by_keys(pane);
                window.shows_nothing_and_asks_nothing();
            }
            window.rest(pointer);
            assert_eq!(window.asked().len(), 2);
        }

        #[test]
        fn a_held_button_that_marks_nothing_takes_the_outline_away_until_it_is_released() {
            for button in [SECONDARY, MIDDLE] {
                let (mut window, pointer) = Window::resting_on_the_icon(ONE_PANE);
                window.hold(button, pointer);
                window.shows_nothing_and_asks_nothing();
                window.let_go(button, pointer);
                window.shows_the_icon_and_asks_nothing();

                window.hold(button, pointer);
                window.resize_to(Size::new(740.0, ONE_PANE.height));
                window.shows_nothing_and_asks_nothing();
                window.let_go(button, pointer);
                window.asks_once_about(pointer, BOX);
            }
        }

        #[test]
        fn a_button_beside_the_first_one_holds_the_outline_back_until_both_are_released() {
            let (mut window, pointer) = Window::resting_on_the_icon(ONE_PANE);
            window.hold(SECONDARY, pointer);
            window.hold(MIDDLE, pointer);
            window.let_go(SECONDARY, pointer);
            window.shows_nothing_and_asks_nothing();
            window.let_go(MIDDLE, pointer);
            window.shows_the_icon_and_asks_nothing();
        }

        #[test]
        fn a_button_pressed_right_after_a_move_holds_the_question_back() {
            let mut window = Window::marking(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            window.send(Event::PointerMove { pos: pointer });
            window.hold(SECONDARY, pointer);
            window.shows_nothing_and_asks_nothing();
            window.let_go(SECONDARY, pointer);
            window.asks_once_about(pointer, ICON);
        }

        #[test]
        fn a_question_that_is_answered_while_a_button_is_held_counts_once_it_is_released() {
            let mut window = Window::marking(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            window.rest(pointer);
            window.hold(SECONDARY, pointer);
            window.answer(ICON);
            window.shows_nothing_and_asks_nothing();
            window.let_go(SECONDARY, pointer);
            window.shows_the_icon_and_asks_nothing();
        }

        #[test]
        fn a_page_that_is_hidden_and_back_under_a_held_button_is_looked_at_once_it_is_released() {
            for (width, questions) in [(TWO_PANES.width, 1), (TWO_PANES.width - 60.0, 2)] {
                let mut window = Window::marking(ONE_PANE);
                window.switch_by_keys(Pane::Side);
                window.resize_to(TWO_PANES);
                let pointer = window.at(150.0, 60.0);
                window.rest(pointer);
                window.answer(ICON);
                window.hold(SECONDARY, pointer);
                window.resize_to(ONE_PANE);
                assert_eq!(window.outline(), None);
                window.resize_to(Size::new(width, TWO_PANES.height));
                window.shows_nothing_and_asks_nothing();
                window.let_go(SECONDARY, pointer);
                window.wait(A_MOMENT);
                assert_eq!(window.asked().len(), questions);
                assert_eq!(window.asked().last().copied(), window.under(pointer));
                window.answer(ICON);
                window.shows_the_icon_and_asks_nothing();
            }
        }

        #[test]
        fn something_in_front_of_another_part_of_the_page_hides_the_outline_with_the_page() {
            for options in [
                OverlayOptions::MENU,
                OverlayOptions::POPOVER,
                OverlayOptions::PASSIVE,
                OverlayOptions::MODAL,
                OverlayOptions::TOOLTIP,
            ] {
                let beside = |pointer: Point| Point::new(pointer.x + 70.0, pointer.y);
                let (mut window, pointer) = Window::resting_on_the_icon(ONE_PANE);
                let cover = window.cover(beside(pointer), options);
                assert!(!window.is_page_in_sight());
                window.shows_nothing_and_asks_nothing();
                window.uncover(cover);
                assert!(window.is_page_in_sight());
                window.shows_the_icon_and_asks_nothing();

                let cover = window.cover(beside(pointer), options);
                window.resize_to(Size::new(740.0, ONE_PANE.height));
                assert!(!window.is_page_in_sight());
                window.shows_nothing_and_asks_nothing();
                window.uncover(cover);
                window.asks_once_about(pointer, BOX);
            }
        }

        #[test]
        fn a_pointer_that_moves_over_a_page_behind_something_else_asks_once_it_is_in_sight() {
            let (mut window, pointer) = Window::resting_on_the_icon(ONE_PANE);
            let corner = Point::new(pointer.x + 70.0, pointer.y);
            let cover = window.cover(corner, OverlayOptions::MENU);
            let next = Point::new(pointer.x + 20.0, pointer.y);
            window.send(Event::PointerMove { pos: next });
            window.shows_nothing_and_asks_nothing();
            window.uncover(cover);
            window.asks_once_about(next, BOX);
        }

        #[test]
        fn a_menu_of_another_panel_that_reaches_the_page_holds_the_question_back() {
            let mut window = Window::marking(Size::new(800.0, 560.0));
            let pointer = window.at(400.0, 100.0);
            window.rest(pointer);
            window.answer(PAGE);
            window.switch_by_keys(Pane::Side);
            let level = window.find(|tree, id| {
                tree.get::<PopUpButton>(id).is_some()
                    && tree.accessible_label(id) == Some("表示するレベル")
            });
            window.screen.tree.set_focus(Some(level));
            window.press_key(Key::Space);
            assert_eq!(window.screen.tree.overlays().count(), 1);
            window.resize_to(Size::new(1000.0, 560.0));
            assert!(window.map().is_some());
            assert!(!window.is_page_in_sight());
            window.shows_nothing_and_asks_nothing();
            window.press_key(Key::Escape);
            assert!(window.is_page_in_sight());
            window.asks_once_about(pointer, PAGE);
        }

        #[test]
        fn what_waits_goes_before_a_request_of_the_toolbar_wherever_the_focus_is() {
            type Focus = fn(&mut Window, Point);
            let on_the_page: Focus = |window, pointer| window.click(pointer);
            let on_the_address: Focus = |window, _| window.press_command('l');
            let nowhere: Focus = |window, _| window.screen.tree.set_focus(None);
            for focus in [on_the_page, on_the_address, nowhere] {
                for (key, expected) in [
                    ('[', HistoryStep::Back),
                    (']', HistoryStep::Forward),
                    ('r', HistoryStep::Reload),
                ] {
                    let mut window = Window::browsing(ONE_PANE);
                    let pointer = window.at(150.0, 60.0);
                    focus(&mut window, pointer);
                    window.wait(A_MOMENT);
                    let sent = window.sent_while(|window| {
                        window.turn_the_wheel(pointer);
                        window.press_command(key);
                    });
                    let [
                        Request::Input {
                            event: InputEvent::Wheel { .. },
                            ..
                        },
                        asked,
                    ] = &sent[..]
                    else {
                        panic!("{sent:?}");
                    };
                    let step = expected;
                    assert_eq!(asked.inside(), &Request::History { step });
                    assert_eq!(window.sent_while(|window| window.wait(A_MOMENT)), []);
                }
            }
        }

        #[test]
        fn what_waits_goes_before_a_button_or_an_address_that_is_entered_by_keys() {
            let mut window = Window::browsing(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            window.focus_the_button("戻る");
            let sent = window.sent_while(|window| {
                window.turn_the_wheel(pointer);
                window.press_key(Key::Space);
            });
            assert!(
                matches!(sent[..], [Request::Input { .. }, Request::History { .. }]),
                "{sent:?}"
            );

            window.press_command('l');
            window.send(Event::Text("http://localhost:4000/".into()));
            let sent = window.sent_while(|window| {
                window.turn_the_wheel(pointer);
                window.press_key(Key::Enter);
            });
            assert!(
                matches!(sent[..], [Request::Input { .. }, Request::Open { .. }]),
                "{sent:?}"
            );
            assert_eq!(window.sent_while(|window| window.wait(A_MOMENT)), []);
        }

        #[test]
        fn what_waits_is_sent_before_the_page_is_frozen_by_a_key() {
            let mut window = Window::browsing(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            window.focus_the_button("注釈");
            let sent = window.sent_while(|window| {
                window.turn_the_wheel(pointer);
                window.press_key(Key::Space);
                window.wait(A_MOMENT);
            });
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert_eq!(turned(&sent[0]), Some(FIRST_TURN));
            assert_eq!(sent[1], Request::Freeze);
        }

        #[test]
        fn assistive_technology_sends_what_waits_before_a_request_and_drops_it_with_the_period() {
            for (label, goes_first) in [("戻る", true), ("注釈", false)] {
                let mut window = Window::browsing(ONE_PANE);
                let pointer = window.at(150.0, 60.0);
                let sent = window.sent_while(|window| {
                    window.turn_the_wheel(pointer);
                    window.press_by_assistive_technology(label);
                    window.wait(A_MOMENT);
                });
                let turns: Vec<_> = sent.iter().map(turned).collect();
                if goes_first {
                    assert_eq!(turns, [Some(FIRST_TURN), None], "{sent:?}");
                } else {
                    assert_eq!(sent, [Request::Freeze]);
                }
            }
        }

        #[test]
        fn a_drag_whose_release_never_came_ends_with_the_next_press_of_its_button() {
            let mut window = Window::marking(ONE_PANE);
            let [from, to] = [(100.0, 50.0), (300.0, 90.0)].map(|(x, y)| window.at(x, y));
            window.hold(PRIMARY, from);
            window.rest(to);
            let is_outlined = |window: &Window| window.screen.panels.preview.marks.drag.is_some();
            assert!(is_outlined(&window));
            let page = window.map().unwrap().rect();
            window.hold(PRIMARY, Point::new(page.x - 20.0, from.y));
            assert!(!is_outlined(&window));
        }

        fn counts_of_the_presses(sent: &[Request]) -> Vec<u32> {
            let count = |request: &Request| match request {
                Request::Input {
                    event: InputEvent::Press { count, .. },
                    ..
                } => Some(*count),
                _ => None,
            };
            sent.iter().filter_map(count).collect()
        }

        fn press_on_a_menu(window: &mut Window, pos: Point) {
            let menu = window.cover(Point::new(0.0, 0.0), OverlayOptions::MENU);
            window.hold(PRIMARY, pos);
            assert!(!window.screen.tree.contains(menu));
        }

        fn press_beside_the_controls(window: &mut Window, _: Point) {
            let pos = Point::new(20.0, ONE_PANE.height - 4.0);
            window.hold(PRIMARY, pos);
        }

        fn press_on_the_address(window: &mut Window, _: Point) {
            let is_the_address = |tree: &UiTree, id| tree.accessible_label(id) == Some("アドレス");
            let field = window.find(is_the_address);
            let Rect { x, y, .. } = window.screen.tree.window_rect(field).unwrap();
            window.hold(PRIMARY, Point::new(x + 5.0, y + 5.0));
        }

        #[test]
        fn a_press_that_the_page_did_not_get_holds_the_moves_over_it_back_until_its_release() {
            let presses: [fn(&mut Window, Point); 3] = [
                press_on_a_menu,
                press_beside_the_controls,
                press_on_the_address,
            ];
            for (place, press) in presses.into_iter().enumerate() {
                for is_released_over_the_page in [true, false] {
                    let mut window = Window::browsing(ONE_PANE);
                    let (first, last) = (window.at(150.0, 60.0), window.at(300.0, 60.0));
                    let sent = window.sent_while(|window| {
                        press(window, first);
                        window.rest(first);
                        window.rest(last);
                        let beside = Point::new(20.0, ONE_PANE.height - 4.0);
                        let released_at = if is_released_over_the_page {
                            last
                        } else {
                            beside
                        };
                        window.let_go(PRIMARY, released_at);
                    });
                    assert_eq!(sent, [], "{place}");
                    let sent = window.sent_while(|window| window.rest(first));
                    let is_a_hover = matches!(&sent[..], [Request::Input { event: InputEvent::Move { held, .. } , ..}] if held.is_empty());
                    assert!(is_a_hover, "{place} {sent:?}");
                }
            }
        }

        #[test]
        fn a_press_between_two_clicks_that_the_page_did_not_get_ends_their_series() {
            let in_the_margin = |window: &mut Window, pos: Point| {
                let page = window.map().unwrap().rect();
                window.hold(PRIMARY, Point::new(page.x - 1.0, pos.y));
            };
            let between: [fn(&mut Window, Point); 4] = [
                press_on_a_menu,
                in_the_margin,
                press_beside_the_controls,
                press_on_the_address,
            ];
            for (place, press_between) in between.into_iter().enumerate() {
                let mut window = Window::browsing(ONE_PANE);
                let page = window.map().unwrap().rect();
                let at = |x: f32| Point::new(page.x + x, page.y + 30.0);
                let sent = window.sent_while(|window| {
                    window.click(at(14.0));
                    window.wait(A_MOMENT);
                    press_between(window, at(20.0));
                    window.let_go(PRIMARY, at(20.0));
                    window.wait(A_MOMENT);
                    window.click(at(17.0));
                });
                assert_eq!(counts_of_the_presses(&sent), [1, 1], "{place}");
                let sent = window.sent_while(|window| window.click(at(17.0)));
                assert_eq!(counts_of_the_presses(&sent), [2], "{place}");
            }
        }

        #[test]
        fn a_press_on_the_button_that_annotates_sends_what_waited_before_it() {
            let mut window = Window::browsing(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            let button = window.button("注釈");
            let button = window.screen.tree.window_rect(button).unwrap();
            let on_the_button = Point::new(button.x + 5.0, button.y + 5.0);
            let mut sent_at_the_press = 0;
            let sent = window.sent_while(|window| {
                window.turn_the_wheel(pointer);
                let earlier = window.requests().len();
                window.hold(PRIMARY, on_the_button);
                sent_at_the_press = window.requests().len() - earlier;
                window.let_go(PRIMARY, on_the_button);
            });
            assert_eq!(sent_at_the_press, 1);
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert_eq!(turned(&sent[0]), Some(FIRST_TURN));
            assert_eq!(sent[1], Request::Freeze);
        }

        fn begin_the_next_stretch(window: &mut Window) {
            window.screen.state.view.as_mut().unwrap().live += 1;
            window.settle();
        }

        #[test]
        fn a_navigation_takes_presses_from_its_first_picture_on_and_keys_without_a_new_click() {
            let mut window = Window::browsing(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            window.click(pointer);
            let sent = window.sent_while(|window| window.press_key(Key::Enter));
            assert_eq!(sent.len(), 1);

            begin_the_next_stretch(&mut window);
            let sent = window.sent_while(|window| {
                window.press_key(Key::Enter);
                window.send(Event::Text("a".into()));
                window.rest(pointer);
                window.turn_the_wheel(pointer);
                window.wait(A_MOMENT);
            });
            assert_eq!(sent, []);
            window.show(None);
            let sent = window.sent_while(|window| {
                window.press_key(Key::Enter);
                window.send(Event::Text("a".into()));
            });
            assert_eq!(sent.len(), 2, "{sent:?}");

            begin_the_next_stretch(&mut window);
            assert_eq!(window.sent_while(|window| window.click(pointer)), []);
            window.show(None);
            let sent = window.sent_while(|window| window.click(pointer));
            let is_of_the_third =
                |request: &Request| matches!(request, Request::Input { live: 3, .. });
            assert!(
                sent.len() == 2 && sent.iter().all(is_of_the_third),
                "{sent:?}"
            );
        }

        #[test]
        fn keys_go_on_without_a_new_click_only_at_the_same_scale() {
            let wide = FrameMeta {
                css_width: WIDE_CSS.0,
                ..meta(1, None)
            };
            let sharp = white(780, 400);
            let shown_next = [
                (meta(1, None), picture(), true),
                (wide, picture(), false),
                (meta(1, None), sharp, false),
            ];
            for (next, image, has_the_same_scale) in shown_next {
                for (raises_the_number, picture_comes_first) in
                    [(false, false), (true, false), (true, true)]
                {
                    let mut window = Window::browsing(ONE_PANE);
                    let pointer = window.at(150.0, 60.0);
                    window.click(pointer);
                    let live = 1 + u64::from(raises_the_number);
                    let next = FrameMeta {
                        live,
                        ..next.clone()
                    };
                    let case = format!("{next:?}, {}, {picture_comes_first}", image.width);
                    if raises_the_number && !picture_comes_first {
                        begin_the_next_stretch(&mut window);
                    }
                    let shown = Ok((next, image.clone()));
                    window.screen.panels.preview.receive(shown);
                    window.receive(Vec::new());
                    if picture_comes_first {
                        begin_the_next_stretch(&mut window);
                    }
                    let sent = window.sent_while(|window| window.press_key(Key::Enter));
                    assert_eq!(sent.len(), usize::from(has_the_same_scale), "{case}");

                    window.click(window.at(150.0, 60.0));
                    let sent = window.sent_while(|window| window.press_key(Key::Enter));
                    let goes_to_it = |request: &Request| matches!(request, Request::Input { live: l, .. } if *l == live);
                    assert!(sent.len() == 1 && sent.iter().all(goes_to_it), "{case}");
                }
            }
        }

        #[test]
        fn a_load_that_this_window_stops_ends_the_drag_under_way() {
            let by_a_press = |window: &mut Window, button: WidgetId| {
                let at = window.screen.tree.window_rect(button).unwrap();
                window.click(Point::new(at.x + 5.0, at.y + 5.0));
            };
            let by_technology = |window: &mut Window, button: WidgetId| {
                window.click_by_assistive_technology(access_id(button));
            };
            let ways: [fn(&mut Window, WidgetId); 2] = [by_a_press, by_technology];
            for (place, press) in ways.into_iter().enumerate() {
                let mut window = Window::browsing(ONE_PANE);
                window.screen.state.view.as_mut().unwrap().load = Load::Loading;
                window.settle();
                let (first, last) = (window.at(150.0, 60.0), window.at(300.0, 60.0));
                window.hold(SECONDARY, first);
                let button = window.button("中止");
                let sent = window.sent_while(|window| press(window, button));
                let step = HistoryStep::Stop;
                assert_eq!(sent.last(), Some(&Request::History { step }), "{place}");

                begin_the_next_stretch(&mut window);
                let sent = window.sent_while(|window| {
                    window.rest(last);
                    window.show(None);
                    window.rest(first);
                    window.let_go(SECONDARY, first);
                });
                assert_eq!(sent, [], "{place}");
                let sent = window.sent_while(|window| window.rest(last));
                assert_eq!(sent.len(), 1, "{place}");
            }
        }

        #[test]
        fn a_button_let_go_right_after_the_page_went_away_takes_the_other_one_with_it() {
            let mut window = Window::browsing(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            window.hold(PRIMARY, pointer);
            window.hold(SECONDARY, pointer);
            let sent = window.sent_while(|window| {
                window.choose_the_side_panel_without_a_frame();
                let layout = Layout::Only(Pane::Side);
                assert_eq!(window.screen.pane, Pane::Side);
                let page = window.screen.page_pane;
                window.screen.tree.set_hidden(page, true);
                window.screen.layout = Some(layout);
                let (pos, button) = (pointer, SECONDARY);
                window.take_without_a_frame(&Event::PointerUp { pos, button });
                window.draw();
                window.let_go(PRIMARY, pointer);
            });
            let [pressed, released] = pressed_and_released(&sent);
            assert_eq!(pressed, []);
            assert_eq!(released, [MouseButton::Right, MouseButton::Left]);
        }

        #[test]
        fn a_turn_goes_before_the_drag_that_leaves_the_page_in_the_same_frame() {
            for leaves_the_area in [false, true] {
                let mut window = Window::browsing(ONE_PANE);
                let pointer = window.at(150.0, 60.0);
                window.hold(PRIMARY, pointer);
                let page = window.map().unwrap().rect();
                let area = window.screen.panels.preview.area;
                let area = window.screen.tree.window_rect(area).unwrap();
                let pos = Point::new(
                    pointer.x,
                    if leaves_the_area {
                        window.size.height - 4.0
                    } else {
                        page.bottom() + 3.0
                    },
                );
                assert!(!page.contains(pos));
                assert_eq!(area.contains(pos), !leaves_the_area);
                let sent = window.sent_while(|window| {
                    window.turn_the_wheel(pointer);
                    window.send(Event::PointerMove { pos });
                    window.wait(A_MOMENT);
                });
                assert_eq!(turned(&sent[0]), Some(FIRST_TURN), "{sent:?}");
                let [
                    _,
                    Request::Input {
                        event: InputEvent::Move { x, y, held, .. },
                        ..
                    },
                ] = &sent[..]
                else {
                    panic!("{sent:?}");
                };
                near((*x, *y), (150.0, CSS.1));
                assert_eq!(*held, [MouseButton::Left]);
            }
        }

        #[test]
        fn a_move_and_the_turns_that_wait_go_in_the_order_in_which_the_last_of_each_was_made() {
            #[derive(Clone, Copy)]
            enum Done {
                Move(f32),
                Turn(f32),
                Hold(Modifiers),
            }
            let plain = Modifiers::on_apple();
            for (done, expected) in [
                (
                    &[Done::Move(150.0), Done::Turn(150.0)][..],
                    &["move 150", "turn 150 by -20"][..],
                ),
                (
                    &[Done::Turn(150.0), Done::Move(170.0)],
                    &["turn 150 by -20", "move 170"],
                ),
                (
                    &[Done::Move(150.0), Done::Turn(150.0), Done::Move(170.0)],
                    &["turn 150 by -20", "move 170"],
                ),
                (
                    &[Done::Turn(150.0), Done::Move(170.0), Done::Turn(170.0)],
                    &["move 170", "turn 170 by -40"],
                ),
                (
                    &[
                        Done::Turn(150.0),
                        Done::Move(170.0),
                        Done::Hold(COMMAND),
                        Done::Turn(170.0),
                    ],
                    &["turn 150 by -20", "move 170", "turn 170 by -20"],
                ),
                (
                    &[
                        Done::Turn(150.0),
                        Done::Hold(COMMAND),
                        Done::Turn(150.0),
                        Done::Hold(plain),
                        Done::Move(170.0),
                    ],
                    &["turn 150 by -20", "turn 150 by -20", "move 170"],
                ),
            ] {
                for is_held in [false, true] {
                    let mut window = Window::browsing(ONE_PANE);
                    if is_held {
                        window.hold(PRIMARY, window.at(150.0, 60.0));
                    }
                    let mut sent = window.sent_while(|window| {
                        for step in done {
                            match *step {
                                Done::Move(css_x) => {
                                    let pos = window.at(css_x, 60.0);
                                    window.send(Event::PointerMove { pos });
                                }
                                Done::Turn(css_x) => window.turn_the_wheel(window.at(css_x, 60.0)),
                                Done::Hold(keys) => window.send(Event::ModifiersChanged(keys)),
                            }
                        }
                        window.wait(A_MOMENT);
                        window
                            .screen
                            .tree
                            .set_hidden(window.screen.panels.preview.area, true);
                        window.settle();
                    });
                    sent.retain(|request| !leaves_the_page(request));
                    let last = |request: &Request| match request {
                        Request::Input {
                            event:
                                InputEvent::Move { x, .. }
                                | InputEvent::Wheel { x, .. }
                                | InputEvent::Release { x, .. },
                            ..
                        } => x.round(),
                        _ => panic!("{request:?}"),
                    };
                    if is_held {
                        let release = sent.pop().unwrap();
                        assert_eq!(released_at(&release), Some(last(&sent[sent.len() - 1])));
                    }
                    let words: Vec<String> = sent
                        .iter()
                        .map(|request| match turned(request) {
                            Some([x, _, by]) => format!("turn {x} by {by}"),
                            None => format!("move {}", last(request)),
                        })
                        .collect();
                    assert_eq!(words, expected, "held: {is_held}");
                }
            }
        }

        fn released_at(request: &Request) -> Option<f64> {
            match request {
                Request::Input {
                    event: InputEvent::Release { x, .. },
                    ..
                } => Some(x.round()),
                _ => None,
            }
        }

        fn segment(window: &Window, label: &str) -> usize {
            let control = window.find(|tree, id| tree.accessible_label(id) == Some(label));
            let control = window.screen.tree.get::<SegmentedControl>(control).unwrap();
            control
                .selected()
                .iter()
                .position(|chosen| *chosen)
                .unwrap()
        }

        #[test]
        fn a_size_that_the_arrows_chose_is_taken_by_the_space_after_it() {
            const DESKTOP_SEGMENT: usize = 2;
            let nothing: fn(&mut Window) = nothing;
            let a_turn: fn(&mut Window) = |window| window.turn_the_wheel(window.at(150.0, 60.0));
            let a_view_of_the_same_size: fn(&mut Window) = |window| {
                window.receive(vec![LinkEvent::Session(Box::new(SessionView {
                    revision: 2,
                    viewport: Viewport::DESKTOP,
                    title: "別の題名".into(),
                    ..view()
                }))]);
            };
            let viewport = Viewport::TABLET;
            for (arrow, expected) in [
                (Key::ArrowLeft, Request::SetViewport { viewport }),
                (
                    Key::ArrowRight,
                    Request::Resize {
                        width: None,
                        height: None,
                    },
                ),
            ] {
                for between in [nothing, a_turn, a_view_of_the_same_size] {
                    let session = SessionView {
                        viewport: Viewport::DESKTOP,
                        ..view()
                    };
                    let mut window = Window::connected(ONE_PANE, session);
                    window.show(None);
                    window.focus("画面サイズ");
                    window.wait(A_MOMENT);
                    let mut sent = window.sent_while(|window| {
                        window.press_key(arrow);
                        between(window);
                        window.press_key(Key::Space);
                    });
                    sent.retain(|request| turned(request).is_none());
                    assert_eq!(sent, std::slice::from_ref(&expected), "{arrow:?}");
                    assert_eq!(segment(&window, "画面サイズ"), DESKTOP_SEGMENT);
                }
            }
        }

        fn labels_of_the_widgets_that_a_sync_changes(window: &mut Window) -> Vec<String> {
            let shift = Modifiers {
                shift: true,
                ..Modifiers::on_apple()
            };
            let selecting = |key| Event::KeyDown {
                key,
                modifiers: shift,
            };
            let events = [
                key(Key::End),
                key(Key::ArrowLeft),
                key(Key::ArrowLeft),
                selecting(Key::ArrowLeft),
                key(Key::ArrowRight),
                key(Key::ArrowDown),
                key(Key::ArrowUp),
                Event::Text("7".into()),
                key(Key::Home),
                selecting(Key::ArrowRight),
                key(Key::ArrowRight),
            ];
            let (mut walked, mut labels) = (Vec::new(), Vec::new());
            loop {
                window.screen.tree.focus_next(false);
                let focused = window.screen.tree.focused().unwrap();
                if walked.contains(&focused) {
                    return labels;
                }
                walked.push(focused);
                for event in &events {
                    window.screen.tree.set_focus(Some(focused));
                    window.send(event.clone());
                    window.draw();
                    let drawn = window.screen.tree.display_list().commands().to_vec();
                    window.settle();
                    if window.screen.tree.display_list().commands() != drawn {
                        let label = window.screen.tree.accessible_label(focused);
                        labels.push(format!("{event:?} in {label:?} {focused:?}"));
                    }
                }
            }
        }

        #[test]
        fn a_sync_without_news_leaves_every_widget_as_the_last_key_left_it() {
            let with_a_custom_size = || SessionView {
                viewport: Viewport {
                    custom: true,
                    ..viewport()
                },
                ..view()
            };
            let without_a_browser = || SessionView {
                phase: Phase::NoBrowser {
                    searched: Vec::new(),
                },
                ..view()
            };
            let with_a_comment = || {
                let mut window = Window::marking(ONE_PANE);
                window.click(window.at(100.0, 50.0));
                window.send(Event::Text("余白".into()));
                window
            };
            let beside_the_side_panel = |tab: usize| {
                let mut window = Window::browsing(TWO_PANES);
                window.fill_the_side_panel();
                window.screen.show_tab(tab);
                window.screen.state.selected = Some(1);
                window.settle();
                window
            };
            for (mut window, has) in [
                (Window::browsing(ONE_PANE), "画面サイズ"),
                (Window::connected(ONE_PANE, with_a_custom_size()), "幅"),
                (
                    Window::connected(ONE_PANE, without_a_browser()),
                    "ブラウザの実行ファイル",
                ),
                (with_a_comment(), "注釈のコメント"),
                (beside_the_side_panel(0), "コンソールの絞り込み"),
                (
                    beside_the_side_panel(FEEDBACK_TAB),
                    "選択した注釈のコメント",
                ),
            ] {
                let widget = window.find(|tree, id| tree.accessible_label(id) == Some(has));
                assert!(window.screen.tree.is_visible(widget), "{has}");
                let changed = labels_of_the_widgets_that_a_sync_changes(&mut window);
                assert_eq!(changed, [""; 0], "beside {has}");
            }
        }

        const FIRST_TURN: [f64; 3] = [150.0, 60.0, -20.0];
        const NEXT_TURN: [f64; 3] = [170.0, 60.0, -20.0];

        fn turned(request: &Request) -> Option<[f64; 3]> {
            match request {
                Request::Input {
                    event: InputEvent::Wheel { x, y, dy, .. },
                    ..
                } => Some([x.round(), y.round(), dy.round()]),
                _ => None,
            }
        }

        fn key(key: Key) -> Event {
            let modifiers = Modifiers::on_apple();
            Event::KeyDown { key, modifiers }
        }

        fn chord(key: char) -> Event {
            let (key, modifiers) = (Key::Char(key), COMMAND);
            Event::KeyDown { key, modifiers }
        }

        fn nothing(_: &mut Window) {}

        fn on_the_page(window: &mut Window) {
            window.click(window.at(150.0, 60.0));
        }

        fn in_the_address(window: &mut Window) {
            window.press_command('l');
        }

        fn nowhere(window: &mut Window) {
            window.screen.tree.set_focus(None);
        }

        struct Place {
            name: &'static str,
            size: Size,
            focus: fn(&mut Window),
            open_after_the_turn: fn(&mut Window),
            key_used_in_silence: Event,
            key_used_with_a_message: Event,
            key_not_used: Event,
            leave: fn(&mut Window),
        }

        impl Place {
            fn new(
                name: &'static str,
                size: Size,
                focus: fn(&mut Window),
                keys: [Event; 3],
            ) -> Self {
                let [key_used_in_silence, key_used_with_a_message, key_not_used] = keys;
                Self {
                    name,
                    size,
                    focus,
                    open_after_the_turn: nothing,
                    key_used_in_silence,
                    key_used_with_a_message,
                    key_not_used,
                    leave: nothing,
                }
            }

            fn window(&self, text: TextStore) -> Window {
                let mut window = Window::browsing_with(text, self.size);
                window.fill_the_side_panel();
                (self.focus)(&mut window);
                window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                window.wait(A_MOMENT);
                window
            }

            fn emits_a_message(&self, event: &Event, text: TextStore) -> (bool, TextStore) {
                let mut window = self.window(text);
                (self.open_after_the_turn)(&mut window);
                let tree = &mut window.screen.tree;
                let nothing_new = Event::ModifiersChanged(Modifiers::on_apple());
                tree.dispatch(nothing_new, &mut window.text);
                tree.take_messages();
                tree.dispatch(event.clone(), &mut window.text);
                (!tree.take_messages().is_empty(), window.text)
            }
        }

        fn every_place_beside_the_comment() -> Vec<Place> {
            let on_the_width: fn(&mut Window) = |window| window.focus("幅");
            let on_a_button: fn(&mut Window) = |window| window.focus_the_button("戻る");
            let on_the_switch_of_the_panes: fn(&mut Window) = |window| {
                window.focus("表示するペイン");
                window.press_key(Key::ArrowRight);
            };
            let on_the_list: fn(&mut Window) = |window| {
                window.focus("コンソール");
                window.press_key(Key::ArrowDown);
                window.press_key(Key::ArrowUp);
            };
            let in_a_menu: fn(&mut Window) = |window| {
                window.focus("表示するレベル");
                for key in [Key::Space, Key::ArrowDown, Key::ArrowDown] {
                    window.press_key(key);
                }
                assert_eq!(window.screen.tree.overlays().count(), 1);
            };
            let in_the_prompt: fn(&mut Window) = |window| {
                window.screen.show_tab(FEEDBACK_TAB);
                window.draw();
                window.focus("送信するプロンプト");
            };
            let in_the_filter: fn(&mut Window) = |window| {
                window.focus("コンソールの絞り込み");
                window.send(Event::Text("行".into()));
            };
            let unused = || key(Key::F5);
            vec![
                Place::new(
                    "the page",
                    ONE_PANE,
                    on_the_page,
                    [key(Key::Char('a')), key(Key::ArrowDown), chord('k')],
                ),
                Place::new(
                    "the address",
                    ONE_PANE,
                    in_the_address,
                    [key(Key::ArrowLeft), key(Key::Backspace), unused()],
                ),
                Place::new(
                    "a side of the size",
                    ONE_PANE,
                    on_the_width,
                    [key(Key::ArrowLeft), key(Key::Backspace), unused()],
                ),
                Place::new(
                    "a button",
                    ONE_PANE,
                    on_a_button,
                    [key(Key::Tab), key(Key::Space), unused()],
                ),
                Place {
                    leave: |window| {
                        if window.map().is_none() {
                            window.switch_by_keys(Pane::Page);
                        }
                    },
                    ..Place::new(
                        "the switch of the panes",
                        ONE_PANE,
                        on_the_switch_of_the_panes,
                        [key(Key::ArrowRight), key(Key::Space), unused()],
                    )
                },
                Place::new(
                    "a list",
                    TWO_PANES,
                    on_the_list,
                    [key(Key::ArrowUp), key(Key::ArrowDown), unused()],
                ),
                Place {
                    leave: |window| window.press_key(Key::Escape),
                    ..Place::new(
                        "an open menu",
                        TWO_PANES,
                        in_a_menu,
                        [key(Key::ArrowDown), key(Key::Enter), unused()],
                    )
                },
                Place {
                    open_after_the_turn: Window::open_a_sheet_with_a_field,
                    leave: Window::close_the_sheet,
                    ..Place::new(
                        "an open sheet",
                        TWO_PANES,
                        nowhere,
                        [key(Key::ArrowLeft), key(Key::Backspace), unused()],
                    )
                },
                Place::new(
                    "the text of the prompt",
                    TWO_PANES,
                    in_the_prompt,
                    [key(Key::ArrowRight), key(Key::Delete), unused()],
                ),
                Place::new(
                    "a field of the debug panel",
                    TWO_PANES,
                    in_the_filter,
                    [key(Key::ArrowLeft), key(Key::Backspace), unused()],
                ),
                Place::new(
                    "nowhere",
                    ONE_PANE,
                    nowhere,
                    [key(Key::Tab), chord('l'), unused()],
                ),
            ]
        }

        fn the_key_parts_two_turns(place: &Place, key: &Event, text: TextStore) -> TextStore {
            let story = format!("{key:?} in {}", place.name);
            let mut window = place.window(text);
            let pointer = window.at(150.0, 60.0);
            window.turn_the_wheel(pointer);
            (place.open_after_the_turn)(&mut window);
            let sent = window.sent_while(|window| window.take_without_a_frame(key));
            let turns: Vec<_> = sent.iter().map(turned).collect();
            assert_eq!(turns.first(), Some(&Some(FIRST_TURN)), "{story}: {sent:?}");
            assert_eq!(turns.iter().flatten().count(), 1, "{story}: {sent:?}");

            window.draw();
            (place.leave)(&mut window);
            window.send(Event::ModifiersChanged(Modifiers::on_apple()));
            let sent = window.sent_while(Window::turn_at_the_next_place);
            assert_eq!(sent.len(), 2, "{story}: {sent:?}");
            let Request::Input {
                event: InputEvent::Move { x, y, .. },
                ..
            } = sent[0]
            else {
                panic!("{story}: {sent:?}");
            };
            near((x, y), (170.0, 60.0));
            assert_eq!(turned(&sent[1]), Some(NEXT_TURN), "{story}");
            window.text
        }

        #[test]
        fn the_left_arrow_in_the_address_and_tab_nowhere_part_two_turns() {
            let places = every_place_beside_the_comment();
            let mut text = TextStore::new(Default::default());
            for (name, pressed) in [("the address", Key::ArrowLeft), ("nowhere", Key::Tab)] {
                let place = places.iter().find(|place| place.name == name).unwrap();
                text = the_key_parts_two_turns(place, &key(pressed), text);
            }
        }

        #[test]
        fn a_turn_before_a_key_arrives_at_once_and_the_next_one_alone_wherever_the_focus_is() {
            let mut text = TextStore::new(Default::default());
            for place in every_place_beside_the_comment() {
                for (key, emits_a_message) in [
                    (&place.key_used_in_silence, false),
                    (&place.key_used_with_a_message, true),
                    (&place.key_not_used, false),
                ] {
                    let (emitted, reused) = place.emits_a_message(key, text);
                    assert_eq!(emitted, emits_a_message, "{key:?} in {}", place.name);
                    text = the_key_parts_two_turns(&place, key, reused);
                }
            }
        }

        #[test]
        fn a_drag_before_a_key_in_the_comment_is_followed_at_once() {
            for (key, emits_a_message) in [
                (key(Key::ArrowLeft), false),
                (key(Key::Backspace), true),
                (key(Key::F5), false),
            ] {
                let mut window = Window::marking(ONE_PANE);
                window.click(window.at(100.0, 50.0));
                window.send(Event::Text("余白".into()));
                let [from, first, next] =
                    [(100.0, 50.0), (300.0, 90.0), (400.0, 130.0)].map(|(x, y)| window.at(x, y));
                window.hold(PRIMARY, from);
                window.focus("注釈のコメント");
                window.wait(A_MOMENT);
                let rounded = |rect: CssRect| {
                    [rect.x, rect.y, rect.width, rect.height].map(|side| side.round())
                };
                let region = |window: &Window| window.screen.panels.preview.marks.drag.map(rounded);
                assert_eq!(region(&window), None);
                let to = |x: f64, y: f64| Some([100.0, 50.0, x - 100.0, y - 50.0]);
                window.send(Event::PointerMove { pos: first });
                window.take_without_a_frame(&key);
                assert_eq!(region(&window), to(300.0, 90.0), "{key:?}");
                let comment = window.screen.panels.preview.comment(&window.screen.tree);
                assert_eq!(comment != "余白", emits_a_message, "{key:?}");
                window.send(Event::PointerMove { pos: next });
                assert_eq!(region(&window), to(300.0, 90.0), "{key:?}");
                window.wait(A_MOMENT);
                assert_eq!(region(&window), to(400.0, 130.0), "{key:?}");
            }
        }

        fn text_and_a_composition() -> [Event; 2] {
            let text = "にほ".to_owned();
            let cursor = None;
            [
                Event::Text(text.clone()),
                Event::Composition { text, cursor },
            ]
        }

        #[test]
        fn a_turn_before_a_text_or_a_composition_arrives_at_once() {
            for focus in [on_the_page, in_the_address, nowhere] {
                for event in text_and_a_composition() {
                    let mut window = Window::browsing(ONE_PANE);
                    let pointer = window.at(150.0, 60.0);
                    focus(&mut window);
                    window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                    window.wait(A_MOMENT);
                    window.turn_the_wheel(pointer);
                    let sent = window.sent_while(|window| window.take_without_a_frame(&event));
                    let turns: Vec<_> = sent.iter().map(turned).collect();
                    assert_eq!(
                        turns.first(),
                        Some(&Some(FIRST_TURN)),
                        "{event:?}: {sent:?}"
                    );
                    assert_eq!(turns.iter().flatten().count(), 1, "{event:?}: {sent:?}");
                }
            }
        }

        #[test]
        fn a_turn_before_a_key_is_not_lost_when_another_window_stops_the_page() {
            let [_, composition] = text_and_a_composition();
            for (focus, event) in [
                (in_the_address as fn(&mut Window), key(Key::ArrowLeft)),
                (in_the_address, composition),
                (nowhere, key(Key::Tab)),
                (nowhere, key(Key::F5)),
            ] {
                let mut window = Window::browsing(ONE_PANE);
                let pointer = window.at(150.0, 60.0);
                focus(&mut window);
                window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                window.wait(A_MOMENT);
                let stopped = SessionView {
                    revision: 2,
                    frozen: Some(frozen(1)),
                    ..view()
                };
                let sent = window.sent_while(|window| {
                    window.turn_the_wheel(pointer);
                    window.take_without_a_frame(&event);
                    window.turn_the_wheel(pointer);
                    window.receive(vec![LinkEvent::Session(Box::new(stopped))]);
                    window.wait(A_MOMENT);
                });
                let turns: Vec<_> = sent.iter().map(turned).collect();
                assert_eq!(turns, [Some(FIRST_TURN)], "{event:?}: {sent:?}");
            }
        }

        fn pressed_and_released(sent: &[Request]) -> [Vec<MouseButton>; 2] {
            let (mut pressed, mut released) = (Vec::new(), Vec::new());
            for request in sent {
                let Request::Input { event, .. } = request else {
                    panic!("{sent:?}");
                };
                match *event {
                    InputEvent::Press { button, .. } => pressed.push(button),
                    InputEvent::Release {
                        x, y, button, mods, ..
                    } => {
                        near((x, y), (150.0, 60.0));
                        assert_eq!(mods, NO_MODS);
                        released.push(button);
                    }
                    _ => panic!("{sent:?}"),
                }
            }
            [pressed, released]
        }

        #[test]
        fn a_button_held_on_a_page_that_goes_away_is_released_without_another_event() {
            for is_narrowed in [false, true] {
                for held in [&[PRIMARY][..], &[SECONDARY], &[MIDDLE, PRIMARY]] {
                    let mut window = Window::browsing(ONE_PANE);
                    if is_narrowed {
                        window.switch_by_keys(Pane::Side);
                        window.resize_to(TWO_PANES);
                    }
                    let pointer = window.at(150.0, 60.0);
                    let sent = window.sent_while(|window| {
                        for button in held {
                            window.hold(*button, pointer);
                        }
                        if is_narrowed {
                            window.resize_to(ONE_PANE);
                        } else {
                            window.switch_by_keys(Pane::Side);
                        }
                    });
                    assert!(window.map().is_none());
                    let buttons: Vec<MouseButton> =
                        held.iter().map(|button| mouse_button(*button)).collect();
                    assert_eq!(pressed_and_released(&sent), [buttons.clone(), buttons]);

                    let sent = window.sent_while(|window| {
                        window.show_at_the_scale_of(&wide(2, None));
                        for button in held {
                            window.let_go(*button, pointer);
                        }
                        window.switch_by_keys(Pane::Page);
                        window.wait(A_MOMENT);
                    });
                    assert_eq!(sent, []);
                }
            }
        }

        #[test]
        fn a_release_is_sent_even_if_its_period_ends_before_the_window_wakes_up() {
            let at_another_scale: fn(&mut Window) =
                |window| window.show_at_the_scale_of(&wide(2, None));
            let frozen_by_another_window: fn(&mut Window) = |window| {
                let session = SessionView {
                    revision: 2,
                    frozen: Some(frozen(1)),
                    ..view()
                };
                let picture = encode_png(&picture()).unwrap();
                window.receive(vec![
                    LinkEvent::Session(Box::new(session)),
                    LinkEvent::Frame(meta(2, Some(1)), picture),
                ]);
            };
            for end in [at_another_scale, frozen_by_another_window] {
                let mut window = Window::browsing(ONE_PANE);
                let pointer = window.at(150.0, 60.0);
                let sent = window.sent_while(|window| {
                    window.hold(PRIMARY, pointer);
                    window.hide_the_page_and_stay_asleep();
                    end(window);
                    window.let_go(PRIMARY, pointer);
                    window.switch_by_keys(Pane::Page);
                    window.wait(A_MOMENT);
                });
                let left = vec![MouseButton::Left];
                assert_eq!(pressed_and_released(&sent), [left.clone(), left]);
            }
        }

        #[test]
        fn a_release_is_not_sent_to_a_page_that_is_gone_or_to_the_next_one() {
            let crashed = || {
                let reason = "終了しました".into();
                LinkEvent::Session(Box::new(SessionView {
                    revision: 2,
                    phase: Phase::Crashed { reason },
                    ..view()
                }))
            };
            let lost = || LinkEvent::Lost {
                reason: "切れました".into(),
            };
            let in_a_frame: fn(&mut Window) = Window::hide_the_page_and_stay_asleep;
            let before_the_frame: fn(&mut Window) = Window::choose_the_side_panel_without_a_frame;
            for (hide, released, end) in [
                (in_a_frame, vec![MouseButton::Left], crashed()),
                (in_a_frame, vec![MouseButton::Left], lost()),
                (before_the_frame, Vec::new(), crashed()),
                (before_the_frame, Vec::new(), lost()),
            ] {
                let mut window = Window::browsing(ONE_PANE);
                let pointer = window.at(150.0, 60.0);
                window.hold(PRIMARY, pointer);
                let sent = window.sent_while(hide);
                assert_eq!(pressed_and_released(&sent), [Vec::new(), released]);
                let sent = window.sent_while(|window| {
                    window.receive(vec![end]);
                    let again = SessionView {
                        revision: 3,
                        ..view()
                    };
                    let again = LinkEvent::Session(Box::new(again));
                    window.receive(vec![LinkEvent::Connected, again]);
                    window.show(None);
                    window.let_go(PRIMARY, pointer);
                    window.switch_by_keys(Pane::Page);
                    window.wait(A_MOMENT);
                });
                assert_eq!(sent, []);
            }
        }

        pub(super) fn lost_and_back(revision: u64) -> Vec<LinkEvent> {
            let again = SessionView { revision, ..view() };
            vec![
                LinkEvent::Lost {
                    reason: "切れました".into(),
                },
                LinkEvent::Connected,
                LinkEvent::Session(Box::new(again)),
            ]
        }

        #[test]
        fn nothing_begun_before_a_loss_reaches_the_connection_that_came_in_the_same_poll() {
            for is_hidden in [false, true] {
                for (comes_with_a_frame, comes_alone) in
                    [(false, true), (true, true), (false, false), (true, false)]
                {
                    let mut window = Window::browsing(ONE_PANE);
                    let pointer = window.at(150.0, 60.0);
                    window.hold(PRIMARY, pointer);
                    window.turn_the_wheel(pointer);
                    if is_hidden {
                        window.hide_the_page_and_stay_asleep();
                    }
                    let sent = window.sent_while(|window| {
                        let mut events = lost_and_back(1);
                        if comes_with_a_frame {
                            let picture = encode_png(&picture()).unwrap();
                            events.push(LinkEvent::Frame(meta(2, None), picture));
                        }
                        let next = events.split_off(if comes_alone { 1 } else { events.len() });
                        window.receive(events);
                        window.receive(next);
                        window.press_key(Key::ArrowDown);
                        window.show(None);
                        if is_hidden {
                            window.switch_by_keys(Pane::Page);
                        } else {
                            window.send(Event::PointerMove { pos: pointer });
                        }
                        window.let_go(PRIMARY, pointer);
                        window.wait(A_MOMENT);
                    });
                    assert_eq!(
                        sent,
                        [],
                        "hidden: {is_hidden}, with a frame: {comes_with_a_frame}, alone: {comes_alone}"
                    );
                    let sent = window.sent_while(Window::turn_at_the_next_place);
                    assert_eq!(turned(&sent[1]), Some(NEXT_TURN), "{sent:?}");
                }
            }
        }

        #[test]
        fn a_side_typed_before_a_loss_is_dropped_although_the_next_connection_came_in_the_same_poll()
         {
            let mut window = Window::connected(ONE_PANE, of_a_custom_size());
            window.focus("幅");
            window.send(Event::Text("7".into()));
            assert_ne!(shown_width(&window), "600");
            let sent = window.sent_while(|window| {
                window.receive(lost_and_back_at_a_custom_size());
                window.press_key(Key::Tab);
                window.wait(A_MOMENT);
            });
            assert_eq!(shown_width(&window), "600");
            assert_eq!(sent, []);
        }

        fn of_a_custom_size() -> SessionView {
            let viewport = Viewport {
                width: 600,
                height: 800,
                mobile: false,
                custom: true,
            };
            SessionView { viewport, ..view() }
        }

        fn lost_and_back_at_a_custom_size() -> Vec<LinkEvent> {
            let mut events = lost_and_back(1);
            events.pop();
            events.push(LinkEvent::Session(Box::new(of_a_custom_size())));
            events
        }

        fn shown_width(window: &Window) -> String {
            let width = window.find(|tree, id| tree.accessible_label(id) == Some("幅"));
            let field = window.screen.tree.get::<TextField>(width);
            field.unwrap().text().to_owned()
        }

        #[test]
        fn leaving_a_typed_side_sends_nothing_and_a_loss_or_a_preset_ends_its_typing() {
            let address = |window: &Window| {
                window.find(|tree, id| tree.accessible_label(id) == Some("アドレス"))
            };
            let is_on_the_width = |window: &Window| {
                let focused = window.screen.tree.focused().unwrap();
                window.screen.tree.accessible_label(focused) == Some("幅")
            };
            let command_l: fn(&mut Window) = |window| {
                window.send(Event::ModifiersChanged(COMMAND));
                window.take_without_a_frame(&chord('l'));
            };
            let tab: fn(&mut Window) = |window| window.take_without_a_frame(&key(Key::Tab));
            let ways_to_leave: [(&str, &dyn Fn(&mut Window)); 4] = [
                ("⌘L", &command_l),
                ("Tab", &tab),
                ("a press", &|window| {
                    let field = window.screen.tree.window_rect(address(window)).unwrap();
                    let pos = Point::new(field.x + 12.0, field.y + field.height / 2.0);
                    let button = PRIMARY;
                    window.take_without_a_frame(&Event::PointerDown { pos, button });
                }),
                ("assistive technology", &|window| {
                    let request = accesskit::ActionRequest {
                        action: accesskit::Action::Focus,
                        target_tree: accesskit::TreeId::ROOT,
                        target_node: access_id(address(window)),
                        data: None,
                    };
                    let tree = &mut window.screen.tree;
                    tree.accessibility_action(&request, &mut window.text);
                }),
            ];
            let in_one_poll: fn(&mut Window) =
                |window| window.receive(lost_and_back_at_a_custom_size());
            let one_by_one: fn(&mut Window) = |window| {
                for event in lost_and_back_at_a_custom_size() {
                    window.receive(vec![event]);
                }
            };
            let another_window_chooses_a_preset: fn(&mut Window) = |window| {
                window.receive(vec![LinkEvent::Session(Box::new(SessionView {
                    revision: 2,
                    viewport: Viewport::DESKTOP,
                    ..view()
                }))]);
            };
            for (way, leave) in ways_to_leave {
                for (news, expected) in [
                    (in_one_poll, "600"),
                    (one_by_one, "600"),
                    (another_window_chooses_a_preset, "1280"),
                ] {
                    let mut window = Window::connected(ONE_PANE, of_a_custom_size());
                    window.focus("幅");
                    window.draw();
                    window.press_command('a');
                    window.send(Event::Text("700".into()));
                    assert!(is_on_the_width(&window));
                    let sent = window.sent_while(|window| {
                        leave(window);
                        window.draw();
                    });
                    assert!(!is_on_the_width(&window), "{way}");
                    assert_eq!(sent, [], "{way}");
                    assert_eq!(shown_width(&window), "700", "{way}");
                    let sent = window.sent_while(|window| {
                        news(window);
                        window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                        window.press_key(Key::ArrowRight);
                        window.wait(A_MOMENT);
                    });
                    assert_eq!(sent, [], "{way}");
                    assert_eq!(shown_width(&window), expected, "{way}");
                }
            }
        }

        fn go_to_the_address_by_technology(window: &mut Window) {
            let address = window.find(|tree, id| tree.accessible_label(id) == Some("アドレス"));
            window.act_by_assistive_technology(accesskit::Action::Focus, access_id(address));
        }

        #[test]
        fn leaving_a_side_keeps_the_last_notice_and_the_frame_that_applies_it_shows_none() {
            let mut window = Window::connected(ONE_PANE, of_a_custom_size());
            window.focus("幅");
            window.draw();
            window.press_command('a');
            window.send(Event::Text("700".into()));
            window.screen.notice = "コピーしました".into();
            window.settle();
            go_to_the_address_by_technology(&mut window);
            assert_ne!(window.screen.notice, "");
            window.screen.prepare(window.size, &mut window.text);
            assert_eq!(window.screen.notice, "コピーしました");

            let apply = access_id(window.button("適用"));
            window.act_by_assistive_technology(accesskit::Action::Click, apply);
            window.screen.prepare(window.size, &mut window.text);
            assert_eq!(window.screen.notice, "");
            let drawn = |window: &Window| window.screen.tree.display_list().commands().to_vec();
            let in_one_frame = drawn(&window);
            window.draw();
            assert_eq!(drawn(&window), in_one_frame);
        }

        #[test]
        fn a_side_that_was_typed_is_dropped_when_the_loss_comes_before_the_frame() {
            let mut window = Window::connected(ONE_PANE, of_a_custom_size());
            window.focus("幅");
            window.draw();
            window.press_command('a');
            window.send(Event::Text("700".into()));
            let sent = window.sent_while(|window| {
                go_to_the_address_by_technology(window);
                window.receive(lost_and_back_at_a_custom_size());
                window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                window.wait(A_MOMENT);
            });
            assert_eq!(sent, []);
            assert_eq!(shown_width(&window), "600");
        }

        fn turns(sent: &[Request]) -> Vec<(f64, bool)> {
            let turn = |request: &Request| match request {
                Request::Input {
                    event: InputEvent::Wheel { dy, mods, .. },
                    ..
                } => (*dy, mods.meta),
                _ => panic!("{sent:?}"),
            };
            sent.iter().map(turn).collect()
        }

        #[test]
        fn a_key_that_the_window_uses_without_a_request_sends_what_waits_first() {
            let nowhere: fn(&mut Window) = |window| window.screen.tree.set_focus(None);
            let on_the_address: fn(&mut Window) = |window| window.press_command('l');
            for focus in [nowhere, on_the_address] {
                for key in ['l', '['] {
                    let mut window = Window::browsing(ONE_PANE);
                    window.receive(vec![LinkEvent::Session(Box::new(SessionView {
                        revision: 2,
                        can_go_back: false,
                        ..view()
                    }))]);
                    let pointer = window.at(150.0, 60.0);
                    focus(&mut window);
                    window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                    window.wait(A_MOMENT);
                    let sent = window.sent_while(|window| {
                        window.turn_the_wheel(pointer);
                        window.send(Event::ModifiersChanged(COMMAND));
                        window.press_command(key);
                    });
                    assert_eq!(turns(&sent), [(-20.0, false)], "⌘{key}");
                    let sent = window.sent_while(|window| {
                        window.turn_the_wheel(pointer);
                        window.wait(A_MOMENT);
                    });
                    assert_eq!(turns(&sent), [(-20.0, true)], "⌘{key}");
                }
            }
        }

        #[test]
        fn what_waits_goes_before_a_question_of_another_panel_that_is_entered_by_keys() {
            let mut window = Window::browsing(TWO_PANES);
            let pointer = window.at(150.0, 60.0);
            let named = |window: &Window, label: &str| {
                window.find(|tree, id| tree.accessible_label(id) == Some(label))
            };
            let views = named(&window, "デバッグの表示");
            window.screen.tree.set_focus(Some(views));
            for key in [Key::ArrowRight, Key::ArrowRight, Key::Space] {
                window.press_key(key);
            }
            let selector = named(&window, "調べる要素の CSS セレクター");
            window.screen.tree.set_focus(Some(selector));
            window.send(Event::Text("#a".into()));
            let sent = window.sent_while(|window| {
                window.turn_the_wheel(pointer);
                window.press_key(Key::Enter);
            });
            assert!(
                matches!(sent[..], [Request::Input { .. }, Request::Inspect { .. }]),
                "{sent:?}"
            );
        }

        #[test]
        fn turns_of_the_wheel_add_up_only_under_the_same_modifiers() {
            let mut window = Window::browsing(ONE_PANE);
            let pointer = window.at(150.0, 60.0);
            let beside = Point::new(pointer.x, window.map().unwrap().rect().y - 2.0);
            let sent = window.sent_while(|window| {
                window.turn_the_wheel(pointer);
                window.turn_the_wheel(pointer);
                window.send(Event::ModifiersChanged(COMMAND));
                window.turn_the_wheel(beside);
                window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                window.turn_the_wheel(pointer);
                window.send(Event::ModifiersChanged(COMMAND));
                window.turn_the_wheel(pointer);
                window.wait(A_MOMENT);
            });
            assert_eq!(turns(&sent), [(-60.0, false), (-20.0, true)]);
        }

        #[test]
        fn the_line_under_the_page_drops_a_composition_that_the_focus_has_left() {
            let mut window = Window::browsing(ONE_PANE);
            window.click(window.at(150.0, 60.0));
            window.send(Event::Composition {
                text: "にほ".into(),
                cursor: None,
            });
            let hint = |window: &Window| {
                let tree = &window.screen.tree;
                let label = tree.get::<Label>(window.screen.panels.preview.hint);
                label.unwrap().text().to_owned()
            };
            assert_eq!(hint(&window), "変換中: にほ");
            window.press_command('l');
            assert!(!hint(&window).contains("にほ"));
        }
        mod order {
            use super::*;

            type Act = fn(&mut Window);

            const WIDTH: (&str, &str) = ("幅", "700");
            const HEIGHT: (&str, &str) = ("高さ", "900");
            const SIZES: &str = "画面サイズ";
            const CUSTOM_SEGMENT: usize = 3;
            const PRESETS: [Viewport; CUSTOM_SEGMENT] =
                [Viewport::MOBILE, Viewport::TABLET, Viewport::DESKTOP];

            fn named(window: &Window, label: &str) -> WidgetId {
                window.find(|tree, id| tree.accessible_label(id) == Some(label))
            }

            fn write_over(window: &mut Window, (label, text): (&str, &str)) {
                window.focus(label);
                window.draw();
                window.press_command('a');
                window.send(Event::Text(text.into()));
            }

            fn leave_without_a_frame(window: &mut Window) {
                window.take_without_a_frame(&chord('l'));
            }

            fn press_without_a_frame(window: &mut Window, pos: Point) {
                let button = PRIMARY;
                window.take_without_a_frame(&Event::PointerDown { pos, button });
                window.take_without_a_frame(&Event::PointerUp { pos, button });
            }

            fn centre(window: &Window, widget: WidgetId) -> Point {
                let rect = window.screen.tree.window_rect(widget).unwrap();
                Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)
            }

            fn right_edge_of(window: &Window, label: &str) -> Point {
                let rect = window.screen.tree.window_rect(named(window, label));
                let rect = rect.unwrap();
                Point::new(rect.right() - 10.0, rect.y + rect.height / 4.0)
            }

            fn apply_button(window: &Window) -> WidgetId {
                let is_it = |button: &Button| button.label() == "適用";
                window.find(|tree, id| tree.get::<Button>(id).is_some_and(is_it))
            }

            fn can_apply(window: &Window) -> bool {
                window.screen.tree.is_enabled(apply_button(window))
            }

            fn apply_by_technology(window: &mut Window) {
                let apply = access_id(apply_button(window));
                click_by_technology(window, apply);
            }

            fn apply_by_a_press(window: &mut Window) {
                let apply = centre(window, apply_button(window));
                press_without_a_frame(window, apply);
            }

            fn write_and_return(window: &mut Window, label: &str, length: u32) {
                write_over(window, (label, &length.to_string()));
                window.press_key(Key::Enter);
            }

            fn click_by_technology(window: &mut Window, target: accesskit::NodeId) {
                window.act_by_assistive_technology(accesskit::Action::Click, target);
            }

            fn choose_by_technology(window: &mut Window, segment: usize) {
                let sizes = named(window, SIZES);
                click_by_technology(window, access_item_id(sizes, segment));
            }

            fn choose_by_keys(window: &mut Window, segment: usize) {
                let sizes = named(window, SIZES);
                let modifiers = Modifiers {
                    shift: true,
                    ..Modifiers::on_apple()
                };
                while window.screen.tree.focused() != Some(sizes) {
                    let key = Key::Tab;
                    window.take_without_a_frame(&Event::KeyDown { key, modifiers });
                }
                let segments = CUSTOM_SEGMENT + 1;
                for _ in 0..(super::segment(window, SIZES) + segments - segment) % segments {
                    window.take_without_a_frame(&key(Key::ArrowLeft));
                }
                window.take_without_a_frame(&key(Key::Space));
            }

            fn choose_by_a_press(window: &mut Window, segment: usize) {
                let rect = window.screen.tree.window_rect(named(window, SIZES));
                let rect = rect.unwrap();
                let share = (segment as f32 + 0.5) / (CUSTOM_SEGMENT + 1) as f32;
                let pos = Point::new(rect.x + rect.width * share, rect.y + rect.height / 2.0);
                press_without_a_frame(window, pos);
            }

            fn news(window: &Window, change: impl FnOnce(&mut SessionView)) -> LinkEvent {
                let mut session = window.screen.state.view.clone().unwrap();
                session.revision += 1;
                change(&mut session);
                LinkEvent::Session(Box::new(session))
            }

            fn hear(window: &mut Window, change: fn(&mut SessionView)) {
                let news = news(window, change);
                window.receive(vec![news]);
            }

            fn hear_of_it_and_of_its_end(window: &mut Window, change: fn(&mut SessionView)) {
                let before = window.screen.state.view.clone().unwrap();
                let begun = news(window, change);
                let ended = news(window, |session| {
                    *session = before;
                    session.revision += 2;
                });
                window.receive(vec![begun, ended]);
            }

            fn number_of_the_newest_request(window: &Window) -> u64 {
                window.requests().len() as u64
            }

            fn is_done(id: u64) -> LinkEvent {
                let result = Ok(Reply::Done);
                LinkEvent::Reply { id, result }
            }

            fn is_refused(id: u64) -> LinkEvent {
                let result = Err(Error::new(ErrorCode::Conflict, "変更できません"));
                LinkEvent::Reply { id, result }
            }

            fn side(label: &str, side: u32) -> Request {
                let of = |wanted: &str| (label == wanted).then_some(side);
                Request::Resize {
                    width: of(WIDTH.0),
                    height: of(HEIGHT.0),
                }
            }

            fn in_a_word(request: &Request) -> String {
                match request.inside() {
                    Request::Input { event, .. } => match event {
                        InputEvent::Move { x, .. } if *x < 0.0 => "leave".into(),
                        InputEvent::Move { .. } => "move".into(),
                        InputEvent::Wheel { .. } => "turn".into(),
                        InputEvent::Press { .. } => "press".into(),
                        InputEvent::Release { .. } => "release".into(),
                        InputEvent::Key { key, .. } => key.clone(),
                        InputEvent::Insert { text } => text.clone(),
                        InputEvent::Drop { .. } => "drop".into(),
                    },
                    Request::Resize { width, height } => match (width, height) {
                        (Some(width), None) => format!("w{width}"),
                        (None, Some(height)) => format!("h{height}"),
                        (Some(width), Some(height)) => format!("w{width}h{height}"),
                        (None, None) => "custom".into(),
                    },
                    Request::SetViewport { .. } => "preset".into(),
                    Request::Open { .. } => "open".into(),
                    Request::History { step } => format!("{step:?}").to_lowercase(),
                    Request::Inspect { .. } => "ask".into(),
                    Request::FeedbackAdd { .. } => "add".into(),
                    other => format!("{other:?}").to_lowercase(),
                }
            }

            fn in_words(sent: &[Request]) -> String {
                let words: Vec<String> = sent.iter().map(in_a_word).collect();
                words.join(" ")
            }

            struct Held {
                name: &'static str,
                begin: Act,
                leave: Act,
                go_on: Act,
            }

            struct Later {
                name: &'static str,
                happens: Act,
            }

            fn held(name: &'static str, begin: Act, go_on: Act) -> Held {
                let leave = nothing;
                Held {
                    name,
                    begin,
                    leave,
                    go_on,
                }
            }

            fn later(name: &'static str, happens: Act) -> Later {
                Later { name, happens }
            }

            fn read(table: &str) -> Vec<Vec<String>> {
                let cells = |line: &str| line.split('|').map(|cell| cell.trim().into()).collect();
                table.trim().lines().map(cells).collect()
            }

            fn in_columns(rows: &[Vec<String>]) -> String {
                let width = |cell: &String| cell.chars().count();
                let widest = |at: usize| rows.iter().map(|row| width(&row[at])).max().unwrap();
                let fill = |(at, cell): (usize, &String)| {
                    format!("{cell}{}", " ".repeat(widest(at) - width(cell)))
                };
                let line = |row: &Vec<String>| {
                    let cells: Vec<String> = row.iter().enumerate().map(fill).collect();
                    cells.join(" | ").trim_end().to_owned()
                };
                rows.iter().map(line).collect::<Vec<String>>().join("\n")
            }

            fn what_is_sent(held: &Held, happens: Act, window: &mut Window) -> String {
                (held.begin)(window);
                let sent = window.sent_while(|window| {
                    (held.leave)(window);
                    happens(window);
                    window.draw();
                    window.wait(A_MOMENT);
                });
                let once_gone_on = window.sent_while(|window| {
                    (held.go_on)(window);
                    window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                    window.wait(A_MOMENT);
                });
                match (in_words(&sent), in_words(&once_gone_on)) {
                    (sent, last) if last.is_empty() => sent,
                    (sent, last) => format!("{sent} ; {last}").trim_start().to_owned(),
                }
            }

            type Start = fn(TextStore, Size) -> Window;

            fn check(table: &str, start: Start, held: &[Held], later: &[Later]) {
                let mut text = TextStore::new(Default::default());
                let names = held.iter().map(|held| held.name.to_owned());
                let mut found = vec![std::iter::once(String::new()).chain(names).collect()];
                for Later { name, happens } in later {
                    let mut row = vec![(*name).to_owned()];
                    for held in held {
                        let mut window = start(text, ONE_PANE);
                        row.push(what_is_sent(held, *happens, &mut window));
                        text = window.text;
                    }
                    found.push(row);
                }
                assert_eq!(found, read(table), "{}", in_columns(&found));
            }

            const FAR_FROM_THE_PAGE: Point = Point::new(400.0, 4.0);

            fn go_back_by_technology(window: &mut Window) {
                let back = access_id(window.button("戻る"));
                click_by_technology(window, back);
            }

            fn annotate_by_technology(window: &mut Window) {
                let annotate = access_id(window.button("注釈"));
                click_by_technology(window, annotate);
            }

            fn choose_the_side_panel_by_technology(window: &mut Window) {
                let panel = access_item_id(window.screen.pane_switch, 1);
                click_by_technology(window, panel);
            }

            fn lose_the_connection(window: &mut Window) {
                let reason = "切れました".into();
                window.receive(vec![LinkEvent::Lost { reason }]);
            }

            fn lose_the_connection_and_get_the_next(window: &mut Window) {
                window.receive(lost_and_back(1));
            }

            const WHILE_BROWSING: &str = "
                                         | a move             | a turn             | a button              | a width left         | a height left        | a width              | a height             | an address           | a composition
                ⌘R                       | move reload        | turn reload        | reload ; release      | reload ; w700        | reload ; h900        | reload ; w700        | reload ; h900        | reload ; open        | reload
                Return                   | move               | turn               | Enter ; release       | open ; w700          | open ; h900          | w700                 | h900                 | open ; open          | Enter
                a text                   | move               | turn               | x ; release           | ; w700               | ; h900               |                      |                      | ; open               | x
                a press on 戻る            | move leave back    | turn back          | release back          | back ; w700          | back ; h900          | back ; w700          | back ; h900          | back ; open          | にほ back
                a press on the page      | move press release | turn press release | release press release | press release ; w700 | press release ; h900 | press release ; w700 | press release ; h900 | press release ; open | にほ press release
                AT: 戻る                   | move back          | turn back          | back ; release        | back ; w700          | back ; h900          | back ; w700          | back ; h900          | back ; open          | back にほ
                AT: モバイル                 | move preset        | turn preset        | preset ; release      | preset               | preset               | preset               | preset               | preset ; open        | preset にほ
                a press on 適用            | move leave         | turn               | release               | w700                 | h900                 | w700                 | h900                 | ; open               | にほ
                AT: 適用                   | move               | turn               | ; release             | w700                 | h900                 | w700                 | h900                 | ; open               |
                AT: 注釈                   | freeze             | freeze             | freeze                | freeze               | freeze               | freeze               | freeze               | freeze               | freeze
                AT: パネル                  |                    |                    | release               | ; w700               | ; h900               | ; w700               | ; h900               | ; open               | にほ
                AT: focus                | move               | turn               | ; release             | ; w700               | ; h900               | ; w700               | ; h900               | ; open               | にほ
                AT: focus, 戻る            | move back          | turn back          | back ; release        | back ; w700          | back ; h900          | back ; w700          | back ; h900          | back ; open          | back にほ
                a layout                 | move               | turn               | ; release             | ; w700               | ; h900               | ; w700               | ; h900               | ; open               |
                a frame                  | move               | turn               | ; release             | ; w700               | ; h900               | ; w700               | ; h900               | ; open               |
                a view                   | move               | turn               | ; release             | ; w700               | ; h900               | ; w700               | ; h900               | ; open               |
                a view: 500 × 901        | move               | turn               | ; release             | ; w700               | ; h900               | ; w700               | ; h900               | ; open               |
                a view: a preset         | move               | turn               | ; release             |                      |                      |                      |                      | ; open               |
                a view: a freeze         |                    |                    |                       |                      |                      |                      |                      |                      |
                another size and back    | move               | turn               | ; release             | ; w700               | ; h900               | ; w700               | ; h900               | ; open               |
                a preset and back        | move               | turn               | ; release             |                      |                      |                      |                      | ; open               |
                a freeze and its end     |                    |                    |                       |                      |                      |                      |                      | ; open               |
                a crash and its end      |                    |                    |                       |                      |                      |                      |                      | ; open               |
                a frame at another scale |                    |                    |                       | ; w700               | ; h900               | ; w700               | ; h900               | ; open               |
                a loss                   |                    |                    |                       |                      |                      |                      |                      | ; open               |
                the next connection      |                    |                    |                       |                      |                      |                      |                      | ; open               |
            ";

            #[test]
            fn what_is_held_back_while_browsing_goes_before_what_comes_later_or_not_at_all() {
                fn point(window: &Window) -> Point {
                    window.at(150.0, 60.0)
                }
                let held = [
                    held(
                        "a move",
                        |window| {
                            let pos = point(window);
                            window.take_without_a_frame(&Event::PointerMove { pos });
                        },
                        nothing,
                    ),
                    held(
                        "a turn",
                        |window| {
                            let (pos, delta) = (point(window), Point::new(0.0, 10.0));
                            window.take_without_a_frame(&Event::Wheel {
                                pos,
                                delta,
                                glide: false,
                            });
                        },
                        nothing,
                    ),
                    held(
                        "a button",
                        |window| window.hold(PRIMARY, point(window)),
                        |window| window.let_go(PRIMARY, FAR_FROM_THE_PAGE),
                    ),
                    Held {
                        leave: leave_without_a_frame,
                        ..held(
                            "a width left",
                            |window| write_over(window, WIDTH),
                            apply_by_technology,
                        )
                    },
                    Held {
                        leave: leave_without_a_frame,
                        ..held(
                            "a height left",
                            |window| write_over(window, HEIGHT),
                            apply_by_technology,
                        )
                    },
                    held(
                        "a width",
                        |window| write_over(window, WIDTH),
                        apply_by_technology,
                    ),
                    held(
                        "a height",
                        |window| write_over(window, HEIGHT),
                        apply_by_technology,
                    ),
                    held(
                        "an address",
                        |window| write_over(window, ("アドレス", "http://localhost:4000/")),
                        |window| {
                            window.focus("アドレス");
                            window.press_key(Key::Enter);
                        },
                    ),
                    held(
                        "a composition",
                        |window| {
                            on_the_page(window);
                            window.send(Event::Composition {
                                text: "にほ".into(),
                                cursor: None,
                            });
                        },
                        nothing,
                    ),
                ];
                let later = [
                    later("⌘R", |window| window.take_without_a_frame(&chord('r'))),
                    later("Return", |window| {
                        window.take_without_a_frame(&key(Key::Enter));
                    }),
                    later("a text", |window| {
                        window.take_without_a_frame(&Event::Text("x".into()));
                    }),
                    later("a press on 戻る", |window| {
                        let back = centre(window, window.button("戻る"));
                        press_without_a_frame(window, back);
                    }),
                    later("a press on the page", |window| {
                        let pos = window.at(170.0, 60.0);
                        press_without_a_frame(window, pos);
                    }),
                    later("AT: 戻る", go_back_by_technology),
                    later("AT: モバイル", |window| choose_by_technology(window, 0)),
                    later("a press on 適用", apply_by_a_press),
                    later("AT: 適用", apply_by_technology),
                    later("AT: 注釈", annotate_by_technology),
                    later("AT: パネル", choose_the_side_panel_by_technology),
                    later("AT: focus", go_to_the_address_by_technology),
                    later("AT: focus, 戻る", |window| {
                        go_to_the_address_by_technology(window);
                        go_back_by_technology(window);
                    }),
                    later("a layout", Window::draw),
                    later("a frame", |window| window.wait(0.01)),
                    later("a view", |window| {
                        hear(window, |session| session.title = "題".into());
                    }),
                    later("a view: 500 × 901", |window| {
                        hear(window, |session| {
                            session.viewport = Viewport::custom(500, 901).unwrap();
                        });
                    }),
                    later("a view: a preset", |window| {
                        hear(window, |session| session.viewport = Viewport::DESKTOP);
                    }),
                    later("a view: a freeze", |window| {
                        hear(window, |session| session.frozen = Some(frozen(1)));
                    }),
                    later("another size and back", |window| {
                        hear_of_it_and_of_its_end(window, |session| {
                            session.viewport = Viewport::custom(500, 901).unwrap();
                        });
                    }),
                    later("a preset and back", |window| {
                        hear_of_it_and_of_its_end(window, |session| {
                            session.viewport = Viewport::DESKTOP;
                        });
                    }),
                    later("a freeze and its end", |window| {
                        hear_of_it_and_of_its_end(window, |session| {
                            session.frozen = Some(frozen(1));
                        });
                    }),
                    later("a crash and its end", |window| {
                        hear_of_it_and_of_its_end(window, |session| {
                            let reason = "落ちました".into();
                            session.phase = Phase::Crashed { reason };
                        });
                    }),
                    later("a frame at another scale", |window| {
                        window.show_at_the_scale_of(&wide(2, None));
                    }),
                    later("a loss", lose_the_connection),
                    later("the next connection", lose_the_connection_and_get_the_next),
                ];
                check(WHILE_BROWSING, Window::browsing_with, &held, &later);
            }

            const WHILE_ANNOTATING: &str = "
                                    | a drag   | a question | a comment | a composition
                F5                  | ; add    | ask        | ; add     |
                Return              | ; add    | ask        | add       |
                a text              | ; add    | ask        | ; add     | ; add
                a press on 注釈       | unfreeze | unfreeze   | unfreeze  | unfreeze
                AT: 追加              | ; add    | ask        | add       |
                AT: 取消              | ; add    | ask        |           |
                AT: 注釈              | unfreeze | unfreeze   | unfreeze  | unfreeze
                AT: パネル             |          |            |           |
                AT: focus           | ; add    | ask        | ; add     |
                a layout            | ; add    | ask        | ; add     |
                a frame             | ; add    | ask        | ; add     |
                a view              | ; add    | ask        | ; add     |
                a view: no freeze   |          |            |           |
                an end and a freeze |          |            |           |
                the next picture    |          |            |           |
                a loss              |          |            |           |
                the next connection |          |            |           |
            ";

            #[test]
            fn what_is_held_back_while_annotating_goes_before_what_comes_later_or_not_at_all() {
                const FROM: Point = Point::new(100.0, 50.0);
                const TO: Point = Point::new(300.0, 90.0);
                let write_a_comment: Act = |window| {
                    window.click(window.at(FROM.x, FROM.y));
                    window.send(Event::Text("余白".into()));
                };
                let held = [
                    held(
                        "a drag",
                        |window| {
                            let [from, pos] = [FROM, TO].map(|at| window.at(at.x, at.y));
                            window.hold(PRIMARY, from);
                            window.take_without_a_frame(&Event::PointerMove { pos });
                        },
                        |window| {
                            window.let_go(PRIMARY, FAR_FROM_THE_PAGE);
                            window.send(Event::Text("余白".into()));
                            window.press_key(Key::Enter);
                        },
                    ),
                    held(
                        "a question",
                        |window| {
                            let pos = window.at(FROM.x, FROM.y);
                            window.take_without_a_frame(&Event::PointerMove { pos });
                        },
                        nothing,
                    ),
                    held("a comment", write_a_comment, |window| {
                        let comment = window.screen.panels.preview.editor.comment;
                        window.screen.tree.set_focus(Some(comment));
                        window.press_key(Key::Enter);
                    }),
                    held(
                        "a composition",
                        |window| {
                            window.click(window.at(FROM.x, FROM.y));
                            window.send(Event::Composition {
                                text: "にほ".into(),
                                cursor: None,
                            });
                        },
                        |window| window.press_key(Key::Enter),
                    ),
                ];
                let later = [
                    later("F5", |window| window.take_without_a_frame(&key(Key::F5))),
                    later("Return", |window| {
                        window.take_without_a_frame(&key(Key::Enter));
                    }),
                    later("a text", |window| {
                        window.take_without_a_frame(&Event::Text("x".into()));
                    }),
                    later("a press on 注釈", |window| {
                        let annotate = centre(window, window.button("注釈を終える"));
                        press_without_a_frame(window, annotate);
                    }),
                    later("AT: 追加", |window| {
                        let add = access_id(window.screen.panels.preview.editor.add);
                        click_by_technology(window, add);
                    }),
                    later("AT: 取消", |window| {
                        let cancel = access_id(window.screen.panels.preview.editor.cancel);
                        click_by_technology(window, cancel);
                    }),
                    later("AT: 注釈", |window| {
                        let end = access_id(window.button("注釈を終える"));
                        click_by_technology(window, end);
                    }),
                    later("AT: パネル", choose_the_side_panel_by_technology),
                    later("AT: focus", go_to_the_address_by_technology),
                    later("a layout", Window::draw),
                    later("a frame", |window| window.wait(0.01)),
                    later("a view", |window| {
                        hear(window, |session| session.title = "題".into());
                    }),
                    later("a view: no freeze", |window| {
                        hear(window, |session| session.frozen = None);
                    }),
                    later("an end and a freeze", |window| {
                        let ended = news(window, |session| session.frozen = None);
                        let begun = news(window, |session| {
                            session.revision += 1;
                            session.frozen = Some(frozen(2));
                        });
                        window.receive(vec![ended, begun]);
                    }),
                    later("the next picture", |window| {
                        hear(window, |session| session.frozen = Some(frozen(2)));
                        window.show_picture(2);
                    }),
                    later("a loss", lose_the_connection),
                    later("the next connection", lose_the_connection_and_get_the_next),
                ];
                check(WHILE_ANNOTATING, Window::marking_with, &held, &later);
            }

            #[test]
            fn what_is_written_in_the_side_panel_is_sent_by_its_own_button_alone() {
                fn in_the_feedback(window: &mut Window) {
                    window.screen.show_tab(FEEDBACK_TAB);
                    window.screen.state.selected = Some(1);
                    window.settle();
                }
                fn click_on(window: &mut Window, label: &str) {
                    window.press_by_assistive_technology(label);
                }
                let written: [(Act, Act, Request); 3] = [
                    (
                        |window| {
                            let views = access_item_id(named(window, "デバッグの表示"), 2);
                            window.click_by_assistive_technology(views);
                            write_over(window, ("調べる要素の CSS セレクター", "#a"));
                        },
                        |window| click_on(window, "調べる"),
                        Request::Inspect {
                            target: Target::Selector("#a".into()),
                        },
                    ),
                    (
                        |window| {
                            in_the_feedback(window);
                            write_over(window, ("選択した注釈のコメント", "広く"));
                        },
                        |window| click_on(window, "コメントを保存"),
                        Request::FeedbackEdit {
                            id: 1,
                            comment: "広く".into(),
                        },
                    ),
                    (
                        |window| {
                            in_the_feedback(window);
                            click_on(window, "注釈を削除");
                        },
                        |window| click_on(window, "もう一度押すと削除"),
                        Request::FeedbackDelete { id: 1 },
                    ),
                ];
                let later: [(Act, &str); 9] = [
                    (|window| window.press_key(Key::F5), ""),
                    (|window| window.press_command('r'), "reload"),
                    (
                        |window| window.click(centre(window, window.button("戻る"))),
                        "back",
                    ),
                    (go_back_by_technology, "back"),
                    (go_to_the_address_by_technology, ""),
                    (Window::draw, ""),
                    (|window| window.wait(A_MOMENT), ""),
                    (
                        |window| hear(window, |session| session.title = "題".into()),
                        "",
                    ),
                    (|window| window.show_at_the_scale_of(&wide(2, None)), ""),
                ];
                let mut text = TextStore::new(Default::default());
                for (write, send, expected) in written {
                    for (at, (happens, own)) in later.iter().enumerate() {
                        let mut window = Window::browsing_with(text, TWO_PANES);
                        window.fill_the_side_panel();
                        write(&mut window);
                        let sent = window.sent_while(|window| {
                            happens(window);
                            window.draw();
                        });
                        assert_eq!(in_words(&sent), *own, "{expected:?} and {at}");
                        let sent = window.sent_while(send);
                        assert_eq!(sent, std::slice::from_ref(&expected), "after {at}");
                        text = window.text;
                    }
                }
            }

            #[test]
            fn a_preset_is_the_last_request_whichever_side_was_edited_and_however_it_is_chosen() {
                let ways: [(&str, fn(&mut Window, usize)); 3] = [
                    ("assistive technology", choose_by_technology),
                    ("keys", choose_by_keys),
                    ("a press", choose_by_a_press),
                ];
                let what_follows: [(&str, Act); 3] = [
                    ("an input", |window| {
                        window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                        window.press_key(Key::F5);
                    }),
                    ("a layout", |window| {
                        window.resize_to(TWO_PANES);
                        window.resize_to(ONE_PANE);
                    }),
                    ("frames", |window| {
                        window.wait(1.0);
                        window.wait(1.0);
                    }),
                ];
                let mut text = TextStore::new(Default::default());
                for edited in [WIDTH, HEIGHT] {
                    for (segment, viewport) in PRESETS.into_iter().enumerate() {
                        for (way, choose) in ways {
                            for is_taken in [true, false] {
                                let case = format!("{edited:?}, {segment} by {way}, {is_taken}");
                                let session = of_a_custom_size();
                                let mut window = Window::connected_with(text, ONE_PANE, session);
                                write_over(&mut window, edited);
                                let sent = window.sent_while(|window| {
                                    choose(window, segment);
                                    window.draw();
                                });
                                assert_eq!(sent, [Request::SetViewport { viewport }], "{case}");
                                assert_eq!(sides_shown(&window), [600, 800], "{case}");
                                assert!(!can_apply(&window), "{case}");

                                let newest = number_of_the_newest_request(&window);
                                let answers = if is_taken {
                                    let taken =
                                        news(&window, |session| session.viewport = viewport);
                                    vec![taken, is_done(newest)]
                                } else {
                                    vec![is_refused(newest)]
                                };
                                for answer in std::iter::once(Vec::new())
                                    .chain(answers.into_iter().map(|answer| vec![answer]))
                                {
                                    let sent = window.sent_while(|window| {
                                        window.receive(answer);
                                        for (_, follows) in what_follows {
                                            follows(window);
                                        }
                                    });
                                    assert_eq!(sent, [], "{case}");
                                }
                                let shown = if is_taken { segment } else { CUSTOM_SEGMENT };
                                assert_eq!(super::segment(&window, SIZES), shown, "{case}");
                                if !is_taken {
                                    assert_eq!(shown_width(&window), "600", "{case}");
                                }
                                text = window.text;
                            }
                        }
                    }
                }
            }

            const WAYS_TO_LEAVE_WITHOUT_A_FRAME: [(&str, Act); 2] = [
                ("⌘L", leave_without_a_frame),
                ("assistive technology", go_to_the_address_by_technology),
            ];

            fn resized(window: &Window, width: u32, height: u32) -> LinkEvent {
                news(window, |session| {
                    session.viewport = Viewport::custom(width, height).unwrap();
                })
            }

            fn answered_and_resized(
                window: &Window,
                id: u64,
                width: u32,
                height: u32,
            ) -> Vec<LinkEvent> {
                let mut session = window.screen.state.view.clone().unwrap();
                let mut next = |width, height| {
                    session.revision += 1;
                    session.viewport = Viewport::custom(width, height).unwrap();
                    Box::new(session.clone())
                };
                let result = Ok(Reply::Session(next(601, 800)));
                vec![
                    LinkEvent::Reply { id, result },
                    LinkEvent::Session(next(width, height)),
                ]
            }

            type Arrives = fn(&Window, u64) -> Vec<LinkEvent>;

            const HAS_APPLIED: bool = true;
            const UNTOUCHED: bool = false;
            const ARRIVES_BEFORE_THE_NEXT_FRAME: [(&str, bool, Arrives); 9] = [
                ("a title", UNTOUCHED, |window, _| {
                    vec![news(window, |session| session.title = "題".into())]
                }),
                ("height", UNTOUCHED, |window, _| {
                    vec![resized(window, 600, 500)]
                }),
                ("width", UNTOUCHED, |window, _| {
                    vec![resized(window, 500, 800)]
                }),
                ("both", UNTOUCHED, |window, _| {
                    vec![resized(window, 500, 500)]
                }),
                ("the first size", HAS_APPLIED, |window, _| {
                    vec![resized(window, 601, 800)]
                }),
                ("its answer", HAS_APPLIED, |window, id| {
                    vec![resized(window, 601, 800), is_done(id)]
                }),
                ("height after it", HAS_APPLIED, |window, id| {
                    answered_and_resized(window, id, 601, 500)
                }),
                ("width after it", HAS_APPLIED, |window, id| {
                    answered_and_resized(window, id, 500, 800)
                }),
                ("its refusal", HAS_APPLIED, |_, id| vec![is_refused(id)]),
            ];

            fn leave_a_typed_width_before(
                text: TextStore,
                leave: Act,
                has_applied: bool,
                arrives: Arrives,
            ) -> (Window, Vec<Request>) {
                let mut window = Window::connected_with(text, ONE_PANE, of_a_custom_size());
                window.focus(WIDTH.0);
                window.draw();
                if has_applied {
                    write_and_return(&mut window, WIDTH.0, 601);
                }
                let own = number_of_the_newest_request(&window);
                write_over(&mut window, WIDTH);
                let sent = window.sent_while(|window| {
                    leave(window);
                    let events = arrives(window, own);
                    window.receive(events);
                    window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                    window.wait(1.0);
                });
                (window, sent)
            }

            #[test]
            fn a_side_left_before_a_frame_stays_typed_also_when_another_window_set_it() {
                let mut text = TextStore::new(Default::default());
                for (case, has_applied, arrives) in ARRIVES_BEFORE_THE_NEXT_FRAME {
                    let leave = leave_without_a_frame;
                    let (window, sent) =
                        leave_a_typed_width_before(text, leave, has_applied, arrives);
                    assert_eq!(in_words(&sent), "", "{case}");
                    assert_eq!(shown_width(&window), "700", "{case}");
                    assert!(can_apply(&window), "{case}");
                    text = window.text;
                }
            }

            #[test]
            fn a_side_that_was_left_is_applied_whatever_arrives_before_the_next_frame() {
                let mut text = TextStore::new(Default::default());
                for (way, leave) in WAYS_TO_LEAVE_WITHOUT_A_FRAME {
                    for (case, has_applied, arrives) in ARRIVES_BEFORE_THE_NEXT_FRAME {
                        let (mut window, sent) =
                            leave_a_typed_width_before(text, leave, has_applied, arrives);
                        assert_eq!(in_words(&sent), "", "{way}, {case}");
                        assert_eq!(shown_width(&window), "700", "{way}, {case}");
                        let sent = window.sent_while(|window| {
                            apply_by_a_press(window);
                            apply_by_a_press(window);
                            window.wait(1.0);
                        });
                        assert_eq!(in_words(&sent), "w700", "{way}, {case}");
                        assert_eq!(shown_width(&window), "700", "{way}, {case}");
                        text = window.text;
                    }
                }
            }

            #[test]
            fn a_side_typed_after_another_window_set_it_is_applied_as_it_was_typed() {
                let mut window = Window::connected(ONE_PANE, of_a_custom_size());
                window.focus(WIDTH.0);
                window.draw();
                hear(&mut window, |session| {
                    session.viewport = Viewport::custom(900, 800).unwrap();
                });
                write_over(&mut window, WIDTH);
                let sent = window.sent_while(|window| {
                    leave_without_a_frame(window);
                    hear(window, |session| session.title = "題".into());
                });
                assert_eq!(sent, []);
                let sent = window.sent_while(apply_by_a_press);
                assert_eq!(sent, [side(WIDTH.0, 700)]);
            }

            #[derive(Clone, Copy, Debug, PartialEq)]
            enum Heard {
                Size(u32, u32),
                Preset,
                Freeze,
                Title,
                Answer(u64, u32, u32),
            }

            fn sized(label: &str, (typed_side, other_side): (u32, u32)) -> Viewport {
                let (width, height) = if label == WIDTH.0 {
                    (typed_side, other_side)
                } else {
                    (other_side, typed_side)
                };
                Viewport::custom(600 + width, 800 + height).unwrap()
            }

            fn sides_shown(window: &Window) -> [u32; 2] {
                [WIDTH.0, HEIGHT.0].map(|label| shown_in(window, label).parse().unwrap())
            }

            fn events_of(window: &Window, label: &str, heard: &[Heard]) -> Vec<LinkEvent> {
                let mut session = window.screen.state.view.clone().unwrap();
                let mut event = |heard: &Heard| {
                    session.revision += 1;
                    session.frozen = None;
                    match *heard {
                        Heard::Size(typed_side, other_side)
                        | Heard::Answer(_, typed_side, other_side) => {
                            session.viewport = sized(label, (typed_side, other_side));
                        }
                        Heard::Preset => session.viewport = Viewport::DESKTOP,
                        Heard::Freeze => session.frozen = Some(frozen(1)),
                        Heard::Title => session.title.push('題'),
                    }
                    let session = Box::new(session.clone());
                    match *heard {
                        Heard::Answer(id, ..) => LinkEvent::Reply {
                            id,
                            result: Ok(Reply::Session(session)),
                        },
                        _ => LinkEvent::Session(session),
                    }
                };
                heard.iter().map(&mut event).collect()
            }

            fn accepted(window: &Window, id: u64, viewport: Viewport) -> LinkEvent {
                let mut session = window.screen.state.view.clone().unwrap();
                session.revision += 1;
                session.viewport = viewport;
                let result = Ok(Reply::Session(Box::new(session)));
                LinkEvent::Reply { id, result }
            }

            fn the_other(label: &str) -> &'static str {
                if label == WIDTH.0 { HEIGHT.0 } else { WIDTH.0 }
            }

            struct Case {
                sizes_of_the_typed_side: u32,
                while_typed: &'static [Heard],
                applies_the_other_side: bool,
                once_left: &'static [Heard],
            }

            impl Case {
                const fn new(
                    sizes_of_the_typed_side: u32,
                    applies_the_other_side: bool,
                    once_left: &'static [Heard],
                ) -> Self {
                    Self {
                        sizes_of_the_typed_side,
                        while_typed: &[],
                        applies_the_other_side,
                        once_left,
                    }
                }

                fn ends_the_typing(&self) -> bool {
                    let ends = [Heard::Preset, Heard::Freeze];
                    self.once_left.iter().any(|heard| ends.contains(heard))
                }

                fn after_a_side_is_left(
                    &self,
                    text: TextStore,
                    (label, typed): (&str, &str),
                    leave: Act,
                    in_one_poll: bool,
                ) -> (Window, Vec<Request>) {
                    let mut window = Window::connected_with(text, ONE_PANE, of_a_custom_size());
                    let base = if label == WIDTH.0 { 600 } else { 800 };
                    for further in 1..=self.sizes_of_the_typed_side {
                        write_and_return(&mut window, label, base + further);
                    }
                    if self.applies_the_other_side {
                        let further = stepped_beside(label);
                        write_and_return(&mut window, the_other(label), further);
                    }
                    write_over(&mut window, (label, typed));
                    let heard = events_of(&window, label, self.while_typed);
                    window.receive(heard);
                    let sent = window.sent_while(|window| {
                        leave(window);
                        let heard = events_of(window, label, self.once_left);
                        if in_one_poll {
                            window.receive(heard);
                        } else {
                            for event in heard {
                                window.receive_without_a_frame(vec![event]);
                            }
                            window.draw();
                        }
                        window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                        window.press_key(Key::F5);
                        window.resize_to(TWO_PANES);
                        window.wait(1.0);
                    });
                    (window, sent)
                }
            }

            const HEARD_ONCE_A_SIDE_IS_LEFT: [Case; 23] = {
                use Heard::{Answer, Freeze, Preset, Size, Title};

                [
                    Case::new(0, false, &[Size(1, 0), Size(0, 0)]),
                    Case::new(0, false, &[Size(1, 0), Size(2, 0)]),
                    Case::new(0, false, &[Size(1, 0), Size(0, 0), Title]),
                    Case::new(0, false, &[Size(0, 1), Size(0, 0)]),
                    Case::new(0, false, &[Preset, Size(0, 0)]),
                    Case::new(0, false, &[Freeze, Size(0, 0)]),
                    Case::new(0, true, &[Size(5, 0)]),
                    Case::new(0, true, &[Answer(1, 0, 1)]),
                    Case::new(0, true, &[Answer(1, 5, 1)]),
                    Case::new(0, true, &[Answer(1, 0, 1), Size(5, 1)]),
                    Case::new(0, true, &[Answer(1, 0, 1), Size(0, 9)]),
                    Case {
                        while_typed: &[Size(300, 0)],
                        ..Case::new(0, true, &[Answer(1, 300, 1), Size(0, 1)])
                    },
                    Case {
                        while_typed: &[Size(300, 0)],
                        ..Case::new(0, true, &[Answer(1, 0, 1)])
                    },
                    Case::new(1, false, &[Answer(1, 1, 0)]),
                    Case::new(1, false, &[Answer(1, 0, 0)]),
                    Case::new(1, false, &[Answer(1, 1, 0), Size(0, 0)]),
                    Case::new(1, false, &[Size(5, 0), Answer(1, 1, 0)]),
                    Case::new(1, false, &[Size(5, 0), Answer(1, 5, 0)]),
                    Case::new(1, false, &[Size(5, 0)]),
                    Case::new(2, false, &[Answer(1, 1, 0), Answer(2, 2, 0)]),
                    Case::new(2, false, &[Answer(1, 1, 0), Answer(2, 1, 0)]),
                    Case::new(1, true, &[Answer(1, 1, 0), Answer(2, 1, 1)]),
                    Case::new(1, true, &[Answer(1, 1, 0), Size(5, 0)]),
                ]
            };

            #[test]
            fn a_side_left_before_a_frame_stays_typed_until_a_preset_or_a_freeze_whatever_is_heard()
            {
                let mut text = TextStore::new(Default::default());
                for (label, typed) in [WIDTH, HEIGHT] {
                    for (at, case) in HEARD_ONCE_A_SIDE_IS_LEFT.iter().enumerate() {
                        for in_one_poll in [true, false] {
                            let name = format!("{label}, {at}, {:?}", case.once_left);
                            let leave = leave_without_a_frame;
                            let (window, sent) =
                                case.after_a_side_is_left(text, (label, typed), leave, in_one_poll);
                            assert_eq!(sent, [], "{name}");
                            let is_ended = case.ends_the_typing();
                            let session = window.screen.state.view.as_ref().unwrap().viewport;
                            let shown = if is_ended {
                                side_of(session, label).to_string()
                            } else {
                                typed.into()
                            };
                            assert_eq!(shown_in(&window, label), shown, "{name}");
                            assert_eq!(can_apply(&window), !is_ended, "{name}");
                            text = window.text;
                        }
                    }
                }
            }

            #[test]
            fn a_side_that_was_left_is_applied_once_and_stays_whatever_was_heard_before_it() {
                let mut text = TextStore::new(Default::default());
                for (label, typed) in [WIDTH, HEIGHT] {
                    for (at, case) in HEARD_ONCE_A_SIDE_IS_LEFT.iter().enumerate() {
                        for ((way, leave), in_one_poll) in WAYS_TO_LEAVE_WITHOUT_A_FRAME
                            .into_iter()
                            .flat_map(|way| [(way, true), (way, false)])
                        {
                            let name = format!("{label} by {way}, {at}, {:?}", case.once_left);
                            let (mut window, sent) =
                                case.after_a_side_is_left(text, (label, typed), leave, in_one_poll);
                            assert_eq!(sent, [], "{name}");
                            let written: u32 = typed.parse().unwrap();
                            let sent = window.sent_while(|window| {
                                apply_by_technology(window);
                                apply_by_technology(window);
                                window.wait(1.0);
                            });
                            if case.ends_the_typing() {
                                assert_eq!(sent, [], "{name}");
                                text = window.text;
                                continue;
                            }
                            assert_eq!(sent, [side(label, written)], "{name}");

                            let newest = number_of_the_newest_request(&window);
                            let last = window.screen.state.view.as_ref().unwrap().viewport;
                            let merged = with_the_side(last, label, written);
                            let sent = window.sent_while(|window| {
                                window.receive(vec![accepted(window, newest, merged)]);
                                window.wait(1.0);
                            });
                            assert_eq!(sent, [], "{name}");
                            let sides = [merged.width, merged.height];
                            assert_eq!(sides_shown(&window), sides, "{name}");
                            text = window.text;
                        }
                    }
                }
            }

            fn side_of(viewport: Viewport, label: &str) -> u32 {
                if label == WIDTH.0 {
                    viewport.width
                } else {
                    viewport.height
                }
            }

            fn with_the_side(viewport: Viewport, label: &str, length: u32) -> Viewport {
                let (width, height) = if label == WIDTH.0 {
                    (length, viewport.height)
                } else {
                    (viewport.width, length)
                };
                Viewport::custom(width, height).unwrap()
            }

            fn apply_both_sides_one_further_from(window: &mut Window, label: &str) {
                for label in [label, the_other(label)] {
                    let further = untouched_beside(the_other(label)) + 1;
                    write_and_return(window, label, further);
                }
            }

            #[test]
            fn a_refusal_of_an_older_request_takes_no_side_back_whenever_it_arrives() {
                #[derive(Clone, Copy, Debug, PartialEq)]
                enum Refused {
                    WhileTyped,
                    OnceLeft,
                    AfterTheFrame,
                }
                use Refused::{AfterTheFrame, OnceLeft, WhileTyped};

                for (label, typed) in [WIDTH, HEIGHT] {
                    for refused in [WhileTyped, OnceLeft, AfterTheFrame] {
                        let name = format!("{label}, {refused:?}");
                        let mut window = Window::connected(ONE_PANE, of_a_custom_size());
                        apply_both_sides_one_further_from(&mut window, label);
                        assert_eq!(number_of_the_newest_request(&window), 2);
                        write_over(&mut window, (label, typed));
                        let sent = window.sent_while(|window| {
                            if refused == WhileTyped {
                                window.receive(vec![is_refused(1)]);
                            }
                            leave_without_a_frame(window);
                            if refused == OnceLeft {
                                window.receive(vec![is_refused(1)]);
                            }
                            window.draw();
                            if refused == AfterTheFrame {
                                window.receive(vec![is_refused(1)]);
                            }
                            window.wait(1.0);
                        });
                        assert_eq!(sent, [], "{name}");
                        assert_eq!(shown_in(&window, label), typed, "{name}");
                        let written: u32 = typed.parse().unwrap();
                        let sent = window.sent_while(apply_by_a_press);
                        assert_eq!(sent, [side(label, written)], "{name}");

                        let both_further = Viewport::custom(601, 801).unwrap();
                        let merged = with_the_side(both_further, label, written);
                        for (id, viewport) in [(2, both_further), (3, merged)] {
                            let sent = window.sent_while(|window| {
                                window.receive(vec![accepted(window, id, viewport)]);
                                window.wait(1.0);
                            });
                            assert_eq!(sent, [], "{name}, {id}");
                            let sides = [merged.width, merged.height];
                            assert_eq!(sides_shown(&window), sides, "{name}, {id}");
                        }
                    }
                }
            }

            fn go_to_the_other_pane_by_keys_without_a_frame(window: &mut Window) {
                let modifiers = Modifiers {
                    shift: true,
                    ..Modifiers::on_apple()
                };
                while window.screen.tree.focused() != Some(window.screen.pane_switch) {
                    let key = Key::Tab;
                    window.take_without_a_frame(&Event::KeyDown { key, modifiers });
                }
                for by in [Key::ArrowRight, Key::Space] {
                    window.take_without_a_frame(&key(by));
                }
                assert_eq!(window.screen.pane, Pane::Side);
            }

            #[test]
            fn only_return_asks_for_a_side_as_soon_as_its_event_returns_and_leaving_never_does() {
                const RETURN: &str = "Return";
                let ways: [(&str, Act); 5] = [
                    ("Tab", |window| {
                        window.take_without_a_frame(&key(Key::Tab));
                    }),
                    ("⌘L", leave_without_a_frame),
                    (RETURN, |window| {
                        window.take_without_a_frame(&key(Key::Enter));
                    }),
                    ("a press elsewhere", |window| {
                        let pos = centre(window, named(window, "アドレス"));
                        let button = PRIMARY;
                        window.take_without_a_frame(&Event::PointerDown { pos, button });
                    }),
                    (
                        "the other pane by keys",
                        go_to_the_other_pane_by_keys_without_a_frame,
                    ),
                ];
                type Arrives = fn(&Window, &str) -> LinkEvent;
                const ENDS_THE_TYPING: bool = true;
                const LEAVES_IT: bool = false;
                let news_after_it: [(&str, bool, Arrives); 9] = [
                    ("a view with that side", LEAVES_IT, |window, label| {
                        news(window, |session| {
                            session.viewport = with_the_side(session.viewport, label, 500);
                        })
                    }),
                    ("a view with the other side", LEAVES_IT, |window, label| {
                        news(window, |session| {
                            session.viewport =
                                with_the_side(session.viewport, the_other(label), 500);
                        })
                    }),
                    ("a view with a preset", ENDS_THE_TYPING, |window, _| {
                        news(window, |session| session.viewport = Viewport::TABLET)
                    }),
                    ("a view with a freeze", ENDS_THE_TYPING, |window, _| {
                        news(window, |session| session.frozen = Some(frozen(1)))
                    }),
                    ("the older answer", LEAVES_IT, |window, _| {
                        accepted(window, 1, Viewport::custom(601, 800).unwrap())
                    }),
                    ("the older refusal", LEAVES_IT, |_, _| is_refused(1)),
                    ("the newer answer", LEAVES_IT, |window, _| {
                        accepted(window, 2, Viewport::custom(601, 801).unwrap())
                    }),
                    ("the newer refusal", LEAVES_IT, |_, _| is_refused(2)),
                    (
                        "the answer after another window",
                        LEAVES_IT,
                        |window, label| {
                            let further = Viewport::custom(601, 801).unwrap();
                            accepted(window, 2, with_the_side(further, label, 500))
                        },
                    ),
                ];
                let mut text = TextStore::new(Default::default());
                for (label, typed) in [WIDTH, HEIGHT] {
                    for (way, leave) in ways {
                        for (heard, ends_the_typing, arrives) in news_after_it {
                            let name = format!("{label} by {way}, then {heard}");
                            let session = of_a_custom_size();
                            let mut window = Window::connected_with(text, ONE_PANE, session);
                            apply_both_sides_one_further_from(&mut window, label);
                            write_over(&mut window, (label, typed));
                            let written: u32 = typed.parse().unwrap();
                            let asked = [side(label, written)];
                            let (at_once, never) = (&asked[..], &asked[..0]);
                            let sent = window.sent_while(leave);
                            let expected = if way == RETURN { at_once } else { never };
                            assert_eq!(sent, expected, "{name}");
                            assert_eq!(shown_in(&window, label), typed, "{name}");

                            let sent = window.sent_while(|window| {
                                let event = arrives(window, label);
                                window.receive(vec![event]);
                                window.press_key(Key::F5);
                                window.wait(1.0);
                            });
                            assert_eq!(sent, [], "{name}");
                            let sent = window.sent_while(|window| {
                                let ended = news(window, |session| session.frozen = None);
                                window.receive(vec![ended]);
                                apply_by_technology(window);
                            });
                            let is_still_typed = way != RETURN && !ends_the_typing;
                            let expected = if is_still_typed { at_once } else { never };
                            assert_eq!(sent, expected, "{name}");
                            if way != RETURN && ends_the_typing {
                                let session = window.screen.state.view.as_ref().unwrap();
                                let sides = [session.viewport.width, session.viewport.height];
                                assert_eq!(sides_shown(&window), sides, "{name}");
                                text = window.text;
                                continue;
                            }
                            let both_further = Viewport::custom(601, 801).unwrap();
                            let merged = with_the_side(both_further, label, written);
                            let sent = window.sent_while(|window| {
                                window.receive(vec![accepted(window, 3, merged)]);
                                window.wait(1.0);
                            });
                            assert_eq!(sent, [], "{name}");
                            let sides = [merged.width, merged.height];
                            assert_eq!(sides_shown(&window), sides, "{name}");
                            text = window.text;
                        }
                    }
                }
            }

            #[test]
            fn a_refusal_of_the_newest_request_leaves_only_a_side_that_is_being_typed() {
                let compose: Act = |window| {
                    window.press_command('a');
                    window.send(Event::Composition {
                        text: "７００".into(),
                        cursor: None,
                    });
                };
                let commit: Act = |window| window.send(Event::Text("700".into()));
                let select_and_type: Act = |window| {
                    window.press_command('a');
                    window.send(Event::Text("70".into()));
                };
                let go_on: Act = |window| window.send(Event::Text("0".into()));
                for label in [WIDTH.0, HEIGHT.0] {
                    for (begin, end) in [(select_and_type, go_on), (compose, commit)] {
                        let mut window = Window::connected(ONE_PANE, of_a_custom_size());
                        apply_both_sides_one_further_from(&mut window, the_other(label));
                        begin(&mut window);
                        let sent = window.sent_while(|window| {
                            window.receive(vec![is_refused(1)]);
                            assert_eq!(shown_beside(window, label), stepped_beside(label));
                            window.receive(vec![is_refused(2)]);
                            assert_eq!(shown_beside(window, label), untouched_beside(label));
                            end(window);
                            leave_without_a_frame(window);
                        });
                        assert_eq!(sent, []);
                        let sent = window.sent_while(apply_by_a_press);
                        assert_eq!(sent, [side(label, 700)]);
                    }
                }
            }

            fn shown_in(window: &Window, label: &str) -> String {
                let field = window.screen.tree.get::<TextField>(named(window, label));
                field.unwrap().text().to_owned()
            }

            fn with_the_composition(window: &Window, label: &str) -> String {
                let field = window.screen.tree.get::<TextField>(named(window, label));
                let field = field.unwrap();
                let mut shown = field.text().to_owned();
                if !field.composition().is_empty() {
                    shown.replace_range(field.selection(), field.composition());
                }
                shown
            }

            fn write_by_key(window: &mut Window, digits: &str) {
                for digit in digits.chars() {
                    window.press_key(Key::Char(digit));
                    window.send(Event::Text(digit.into()));
                }
            }

            fn compose(window: &mut Window, text: &str) {
                window.send(Event::Composition {
                    text: text.into(),
                    cursor: None,
                });
            }

            fn select_back(window: &mut Window) {
                let modifiers = Modifiers {
                    shift: true,
                    ..Modifiers::on_apple()
                };
                let key = Key::ArrowLeft;
                window.send(Event::KeyDown { key, modifiers });
            }

            fn applied_one_further_from(text: TextStore, label: &str, length: u32) -> Window {
                let mut session = of_a_custom_size();
                session.viewport = with_the_side(session.viewport, label, length);
                let mut window = Window::connected_with(text, ONE_PANE, session);
                let sent = window.sent_while(|window| write_and_return(window, label, length + 1));
                assert_eq!(sent, [side(label, length + 1)]);
                window
            }

            fn longest(label: &str) -> u32 {
                if label == WIDTH.0 { 3840 } else { 2160 }
            }

            fn length_of(label: &str, text: &str) -> Option<u32> {
                let written = text.parse::<f64>().ok()?;
                Some(written.clamp(200.0, longest(label).into()) as u32)
            }

            #[test]
            fn a_side_is_applied_as_it_was_written_wherever_the_refusal_of_the_last_size_falls() {
                let mut text = TextStore::new(Default::default());
                for label in [WIDTH.0, HEIGHT.0] {
                    for (length, written) in [
                        (600, "700"),
                        (600, "601"),
                        (600, "600"),
                        (200, "2016"),
                        (200, "201"),
                        (209, "2106"),
                    ] {
                        for is_selected_again in [false, true] {
                            for before in 0..=written.len() {
                                let name = format!(
                                    "{label} {length}, {written} refused after {before}, \
                                     {is_selected_again}"
                                );
                                let mut window = applied_one_further_from(text, label, length);
                                if is_selected_again {
                                    window.press_command('a');
                                }
                                let (earlier, later) = written.split_at(before);
                                write_by_key(&mut window, earlier);
                                window.receive(vec![is_refused(1)]);
                                let there_before = match (is_selected_again, before) {
                                    (true, _) => String::new(),
                                    (false, 0) => length.to_string(),
                                    (false, _) => (length + 1).to_string(),
                                };
                                let kept = if before == 0 {
                                    length.to_string()
                                } else {
                                    format!("{there_before}{earlier}")
                                };
                                assert_eq!(shown_in(&window, label), kept, "{name}");
                                write_by_key(&mut window, later);
                                let whole = format!("{there_before}{written}");
                                assert_eq!(shown_in(&window, label), whole, "{name}");

                                let sent = window.sent_while(leave_without_a_frame);
                                assert_eq!(sent, [], "{name}");
                                assert_eq!(shown_in(&window, label), whole, "{name}");
                                let sent = window.sent_while(apply_by_a_press);
                                let asked = length_of(label, &whole).unwrap();
                                assert_eq!(sent, [side(label, asked)], "{name}");
                                let sent = window.sent_while(|window| {
                                    apply_by_a_press(window);
                                    window.wait(1.0);
                                });
                                assert_eq!(sent, [], "{name}");
                                assert_eq!(shown_in(&window, label), asked.to_string(), "{name}");
                                text = window.text;
                            }
                        }
                    }
                }
            }

            fn place_in_the_text(window: &Window) -> (std::ops::Range<usize>, Option<String>) {
                let context = window.screen.tree.ime_context(&window.text).unwrap();
                let composed = context.composition.map(|range| context.text[range].into());
                (context.selection, composed)
            }

            #[test]
            fn the_place_in_a_side_stays_when_the_last_size_is_refused() {
                let cases: [(&str, Act, Act, &str, Option<u32>); 12] = [
                    (
                        "between two digits",
                        |window| {
                            write_by_key(window, "216");
                            window.press_key(Key::ArrowLeft);
                            window.press_key(Key::ArrowLeft);
                        },
                        |window| write_by_key(window, "0"),
                        "216",
                        Some(2016),
                    ),
                    (
                        "a selection made backwards",
                        |window| {
                            write_by_key(window, "2016");
                            select_back(window);
                            select_back(window);
                        },
                        |window| {
                            select_back(window);
                            write_by_key(window, "50");
                        },
                        "2016",
                        Some(250),
                    ),
                    (
                        "at the end of the size",
                        |window| window.press_key(Key::ArrowRight),
                        |window| {
                            window.press_key(Key::Backspace);
                            write_by_key(window, "5");
                        },
                        "609",
                        Some(605),
                    ),
                    (
                        "at the end of the size and left",
                        |window| window.press_key(Key::ArrowRight),
                        |_| {},
                        "609",
                        None,
                    ),
                    (
                        "in a composition over the size",
                        |window| compose(window, "６"),
                        |window| {
                            compose(window, "６１");
                            window.send(Event::Text("610".into()));
                        },
                        "610",
                        Some(610),
                    ),
                    (
                        "in a composition over the size that is given up",
                        |window| compose(window, "６"),
                        |window| compose(window, ""),
                        "610",
                        Some(610),
                    ),
                    (
                        "in a composition behind what is typed",
                        |window| {
                            write_by_key(window, "20");
                            compose(window, "１");
                        },
                        |window| window.send(Event::Text("16".into())),
                        "20",
                        Some(2016),
                    ),
                    (
                        "in a composition over a part of what is typed",
                        |window| {
                            write_by_key(window, "2996");
                            window.press_key(Key::ArrowLeft);
                            select_back(window);
                            select_back(window);
                            compose(window, "０");
                        },
                        |window| window.send(Event::Text("01".into())),
                        "2996",
                        Some(2016),
                    ),
                    (
                        "in nothing at all",
                        |window| window.press_key(Key::Backspace),
                        |window| write_by_key(window, "610"),
                        "",
                        Some(610),
                    ),
                    (
                        "in nothing at all and left",
                        |window| window.press_key(Key::Backspace),
                        |_| {},
                        "",
                        None,
                    ),
                    (
                        "in what is typed and given up",
                        |window| write_by_key(window, "61"),
                        |window| window.press_key(Key::Escape),
                        "61",
                        None,
                    ),
                    (
                        "in what is typed before an arrow key",
                        |window| write_by_key(window, "608"),
                        |window| window.press_key(Key::ArrowUp),
                        "608",
                        Some(608),
                    ),
                ];
                let mut text = TextStore::new(Default::default());
                for label in [WIDTH.0, HEIGHT.0] {
                    for (name, before, after, kept, expected) in cases {
                        let name = format!("{label}, {name}");
                        let mut window = applied_one_further_from(text, label, 609);
                        window.press_command('a');
                        let sent = window.sent_while(|window| {
                            before(window);
                            let place = place_in_the_text(window);
                            window.receive(vec![is_refused(1)]);
                            assert_eq!(shown_in(window, label), kept, "{name}");
                            assert_eq!(place_in_the_text(window), place, "{name}");
                            after(window);
                            leave_without_a_frame(window);
                            window.wait(1.0);
                        });
                        assert_eq!(sent, [], "{name}");
                        let sent = window.sent_while(|window| {
                            apply_by_a_press(window);
                            window.wait(1.0);
                        });
                        let sent_side = expected.map(|length| side(label, length));
                        assert_eq!(sent, Vec::from_iter(sent_side), "{name}");
                        let shown = expected.unwrap_or(609).to_string();
                        assert_eq!(shown_in(&window, label), shown, "{name}");
                        text = window.text;
                    }
                }
            }

            fn with_a_custom_side(label: &str, length: u32) -> Viewport {
                with_the_side(of_a_custom_size().viewport, label, length)
            }

            fn hear_of_that_side(window: &mut Window, label: &str, length: u32) {
                let set = news(window, |session| {
                    session.viewport = with_the_side(session.viewport, label, length);
                });
                window.receive(vec![set]);
            }

            fn typed_over(label: &str, digits: &str) -> Window {
                let mut window = Window::connected(ONE_PANE, of_a_custom_size());
                window.click(centre(&window, named(&window, label)));
                window.press_command('a');
                write_by_key(&mut window, digits);
                window
            }

            #[test]
            fn a_side_that_was_applied_is_not_sent_again_when_it_is_left() {
                for label in [WIDTH.0, HEIGHT.0] {
                    let mut window = typed_over(label, "700");
                    for (id, length) in [(1, 701), (2, 700)] {
                        let sent =
                            window.sent_while(|window| write_and_return(window, label, length));
                        assert_eq!(sent, [side(label, length)]);
                        let viewport = with_a_custom_side(label, length);
                        window.receive(vec![accepted(&window, id, viewport)]);
                    }
                    hear_of_that_side(&mut window, label, 900);
                    let sent = window.sent_while(|window| {
                        leave_without_a_frame(window);
                        apply_by_a_press(window);
                        window.wait(1.0);
                    });
                    assert_eq!(sent, [], "{label}");
                    assert_eq!(shown_in(&window, label), "900");

                    let mut window = typed_over(label, "700");
                    write_and_return(&mut window, label, 701);
                    write_and_return(&mut window, label, 700);
                    let first = accepted(&window, 1, with_a_custom_side(label, 701));
                    window.receive(vec![first]);
                    window.receive(vec![is_refused(2)]);
                    assert_eq!(shown_in(&window, label), "701");
                    let sent = window.sent_while(|window| {
                        leave_without_a_frame(window);
                        apply_by_a_press(window);
                    });
                    assert_eq!(sent, [], "{label}");
                }
            }

            #[test]
            fn a_side_typed_as_it_was_at_a_limit_is_sent_by_no_key_and_by_no_way_out() {
                for (label, limit, further, before) in [
                    (WIDTH.0, 200, Key::ArrowDown, 201),
                    (HEIGHT.0, 200, Key::ArrowDown, 201),
                    (WIDTH.0, 3840, Key::ArrowUp, 3839),
                    (HEIGHT.0, 2160, Key::ArrowUp, 2159),
                ] {
                    for is_refused_before in [false, true] {
                        let name = format!("{label} {limit}, {is_refused_before}");
                        let shown = limit.to_string();
                        let mut session = of_a_custom_size();
                        let earlier = if is_refused_before { before } else { limit };
                        session.viewport = with_the_side(session.viewport, label, earlier);
                        let mut window = Window::connected(ONE_PANE, session);
                        if is_refused_before {
                            write_and_return(&mut window, label, limit);
                        }
                        let sent = window.sent_while(|window| {
                            window.click(centre(window, named(window, label)));
                            window.press_command('a');
                            write_by_key(window, &shown);
                            window.press_key(further);
                            if is_refused_before {
                                window.receive(vec![is_refused(1)]);
                            }
                            hear_of_that_side(window, label, 900);
                            leave_without_a_frame(window);
                            window.wait(1.0);
                        });
                        assert_eq!(sent, [], "{name}");
                        assert_eq!(shown_in(&window, label), shown, "{name}");
                        let session = window.screen.state.view.as_ref().unwrap().viewport;
                        assert_eq!(side_of(session, label), 900, "{name}");

                        let sent = window.sent_while(|window| {
                            window.click(centre(window, named(window, label)));
                            window.press_key(Key::Escape);
                            apply_by_a_press(window);
                        });
                        assert_eq!(sent, [], "{name}");
                        assert_eq!(shown_in(&window, label), "900", "{name}");
                    }
                }
            }

            #[test]
            fn a_refusal_changes_nothing_in_a_side_that_was_emptied_or_written_as_it_was() {
                for label in [WIDTH.0, HEIGHT.0] {
                    for (written, asked) in [("", None), ("600", Some(600)), ("601", Some(601))] {
                        let text = TextStore::new(Default::default());
                        let mut window = applied_one_further_from(text, label, 600);
                        window.press_command('a');
                        window.press_key(Key::Backspace);
                        write_by_key(&mut window, written);
                        let place = place_in_the_text(&window);
                        let sent = window.sent_while(|window| {
                            window.receive(vec![is_refused(1)]);
                            window.wait(0.41);
                            window.wait(1.0);
                        });
                        assert_eq!(sent, [], "{label} {written:?}");
                        assert_eq!(shown_in(&window, label), written);
                        assert_eq!(place_in_the_text(&window), place);
                        assert!(can_apply(&window));
                        let sent = window.sent_while(|window| {
                            window.press_key(Key::Enter);
                            window.press_key(Key::Enter);
                        });
                        let expected = asked.map(|length| side(label, length));
                        assert_eq!(sent, Vec::from_iter(expected), "{label} {written:?}");
                        let shown = asked.unwrap_or(600).to_string();
                        assert_eq!(shown_in(&window, label), shown);
                    }
                }
            }

            #[test]
            fn a_selection_grows_the_same_way_wherever_the_refusal_of_a_size_falls() {
                let shift_left = Event::KeyDown {
                    key: Key::ArrowLeft,
                    modifiers: Modifiers {
                        shift: true,
                        ..Modifiers::on_apple()
                    },
                };
                for label in [WIDTH.0, HEIGHT.0] {
                    for (is_drawn, composes) in [(false, false), (true, false), (true, true)] {
                        let text = TextStore::new(Default::default());
                        let mut window = applied_one_further_from(text, label, 600);
                        window.press_command('a');
                        write_by_key(&mut window, "2016");
                        window.take_without_a_frame(&shift_left);
                        if is_drawn {
                            window.draw();
                        }
                        if composes {
                            compose(&mut window, "５");
                        }
                        window.receive(vec![is_refused(1)]);
                        if composes {
                            compose(&mut window, "");
                        }
                        select_back(&mut window);
                        assert_eq!(place_in_the_text(&window), (2..4, None));
                        write_by_key(&mut window, "5");
                        assert_eq!(shown_in(&window, label), "205");
                        let sent = window.sent_while(leave_without_a_frame);
                        assert_eq!(sent, [], "{is_drawn} {composes}");
                        let sent = window.sent_while(apply_by_a_press);
                        assert_eq!(sent, [side(label, 205)], "{is_drawn} {composes}");
                    }
                }
            }

            fn redo(window: &mut Window) {
                let modifiers = Modifiers {
                    shift: true,
                    ..COMMAND
                };
                let key = Key::Char('z');
                window.send(Event::KeyDown { key, modifiers });
            }

            #[test]
            fn what_is_typed_is_undone_as_if_no_other_window_had_changed_the_side() {
                for (label, length) in [(WIDTH.0, "600"), (HEIGHT.0, "800")] {
                    for undone in 0..=2 {
                        let mut window = typed_over(label, "700");
                        window.press_key(Key::ArrowLeft);
                        window.press_key(Key::Backspace);
                        for before in 0..=2 {
                            if before == undone {
                                hear_of_that_side(&mut window, label, 900);
                            }
                            assert_eq!(shown_in(&window, label), ["70", "700", length][before]);
                            window.press_command('z');
                        }
                        assert_eq!(shown_in(&window, label), length);
                        let sent = window.sent_while(|window| {
                            leave_without_a_frame(window);
                            window.wait(1.0);
                        });
                        assert_eq!(sent, [], "{label} {undone}");
                        assert_eq!(shown_in(&window, label), length);
                        let sent = window.sent_while(apply_by_a_press);
                        assert_eq!(sent, [side(label, length.parse().unwrap())]);
                    }

                    let mut window = typed_over(label, "700");
                    hear_of_that_side(&mut window, label, 900);
                    window.press_command('z');
                    assert_eq!(shown_in(&window, label), length);
                    redo(&mut window);
                    assert_eq!(shown_in(&window, label), "700");
                    let sent = window.sent_while(leave_without_a_frame);
                    assert_eq!(sent, []);
                    let sent = window.sent_while(apply_by_a_press);
                    assert_eq!(sent, [side(label, 700)]);
                }
            }

            #[test]
            fn an_arrow_key_after_the_typing_was_undone_changes_no_length_whatever_was_heard() {
                for (label, length) in [(WIDTH.0, 600), (HEIGHT.0, 800)] {
                    let mut window = typed_over(label, "700");
                    hear_of_that_side(&mut window, label, length + 1);
                    window.press_command('z');
                    hear_of_that_side(&mut window, label, 1000);
                    assert_eq!(shown_in(&window, label), length.to_string());
                    let sent = window.sent_while(|window| window.press_key(Key::ArrowUp));
                    assert_eq!(sent, []);
                    assert_eq!(shown_in(&window, label), length.to_string());
                    let sent = window.sent_while(apply_by_a_press);
                    assert_eq!(sent, [side(label, length)]);
                }
            }

            #[test]
            fn a_key_during_a_composition_ends_no_typing() {
                let keys = [Key::Escape, Key::Enter, Key::ArrowUp, Key::PageDown];
                for label in [WIDTH.0, HEIGHT.0] {
                    for typed in ["", "601"] {
                        for by in keys {
                            let text = TextStore::new(Default::default());
                            let mut window = applied_one_further_from(text, label, 600);
                            window.press_command('a');
                            window.press_key(Key::Backspace);
                            write_by_key(&mut window, typed);
                            compose(&mut window, "５");
                            window.receive(vec![is_refused(1)]);
                            let place = place_in_the_text(&window);
                            let sent = window.sent_while(|window| window.press_key(by));
                            assert_eq!(sent, [], "{label}, {typed:?}, {by:?}");
                            assert_eq!(shown_in(&window, label), typed);
                            assert_eq!(place_in_the_text(&window), place);
                            assert!(can_apply(&window));
                        }
                    }
                }
            }

            #[derive(Clone, Copy, Debug, PartialEq)]
            enum Next {
                Leaving,
                Return,
                Tab,
                APressOnTheAddress,
                APressOnThePage,
                APreset,
                Escape,
                TheRightEdge { is_upper: bool },
                TheKey(Key),
                APressOnApply,
            }

            impl Next {
                const ALL: [Next; 14] = [
                    Next::Leaving,
                    Next::Return,
                    Next::Tab,
                    Next::APressOnTheAddress,
                    Next::APressOnThePage,
                    Next::APreset,
                    Next::Escape,
                    Next::TheRightEdge { is_upper: true },
                    Next::TheRightEdge { is_upper: false },
                    Next::TheKey(Key::ArrowUp),
                    Next::TheKey(Key::ArrowDown),
                    Next::TheKey(Key::PageUp),
                    Next::TheKey(Key::PageDown),
                    Next::APressOnApply,
                ];

                fn act(self, window: &mut Window, label: &str) {
                    match self {
                        Next::Leaving => leave_without_a_frame(window),
                        Next::Return => window.take_without_a_frame(&key(Key::Enter)),
                        Next::Tab => window.take_without_a_frame(&key(Key::Tab)),
                        Next::APressOnTheAddress => {
                            let address = centre(window, named(window, "アドレス"));
                            press_without_a_frame(window, address);
                        }
                        Next::APressOnThePage => {
                            let page = window.at(150.0, 60.0);
                            press_without_a_frame(window, page);
                        }
                        Next::APreset => choose_by_a_press(window, 0),
                        Next::Escape => window.take_without_a_frame(&key(Key::Escape)),
                        Next::TheRightEdge { is_upper } => {
                            let upper = right_edge_of(window, label);
                            let below = if is_upper { 0.0 } else { 12.0 };
                            press_without_a_frame(window, Point::new(upper.x, upper.y + below));
                        }
                        Next::TheKey(by) => window.take_without_a_frame(&key(by)),
                        Next::APressOnApply => apply_by_a_press(window),
                    }
                }

                fn applies(self) -> bool {
                    matches!(self, Next::Return | Next::APressOnApply)
                }

                fn ends_the_typing(self) -> bool {
                    self.applies() || matches!(self, Next::APreset | Next::Escape)
                }

                fn is_a_press_elsewhere(self) -> bool {
                    matches!(
                        self,
                        Next::APressOnTheAddress
                            | Next::APressOnThePage
                            | Next::APreset
                            | Next::APressOnApply
                    )
                }

                fn expected(self, label: &str, is_typed: bool, text: &str) -> Vec<Request> {
                    if self == Next::APreset {
                        let viewport = PRESETS[0];
                        return vec![Request::SetViewport { viewport }];
                    }
                    let asked = length_of(label, text).filter(|_| is_typed && self.applies());
                    Vec::from_iter(asked.map(|length| side(label, length)))
                }
            }

            fn sizes_sent_while(
                window: &mut Window,
                act: impl FnOnce(&mut Window),
            ) -> Vec<Request> {
                let mut sent = window.sent_while(act);
                sent.retain(|request| !matches!(request, Request::Input { .. }));
                sent
            }

            #[test]
            fn only_return_and_apply_send_a_side_and_only_a_preset_and_escape_give_it_up() {
                let mut text = TextStore::new(Default::default());
                for label in [WIDTH.0, HEIGHT.0] {
                    for typed in ["", "599", "600", "601", "602", "0601", "591", "611"] {
                        for next in Next::ALL {
                            let name = format!("{label}, {typed:?}, {next:?}");
                            let mut window = applied_one_further_from(text, label, 600);
                            window.show(None);
                            window.press_command('a');
                            window.press_key(Key::Backspace);
                            write_by_key(&mut window, typed);
                            window.receive(vec![is_refused(1)]);
                            assert_eq!(shown_in(&window, label), typed, "{name}");
                            let sent =
                                sizes_sent_while(&mut window, |window| next.act(window, label));
                            assert_eq!(sent, next.expected(label, true, typed), "{name}");
                            let asked = length_of(label, typed).filter(|_| next.applies());
                            let length = asked.unwrap_or(600);
                            let shown = if next.ends_the_typing() {
                                length.to_string()
                            } else {
                                typed.into()
                            };
                            assert_eq!(shown_in(&window, label), shown, "{name}");
                            assert_eq!(can_apply(&window), !next.ends_the_typing(), "{name}");
                            if next == Next::APreset {
                                text = window.text;
                                continue;
                            }

                            let is_a_size = |sent: &Request| matches!(sent, Request::Resize { .. });
                            let newest = window.requests().iter().rposition(is_a_size).unwrap();
                            let viewport = with_a_custom_side(label, length);
                            let answer = accepted(&window, newest as u64 + 1, viewport);
                            window.receive(vec![answer]);
                            hear_of_that_side(&mut window, label, 1000);
                            let sent = sizes_sent_while(&mut window, |window| {
                                leave_without_a_frame(window);
                                window.wait(1.0);
                            });
                            assert_eq!(sent, [], "{name}");
                            let is_typed = !next.ends_the_typing();
                            let shown = if is_typed { typed } else { "1000" };
                            assert_eq!(shown_in(&window, label), shown, "{name}");
                            let sent = sizes_sent_while(&mut window, apply_by_a_press);
                            let expected = Next::APressOnApply.expected(label, is_typed, typed);
                            assert_eq!(sent, expected, "{name}");
                            text = window.text;
                        }
                    }
                }
            }

            #[test]
            fn what_waits_on_the_page_goes_before_a_side_that_is_applied() {
                let turn: Act = |window| {
                    let delta = Point::new(0.0, 10.0);
                    let pos = window.at(150.0, 60.0);
                    window.take_without_a_frame(&Event::Wheel {
                        pos,
                        delta,
                        glide: false,
                    });
                };
                let move_over_the_page: Act = |window| {
                    let pos = window.at(170.0, 60.0);
                    window.take_without_a_frame(&Event::PointerMove { pos });
                };
                let in_the_field_and_return: Act = |window| {
                    window.focus(WIDTH.0);
                    window.take_without_a_frame(&key(Key::Enter));
                };
                for (label, length) in [(WIDTH.0, "600"), (HEIGHT.0, "800")] {
                    for (waits, word) in [(turn, "turn"), (move_over_the_page, "move")] {
                        for apply in [
                            apply_by_a_press,
                            apply_by_technology,
                            in_the_field_and_return,
                        ] {
                            let mut window = typed_over(label, length);
                            window.show(None);
                            hear_of_that_side(&mut window, label, 900);
                            let sent = window.sent_while(|window| {
                                waits(window);
                                Next::APressOnTheAddress.act(window, label);
                                window.wait(A_MOMENT);
                            });
                            assert_eq!(in_words(&sent).replace(" leave", ""), word, "{label}");
                            let sent = window.sent_while(|window| {
                                Next::APressOnThePage.act(window, label);
                            });
                            assert_eq!(in_words(&sent), "press release", "{label}");
                            let sent = window.sent_while(|window| {
                                waits(window);
                                apply(window);
                                window.wait(1.0);
                            });
                            let size = in_a_word(&side(label, length.parse().unwrap()));
                            let words = in_words(&sent).replace(" leave", "");
                            assert_eq!(words, format!("{word} {size}"), "{label}");
                        }
                    }
                }
            }

            #[test]
            fn a_side_that_was_left_in_any_way_is_still_there_and_is_applied_once() {
                let shift_tab: Act = |window| {
                    let modifiers = Modifiers {
                        shift: true,
                        ..Modifiers::on_apple()
                    };
                    let key = Key::Tab;
                    window.take_without_a_frame(&Event::KeyDown { key, modifiers });
                };
                let ways: [(&str, Act); 9] = [
                    ("Tab", |window| {
                        window.take_without_a_frame(&key(Key::Tab));
                    }),
                    ("⇧Tab", shift_tab),
                    ("⌘L", leave_without_a_frame),
                    ("a press on the address", |window| {
                        Next::APressOnTheAddress.act(window, "");
                    }),
                    ("a press on the page", |window| {
                        Next::APressOnThePage.act(window, "");
                    }),
                    ("a press on 戻る", |window| {
                        let back = centre(window, window.button("戻る"));
                        press_without_a_frame(window, back);
                    }),
                    (
                        "the other pane by keys",
                        go_to_the_other_pane_by_keys_without_a_frame,
                    ),
                    ("assistive technology", go_to_the_address_by_technology),
                    ("戻る by assistive technology", go_back_by_technology),
                ];
                let mut text = TextStore::new(Default::default());
                for (label, typed) in [WIDTH, HEIGHT] {
                    for (way, leave) in ways {
                        for is_drawn in [false, true] {
                            let name = format!("{label} by {way}, {is_drawn}");
                            let session = of_a_custom_size();
                            let mut window = Window::connected_with(text, ONE_PANE, session);
                            window.show(None);
                            write_over(&mut window, (label, typed));
                            let field = named(&window, label);
                            let is_a_size = |request: &Request| {
                                matches!(
                                    request,
                                    Request::Resize { .. } | Request::SetViewport { .. }
                                )
                            };
                            let mut sent = window.sent_while(|window| {
                                leave(window);
                                if is_drawn {
                                    window.wait(1.0);
                                }
                            });
                            sent.retain(is_a_size);
                            assert_eq!(sent, [], "{name}");
                            assert_ne!(window.screen.tree.focused(), Some(field), "{name}");
                            assert_eq!(shown_in(&window, label), typed, "{name}");
                            assert!(can_apply(&window), "{name}");
                            for expected in [vec![side(label, typed.parse().unwrap())], vec![]] {
                                let sent = window.sent_while(|window| {
                                    apply_by_a_press(window);
                                    if is_drawn {
                                        window.wait(1.0);
                                    }
                                });
                                assert_eq!(sent, expected, "{name}");
                                assert!(!can_apply(&window), "{name}");
                            }
                            text = window.text;
                        }
                    }
                }
            }

            struct Composed {
                keys: &'static [Key],
                text: &'static str,
            }

            const COMPOSED: [Composed; 3] = [
                Composed {
                    keys: &[],
                    text: "700",
                },
                Composed {
                    keys: &[Key::Home, Key::ArrowRight],
                    text: "5",
                },
                Composed {
                    keys: &[Key::End],
                    text: "1",
                },
            ];

            impl Composed {
                fn shown_in(&self, label: &str) -> String {
                    let session = side_of(of_a_custom_size().viewport, label).to_string();
                    match self.keys {
                        [] => self.text.into(),
                        [Key::End] => format!("{session}{}", self.text),
                        _ => format!("{}{}{}", &session[..1], self.text, &session[1..]),
                    }
                }

                fn open_in(&self, text: TextStore, label: &str) -> Window {
                    let mut window = Window::connected_with(text, ONE_PANE, of_a_custom_size());
                    window.show(None);
                    window.click(centre(&window, named(&window, label)));
                    window.press_command('a');
                    for by in self.keys {
                        window.press_key(*by);
                    }
                    for end in 1..=self.text.len() {
                        compose(&mut window, &self.text[..end]);
                    }
                    assert_eq!(with_the_composition(&window, label), self.shown_in(label));
                    window.wait(1.0);
                    window
                }
            }

            #[test]
            fn a_composition_stays_in_a_side_that_is_left_and_is_applied_once() {
                let ways: [(&str, Act); 9] = [
                    ("a press on the width", |window| {
                        press_without_a_frame(window, centre(window, named(window, WIDTH.0)));
                    }),
                    ("a press on the height", |window| {
                        press_without_a_frame(window, centre(window, named(window, HEIGHT.0)));
                    }),
                    ("a press on the address", |window| {
                        Next::APressOnTheAddress.act(window, "");
                    }),
                    ("a press on the page", |window| {
                        Next::APressOnThePage.act(window, "");
                    }),
                    ("a press beside every control", |window| {
                        let field = window.screen.tree.window_rect(named(window, HEIGHT.0));
                        let apply = window.screen.tree.window_rect(apply_button(window));
                        let (field, apply) = (field.unwrap(), apply.unwrap());
                        let between = (field.right() + apply.x) / 2.0;
                        press_without_a_frame(window, Point::new(between, apply.y + 1.0));
                    }),
                    ("a press on the other pane", |window| {
                        let switch = window.screen.tree.window_rect(window.screen.pane_switch);
                        let switch = switch.unwrap();
                        let pos = Point::new(
                            switch.x + switch.width * 0.75,
                            switch.y + switch.height / 2.0,
                        );
                        press_without_a_frame(window, pos);
                        assert_eq!(window.screen.pane, Pane::Side);
                    }),
                    ("the start of a press on 適用", |window| {
                        let pos = centre(window, apply_button(window));
                        let button = PRIMARY;
                        window.take_without_a_frame(&Event::PointerDown { pos, button });
                        let pos = window.at(150.0, 60.0);
                        window.take_without_a_frame(&Event::PointerMove { pos });
                        window.take_without_a_frame(&Event::PointerUp { pos, button });
                    }),
                    ("assistive technology", |window| {
                        go_to_the_address_by_technology(window);
                        window.draw();
                    }),
                    ("戻る by assistive technology", |window| {
                        go_back_by_technology(window);
                        window.draw();
                    }),
                ];
                let mut text = TextStore::new(Default::default());
                for label in [WIDTH.0, HEIGHT.0] {
                    for composed in &COMPOSED {
                        for (way, leave) in ways {
                            let stays_there = way.ends_with(if label == WIDTH.0 {
                                "on the width"
                            } else {
                                "on the height"
                            });
                            for (is_heard, is_drawn) in
                                [(false, false), (false, true), (true, false), (true, true)]
                            {
                                let shown = composed.shown_in(label);
                                let name =
                                    format!("{label}, {shown} by {way}, {is_heard}, {is_drawn}");
                                let mut window = composed.open_in(text, label);
                                if is_heard {
                                    hear_of_that_side(&mut window, label, 900);
                                }
                                let sent = window.sent_while(|window| {
                                    leave(window);
                                    if is_drawn {
                                        window.wait(1.0);
                                    }
                                });
                                assert_eq!(asked_for_a_size(&sent), [], "{name}");
                                assert_eq!(with_the_composition(&window, label), shown, "{name}");
                                let field = named(&window, label);
                                let is_in_use = window.screen.tree.focused() == Some(field);
                                assert_eq!(is_in_use, stays_there, "{name}");
                                assert!(can_apply(&window), "{name}");
                                let length = length_of(label, &shown).unwrap();
                                for expected in [vec![side(label, length)], vec![]] {
                                    let sent = window.sent_while(|window| {
                                        apply_by_a_press(window);
                                        if is_drawn {
                                            window.wait(1.0);
                                        }
                                    });
                                    assert_eq!(asked_for_a_size(&sent), expected, "{name}");
                                    assert_eq!(shown_in(&window, label), length.to_string());
                                    assert!(!can_apply(&window), "{name}");
                                }
                                text = window.text;
                            }
                        }
                    }
                }
            }

            fn asked_for_a_size(sent: &[Request]) -> Vec<Request> {
                let is_a_size = |request: &&Request| {
                    matches!(
                        request,
                        Request::Resize { .. } | Request::SetViewport { .. }
                    )
                };
                sent.iter().filter(is_a_size).cloned().collect()
            }

            #[test]
            fn apply_sends_what_a_side_shows_during_a_composition() {
                let ways: [(&str, Act); 2] = [
                    ("a press", apply_by_a_press),
                    ("assistive technology", apply_by_technology),
                ];
                let mut text = TextStore::new(Default::default());
                for label in [WIDTH.0, HEIGHT.0] {
                    for composed in &COMPOSED {
                        for (way, apply) in ways {
                            for is_heard in [false, true] {
                                let shown = composed.shown_in(label);
                                let name = format!("{label}, {shown} by {way}, {is_heard}");
                                let mut window = composed.open_in(text, label);
                                if is_heard {
                                    hear_of_that_side(&mut window, label, 900);
                                }
                                let length = length_of(label, &shown).unwrap();
                                let sent = window.sent_while(apply);
                                assert_eq!(sent, [side(label, length)], "{name}");
                                window.draw();
                                assert_eq!(
                                    with_the_composition(&window, label),
                                    length.to_string(),
                                    "{name}"
                                );
                                let sent = window.sent_while(|window| {
                                    apply_by_a_press(window);
                                    apply_by_technology(window);
                                    window.wait(1.0);
                                });
                                assert_eq!(sent, [], "{name}");
                                text = window.text;
                            }
                        }
                    }
                }
            }

            #[test]
            fn a_composition_that_a_press_ends_is_undone_as_one_that_was_accepted() {
                for label in [WIDTH.0, HEIGHT.0] {
                    let session = side_of(of_a_custom_size().viewport, label).to_string();
                    let [pressed, accepted] = [false, true].map(|is_accepted| {
                        let text = TextStore::new(Default::default());
                        let mut window = COMPOSED[0].open_in(text, label);
                        if is_accepted {
                            window.send(Event::Text(COMPOSED[0].text.into()));
                        }
                        Next::APressOnTheAddress.act(&mut window, label);
                        window.wait(1.0);
                        window.click(centre(&window, named(&window, label)));
                        let mut shown = vec![shown_in(&window, label)];
                        for undoes in [true, false] {
                            if undoes {
                                window.press_command('z');
                            } else {
                                redo(&mut window);
                            }
                            shown.push(shown_in(&window, label));
                        }
                        shown
                    });
                    assert_eq!(pressed, ["700", &session, "700"]);
                    assert_eq!(pressed, accepted);
                }
            }

            #[test]
            fn a_composition_goes_on_at_a_press_on_its_side_and_ends_unsent_at_a_preset() {
                for label in [WIDTH.0, HEIGHT.0] {
                    let text = TextStore::new(Default::default());
                    let mut window = COMPOSED[0].open_in(text, label);
                    for is_upper in [true, false] {
                        let press = Next::TheRightEdge { is_upper };
                        let sent = window.sent_while(|window| press.act(window, label));
                        assert_eq!(sent, []);
                        assert_eq!(place_in_the_text(&window).1.as_deref(), Some("700"));
                    }
                    let shown = |window: &Window| {
                        [WIDTH.0, HEIGHT.0].map(|label| with_the_composition(window, label))
                    };
                    let mut by_technology = COMPOSED[0].open_in(window.text, label);
                    window = COMPOSED[0].open_in(TextStore::new(Default::default()), label);
                    for (window, choose) in [
                        (&mut window, choose_by_a_press as fn(&mut Window, usize)),
                        (&mut by_technology, choose_by_technology),
                    ] {
                        let sent = window.sent_while(|window| choose(window, 0));
                        let viewport = PRESETS[0];
                        assert_eq!(sent, [Request::SetViewport { viewport }]);
                        window.draw();
                        assert_eq!(shown(window), ["600", "800"]);
                        assert!(!can_apply(window));
                    }
                }
            }

            #[test]
            fn a_composition_without_a_number_is_not_sent_and_gives_way_to_the_session() {
                for label in [WIDTH.0, HEIGHT.0] {
                    for apply in [apply_by_a_press as Act, apply_by_technology] {
                        let mut window = typed_over(label, "70");
                        compose(&mut window, "な");
                        hear_of_that_side(&mut window, label, 900);
                        assert_eq!(window.sent_while(apply), []);
                        window.draw();
                        assert_eq!(with_the_composition(&window, label), "900");
                        assert!(!can_apply(&window));
                    }
                }
            }

            #[test]
            fn a_third_click_selects_the_text_that_a_side_shows_since_the_second() {
                type Changes = fn(&mut Window, &str);
                let another_window_sets_it: Changes = |window, label| {
                    let viewport = with_a_custom_side(label, 900);
                    let set = news(window, |session| session.viewport = viewport);
                    window.receive_without_a_frame(vec![set]);
                };
                let changes: [(&str, u32, &str, Changes, &str); 7] = [
                    ("another window", 1000, "", another_window_sets_it, "900"),
                    (
                        "a refusal",
                        600,
                        "1000\n",
                        |window, _| window.receive_without_a_frame(vec![is_refused(1)]),
                        "600",
                    ),
                    (
                        "Escape",
                        600,
                        "1000",
                        |window, _| window.take_without_a_frame(&key(Key::Escape)),
                        "600",
                    ),
                    (
                        "Return",
                        600,
                        "99999",
                        |window, _| window.take_without_a_frame(&key(Key::Enter)),
                        "",
                    ),
                    (
                        "a digit",
                        1000,
                        "",
                        |window, _| window.take_without_a_frame(&Event::Text("5".into())),
                        "5",
                    ),
                    (
                        "Backspace",
                        1000,
                        "",
                        |window, _| window.take_without_a_frame(&key(Key::Backspace)),
                        "",
                    ),
                    (
                        "more digits",
                        600,
                        "",
                        |window, _| window.take_without_a_frame(&Event::Text("12345".into())),
                        "12345",
                    ),
                ];
                for label in [WIDTH.0, HEIGHT.0] {
                    for (change, length, written, happens, shown) in changes {
                        let mut session = of_a_custom_size();
                        session.viewport = with_a_custom_side(label, length);
                        let mut window = Window::connected(ONE_PANE, session);
                        if !written.is_empty() {
                            write_over(&mut window, (label, written.trim_end()));
                        }
                        if written.ends_with('\n') {
                            window.press_key(Key::Enter);
                        }
                        let edge = right_edge_of(&window, label);
                        for _ in 0..2 {
                            window.wait(0.1);
                            window.click(edge);
                        }
                        window.wait(0.1);
                        happens(&mut window, label);
                        let shown = match change {
                            "Return" => longest(label).to_string(),
                            _ => shown.to_owned(),
                        };
                        assert_eq!(shown_in(&window, label), shown, "{label}, {change}");
                        let sent = window.sent_while(|window| press_without_a_frame(window, edge));
                        assert_eq!(sent, [], "{label}, {change}");
                        assert_eq!(shown_in(&window, label), shown, "{label}, {change}");
                        assert!(window.screen.needs_update(window.size), "{label}, {change}");
                        assert!(window.screen.prepare(window.size, &mut window.text));
                        let place = place_in_the_text(&window);
                        assert_eq!(place, (0..shown.len(), None), "{label}, {change}");
                    }
                }
            }

            #[test]
            fn a_third_click_selects_the_text_that_was_shortened_since_the_second_anywhere() {
                const SEARCH: &str = "コンソールの絞り込み";
                fn text_in(window: &Window, label: &str) -> String {
                    let (tree, id) = (&window.screen.tree, named(window, label));
                    let field = tree.get::<TextField>(id).map(TextField::text);
                    let search = tree.get::<SearchField>(id).map(SearchField::text);
                    let area = tree.get::<TextArea>(id).map(TextArea::text);
                    let view = tree.get::<TextView>(id).map(TextView::text);
                    field.or(search).or(area).or(view).unwrap().to_owned()
                }
                let places: [(&str, Act, Act, &str); 4] = [
                    (
                        "アドレス",
                        |_| {},
                        |window| {
                            let event = news(window, |session| session.url = "http://a".into());
                            window.receive_without_a_frame(vec![event]);
                        },
                        "http://a",
                    ),
                    (
                        SEARCH,
                        |window| {
                            window.fill_the_side_panel();
                            window.click(centre(window, named(window, SEARCH)));
                            window.send(Event::Text("abcd".into()));
                            window.wait(1.0);
                        },
                        |window| window.take_without_a_frame(&Event::Text("x".into())),
                        "x",
                    ),
                    (
                        "送信するプロンプト",
                        |window| {
                            window.fill_the_side_panel();
                            window.screen.show_tab(FEEDBACK_TAB);
                            window.settle();
                        },
                        |window| {
                            window.screen.state.prompt = Some(Ok(PromptDraft {
                                revision: 0,
                                text: "文".into(),
                                screenshots: Vec::new(),
                                shortened: false,
                            }));
                            window.screen.sync(&mut window.text);
                        },
                        "文",
                    ),
                    (
                        "選択した注釈のコメント",
                        |window| {
                            window.fill_the_side_panel();
                            window.screen.state.selected = Some(1);
                            window.screen.show_tab(FEEDBACK_TAB);
                            window.settle();
                        },
                        |window| {
                            window.screen.state.feedback.annotations[0].comment = "余".into();
                            window.screen.sync(&mut window.text);
                        },
                        "余",
                    ),
                ];
                for (label, open, shorten, shown) in places {
                    let mut window = Window::connected(TWO_PANES, view());
                    open(&mut window);
                    let rect = window.screen.tree.window_rect(named(&window, label));
                    let rect = rect.unwrap();
                    let past_the_text = Point::new(rect.right() - 40.0, rect.y + 14.0);
                    for _ in 0..2 {
                        window.wait(0.1);
                        window.click(past_the_text);
                    }
                    window.wait(0.1);
                    shorten(&mut window);
                    press_without_a_frame(&mut window, past_the_text);
                    assert_eq!(text_in(&window, label), shown, "{label}");
                    window.send(Event::Text("z".into()));
                    assert_eq!(text_in(&window, label), "z", "{label}");
                }
            }

            #[test]
            fn a_change_before_a_press_is_still_drawn_when_the_press_does_nothing() {
                let mut window = COMPOSED[0].open_in(TextStore::new(Default::default()), WIDTH.0);
                let edge = right_edge_of(&window, WIDTH.0);
                window.take_without_a_frame(&Event::Composition {
                    text: "7".into(),
                    cursor: None,
                });
                press_without_a_frame(&mut window, edge);
                assert!(window.screen.needs_update(window.size));
                assert!(window.screen.prepare(window.size, &mut window.text));
            }

            /// In these windows an annotation waits for the person once the page has
            /// loaded, and none while it loads: the count that the header then shows is
            /// what moves the sides.
            fn let_an_annotation_wait_once_loaded(window: &mut Window) {
                use web_preview::review::{Progress, Review};
                let state = &mut window.screen.state;
                let has_loaded = state.view.as_ref().unwrap().load == Load::Loaded;
                let review = Review {
                    progress: Progress::Asked,
                    ..Default::default()
                };
                let waiting = has_loaded.then(|| Annotation {
                    id: 1,
                    frame: 1,
                    mark: Mark::Region(BOX),
                    comment: "余白".into(),
                    review,
                });
                state.feedback.annotations = waiting.into_iter().collect();
                window.screen.synced = false;
            }

            /// A window whose header has the button 適用 on a line of its own once the
            /// page has loaded, and not while it loads. Which widths do that depends
            /// on the system's fonts, so it is measured: the middle of them.
            fn wrapping() -> Size {
                static MEASURED: OnceLock<f32> = OnceLock::new();
                let size = |width| Size::new(width, 860.0);
                let measure = || {
                    let mut text = Some(TextStore::new(Default::default()));
                    let mut line_of_apply = |width: u16, load| {
                        let session = SessionView {
                            load,
                            ..of_a_custom_size()
                        };
                        let text_of_last = text.take().unwrap();
                        let mut window =
                            Window::connected_with(text_of_last, size(width.into()), session);
                        let_an_annotation_wait_once_loaded(&mut window);
                        window.draw();
                        let y = centre(&window, apply_button(&window)).y;
                        text = Some(window.text);
                        y
                    };
                    let mut narrowest_on_one_line = |load: Load| {
                        let (mut wraps, mut fits) = (500, 1600);
                        let first_line = line_of_apply(fits, load.clone());
                        assert!(line_of_apply(wraps, load.clone()) > first_line);
                        while fits - wraps > 1 {
                            let width = (wraps + fits) / 2;
                            if line_of_apply(width, load.clone()) > first_line {
                                wraps = width;
                            } else {
                                fits = width;
                            }
                        }
                        fits
                    };
                    let while_it_loads = narrowest_on_one_line(Load::Loading);
                    let once_loaded = narrowest_on_one_line(Load::Loaded);
                    assert!(while_it_loads < once_loaded);
                    f32::from((while_it_loads + once_loaded) / 2)
                };
                size(*MEASURED.get_or_init(measure))
            }

            fn about_to_wrap(text: TextStore, is_loading: bool, viewport: Viewport) -> Window {
                let session = SessionView {
                    load: if is_loading {
                        Load::Loading
                    } else {
                        Load::Loaded
                    },
                    viewport,
                    ..of_a_custom_size()
                };
                let mut window = Window::connected_with(text, wrapping(), session);
                let_an_annotation_wait_once_loaded(&mut window);
                let meta = FrameMeta {
                    css_width: 600.0,
                    css_height: 800.0,
                    ..meta(1, None)
                };
                let shown = Ok((meta, white(600, 800)));
                window.screen.panels.preview.receive(shown);
                window.receive(Vec::new());
                window
            }

            fn turn_the_load(session: &mut SessionView) {
                session.load = match session.load {
                    Load::Loading => Load::Loaded,
                    _ => Load::Loading,
                };
            }

            fn hear_that_the_load_turns(window: &mut Window) {
                let turned = news(window, turn_the_load);
                window.receive_without_a_frame(vec![turned]);
                let_an_annotation_wait_once_loaded(window);
            }

            #[test]
            fn a_press_before_a_frame_goes_to_the_text_that_the_last_frame_showed_there() {
                let mut text = TextStore::new(Default::default());
                for is_loading in [false, true] {
                    for label in [WIDTH.0, HEIGHT.0, "アドレス"] {
                        for clicks in 1..=4 {
                            let name = format!("{label}, {clicks} clicks, {is_loading}");
                            let viewport = of_a_custom_size().viewport;
                            let mut window = about_to_wrap(text, is_loading, viewport);
                            let field = named(&window, label);
                            let seen = centre(&window, field);
                            hear_that_the_load_turns(&mut window);
                            let sent = window.sent_while(|window| {
                                for _ in 0..clicks {
                                    press_without_a_frame(window, seen);
                                }
                                window.take_without_a_frame(&chord('a'));
                                window.take_without_a_frame(&Event::Text("700".into()));
                            });
                            assert_eq!(sent, [], "{name}");
                            window.draw();
                            assert_ne!(centre(&window, field), seen, "{name}");
                            assert_eq!(window.screen.tree.focused(), Some(field), "{name}");
                            assert_eq!(shown_in(&window, label), "700", "{name}");
                            text = window.text;
                        }
                    }
                }
            }

            #[test]
            fn a_press_before_a_frame_that_moves_a_side_keeps_its_composition() {
                type Place = fn(&Window, &str) -> Point;
                let itself: Place = |window, label| centre(window, named(window, label));
                let places: [(&str, Place, bool); 5] = [
                    ("the side", itself, true),
                    ("its right edge", right_edge_of, true),
                    (
                        "the other side",
                        |window, label| {
                            let other = if label == WIDTH.0 { HEIGHT.0 } else { WIDTH.0 };
                            centre(window, named(window, other))
                        },
                        false,
                    ),
                    (
                        "the address",
                        |window, _| centre(window, named(window, "アドレス")),
                        false,
                    ),
                    (
                        "beside the page",
                        |window, _| {
                            let page = window.map().unwrap().rect();
                            Point::new(page.x - 4.0, page.y + page.height / 2.0)
                        },
                        false,
                    ),
                ];
                let mut text = TextStore::new(Default::default());
                for is_loading in [false, true] {
                    for label in [WIDTH.0, HEIGHT.0] {
                        for (place, place_of, goes_on) in places {
                            for clicks in 1..=3 {
                                let name = format!("{label}, {place}, {clicks}, {is_loading}");
                                let viewport = of_a_custom_size().viewport;
                                let mut window = about_to_wrap(text, is_loading, viewport);
                                window.click(centre(&window, named(&window, label)));
                                window.press_command('a');
                                compose(&mut window, "700");
                                window.wait(1.0);
                                let seen = place_of(&window, label);
                                hear_that_the_load_turns(&mut window);
                                let sent = window.sent_while(|window| {
                                    for _ in 0..clicks {
                                        press_without_a_frame(window, seen);
                                    }
                                    window.draw();
                                });
                                assert_eq!(sent, [], "{name}");
                                assert_eq!(with_the_composition(&window, label), "700", "{name}");
                                let field =
                                    window.screen.tree.get::<TextField>(named(&window, label));
                                let is_open = !field.unwrap().composition().is_empty();
                                assert_eq!(is_open, goes_on, "{name}");
                                let sent = window.sent_while(apply_by_a_press);
                                assert_eq!(sent, [side(label, 700)], "{name}");
                                let sent = window.sent_while(apply_by_a_press);
                                assert_eq!(sent, [], "{name}");
                                text = window.text;
                            }
                        }
                    }
                }
            }

            #[test]
            fn apply_is_pressed_where_the_last_frame_showed_it() {
                let mut text = TextStore::new(Default::default());
                for is_loading in [false, true] {
                    for label in [WIDTH.0, HEIGHT.0] {
                        for is_composed in [false, true] {
                            let name = format!("{label}, {is_composed}, {is_loading}");
                            let viewport = of_a_custom_size().viewport;
                            let mut window = about_to_wrap(text, is_loading, viewport);
                            window.click(centre(&window, named(&window, label)));
                            window.press_command('a');
                            if is_composed {
                                compose(&mut window, "700");
                            } else {
                                write_by_key(&mut window, "700");
                            }
                            hear_that_the_load_turns(&mut window);
                            let seen = centre(&window, apply_button(&window));
                            let sent = window.sent_while(apply_by_a_press);
                            assert_eq!(sent, [side(label, 700)], "{name}");
                            window.draw();
                            assert_ne!(centre(&window, apply_button(&window)), seen, "{name}");
                            text = window.text;
                        }
                    }
                }
            }

            #[test]
            fn a_third_click_on_a_side_that_is_about_to_change_and_to_move_selects_its_text() {
                let mut text = TextStore::new(Default::default());
                for is_loading in [false, true] {
                    for label in [WIDTH.0, HEIGHT.0] {
                        let name = format!("{label}, {is_loading}");
                        let viewport = with_a_custom_side(label, 1000);
                        let mut window = about_to_wrap(text, is_loading, viewport);
                        let edge = right_edge_of(&window, label);
                        for _ in 0..2 {
                            window.wait(0.1);
                            window.click(edge);
                        }
                        window.wait(0.1);
                        let viewport = with_a_custom_side(label, 900);
                        let changed = news(&window, |session| {
                            turn_the_load(session);
                            session.viewport = viewport;
                        });
                        window.receive_without_a_frame(vec![changed]);
                        let_an_annotation_wait_once_loaded(&mut window);
                        let sent = window.sent_while(|window| {
                            let (pos, button) = (edge, PRIMARY);
                            window.take_without_a_frame(&Event::PointerDown { pos, button });
                            let pos = Point::new(edge.x + 1.0, edge.y);
                            window.take_without_a_frame(&Event::PointerMove { pos });
                            window.take_without_a_frame(&Event::PointerUp { pos, button });
                            window.draw();
                        });
                        assert_eq!(sent, [], "{name}");
                        assert_ne!(right_edge_of(&window, label), edge, "{name}");
                        assert_eq!(shown_in(&window, label), "900", "{name}");
                        assert_eq!(place_in_the_text(&window), (0..3, None), "{name}");
                        window.wait(1.0);
                        let (pos, button) = (right_edge_of(&window, label), PRIMARY);
                        window.send(Event::PointerDown { pos, button });
                        assert_eq!(place_in_the_text(&window), (3..3, None), "{name}");
                        let pos = Point::new(pos.x - 50.0, pos.y);
                        window.send(Event::PointerMove { pos });
                        window.send(Event::PointerUp { pos, button });
                        assert_eq!(place_in_the_text(&window), (0..3, None), "{name}");
                        text = window.text;
                    }
                }
            }

            #[test]
            fn clicks_on_a_text_select_the_same_whatever_was_heard_before_each_of_them() {
                const PARAGRAPHS: &str = "一 二\n三 四\n五 六";
                const THE_SECOND: std::ops::Range<usize> = 8..15;
                const SOON: f64 = 0.1;
                const LATER: f64 = 1.0;
                const CLICKS: [(f64, f32); 13] = [
                    (SOON, 0.0),
                    (SOON, 0.0),
                    (SOON, 0.0),
                    (SOON, 0.0),
                    (SOON, 0.0),
                    (SOON, 0.0),
                    (SOON, 0.0),
                    (SOON, 0.0),
                    (LATER, 0.0),
                    (SOON, 0.0),
                    (SOON, 12.0),
                    (SOON, 12.0),
                    (LATER, 12.0),
                ];
                fn selected_in(window: &Window, label: &str) -> std::ops::Range<usize> {
                    let (tree, id) = (&window.screen.tree, named(window, label));
                    assert_eq!(tree.focused(), Some(id), "{label}");
                    let field = tree.get::<TextField>(id).map(TextField::selection);
                    let area = tree.get::<TextArea>(id).map(TextArea::selection);
                    let view = tree.get::<TextView>(id).map(TextView::selection);
                    field.or(area).or(view).unwrap()
                }
                fn with_paragraphs(window: &mut Window) {
                    window.fill_the_side_panel();
                    let state = &mut window.screen.state;
                    state.feedback.annotations[0].comment = PARAGRAPHS.into();
                    state.selected = Some(1);
                    state.prompt = Some(Ok(PromptDraft {
                        revision: 0,
                        text: PARAGRAPHS.into(),
                        screenshots: Vec::new(),
                        shortened: false,
                    }));
                    window.screen.show_tab(FEEDBACK_TAB);
                    window.settle();
                }
                fn beside_the_start(window: &Window, label: &str) -> Point {
                    let rect = window.screen.tree.window_rect(named(window, label));
                    let rect = rect.unwrap();
                    Point::new(rect.x + 14.0, rect.y + rect.height.min(28.0) / 2.0)
                }
                fn on_the_second_line(window: &Window, label: &str) -> Point {
                    let first = beside_the_start(window, label);
                    Point::new(first.x, first.y + 22.0)
                }
                type Place = fn(&Window, &str) -> Point;
                let texts: [(&str, Act, Place, std::ops::Range<usize>); 4] = [
                    (WIDTH.0, |_| {}, beside_the_start, 0..3),
                    (
                        "アドレス",
                        |_| {},
                        beside_the_start,
                        0..of_a_custom_size().url.len(),
                    ),
                    (
                        "送信するプロンプト",
                        with_paragraphs,
                        on_the_second_line,
                        THE_SECOND,
                    ),
                    (
                        "選択した注釈のコメント",
                        with_paragraphs,
                        on_the_second_line,
                        THE_SECOND,
                    ),
                ];
                for (label, open, place, whole) in texts {
                    let [quiet, drawn, late] =
                        [(false, true), (true, true), (true, false)].map(|(is_heard, is_drawn)| {
                            let mut window = Window::connected(TWO_PANES, of_a_custom_size());
                            open(&mut window);
                            let first = place(&window, label);
                            let clicks = if is_drawn { CLICKS.len() } else { 3 };
                            let selected = CLICKS[..clicks].iter().map(|(pause, aside)| {
                                let pos = Point::new(first.x + aside, first.y);
                                if is_drawn {
                                    window.wait(*pause);
                                }
                                if is_heard {
                                    let title = news(&window, |s| s.title.push('題'));
                                    window.receive_without_a_frame(vec![title]);
                                    assert!(window.screen.tree.needs_update(window.size));
                                }
                                press_without_a_frame(&mut window, pos);
                                let selected = selected_in(&window, label);
                                if is_drawn {
                                    window.draw();
                                    assert_eq!(selected_in(&window, label), selected);
                                }
                                selected
                            });
                            selected.collect::<Vec<_>>()
                        });
                    assert_eq!(quiet[2], whole, "{label}");
                    assert_eq!(quiet, drawn, "{label}");
                    assert_eq!(quiet[..3], late, "{label}");
                }
            }

            fn after_a_third_click_near_the_end_of_the_width(
                is_heard: bool,
                goes_on: impl FnOnce(&mut Window, Point),
            ) -> Vec<Request> {
                let mut window = Window::connected(ONE_PANE, of_a_custom_size());
                window.show(None);
                write_over(&mut window, (WIDTH.0, "700"));
                window.wait(1.0);
                let edge = right_edge_of(&window, WIDTH.0);
                let pos = Point::new(edge.x - 30.0, edge.y);
                for _ in 0..2 {
                    window.click(pos);
                    window.wait(0.1);
                }
                if is_heard {
                    let title = news(&window, |session| session.title.push('題'));
                    window.receive_without_a_frame(vec![title]);
                    assert!(window.screen.tree.needs_update(window.size));
                }
                let button = PRIMARY;
                window.sent_while(|window| {
                    window.take_without_a_frame(&Event::PointerDown { pos, button });
                    goes_on(window, pos);
                })
            }

            #[test]
            fn a_length_typed_after_a_third_click_is_the_same_whatever_was_heard_before_it() {
                let [quiet, heard] = [false, true].map(|is_heard| {
                    after_a_third_click_near_the_end_of_the_width(is_heard, |window, pos| {
                        let (pos, button) = (Point::new(pos.x + 1.0, pos.y), PRIMARY);
                        window.take_without_a_frame(&Event::PointerMove { pos });
                        window.take_without_a_frame(&Event::PointerUp { pos, button });
                        window.draw();
                        window.take_without_a_frame(&Event::Text("99".into()));
                        window.take_without_a_frame(&key(Key::Enter));
                    })
                });
                assert!(matches!(quiet[..], [Request::Resize { .. }]), "{quiet:?}");
                assert_eq!(heard, quiet);
            }

            #[test]
            fn a_drag_over_the_page_after_a_third_click_elsewhere_reaches_the_page_whole() {
                let [quiet, heard] = [false, true].map(|is_heard| {
                    after_a_third_click_near_the_end_of_the_width(is_heard, |window, pos| {
                        let (from, to) = (window.at(150.0, 60.0), window.at(170.0, 70.0));
                        let button = PRIMARY;
                        window.take_without_a_frame(&Event::PointerUp { pos, button });
                        window.take_without_a_frame(&Event::PointerDown { pos: from, button });
                        window.take_without_a_frame(&Event::PointerMove { pos: to });
                        window.take_without_a_frame(&Event::PointerUp { pos: to, button });
                    })
                });
                assert!(quiet.len() >= 3, "{quiet:?}");
                assert_eq!(heard, quiet);
            }

            #[test]
            fn a_drag_from_a_third_click_on_the_page_is_the_same_whatever_was_heard_before_it() {
                let [quiet, heard] = [false, true].map(|is_heard| {
                    let mut window = Window::browsing(ONE_PANE);
                    let (from, to) = (window.at(150.0, 60.0), window.at(170.0, 70.0));
                    window.wait(1.0);
                    window.sent_while(|window| {
                        for _ in 0..2 {
                            press_without_a_frame(window, from);
                            window.wait(0.1);
                        }
                        if is_heard {
                            let title = news(window, |session| session.title.push('題'));
                            window.receive_without_a_frame(vec![title]);
                            assert!(window.screen.tree.needs_update(window.size));
                        }
                        let button = PRIMARY;
                        window.take_without_a_frame(&Event::PointerDown { pos: from, button });
                        window.take_without_a_frame(&Event::PointerMove { pos: to });
                        window.take_without_a_frame(&Event::PointerUp { pos: to, button });
                    })
                });
                let is_a_move = |request: &&Request| {
                    let event = match request {
                        Request::Input { event, .. } => event,
                        _ => return false,
                    };
                    matches!(event, InputEvent::Move { held, .. } if !held.is_empty())
                };
                assert_eq!(quiet.iter().filter(is_a_move).count(), 1, "{quiet:?}");
                assert_eq!(heard, quiet);
            }

            #[test]
            fn exactly_the_typed_sides_are_asked_for_once_by_every_way_to_apply_them() {
                let ways: [(&str, Act); 6] = [
                    ("a press", apply_by_a_press),
                    ("Tab and Space", |window| {
                        while window.screen.tree.focused() != Some(apply_button(window)) {
                            window.take_without_a_frame(&key(Key::Tab));
                        }
                        window.take_without_a_frame(&key(Key::Space));
                    }),
                    ("assistive technology", apply_by_technology),
                    ("Return where it was typed", |window| {
                        window.take_without_a_frame(&key(Key::Enter));
                    }),
                    ("Return in the width", |window| {
                        press_without_a_frame(window, centre(window, named(window, WIDTH.0)));
                        window.take_without_a_frame(&key(Key::Enter));
                    }),
                    ("Return in the height", |window| {
                        press_without_a_frame(window, centre(window, named(window, HEIGHT.0)));
                        window.take_without_a_frame(&key(Key::Enter));
                    }),
                ];
                let mut text = TextStore::new(Default::default());
                for typed in [&[WIDTH][..], &[HEIGHT], &[WIDTH, HEIGHT], &[HEIGHT, WIDTH]] {
                    for (way, apply) in ways {
                        for is_answered in [false, true] {
                            let name = format!("{typed:?} by {way}, {is_answered}");
                            let session = of_a_custom_size();
                            let mut window = Window::connected_with(text, ONE_PANE, session);
                            for (label, length) in typed {
                                window.focus(label);
                                for input in [chord('a'), Event::Text((*length).into())] {
                                    window.take_without_a_frame(&input);
                                }
                            }
                            let sent = window.sent_while(apply);
                            let length_of_the = |label| {
                                let side = typed.iter().find(|(of, _)| *of == label);
                                side.map(|(_, length)| length.parse::<u32>().unwrap())
                            };
                            let (width, height) = (length_of_the(WIDTH.0), length_of_the(HEIGHT.0));
                            assert_eq!(sent, [Request::Resize { width, height }], "{name}");
                            let shown = [width.unwrap_or(600), height.unwrap_or(800)];
                            assert_eq!(sides_shown(&window), shown, "{name}");
                            if is_answered {
                                let viewport = Viewport::custom(shown[0], shown[1]).unwrap();
                                window.receive(vec![accepted(&window, 1, viewport)]);
                            }
                            assert!(!can_apply(&window), "{name}");
                            let sent = window.sent_while(|window| {
                                if way != "Tab and Space" {
                                    apply(window);
                                }
                                window.take_without_a_frame(&key(Key::Space));
                                apply_by_a_press(window);
                                apply_by_technology(window);
                                window.wait(1.0);
                            });
                            assert_eq!(sent, [], "{name}");
                            text = window.text;
                        }
                    }
                }
            }

            #[test]
            fn news_between_any_two_inputs_changes_nothing_in_a_typed_side() {
                let selecting_back = Event::KeyDown {
                    key: Key::ArrowLeft,
                    modifiers: Modifiers {
                        shift: true,
                        ..Modifiers::on_apple()
                    },
                };
                let redoing = Event::KeyDown {
                    key: Key::Char('z'),
                    modifiers: Modifiers {
                        shift: true,
                        ..COMMAND
                    },
                };
                let written = |text: &str| Event::Text(text.into());
                let composed = |text: &str| Event::Composition {
                    text: text.into(),
                    cursor: None,
                };
                let typed_first = [
                    chord('a'),
                    written("2"),
                    written("0"),
                    written("16"),
                    selecting_back.clone(),
                    selecting_back.clone(),
                    composed("５"),
                    composed("５６"),
                    written("56"),
                    selecting_back.clone(),
                    composed("７"),
                    composed(""),
                    selecting_back.clone(),
                    chord('z'),
                    chord('z'),
                    redoing.clone(),
                    chord('z'),
                    chord('z'),
                    redoing.clone(),
                ];
                let composed_first = [
                    chord('a'),
                    composed("７"),
                    composed("７０"),
                    composed(""),
                    selecting_back.clone(),
                    written("5"),
                    chord('z'),
                    redoing,
                ];
                type Arrives = fn(&Window, &str) -> LinkEvent;
                let news: [(&str, Arrives); 5] = [
                    ("a refusal", |_, _| is_refused(1)),
                    ("an answer", |window, label| {
                        accepted(window, 1, with_a_custom_side(label, 601))
                    }),
                    ("an answer with another length", |window, label| {
                        accepted(window, 1, with_a_custom_side(label, 1000))
                    }),
                    ("a view of that side", |window, label| {
                        news(window, |session| {
                            session.viewport = with_the_side(session.viewport, label, 1000);
                        })
                    }),
                    ("a view of the other side", |window, label| {
                        news(window, |session| {
                            session.viewport =
                                with_the_side(session.viewport, the_other(label), 1000);
                        })
                    }),
                ];
                let mut texts = [0; 2].map(|_| TextStore::new(Default::default()));
                for label in [WIDTH.0, HEIGHT.0] {
                    for inputs in [&typed_first[..], &composed_first] {
                        for (heard, arrives) in news {
                            for after in 2..=inputs.len() {
                                let name = format!("{label}, {heard} after {after} of {inputs:?}");
                                let mut windows =
                                    texts.map(|text| applied_one_further_from(text, label, 600));
                                for (at, input) in inputs.iter().enumerate() {
                                    let [window, in_silence] = &mut windows;
                                    window.take_without_a_frame(input);
                                    if at + 1 == after {
                                        let event = arrives(window, label);
                                        window.receive_without_a_frame(vec![event]);
                                    }
                                    in_silence.take_without_a_frame(input);
                                    window.draw();
                                    in_silence.draw();
                                    let shown = windows.each_ref().map(|window| {
                                        (shown_in(window, label), place_in_the_text(window))
                                    });
                                    assert_eq!(shown[0], shown[1], "{name}, at {at}");
                                    assert_eq!(can_apply(&windows[0]), at > 0, "{name}, at {at}");
                                }
                                texts = windows.map(|window| window.text);
                            }
                        }
                    }
                }
            }

            #[test]
            fn every_end_of_the_typing_shows_the_session_in_both_sides_and_sends_neither() {
                const A_PRESET: &str = "preset";
                let ends: [(&str, Act, &str); 18] = [
                    (
                        "Escape in the width",
                        |window| {
                            window.focus(WIDTH.0);
                            window.take_without_a_frame(&key(Key::Escape));
                        },
                        "",
                    ),
                    (
                        "Escape in the height",
                        |window| {
                            window.focus(HEIGHT.0);
                            window.take_without_a_frame(&key(Key::Escape));
                        },
                        "",
                    ),
                    (
                        "モバイル by a press",
                        |window| choose_by_a_press(window, 0),
                        A_PRESET,
                    ),
                    (
                        "タブレット by keys",
                        |window| choose_by_keys(window, 1),
                        A_PRESET,
                    ),
                    (
                        "デスクトップ by assistive technology",
                        |window| choose_by_technology(window, 2),
                        A_PRESET,
                    ),
                    (
                        "a preset by another window",
                        |window| {
                            hear(window, |session| session.viewport = Viewport::TABLET);
                        },
                        "",
                    ),
                    (
                        "a preset and back",
                        |window| {
                            hear_of_it_and_of_its_end(window, |session| {
                                session.viewport = Viewport::TABLET;
                            });
                        },
                        "",
                    ),
                    (
                        "注釈",
                        |window| {
                            let annotate = centre(window, window.button("注釈"));
                            press_without_a_frame(window, annotate);
                        },
                        "freeze",
                    ),
                    (
                        "注釈 by assistive technology",
                        annotate_by_technology,
                        "freeze",
                    ),
                    (
                        "a freeze by another window",
                        |window| hear(window, |session| session.frozen = Some(frozen(1))),
                        "",
                    ),
                    (
                        "a freeze and its end",
                        |window| {
                            hear_of_it_and_of_its_end(window, |session| {
                                session.frozen = Some(frozen(1));
                            });
                        },
                        "",
                    ),
                    (
                        "a crash",
                        |window| {
                            hear(window, |session| {
                                let reason = "落ちました".into();
                                session.phase = Phase::Crashed { reason };
                            });
                        },
                        "",
                    ),
                    (
                        "a failed load",
                        |window| hear(window, |session| session.load = refused()),
                        "",
                    ),
                    (
                        "a failed load and the next one",
                        |window| {
                            hear_of_it_and_of_its_end(window, |session| session.load = refused());
                        },
                        "",
                    ),
                    (
                        "a blank page",
                        |window| hear(window, |session| session.load = Load::Blank),
                        "",
                    ),
                    (
                        "a blank page and the next one",
                        |window| {
                            hear_of_it_and_of_its_end(window, |session| session.load = Load::Blank);
                        },
                        "",
                    ),
                    ("a loss", lose_the_connection, ""),
                    (
                        "the next connection",
                        |window| window.receive(lost_and_back_at_a_custom_size()),
                        "",
                    ),
                ];
                let mut text = TextStore::new(Default::default());
                for typed in [&[WIDTH][..], &[HEIGHT], &[WIDTH, HEIGHT]] {
                    for (end, ends_it, expected) in ends {
                        for has_applied in [false, true] {
                            let name = format!("{typed:?}, {end}, {has_applied}");
                            let session = of_a_custom_size();
                            let mut window = Window::connected_with(text, ONE_PANE, session);
                            if has_applied {
                                write_and_return(&mut window, WIDTH.0, 1000);
                            }
                            for side in typed {
                                write_over(&mut window, *side);
                            }
                            assert!(can_apply(&window), "{name}");
                            let sent = window.sent_while(ends_it);
                            assert_eq!(in_words(&sent), expected, "{name}");
                            let session = window.screen.state.view.as_ref();
                            let viewport = session.map(|session| session.viewport);
                            let viewport = viewport.unwrap_or(of_a_custom_size().viewport);
                            let sides = [viewport.width, viewport.height];
                            assert_eq!(sides_shown(&window), sides, "{name}");
                            assert!(!can_apply(&window), "{name}");
                            let sent = window.sent_while(|window| {
                                apply_by_technology(window);
                                window.wait(1.0);
                            });
                            assert_eq!(sent, [], "{name}");
                            text = window.text;
                        }
                    }
                }
            }

            #[test]
            fn a_side_typed_again_before_the_answer_keeps_what_is_typed() {
                type Arrives = fn(&Window, &str) -> LinkEvent;
                let news: [(&str, u32, Arrives); 3] = [
                    ("its answer", 700, |window, label| {
                        accepted(window, 1, with_a_custom_side(label, 700))
                    }),
                    ("its refusal", 0, |_, _| is_refused(1)),
                    ("another window after it", 1000, |window, label| {
                        accepted(window, 1, with_a_custom_side(label, 1000))
                    }),
                ];
                for (label, base) in [(WIDTH.0, 600), (HEIGHT.0, 800)] {
                    for (heard, answered, arrives) in news {
                        let name = format!("{label}, {heard}");
                        let session = if answered == 0 { base } else { answered };
                        for is_typed_again in [false, true] {
                            let mut window = Window::connected(ONE_PANE, of_a_custom_size());
                            write_and_return(&mut window, label, 700);
                            hear_of_that_side(&mut window, label, base);
                            assert_eq!(shown_in(&window, label), "700", "{name}");
                            if is_typed_again {
                                window.press_key(Key::Backspace);
                                assert_eq!(shown_in(&window, label), "70", "{name}");
                            }
                            let event = arrives(&window, label);
                            window.receive(vec![event]);
                            let shown = if is_typed_again {
                                "70".into()
                            } else {
                                session.to_string()
                            };
                            assert_eq!(shown_in(&window, label), shown, "{name}");
                            assert_eq!(can_apply(&window), is_typed_again, "{name}");
                            let sent = window.sent_while(|window| {
                                write_by_key(window, "5");
                                window.press_key(Key::Enter);
                            });
                            let written = format!("{shown}5");
                            let asked = length_of(label, &written).unwrap();
                            assert_eq!(sent, [side(label, asked)], "{name}");
                        }
                    }
                }
            }

            #[derive(Clone, Copy, Debug)]
            enum Edit {
                Digit(usize),
                Move { key: Key, extends: bool },
                Erase(Key),
                SelectAll,
                Undo,
                Redo,
                Compose(&'static str),
                Commit(&'static str),
            }

            impl Edit {
                fn thrown(dice: &mut Dice) -> Edit {
                    let aside = [Key::ArrowLeft, Key::ArrowRight, Key::Home, Key::End];
                    match dice.below(16) {
                        0..6 => Edit::Digit(dice.below(10)),
                        6..10 => Edit::Move {
                            key: dice.one_of(&aside),
                            extends: dice.below(2) == 0,
                        },
                        10 => Edit::Erase(dice.one_of(&[Key::Backspace, Key::Delete])),
                        11 => Edit::SelectAll,
                        12 => Edit::Undo,
                        13 => Edit::Redo,
                        14 => Edit::Compose(dice.one_of(&["", "１", "２３", "7", "89"])),
                        _ => Edit::Commit(dice.one_of(&["4", "56"])),
                    }
                }

                fn event(self) -> Event {
                    let shifted = |modifiers| Modifiers {
                        shift: true,
                        ..modifiers
                    };
                    match self {
                        Edit::Digit(digit) => Event::Text(digit.to_string()),
                        Edit::Move { key, extends } => Event::KeyDown {
                            key,
                            modifiers: Modifiers {
                                shift: extends,
                                ..Modifiers::on_apple()
                            },
                        },
                        Edit::Erase(by) => key(by),
                        Edit::SelectAll => chord('a'),
                        Edit::Undo => chord('z'),
                        Edit::Redo => Event::KeyDown {
                            key: Key::Char('z'),
                            modifiers: shifted(COMMAND),
                        },
                        Edit::Compose(text) => Event::Composition {
                            text: text.into(),
                            cursor: None,
                        },
                        Edit::Commit(text) => Event::Text(text.into()),
                    }
                }

                fn puts_something_in(self) -> bool {
                    match self {
                        Edit::Digit(_) | Edit::Commit(_) => true,
                        Edit::Compose(text) => !text.is_empty(),
                        _ => false,
                    }
                }
            }

            #[test]
            fn a_side_is_edited_as_if_nothing_had_been_heard() {
                const SEEDS: u64 = 600;
                const EDITS_OF_A_SEED: usize = 24;

                let mut texts = [0; 2].map(|_| TextStore::new(Default::default()));
                for seed in 0..SEEDS {
                    let mut dice = Dice::new(seed);
                    let label = dice.one_of(&[WIDTH.0, HEIGHT.0]);
                    let is_unanswered = dice.below(2) == 0;
                    let [mut window, mut in_silence] = texts.map(|text| {
                        let mut window = applied_one_further_from(text, label, 600);
                        window.show(None);
                        if !is_unanswered {
                            let answer = accepted(&window, 1, with_a_custom_side(label, 601));
                            window.receive(vec![answer]);
                        }
                        window.press_command('a');
                        window
                    });
                    let mut is_open = is_unanswered;
                    let mut session = if is_unanswered { 600 } else { 601 };
                    let mut is_typed = false;
                    let mut steps = Vec::new();
                    for _ in 0..1 + dice.below(EDITS_OF_A_SEED) {
                        let edit = Edit::thrown(&mut dice);
                        let before = shown_in(&in_silence, label);
                        in_silence.send(edit.event());
                        window.take_without_a_frame(&edit.event());
                        let shown = shown_in(&in_silence, label);
                        is_typed |= edit.puts_something_in() || shown != before;
                        let mut news = String::new();
                        match dice.below(6) {
                            0 if is_open && is_typed => {
                                window.receive_without_a_frame(vec![is_refused(1)]);
                                is_open = false;
                                news = "a refusal".into();
                            }
                            1 if is_typed => {
                                session = 200 + dice.below(1900) as u32;
                                hear_of_that_side(&mut window, label, session);
                                news = format!("{session}");
                            }
                            2 => hear(&mut window, |session| session.title.push('題')),
                            _ => {}
                        }
                        steps.push((edit, news));
                        window.draw();
                        let name = format!("seed {seed}, {label} after {steps:?}");
                        assert_eq!(shown_in(&window, label), shown, "{name}");
                        let place = place_in_the_text(&in_silence);
                        assert_eq!(place_in_the_text(&window), place, "{name}");
                        assert_eq!(can_apply(&window), is_typed, "{name}");
                    }
                    let next = dice.one_of(&Next::ALL);
                    let text = with_the_composition(&window, label);
                    let name = format!("seed {seed}, {label} after {steps:?}, {next:?}");
                    let is_composed = place_in_the_text(&window).1.is_some();
                    let is_spent = is_composed && !next.is_a_press_elsewhere();
                    let expected = match is_spent {
                        true => Vec::new(),
                        false => next.expected(label, is_typed, &text),
                    };
                    let sent = sizes_sent_while(&mut window, |window| next.act(window, label));
                    assert_eq!(sent, expected, "{name}");
                    let ends_the_typing = next.ends_the_typing() && !is_spent;
                    let gives_up = ends_the_typing && !next.applies();
                    let is_applied = is_typed && ends_the_typing && next.applies();
                    let shown = match length_of(label, &text) {
                        Some(length) if is_applied => length.to_string(),
                        None if is_applied => session.to_string(),
                        _ if gives_up => session.to_string(),
                        _ => text.clone(),
                    };
                    assert_eq!(with_the_composition(&window, label), shown, "{name}");
                    is_typed &= !ends_the_typing;
                    let sent = sizes_sent_while(&mut window, |window| {
                        leave_without_a_frame(window);
                        window.wait(1.0);
                    });
                    assert_eq!(sent, [], "{name}");
                    let sent = sizes_sent_while(&mut window, apply_by_a_press);
                    let expected = Next::APressOnApply.expected(label, is_typed, &text);
                    assert_eq!(sent, expected, "{name}");
                    texts = [window.text, in_silence.text];
                }
            }

            #[test]
            fn a_side_sent_by_return_is_written_over_once_it_is_refused() {
                for label in [WIDTH.0, HEIGHT.0] {
                    let text = TextStore::new(Default::default());
                    let mut window = applied_one_further_from(text, label, 600);
                    let sent = window.sent_while(|window| {
                        window.press_command('a');
                        write_by_key(window, "700");
                        window.press_key(Key::Enter);
                        window.receive(vec![is_refused(1)]);
                        assert_eq!(shown_in(window, label), "700");
                        window.receive(vec![is_refused(2)]);
                        assert_eq!(shown_in(window, label), "600");
                        window.press_command('a');
                        write_by_key(window, "650");
                        leave_without_a_frame(window);
                    });
                    assert_eq!(sent, [side(label, 700)]);
                    let sent = window.sent_while(apply_by_a_press);
                    assert_eq!(sent, [side(label, 650)]);
                }
            }

            #[test]
            fn a_side_written_as_it_was_is_applied_after_another_window_has_changed_it() {
                for (label, (width, height)) in [(WIDTH.0, (900, 800)), (HEIGHT.0, (600, 900))] {
                    let length = if label == WIDTH.0 { "600" } else { "800" };
                    for before in 1..=length.len() {
                        let session = of_a_custom_size();
                        let mut window = Window::connected(ONE_PANE, session);
                        window.click(centre(&window, named(&window, label)));
                        window.press_command('a');
                        let (earlier, later) = length.split_at(before);
                        write_by_key(&mut window, earlier);
                        let set = news(&window, |session| {
                            session.viewport = Viewport::custom(width, height).unwrap();
                        });
                        window.receive(vec![set]);
                        write_by_key(&mut window, later);
                        let sent = window.sent_while(leave_without_a_frame);
                        assert_eq!(sent, [], "{label} after {before}");
                        let sent = window.sent_while(apply_by_a_press);
                        let written = length.parse().unwrap();
                        assert_eq!(sent, [side(label, written)], "{label} after {before}");
                    }
                }
            }

            #[test]
            fn a_side_written_and_left_earlier_stays_typed_when_another_window_sets_it() {
                for (label, (width, height)) in [(WIDTH.0, (900, 800)), (HEIGHT.0, (600, 900))] {
                    let ways: [(&str, Act, Act); 2] = [
                        (
                            "Tab",
                            |window| {
                                window.take_without_a_frame(&key(Key::Tab));
                            },
                            |window| {
                                let modifiers = Modifiers {
                                    shift: true,
                                    ..Modifiers::on_apple()
                                };
                                let key = Key::Tab;
                                window.take_without_a_frame(&Event::KeyDown { key, modifiers });
                            },
                        ),
                        ("⌘L", leave_without_a_frame, |_| {}),
                    ];
                    for (way, leave, go_back) in ways {
                        let name = format!("{label} by {way}");
                        let mut window = Window::connected(ONE_PANE, of_a_custom_size());
                        let field = named(&window, label);
                        let inside = centre(&window, field);
                        window.click(inside);
                        let shown = shown_in(&window, label);
                        write_over(&mut window, (label, &shown));
                        let sent = window.sent_while(|window| {
                            leave(window);
                            go_back(window);
                            if window.screen.tree.focused() != Some(field) {
                                press_without_a_frame(window, inside);
                            }
                            assert_eq!(window.screen.tree.focused(), Some(field), "{name}");
                            let set = news(window, |session| {
                                session.viewport = Viewport::custom(width, height).unwrap();
                            });
                            window.receive(vec![set]);
                            leave_without_a_frame(window);
                            window.wait(1.0);
                        });
                        assert_eq!(sent, [], "{name}");
                        assert_eq!(shown_in(&window, label), shown, "{name}");
                        let sent = window.sent_while(apply_by_a_press);
                        assert_eq!(sent, [side(label, shown.parse().unwrap())], "{name}");
                    }
                }
            }

            fn shown_beside(window: &Window, label: &str) -> u32 {
                sides_shown(window)[usize::from(label == WIDTH.0)]
            }

            fn untouched_beside(label: &str) -> u32 {
                if label == WIDTH.0 { 800 } else { 600 }
            }

            fn stepped_beside(label: &str) -> u32 {
                untouched_beside(label) + 1
            }

            #[test]
            fn a_notice_of_what_assistive_technology_did_stays_although_a_side_was_left() {
                let mut window = Window::browsing(TWO_PANES);
                window.fill_the_side_panel();
                window.screen.show_tab(FEEDBACK_TAB);
                window.draw();
                write_over(&mut window, WIDTH);
                let sent = window.sent_while(|window| {
                    window.press_by_assistive_technology("コピー");
                    window.wait(A_MOMENT);
                });
                assert_eq!(sent, []);
                assert_eq!(shown_width(&window), "700");
                assert_eq!(window.screen.notice, "コピーしました");
            }

            #[test]
            fn a_row_that_assistive_technology_selects_stays_selected_wherever_the_focus_was() {
                let on_the_width: Act = |window| write_over(window, WIDTH);
                for focus in [on_the_page, in_the_address, on_the_width, nowhere] {
                    let mut window = Window::browsing(TWO_PANES);
                    window.fill_the_side_panel();
                    window.screen.show_tab(FEEDBACK_TAB);
                    window.draw();
                    focus(&mut window);
                    let row = access_item_id(named(&window, "注釈の一覧"), 0);
                    window.click_by_assistive_technology(row);
                    assert_eq!(window.screen.state.selected, Some(1));
                }
            }

            mod in_any_order {
                use std::collections::VecDeque;

                use super::*;
                use crate::ui::toolbar::story::{Story, What};

                const SEEDS: u64 = 600;
                const STEPS_OF_A_SEED: usize = 60;
                const LABELS: [&str; 2] = [WIDTH.0, HEIGHT.0];
                const LONGEST: [u32; 2] = [3840, 2160];
                const MOST_DIGITS: usize = 4;
                const BOTH: [usize; 2] = [0, 1];
                const THIS_WINDOW: usize = 0;

                #[derive(Clone, Copy, Debug)]
                enum By {
                    APress,
                    Keys,
                    Technology,
                }

                const WAYS: [By; 3] = [By::APress, By::Keys, By::Technology];

                #[derive(Clone, Copy, Debug)]
                enum Written {
                    Length(u32),
                    WhatIsShown,
                    WhatIsShownAnd(usize),
                    NoNumber,
                    Nothing,
                }

                #[derive(Clone, Copy, Debug)]
                enum News {
                    ARefusal,
                    Answers(usize),
                }

                #[derive(Clone, Copy, Debug)]
                enum Step {
                    GoInto(usize),
                    Type {
                        written: Written,
                        heard_after: Option<(usize, News)>,
                    },
                    Compose(u32, Option<News>),
                    LeaveByAPressOn(&'static str),
                    Return,
                    Apply(By),
                    Escape,
                    PressInASide(Key),
                    LeaveByKeys {
                        is_drawn: bool,
                    },
                    LeaveByTechnology {
                        is_drawn: bool,
                    },
                    Choose(usize, By),
                    Reload,
                    GoBackByTechnology,
                    Frame,
                    AnotherWindowSets(Option<u32>, Option<u32>),
                    AnotherWindowGoesThereAndBack(usize),
                    AnotherWindowChooses(usize),
                    AnotherWindowFreezesAndGoesOn {
                        in_one_poll: bool,
                    },
                    GetAnotherTitle,
                    Hear(News),
                    LoseTheConnection,
                }

                impl Step {
                    fn thrown(dice: &mut Dice) -> Vec<Step> {
                        let side = dice.below(2);
                        let length = 100 + dice.below(2_200) as u32;
                        let heard = match dice.below(2) {
                            0 => News::ARefusal,
                            _ => News::Answers(1 + dice.below(2)),
                        };
                        let write = Step::Type {
                            written: match dice.below(12) {
                                0..3 => Written::WhatIsShown,
                                3..6 => Written::WhatIsShownAnd(dice.below(10)),
                                6 => Written::NoNumber,
                                7 => Written::Nothing,
                                _ => Written::Length(length),
                            },
                            heard_after: (dice.below(2) == 0).then(|| (dice.below(5), heard)),
                        };
                        let is_drawn = dice.below(3) == 0;
                        let leave = dice.one_of(&[
                            Step::LeaveByKeys { is_drawn },
                            Step::LeaveByTechnology { is_drawn },
                        ]);
                        let apply = match dice.below(2) {
                            0 => Step::Return,
                            _ => Step::Apply(dice.one_of(&WAYS)),
                        };
                        let no_step = [Key::ArrowUp, Key::ArrowDown, Key::PageUp, Key::PageDown];
                        let one = match dice.below(40) {
                            36.. => {
                                let news = (dice.below(2) == 0).then_some(heard);
                                let after = match dice.below(4) {
                                    0 => Step::LeaveByAPressOn("アドレス"),
                                    1 => Step::LeaveByAPressOn(LABELS[1 - side]),
                                    2 => Step::LeaveByTechnology { is_drawn: true },
                                    _ => Step::Apply(dice.one_of(&[By::APress, By::Technology])),
                                };
                                return vec![
                                    Step::GoInto(side),
                                    Step::Compose(length, news),
                                    after,
                                ];
                            }
                            0..5 => return vec![Step::GoInto(side), write, leave],
                            5..11 => return vec![Step::GoInto(side), write, apply],
                            11..14 => return vec![Step::GoInto(side), write],
                            14 => return vec![write, Step::Escape],
                            15 => Step::GoInto(side),
                            16..18 => apply,
                            18 => Step::PressInASide(dice.one_of(&no_step)),
                            19 => leave,
                            20 => Step::Choose(dice.below(PRESETS.len()), dice.one_of(&WAYS)),
                            21..24 => Step::Choose(CUSTOM_SEGMENT, dice.one_of(&WAYS)),
                            24 => Step::Reload,
                            25 => Step::GoBackByTechnology,
                            26 => Step::Frame,
                            27 if side == 0 => Step::AnotherWindowSets(Some(length.max(200)), None),
                            27 => Step::AnotherWindowSets(None, Some(length.clamp(200, 2_160))),
                            28 if side == 0 => Step::AnotherWindowGoesThereAndBack(dice.below(2)),
                            28 => Step::AnotherWindowChooses(dice.below(PRESETS.len())),
                            29 if side == 0 => {
                                let in_one_poll = is_drawn;
                                Step::AnotherWindowFreezesAndGoesOn { in_one_poll }
                            }
                            29 => Step::GetAnotherTitle,
                            30 if dice.below(4) == 0 => Step::LoseTheConnection,
                            31 => Step::Hear(News::ARefusal),
                            30 | 32..36 => Step::Hear(News::Answers(1 + dice.below(4))),
                        };
                        vec![one]
                    }
                }

                fn of_both(viewport: Viewport) -> [u32; 2] {
                    [viewport.width, viewport.height]
                }

                struct Unanswered {
                    id: Option<u64>,
                    viewport: Viewport,
                }

                struct Host {
                    asked: Viewport,
                    viewport: Viewport,
                    unanswered: VecDeque<Unanswered>,
                }

                impl Host {
                    fn take(&mut self, id: Option<u64>, request: &Request) {
                        let viewport = match *request {
                            Request::SetViewport { viewport } => viewport,
                            Request::Resize { width, height } => {
                                let merged = Viewport::custom(
                                    width.unwrap_or(self.asked.width),
                                    height.unwrap_or(self.asked.height),
                                );
                                merged.unwrap()
                            }
                            _ => return,
                        };
                        self.asked = viewport;
                        self.unanswered.push_back(Unanswered { id, viewport });
                    }
                }

                struct Play {
                    window: Window,
                    host: Host,
                    story: Story,
                    sizes_asked: Vec<u64>,
                    heard: usize,
                    steps: String,
                    turns_of_the_load: Option<Dice>,
                }

                impl Play {
                    fn new(text: TextStore, seed: u64) -> Self {
                        let session = of_a_custom_size();
                        let viewport = session.viewport;
                        let wraps = seed % 2 == 1;
                        let size = if wraps { wrapping() } else { ONE_PANE };
                        let mut play = Self {
                            window: Window::connected_with(text, size, session),
                            host: Host {
                                asked: viewport,
                                viewport,
                                unanswered: VecDeque::new(),
                            },
                            story: Story::default(),
                            sizes_asked: Vec::new(),
                            heard: 0,
                            steps: format!("seed {seed}"),
                            turns_of_the_load: wraps.then(|| Dice::new(SEEDS + seed)),
                        };
                        play.happened(What::Heard(0, viewport));
                        play
                    }

                    fn happened(&mut self, what: What) {
                        self.story.0.push((THIS_WINDOW, what));
                    }

                    fn has_heard_of(&mut self, viewport: Viewport) {
                        self.heard += 1;
                        self.happened(What::Heard(self.heard as u64, viewport));
                    }

                    fn is_answered(&mut self, id: u64) {
                        let place = self.sizes_asked.iter().position(|asked| *asked == id);
                        self.happened(What::Answered(place.unwrap() as u64 + 1));
                    }

                    fn check(&self) {
                        let shown = LABELS.map(|label| with_the_composition(&self.window, label));
                        assert_eq!(shown, self.story.shown(THIS_WINDOW), "{}", self.steps);
                        let can_apply = self.story.can_apply(THIS_WINDOW);
                        let is_enabled = super::can_apply(&self.window);
                        assert_eq!(is_enabled, can_apply, "{}", self.steps);
                    }

                    fn side_in_use(&self) -> Option<usize> {
                        let focused = self.window.screen.tree.focused();
                        let is_in_use =
                            |at: &usize| Some(named(&self.window, LABELS[*at])) == focused;
                        BOTH.into_iter().find(is_in_use)
                    }

                    fn does(&self, step: Step) -> Option<What> {
                        match step {
                            Step::Return if self.side_in_use().is_some() => Some(What::Applied),
                            Step::Apply(_) if self.story.has_sides(THIS_WINDOW) => {
                                Some(What::Applied)
                            }
                            Step::Escape if self.side_in_use().is_some() => Some(What::GivenUp),
                            Step::Choose(segment, _) => self.story.chosen(THIS_WINDOW, segment),
                            _ => None,
                        }
                    }

                    fn expected(&self, step: Step, done: Option<&What>) -> Vec<Request> {
                        let beside = match step {
                            Step::Reload => {
                                let step = HistoryStep::Reload;
                                Some(Request::History { step }.at(1))
                            }
                            Step::GoBackByTechnology => {
                                let step = HistoryStep::Back;
                                Some(Request::History { step })
                            }
                            _ => None,
                        };
                        let size = self.story.asked_by(THIS_WINDOW, done);
                        size.into_iter().chain(beside).collect()
                    }

                    fn hear(&mut self, news: News) {
                        match news {
                            News::ARefusal => self.refuse_one(),
                            News::Answers(answers) => self.answer_in_one_poll(answers),
                        }
                    }

                    fn refuse_one(&mut self) {
                        let oldest = self.host.unanswered.front().and_then(|it| it.id);
                        let Some(id) = oldest.filter(|_| self.host.unanswered.len() <= 2) else {
                            return;
                        };
                        self.host.unanswered.pop_front();
                        let newest = self.host.unanswered.back();
                        self.host.asked =
                            newest.map_or(self.host.viewport, |newest| newest.viewport);
                        self.window.receive(vec![is_refused(id)]);
                        self.is_answered(id);
                    }

                    fn answer_in_one_poll(&mut self, answers: usize) {
                        let mut session = self.window.screen.state.view.clone().unwrap();
                        let answers = answers.min(self.host.unanswered.len());
                        let answered: Vec<Unanswered> =
                            self.host.unanswered.drain(..answers).collect();
                        let mut events = Vec::new();
                        for answer in answered {
                            self.host.viewport = answer.viewport;
                            session.revision += 1;
                            session.viewport = answer.viewport;
                            events.push(LinkEvent::Session(Box::new(session.clone())));
                            events.extend(answer.id.map(is_done));
                            self.has_heard_of(answer.viewport);
                            if let Some(id) = answer.id {
                                self.is_answered(id);
                            }
                        }
                        self.window.receive(events);
                    }

                    fn write(
                        &mut self,
                        at: usize,
                        written: Written,
                        heard_after: Option<(usize, News)>,
                    ) {
                        let shown = shown_in(&self.window, LABELS[at]);
                        let written = match written {
                            Written::Length(length) => length.to_string(),
                            Written::WhatIsShown => shown,
                            Written::WhatIsShownAnd(digit) => format!("{shown}{digit}")
                                .chars()
                                .take(MOST_DIGITS)
                                .collect(),
                            Written::NoNumber => "7?".into(),
                            Written::Nothing => String::new(),
                        };
                        self.window.press_command('a');
                        if written.is_empty() {
                            self.window.press_key(Key::Backspace);
                            self.happened(What::Typed(at, String::new()));
                            self.check();
                        }
                        for before in 0..=written.len() {
                            if let Some((_, news)) = heard_after.filter(|(at, _)| *at == before) {
                                self.hear(news);
                                self.check();
                                if self.side_in_use() != Some(at) {
                                    return;
                                }
                            }
                            if let Some(character) = written.get(before..before + 1) {
                                write_by_key(&mut self.window, character);
                                self.happened(What::Typed(at, written[..=before].into()));
                                self.check();
                            }
                        }
                    }

                    fn act(&mut self, step: Step) {
                        let has_sides = self.story.has_sides(THIS_WINDOW);
                        let side_in_use = self.side_in_use();
                        let is_in_a_side = side_in_use.is_some();
                        let window = &mut self.window;
                        match step {
                            Step::GoInto(at) if has_sides => {
                                window.click(centre(window, named(window, LABELS[at])));
                                window.press_key(Key::ArrowRight);
                            }
                            Step::Type {
                                written,
                                heard_after,
                            } if is_in_a_side => {
                                self.write(side_in_use.unwrap(), written, heard_after);
                            }
                            Step::Compose(length, news) if is_in_a_side => {
                                window.press_command('a');
                                compose(window, &length.to_string());
                                let at = side_in_use.unwrap();
                                self.happened(What::Typed(at, length.to_string()));
                                if let Some(news) = news {
                                    self.check();
                                    self.hear(news);
                                }
                            }
                            Step::LeaveByAPressOn(label) if has_sides => {
                                press_without_a_frame(window, centre(window, named(window, label)));
                                window.wait(1.0);
                            }
                            Step::Return if is_in_a_side => window.press_key(Key::Enter),
                            Step::Escape if is_in_a_side => window.press_key(Key::Escape),
                            Step::PressInASide(by) if is_in_a_side => window.press_key(by),
                            Step::Apply(by) if has_sides && super::can_apply(window) => {
                                match by {
                                    By::APress => apply_by_a_press(window),
                                    By::Keys => {
                                        let apply = apply_button(window);
                                        while window.screen.tree.focused() != Some(apply) {
                                            window.take_without_a_frame(&key(Key::Tab));
                                        }
                                        window.take_without_a_frame(&key(Key::Space));
                                    }
                                    By::Technology => apply_by_technology(window),
                                }
                                window.draw();
                            }
                            Step::LeaveByKeys { is_drawn } => {
                                leave_without_a_frame(window);
                                if is_drawn {
                                    window.draw();
                                }
                            }
                            Step::LeaveByTechnology { is_drawn } => {
                                go_to_the_address_by_technology(window);
                                if is_drawn {
                                    window.draw();
                                }
                            }
                            Step::Choose(segment, by) => {
                                match by {
                                    By::APress => choose_by_a_press(window, segment),
                                    By::Keys => choose_by_keys(window, segment),
                                    By::Technology => choose_by_technology(window, segment),
                                }
                                window.draw();
                            }
                            Step::Reload => window.press_command('r'),
                            Step::GoBackByTechnology => {
                                go_back_by_technology(window);
                                window.draw();
                            }
                            Step::Frame => window.wait(0.02),
                            Step::AnotherWindowSets(width, height) => {
                                self.host.take(None, &Request::Resize { width, height });
                                window.draw();
                            }
                            Step::AnotherWindowGoesThereAndBack(at) => {
                                let there = of_both(self.host.asked).map(|side| side + 1);
                                let back = of_both(self.host.asked);
                                for length in [there[at].min(LONGEST[at]), back[at]] {
                                    self.host.take(None, &side(LABELS[at], length));
                                }
                                window.draw();
                            }
                            Step::AnotherWindowChooses(segment) => {
                                let viewport = PRESETS[segment];
                                self.host.take(None, &Request::SetViewport { viewport });
                                window.draw();
                            }
                            Step::AnotherWindowFreezesAndGoesOn { in_one_poll } => {
                                let freeze = |session: &mut SessionView| {
                                    session.frozen = Some(frozen(1));
                                };
                                if in_one_poll {
                                    hear_of_it_and_of_its_end(window, freeze);
                                } else {
                                    hear(window, freeze);
                                    hear(window, |session| session.frozen = None);
                                }
                                self.happened(What::GivenUp);
                            }
                            Step::GetAnotherTitle => {
                                hear(window, |session| session.title.push('題'));
                            }
                            Step::Hear(news) => self.hear(news),
                            Step::LoseTheConnection => {
                                let mut events = lost_and_back(1);
                                events.pop();
                                self.host.unanswered.clear();
                                self.host.asked = self.host.viewport;
                                events.push(LinkEvent::Session(Box::new(SessionView {
                                    viewport: self.host.viewport,
                                    ..view()
                                })));
                                self.window.receive(events);
                                self.happened(What::GivenUp);
                                self.has_heard_of(self.host.viewport);
                            }
                            _ => {}
                        }
                    }

                    fn turn_the_load(&mut self) {
                        let dice = self.turns_of_the_load.as_mut();
                        if dice.is_some_and(|dice| dice.below(2) == 0) {
                            self.steps.push_str(", the load turns");
                            hear_that_the_load_turns(&mut self.window);
                        }
                    }

                    fn take(&mut self, step: Step) {
                        self.turn_the_load();
                        self.steps.push_str(&format!(", {step:?}"));
                        let done = self.does(step);
                        let expected = self.expected(step, done.as_ref());
                        let earlier = self.window.requests().len();
                        self.act(step);
                        let sent = self.window.requests()[earlier..].to_vec();
                        assert_eq!(sent, expected, "{}", self.steps);
                        for (id, request) in (earlier as u64 + 1..).zip(&sent) {
                            self.host.take(Some(id), request);
                            let is_a_reload = matches!(request.inside(), Request::History { .. });
                            self.sizes_asked.extend((!is_a_reload).then_some(id));
                        }
                        if let Some(what) = done {
                            self.happened(what);
                        }
                        self.check();
                    }
                }

                #[test]
                fn only_what_was_applied_is_sent_and_only_what_was_typed_stays() {
                    let mut text = TextStore::new(Default::default());
                    for seed in 0..SEEDS {
                        let mut dice = Dice::new(seed);
                        let mut play = Play::new(text, seed);
                        let mut steps = 0;
                        while steps < STEPS_OF_A_SEED {
                            for step in Step::thrown(&mut dice) {
                                steps += 1;
                                play.take(step);
                            }
                        }
                        for step in [
                            Step::Apply(By::APress),
                            Step::LeaveByKeys { is_drawn: true },
                        ] {
                            play.take(step);
                        }
                        while !play.host.unanswered.is_empty() {
                            play.take(Step::Hear(News::Answers(1)));
                        }
                        let viewport = play.host.viewport;
                        let is_the_session = |preset: &Viewport| *preset == viewport;
                        let segment = PRESETS.iter().position(is_the_session);
                        let shown = super::super::segment(&play.window, SIZES);
                        let steps = &play.steps;
                        assert_eq!(shown, segment.unwrap_or(CUSTOM_SEGMENT), "{steps}");
                        assert_eq!(sides_shown(&play.window), of_both(viewport), "{steps}");
                        text = play.window.text;
                    }
                }
            }
        }

        mod in_one_poll {
            use super::*;

            const SELECTOR: &str = "調べる要素の CSS セレクター";

            struct Poll {
                session: SessionView,
                events: Vec<LinkEvent>,
            }

            type Tail = fn(&mut Poll);

            impl Poll {
                fn after(window: &Window) -> Self {
                    Self {
                        session: window.screen.state.view.clone().unwrap(),
                        events: Vec::new(),
                    }
                }

                fn view(&mut self, change: impl FnOnce(&mut SessionView)) {
                    self.session.revision += 1;
                    change(&mut self.session);
                    let session = Box::new(self.session.clone());
                    self.events.push(LinkEvent::Session(session));
                }

                fn freeze(&mut self, id: Option<u64>) {
                    self.view(|session| session.frozen = id.map(frozen));
                }

                fn crash(&mut self) {
                    let reason = "落ちました".into();
                    self.view(|session| session.phase = Phase::Crashed { reason });
                }

                fn crash_and_go_on(&mut self) {
                    self.crash();
                    self.view(|session| session.phase = Phase::Ready);
                }

                fn lose_the_connection(&mut self) {
                    let reason = "切れました".into();
                    self.events.push(LinkEvent::Lost { reason });
                }

                fn get_the_next_connection(&mut self) {
                    self.lose_the_connection();
                    self.events.push(LinkEvent::Connected);
                    self.view(|_| {});
                }

                fn answer(&mut self, id: u64, result: Result<Reply>) {
                    self.events.push(LinkEvent::Reply { id, result });
                }

                fn settle(&mut self, id: u64, found: Option<CssRect>) {
                    let refused = || Error::new(ErrorCode::Conflict, "画面が変わりました");
                    let found = found.map(|rect| Reply::Element(Box::new(element(rect))));
                    self.answer(id, found.ok_or_else(refused));
                }
            }

            fn labelled(window: &Window, label: &str) -> WidgetId {
                window.find(|tree, id| tree.accessible_label(id) == Some(label))
            }

            fn marking_beside_the_elements(text: TextStore) -> Window {
                let mut window = Window::marking_with(text, TWO_PANES);
                let elements = access_item_id(labelled(&window, "デバッグの表示"), 2);
                window.screen.show_tab(0);
                window.draw();
                window.click_by_assistive_technology(elements);
                window.focus(SELECTOR);
                window.send(Event::Text("#buy".into()));
                window
            }

            fn ask_by_the_selector(window: &mut Window) -> u64 {
                window.focus(SELECTOR);
                let sent = window.sent_while(|window| window.press_key(Key::Enter));
                let target = Target::Selector("#buy".into());
                assert_eq!(sent, [Request::Inspect { target }]);
                window.requests().len() as u64
            }

            fn go_on(window: &mut Window) {
                window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                window.wait(1.0);
                window.receive(Vec::new());
            }

            #[test]
            fn a_pick_is_asked_about_again_only_if_the_whole_poll_leaves_it_on_its_picture() {
                const AGAIN: bool = true;
                const GIVEN_UP: bool = false;
                let tails: [(&str, Tail, bool); 9] = [
                    ("nothing", |_| {}, AGAIN),
                    ("a title", |poll| poll.view(|s| s.title.push('題')), AGAIN),
                    ("the end of the freeze", |poll| poll.freeze(None), GIVEN_UP),
                    (
                        "the end and the next freeze",
                        |poll| {
                            poll.freeze(None);
                            poll.freeze(Some(2));
                        },
                        GIVEN_UP,
                    ),
                    ("another freeze", |poll| poll.freeze(Some(2)), GIVEN_UP),
                    ("a crash", Poll::crash, GIVEN_UP),
                    ("a crash and its end", Poll::crash_and_go_on, GIVEN_UP),
                    ("a loss", Poll::lose_the_connection, GIVEN_UP),
                    (
                        "the next connection",
                        Poll::get_the_next_connection,
                        GIVEN_UP,
                    ),
                ];
                let mut text = TextStore::new(Default::default());
                for (name, tail, is_asked_again) in tails {
                    for found in [Some(BOX), None] {
                        let mut window = marking_beside_the_elements(text);
                        let picked = window.sent_while(|window| {
                            window.click(window.at(150.0, 60.0));
                        });
                        assert_eq!(picked.len(), 1);
                        let own = window.requests().len() as u64;
                        let of_the_selector = ask_by_the_selector(&mut window);
                        let mut poll = Poll::after(&window);
                        poll.settle(own, Some(ICON));
                        poll.settle(of_the_selector, found);
                        tail(&mut poll);
                        let sent = window.sent_while(|window| {
                            window.receive(poll.events);
                            go_on(window);
                        });
                        let expected = if is_asked_again { picked } else { Vec::new() };
                        assert_eq!(sent, expected, "{name}, {found:?}");
                        let is_awaited = matches!(window.screen.state.inspected, Asked::Open(_));
                        assert_eq!(is_awaited, is_asked_again, "{name}, {found:?}");
                        text = window.text;
                    }
                }
            }

            #[test]
            fn a_pick_that_is_listed_in_the_poll_that_answers_another_panel_is_not_asked_about() {
                let mut window = marking_beside_the_elements(TextStore::new(Default::default()));
                window.click(window.at(150.0, 60.0));
                window.send(Event::Text("余白".into()));
                window.press_key(Key::Enter);
                let added = window.requests().len() as u64;
                let of_the_selector = ask_by_the_selector(&mut window);
                let mut poll = Poll::after(&window);
                poll.view(|session| session.feedback_revision = 1);
                window.receive(poll.events);
                assert_eq!(window.requests().last(), Some(&Request::FeedbackList));
                let list = window.requests().len() as u64;

                let annotation = Annotation {
                    id: 1,
                    frame: 1,
                    mark: marked_element(ICON),
                    comment: "余白".into(),
                    review: Default::default(),
                };
                let feedback = Feedback {
                    revision: 1,
                    annotations: vec![annotation.clone()],
                    ..Default::default()
                };
                let mut poll = Poll::after(&window);
                poll.settle(of_the_selector, Some(BOX));
                poll.answer(list, Ok(Reply::Feedback(feedback)));
                poll.answer(added, Ok(Reply::Annotation(Box::new(annotation))));
                let sent = window.sent_while(|window| window.receive(poll.events));
                let asks = |request: &&Request| matches!(request, Request::Inspect { .. });
                assert_eq!(sent.iter().filter(asks).count(), 0, "{sent:?}");
                assert_eq!(window.screen.state.selected, Some(1));
            }

            #[test]
            fn the_prompt_is_asked_for_once_the_whole_poll_is_heard() {
                fn listed(revision: u64) -> Result<Reply> {
                    let annotation = Annotation {
                        id: 1,
                        frame: 1,
                        mark: Mark::Region(BOX),
                        comment: "余白".into(),
                        review: Default::default(),
                    };
                    Ok(Reply::Feedback(Feedback {
                        revision,
                        annotations: vec![annotation],
                        ..Default::default()
                    }))
                }
                const PROMPT: &[Request] = &[Request::FeedbackPrompt];
                const LIST: &[Request] = &[Request::FeedbackList];
                let tails: [(&str, Tail, &[Request]); 5] = [
                    ("nothing", |_| {}, PROMPT),
                    ("a title", |poll| poll.view(|s| s.title.push('題')), PROMPT),
                    (
                        "another annotation",
                        |poll| poll.view(|session| session.feedback_revision = 2),
                        LIST,
                    ),
                    ("a loss", Poll::lose_the_connection, &[]),
                    ("the next connection", Poll::get_the_next_connection, LIST),
                ];
                for (name, tail, expected) in tails {
                    let mut window = Window::browsing(TWO_PANES);
                    window.screen.show_tab(FEEDBACK_TAB);
                    window.draw();
                    let mut poll = Poll::after(&window);
                    poll.view(|session| session.feedback_revision = 1);
                    let sent = window.sent_while(|window| window.receive(poll.events));
                    assert_eq!(sent, LIST, "{name}");
                    let mut poll = Poll::after(&window);
                    poll.answer(window.requests().len() as u64, listed(1));
                    tail(&mut poll);
                    let sent = window.sent_while(|window| window.receive(poll.events));
                    assert_eq!(sent, expected, "{name}");
                    if expected == LIST {
                        let mut poll = Poll::after(&window);
                        let revision = poll.session.feedback_revision;
                        poll.answer(window.requests().len() as u64, listed(revision));
                        let sent = window.sent_while(|window| window.receive(poll.events));
                        assert_eq!(sent, PROMPT, "{name}");
                    }
                }
            }

            #[test]
            fn a_frame_of_a_page_that_is_gone_is_taken_on_its_own_connection_and_never_shown() {
                let tails: [(&str, Tail, &[u64]); 5] = [
                    ("a crash", Poll::crash, &[2]),
                    ("a crash and its end", Poll::crash_and_go_on, &[2]),
                    ("a loss", Poll::lose_the_connection, &[]),
                    ("the next connection", Poll::get_the_next_connection, &[]),
                    (
                        "a crash and the next connection",
                        |poll| {
                            poll.crash();
                            poll.get_the_next_connection();
                        },
                        &[],
                    ),
                ];
                for (name, tail, expected) in tails {
                    let mut window = Window::connected(ONE_PANE, view());
                    let mut poll = Poll::after(&window);
                    let bytes = encode_png(&picture()).unwrap();
                    poll.events.push(LinkEvent::Frame(meta(2, None), bytes));
                    tail(&mut poll);
                    window.receive(poll.events);
                    assert_eq!(*window.peer.taken.borrow(), expected, "{name}");
                    std::thread::sleep(Duration::from_millis(50));
                    go_on(&mut window);
                    assert_eq!(*window.peer.taken.borrow(), expected, "{name}");
                    assert!(window.map().is_none(), "{name}");
                }
            }

            #[derive(Clone, Copy, Debug)]
            enum Came {
                Answer,
                Refusal,
                Title,
                EndOfTheFreeze,
                AnotherFreeze,
                CrashAndItsEnd,
                TheNextConnection,
            }

            #[derive(Clone, Copy, Debug)]
            enum Step {
                Pick(usize),
                AskByTheSelector,
                GoOnMarking,
                Receive([Option<Came>; 4]),
                Wait,
            }

            impl Step {
                fn thrown(dice: &mut Dice, is_marking: bool) -> Vec<Step> {
                    if !is_marking && dice.below(2) == 0 {
                        return vec![Step::GoOnMarking];
                    }
                    let one = match dice.below(12) {
                        0..3 => {
                            return vec![Step::Pick(dice.below(2)), Step::AskByTheSelector];
                        }
                        3 => Step::Pick(dice.below(2)),
                        4 => Step::AskByTheSelector,
                        5 => Step::GoOnMarking,
                        6 => Step::Wait,
                        _ => Step::Receive(std::array::from_fn(|_| match dice.below(16) {
                            0..5 => Some(Came::Answer),
                            5..7 => Some(Came::Refusal),
                            7 => Some(Came::Title),
                            8 => Some(Came::EndOfTheFreeze),
                            9 => Some(Came::AnotherFreeze),
                            10 if dice.below(2) == 0 => Some(Came::CrashAndItsEnd),
                            11 if dice.below(2) == 0 => Some(Came::TheNextConnection),
                            _ => None,
                        })),
                    };
                    vec![one]
                }
            }

            struct Picked {
                request: Request,
                frame: u64,
                question: u64,
                is_outlined: bool,
            }

            struct Question {
                id: u64,
                is_open: bool,
            }

            struct Story {
                window: Window,
                freezes: u64,
                marks_on: Option<u64>,
                picked: Option<Picked>,
                newest: Option<Question>,
                asked_again: u64,
            }

            impl Story {
                fn new(text: TextStore) -> Self {
                    Self {
                        window: marking_beside_the_elements(text),
                        freezes: 1,
                        marks_on: Some(1),
                        picked: None,
                        newest: None,
                        asked_again: 0,
                    }
                }

                fn is_frozen_on(&self, frame: u64) -> bool {
                    let view = self.window.screen.state.view.as_ref();
                    let frozen = view.and_then(|view| view.frozen.as_ref());
                    frozen.is_some_and(|frozen| frozen.id == frame)
                }

                fn asked(&mut self) -> u64 {
                    let id = self.window.requests().len() as u64;
                    self.newest = Some(Question { id, is_open: true });
                    id
                }

                fn stop_marking(&mut self) {
                    (self.marks_on, self.picked) = (None, None);
                }

                fn pick(&mut self, place: usize) -> String {
                    let Some(frame) = self.marks_on.filter(|frame| self.is_frozen_on(*frame))
                    else {
                        return String::new();
                    };
                    let at = [(150.0, 60.0), (170.0, 60.0)][place];
                    let at = self.window.at(at.0, at.1);
                    let (x, y) = self.window.under(at).unwrap();
                    let request = Request::Inspect {
                        target: Target::Point { x, y },
                    };
                    let is_known = self.picked.as_ref().is_some_and(|picked| {
                        let newest = self.newest.as_ref();
                        let is_awaited =
                            newest.is_some_and(|q| q.is_open && q.id == picked.question);
                        picked.request == request && (picked.is_outlined || is_awaited)
                    });
                    let sent = self.window.sent_while(|window| window.click(at));
                    if is_known {
                        return differs(&sent, &[]);
                    }
                    let wrong = differs(&sent, std::slice::from_ref(&request));
                    self.picked = Some(Picked {
                        request,
                        frame,
                        question: self.asked(),
                        is_outlined: false,
                    });
                    wrong
                }

                fn go_on_marking(&mut self) -> String {
                    self.freezes += 1;
                    let id = self.freezes;
                    let mut poll = Poll::after(&self.window);
                    poll.freeze(Some(id));
                    let sent = self.window.sent_while(|window| {
                        window.receive(poll.events);
                        window.screen.state.mode = Mode::Annotate;
                        window.show_picture(id);
                    });
                    (self.marks_on, self.picked) = (Some(id), None);
                    differs(&sent, &[])
                }

                fn settle(&mut self, poll: &mut Poll, is_refused: bool) {
                    let Some(newest) = self.newest.as_mut().filter(|newest| newest.is_open) else {
                        return;
                    };
                    newest.is_open = false;
                    let mut found = BOX;
                    if let Some(picked) = &mut self.picked
                        && picked.question == newest.id
                    {
                        found = ICON;
                        let frozen = poll.session.frozen.as_ref();
                        let is_in_time = frozen.is_some_and(|frozen| frozen.id == picked.frame);
                        picked.is_outlined = is_in_time && !is_refused;
                    }
                    poll.settle(newest.id, Some(found).filter(|_| !is_refused));
                }

                fn receive(&mut self, came: &[Option<Came>]) -> String {
                    let mut poll = Poll::after(&self.window);
                    for came in came.iter().flatten() {
                        match came {
                            Came::Answer => self.settle(&mut poll, false),
                            Came::Refusal => self.settle(&mut poll, true),
                            Came::Title => poll.view(|session| session.title.push('題')),
                            Came::EndOfTheFreeze => {
                                poll.freeze(None);
                                self.stop_marking();
                            }
                            Came::AnotherFreeze => {
                                self.freezes += 1;
                                poll.freeze(Some(self.freezes));
                                self.stop_marking();
                            }
                            Came::CrashAndItsEnd => {
                                poll.crash_and_go_on();
                                self.stop_marking();
                            }
                            Came::TheNextConnection => {
                                poll.get_the_next_connection();
                                self.stop_marking();
                                self.newest = None;
                            }
                        }
                    }
                    let sent = self.window.sent_while(|window| window.receive(poll.events));
                    let newest = self.newest.as_ref();
                    let again = self.picked.as_ref().filter(|picked| {
                        self.is_frozen_on(picked.frame)
                            && !picked.is_outlined
                            && newest.is_some_and(|q| !q.is_open && q.id != picked.question)
                    });
                    let again: Vec<Request> =
                        again.map(|p| p.request.clone()).into_iter().collect();
                    let wrong = differs(&sent, &again);
                    if !again.is_empty() {
                        let question = self.asked();
                        self.picked.as_mut().unwrap().question = question;
                        self.asked_again += 1;
                    }
                    wrong
                }

                fn take(&mut self, step: Step) -> String {
                    match step {
                        Step::Pick(place) => self.pick(place),
                        Step::AskByTheSelector => {
                            ask_by_the_selector(&mut self.window);
                            self.asked();
                            String::new()
                        }
                        Step::GoOnMarking => self.go_on_marking(),
                        Step::Receive(came) => self.receive(&came),
                        Step::Wait => differs(&self.window.sent_while(go_on), &[]),
                    }
                }

                fn outline(&self) -> Option<CssRect> {
                    let picked = self.picked.as_ref()?;
                    picked.is_outlined.then_some(ICON)
                }
            }

            fn differs(sent: &[Request], expected: &[Request]) -> String {
                if sent == expected {
                    return String::new();
                }
                format!("sent {sent:?} and not {expected:?}")
            }

            #[test]
            fn a_pick_is_asked_about_as_the_last_event_of_any_random_poll_leaves_it() {
                const SEEDS: u64 = 500;
                const STEPS_OF_A_SEED: usize = 60;
                let mut text = TextStore::new(Default::default());
                let mut asked_again = 0;
                for seed in 0..SEEDS {
                    let mut dice = Dice::new(seed);
                    let mut story = Story::new(text);
                    let mut steps = Vec::new();
                    while steps.len() < STEPS_OF_A_SEED {
                        for step in Step::thrown(&mut dice, story.marks_on.is_some()) {
                            steps.push(step);
                            let wrong = story.take(step);
                            assert_eq!(wrong, "", "seed {seed} after {steps:?}");
                            let outline = story.window.outline();
                            assert_eq!(outline, story.outline(), "seed {seed} after {steps:?}");
                        }
                    }
                    asked_again += story.asked_again;
                    text = story.window.text;
                }
                assert!(asked_again > SEEDS, "{asked_again}");
            }
        }
    }

    mod sequences {
        use super::still_pointer::{ONE_PANE, Window, lost_and_back};
        use super::*;

        const SEEDS: u64 = 2_000;
        const STEPS_OF_A_SEED: usize = 60;
        const BUTTONS: [PointerButton; 3] = [PRIMARY, SECONDARY, MIDDLE];
        const TURN: f32 = 10.0;

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Spot {
            Here,
            CloseToHere,
            Far,
            Margin,
            Outside,
        }

        const IN_THE_AREA: [Spot; 4] = [Spot::Here, Spot::CloseToHere, Spot::Far, Spot::Margin];
        const ANYWHERE: [Spot; 5] = [
            Spot::Here,
            Spot::CloseToHere,
            Spot::Far,
            Spot::Margin,
            Spot::Outside,
        ];

        impl Spot {
            fn on(self, page: Rect) -> Point {
                let (x, y) = match self {
                    Spot::Here => (20.0, 12.0),
                    Spot::CloseToHere => (23.0, 12.0),
                    Spot::Far => (300.0, 15.0),
                    Spot::Margin => (-20.0, 12.0),
                    Spot::Outside => return Point::new(page.x + 20.0, ONE_PANE.height - 4.0),
                };
                Point::new(page.x + x, page.y + y)
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Gets {
            Input,
            Marks,
            Nothing,
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Scene {
            Live,
            AskingForAFreeze,
            FrozenElsewhere,
            Freezing,
            Marking,
            GoingOn,
            Gone,
            Reconnected,
            BeforeThePicture,
            BeforeTheView,
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Change {
            Freeze,
            Annotate,
            Browse,
            Rescale,
            FailToLoad,
            GoBlank,
            Start,
            FindNoBrowser,
            Crash,
            Close,
            Disconnect,
            DisconnectAndConnectInOnePoll,
            GetAFrameOfANewConnection,
            ShowTheFrozenPicture,
            ShowALivePicture,
            HearOfTheNextStretch,
            ShowThePictureOfTheNextStretch,
        }

        const ENDS_OF_THE_PAGE: [Change; 8] = [
            Change::FailToLoad,
            Change::GoBlank,
            Change::Start,
            Change::FindNoBrowser,
            Change::Crash,
            Change::Close,
            Change::Disconnect,
            Change::DisconnectAndConnectInOnePoll,
        ];

        impl Scene {
            fn gets(self) -> Gets {
                match self {
                    Scene::Live => Gets::Input,
                    Scene::Marking => Gets::Marks,
                    _ => Gets::Nothing,
                }
            }

            fn ways_on(self) -> &'static [(Change, Scene)] {
                match self {
                    Scene::Live => &[
                        (Change::Freeze, Scene::FrozenElsewhere),
                        (Change::Annotate, Scene::AskingForAFreeze),
                        (Change::Rescale, Scene::Live),
                        (Change::HearOfTheNextStretch, Scene::BeforeThePicture),
                        (Change::HearOfTheNextStretch, Scene::BeforeThePicture),
                        (Change::ShowThePictureOfTheNextStretch, Scene::BeforeTheView),
                        (Change::GetAFrameOfANewConnection, Scene::Reconnected),
                    ],
                    Scene::AskingForAFreeze => &[
                        (Change::Freeze, Scene::Freezing),
                        (Change::Freeze, Scene::Freezing),
                        (Change::Browse, Scene::Live),
                    ],
                    Scene::Freezing => &[
                        (Change::ShowTheFrozenPicture, Scene::Marking),
                        (Change::ShowTheFrozenPicture, Scene::Marking),
                        (Change::Browse, Scene::GoingOn),
                    ],
                    Scene::Marking => &[
                        (Change::ShowTheFrozenPicture, Scene::Marking),
                        (Change::Rescale, Scene::Marking),
                        (Change::Browse, Scene::GoingOn),
                    ],
                    Scene::BeforeThePicture => &[
                        (Change::ShowThePictureOfTheNextStretch, Scene::BeforeTheView),
                        (Change::ShowALivePicture, Scene::Live),
                        (Change::ShowALivePicture, Scene::Live),
                    ],
                    Scene::BeforeTheView => &[(Change::HearOfTheNextStretch, Scene::Live)],
                    Scene::FrozenElsewhere | Scene::GoingOn | Scene::Gone | Scene::Reconnected => {
                        &[(Change::ShowALivePicture, Scene::Live)]
                    }
                }
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Focus {
            OnThePage,
            InTheAddress,
            Nowhere,
        }

        impl Focus {
            fn thrown(dice: &mut Dice, model: &Model) -> Self {
                let elsewhere = [Focus::InTheAddress, Focus::Nowhere];
                match dice.below(3) {
                    0 if model.is_in_sight() => Focus::OnThePage,
                    _ => dice.one_of(&elsewhere),
                }
            }

            fn key_without_a_message(self) -> Event {
                let key = match self {
                    Focus::OnThePage => Key::Char('a'),
                    Focus::InTheAddress => Key::ArrowLeft,
                    Focus::Nowhere => Key::Tab,
                };
                let modifiers = Modifiers::on_apple();
                Event::KeyDown { key, modifiers }
            }
        }

        #[derive(Clone, Copy, Debug)]
        enum Step {
            Press(PointerButton, Spot),
            PressBesideTheArea(PointerButton),
            PressTheAddress,
            PressThatClosesAMenu(PointerButton, Spot),
            Release(PointerButton, Spot),
            Move(Spot),
            Wheel(Spot),
            KeyWithoutAMessage(Focus),
            FocusByAssistiveTechnology(Focus),
            GoBackByAssistiveTechnology,
            HoldCommand,
            LetGoOfCommand,
            Hide,
            Show,
            CoverAPart,
            Uncover,
            SwitchToTheOtherPane,
            SwitchBack,
            SwitchByAssistiveTechnology(Pane),
            Wait(f64),
            Change(Change, Scene),
        }

        impl Step {
            fn next(dice: &mut Dice, model: &Model) -> Vec<Step> {
                if model.pane == Pane::Side && dice.below(3) == 0 {
                    return vec![Step::SwitchBack, Step::Wait(0.1)];
                }
                if model.is_in_sight() && dice.below(16) == 0 {
                    let (first, next) = (dice.one_of(&IN_THE_AREA), dice.one_of(&IN_THE_AREA));
                    return vec![
                        Step::Move(first),
                        Step::Wheel(first),
                        Step::KeyWithoutAMessage(Focus::thrown(dice, model)),
                        Step::Move(next),
                        Step::Wheel(next),
                        Step::Wait(0.1),
                    ];
                }
                if model.gets_nothing_done_by_the_pointer() || dice.below(2) == 0 {
                    return vec![Step::thrown(dice, model)];
                }
                match dice.below(11) {
                    8 => {
                        let (button, spot) = (dice.one_of(&BUTTONS), dice.one_of(&IN_THE_AREA));
                        let press = dice.one_of(&[
                            Step::PressThatClosesAMenu(button, spot),
                            Step::PressBesideTheArea(button),
                        ]);
                        vec![
                            press,
                            Step::Move(dice.one_of(&IN_THE_AREA)),
                            Step::Wait(0.1),
                            Step::Release(button, dice.one_of(&ANYWHERE)),
                            Step::Move(dice.one_of(&IN_THE_AREA)),
                            Step::Wait(0.1),
                        ]
                    }
                    9..11 => vec![
                        Step::Press(PRIMARY, Spot::Here),
                        Step::Release(PRIMARY, Spot::Here),
                        Step::Wait(0.1),
                        dice.one_of(&[
                            Step::PressThatClosesAMenu(PRIMARY, Spot::CloseToHere),
                            Step::Press(PRIMARY, Spot::Margin),
                            Step::PressTheAddress,
                        ]),
                        Step::Release(PRIMARY, Spot::CloseToHere),
                        Step::Wait(0.1),
                        Step::Press(PRIMARY, Spot::CloseToHere),
                        Step::Release(PRIMARY, Spot::CloseToHere),
                    ],
                    0..2 => {
                        let spot = dice.one_of(&IN_THE_AREA);
                        vec![Step::Press(PRIMARY, spot), Step::Release(PRIMARY, spot)]
                    }
                    2..4 => vec![Step::Move(dice.one_of(&ANYWHERE)), Step::Wait(0.1)],
                    4 => {
                        let (button, spot) = (dice.one_of(&BUTTONS), dice.one_of(&IN_THE_AREA));
                        vec![
                            Step::Move(spot),
                            Step::Press(button, spot),
                            Step::Wait(0.1),
                            Step::Release(button, spot),
                            Step::Wait(0.1),
                        ]
                    }
                    5 => vec![
                        Step::CoverAPart,
                        Step::Move(dice.one_of(&ANYWHERE)),
                        Step::Wait(0.1),
                        Step::Uncover,
                        Step::Wait(0.1),
                    ],
                    6 => vec![
                        Step::Wheel(dice.one_of(&IN_THE_AREA)),
                        Step::HoldCommand,
                        Step::Wheel(dice.one_of(&IN_THE_AREA)),
                        Step::LetGoOfCommand,
                    ],
                    _ => vec![
                        Step::Move(dice.one_of(&ANYWHERE)),
                        Step::SwitchToTheOtherPane,
                        Step::SwitchBack,
                        Step::Wait(0.1),
                    ],
                }
            }

            fn thrown(dice: &mut Dice, model: &Model) -> Step {
                let (scene, is_hidden) = (model.scene, model.is_hidden);
                let is_in_sight = model.is_in_sight();
                let is_waiting_for_a_picture = scene.gets() == Gets::Nothing;
                match dice.below(if is_waiting_for_a_picture { 46 } else { 38 }) {
                    35 => Step::PressBesideTheArea(dice.one_of(&BUTTONS)),
                    36 => Step::PressTheAddress,
                    37 if is_in_sight => {
                        Step::PressThatClosesAMenu(dice.one_of(&BUTTONS), dice.one_of(&IN_THE_AREA))
                    }
                    0..6 if is_in_sight => {
                        Step::Press(dice.one_of(&BUTTONS), dice.one_of(&IN_THE_AREA))
                    }
                    6..11 => Step::Release(dice.one_of(&BUTTONS), dice.one_of(&ANYWHERE)),
                    0..6 | 11..16 => Step::Move(dice.one_of(&ANYWHERE)),
                    16..18 => Step::Wheel(dice.one_of(&[Spot::Here, Spot::Far, Spot::Margin])),
                    18 if is_hidden => Step::Show,
                    18 => Step::Hide,
                    19..21 => Step::Wait(dice.one_of(&[0.1, 0.1, 1.0])),
                    21 if is_hidden => Step::Show,
                    21 if scene != Scene::Gone => {
                        Step::Change(dice.one_of(&ENDS_OF_THE_PAGE), Scene::Gone)
                    }
                    22..25 if model.pane == Pane::Side => Step::SwitchBack,
                    22..25 => Step::SwitchToTheOtherPane,
                    25..27 if model.is_covered => Step::Uncover,
                    25..27 => Step::CoverAPart,
                    27..29 if model.mods.meta => Step::LetGoOfCommand,
                    27..29 => Step::HoldCommand,
                    29..31 => Step::KeyWithoutAMessage(Focus::thrown(dice, model)),
                    31 => Step::FocusByAssistiveTechnology(
                        dice.one_of(&[Focus::OnThePage, Focus::InTheAddress]),
                    ),
                    32 if dice.below(2) == 0 => Step::GoBackByAssistiveTechnology,
                    32 => Step::SwitchByAssistiveTechnology(dice.one_of(&Pane::ALL)),
                    _ => {
                        let (change, next) = dice.one_of(scene.ways_on());
                        Step::Change(change, next)
                    }
                }
            }
        }

        #[derive(Clone, Copy, Debug)]
        struct Place {
            at: Point,
            clamped: (f64, f64),
            is_inside: bool,
            mods: Mods,
        }

        #[derive(Clone, Debug)]
        struct Picked {
            frame: u64,
            mark: MarkRequest,
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum To {
            TheArea,
            AWidgetThatTakesThePointer,
            Nothing,
        }

        #[derive(Clone, Debug)]
        enum Heard {
            Press(MouseButton, Place, f64, To),
            Release(MouseButton, Place),
            Move(Place),
            Wheel(Place),
            Leave,
            Key(Option<Focus>),
            Focus(Focus),
            PointerElsewhere(Place),
            Frame,
            Loss,
            Beginning {
                gets: Gets,
                is_another_picture: bool,
                keeps_the_focus: bool,
            },
            HideOfTheArea,
            Wait,
            Sending(Request),
            Pick(Picked),
        }

        impl Heard {
            fn sends_what_waits(&self) -> bool {
                matches!(
                    self,
                    Heard::Press(..)
                        | Heard::Release(..)
                        | Heard::Leave
                        | Heard::Key(_)
                        | Heard::Frame
                        | Heard::Loss
                )
            }
        }

        #[derive(Clone, Copy)]
        struct Stretches {
            of_the_host: u64,
            of_the_view: u64,
            of_the_picture: u64,
        }

        impl Default for Stretches {
            fn default() -> Self {
                Self {
                    of_the_host: 1,
                    of_the_view: 1,
                    of_the_picture: 1,
                }
            }
        }

        impl Stretches {
            fn take(&mut self, change: Change, before: Scene, last_change: Option<Change>) {
                let is_ahead = self.of_the_host > self.of_the_view.min(self.of_the_picture);
                let is_of_a_new_connection = before == Scene::Reconnected
                    || before == Scene::Gone
                        && matches!(
                            last_change,
                            Some(Change::Disconnect | Change::DisconnectAndConnectInOnePoll)
                        );
                match change {
                    Change::ShowALivePicture => {
                        let begins = !is_of_a_new_connection && before != Scene::BeforeThePicture;
                        self.of_the_host += u64::from(begins);
                        self.of_the_view = self.of_the_host;
                        self.of_the_picture = self.of_the_host;
                    }
                    Change::HearOfTheNextStretch => {
                        self.of_the_host += u64::from(!is_ahead);
                        self.of_the_view = self.of_the_host;
                    }
                    Change::ShowThePictureOfTheNextStretch => {
                        self.of_the_host += 1;
                        self.of_the_picture = self.of_the_host;
                    }
                    _ => {}
                }
            }
        }

        struct Model {
            log: Vec<Heard>,
            page: Rect,
            address: Point,
            css: (f64, f64),
            scene: Scene,
            last_change: Option<Change>,
            stretches: Stretches,
            picture: u64,
            pane: Pane,
            is_hidden: bool,
            is_covered: bool,
            is_hovered: bool,
            mods: Mods,
        }

        impl Model {
            fn new(page: Rect, address: Point) -> Self {
                Self {
                    address,
                    log: vec![Heard::Beginning {
                        gets: Gets::Input,
                        is_another_picture: true,
                        keeps_the_focus: false,
                    }],
                    page,
                    css: CSS,
                    scene: Scene::Live,
                    last_change: None,
                    stretches: Stretches::default(),
                    picture: 0,
                    pane: Pane::Page,
                    is_hidden: false,
                    is_covered: false,
                    is_hovered: false,
                    mods: NO_MODS,
                }
            }

            fn is_in_sight(&self) -> bool {
                !self.is_hidden && self.pane == Pane::Page && self.scene != Scene::Gone
            }

            fn can_go_back(&self) -> bool {
                match self.scene {
                    Scene::Live
                    | Scene::Reconnected
                    | Scene::BeforeThePicture
                    | Scene::BeforeTheView => true,
                    Scene::Gone => matches!(
                        self.last_change,
                        Some(
                            Change::FailToLoad
                                | Change::GoBlank
                                | Change::DisconnectAndConnectInOnePoll
                        )
                    ),
                    _ => false,
                }
            }

            fn gets_nothing_done_by_the_pointer(&self) -> bool {
                self.scene != Scene::Marking || !self.is_in_sight()
            }

            fn place(&self, at: Point) -> Place {
                let (x, y) = (at.x - self.page.x, at.y - self.page.y);
                let (width, height) = (self.page.width, self.page.height);
                let share = |along: f32, length: f32| f64::from(along.clamp(0.0, length) / length);
                Place {
                    at,
                    clamped: (share(x, width) * self.css.0, share(y, height) * self.css.1),
                    is_inside: (0.0..=width).contains(&x) && (0.0..=height).contains(&y),
                    mods: self.mods,
                }
            }

            fn beginning(&self, until: usize) -> usize {
                let begins = |heard: &Heard| matches!(heard, Heard::Beginning { .. });
                self.log[..until].iter().rposition(begins).unwrap()
            }

            fn gets(&self, until: usize) -> Gets {
                match self.log[self.beginning(until)] {
                    Heard::Beginning { gets, .. } => gets,
                    _ => unreachable!(),
                }
            }

            fn counts(&self, press: usize, until: usize) -> bool {
                let Heard::Press(button, place, _, To::TheArea) = &self.log[press] else {
                    return false;
                };
                let lost = |heard: &Heard| matches!(heard, Heard::Loss);
                if self.log[press..until].iter().any(lost) {
                    return false;
                }
                let is_taken = match self.gets(press) {
                    Gets::Input => true,
                    Gets::Marks => *button == MouseButton::Left,
                    Gets::Nothing => false,
                };
                is_taken && place.is_inside && self.beginning(until) < press
            }

            fn is_down(&self, press: usize, until: usize) -> bool {
                let Heard::Press(button, ..) = self.log[press] else {
                    return false;
                };
                !(press + 1..until).any(|later| match self.log[later] {
                    Heard::Press(again, ..) => again == button,
                    Heard::Release(released, _) => released == button,
                    _ => false,
                })
            }

            fn down(&self, until: usize) -> Vec<usize> {
                (0..until)
                    .filter(|press| self.is_down(*press, until))
                    .collect()
            }

            fn counting(&self) -> Vec<(usize, MouseButton)> {
                self.counting_until(self.log.len())
            }

            fn counting_beside(&self, button: MouseButton) -> Vec<MouseButton> {
                let counting = self.counting().into_iter().map(|(_, held)| held);
                counting.filter(|held| *held != button).collect()
            }

            fn counting_until(&self, until: usize) -> Vec<(usize, MouseButton)> {
                self.down(until)
                    .into_iter()
                    .filter(|press| self.counts(*press, until))
                    .map(|press| match self.log[press] {
                        Heard::Press(button, ..) => (press, button),
                        _ => unreachable!(),
                    })
                    .collect()
            }

            fn waiting(&self, until: usize) -> &[Heard] {
                let ends = |heard: &Heard| {
                    heard.sends_what_waits()
                        || matches!(heard, Heard::Beginning { .. } | Heard::HideOfTheArea)
                };
                let from = self.log[..until].iter().rposition(ends).unwrap() + 1;
                &self.log[from..until]
            }

            fn place_told_at_the_last_frame(&self, until: usize) -> Option<Place> {
                let happens = |heard: &Heard| !matches!(heard, Heard::Frame | Heard::Sending(_));
                let frame = self.log[..until].iter().rposition(happens)? + 1;
                self.waiting(frame)
                    .iter()
                    .rev()
                    .find_map(|heard| match heard {
                        Heard::Move(place) => Some(*place),
                        _ => None,
                    })
            }

            fn place_of_the_pointer(&self, until: usize) -> Option<Place> {
                self.log[..until]
                    .iter()
                    .rev()
                    .find_map(|heard| match heard {
                        Heard::Press(_, place, ..)
                        | Heard::Release(_, place)
                        | Heard::Move(place)
                        | Heard::PointerElsewhere(place) => Some(*place),
                        _ => None,
                    })
            }

            fn has_heard_of_the_pointer(&self, until: usize) -> bool {
                let tells = |heard: &Heard| {
                    matches!(
                        heard,
                        Heard::Press(..) | Heard::Release(..) | Heard::Move(_)
                    )
                };
                self.log[self.beginning(until)..until].iter().any(tells)
            }

            fn hovered(&self, until: usize) -> Option<Place> {
                if !self.has_heard_of_the_pointer(until) || !self.down(until).is_empty() {
                    return None;
                }
                let told = self.place_told_at_the_last_frame(until);
                let place = told.or_else(|| self.place_of_the_pointer(until));
                place.filter(|place| place.is_inside)
            }

            fn what_waits(&self) -> Vec<Request> {
                if self.gets(self.log.len()) != Gets::Input {
                    return Vec::new();
                }
                let waiting = self.waiting(self.log.len());
                let newest =
                    (waiting.iter().enumerate().rev()).find_map(|(at, heard)| match heard {
                        Heard::Move(place) => Some((at, *place)),
                        _ => None,
                    });
                let held: Vec<_> = self.counting().into_iter().map(|(_, held)| held).collect();
                let is_up = self.down(self.log.len()).is_empty();
                let moved = newest
                    .filter(|(_, place)| !held.is_empty() || (is_up && place.is_inside))
                    .map(|(at, place)| {
                        let (x, y) = place.clamped;
                        let (mods, held) = (place.mods, held.clone());
                        (at, InputEvent::Move { x, y, held, mods })
                    });
                let turns: Vec<(usize, Place)> = waiting
                    .iter()
                    .enumerate()
                    .filter_map(|(at, heard)| match heard {
                        Heard::Wheel(place) if place.is_inside => Some((at, *place)),
                        _ => None,
                    })
                    .collect();
                let per_point = self.css.0 / f64::from(self.page.width);
                let runs = turns.chunk_by(|(_, turn), (_, next)| turn.mods == next.mods);
                let turned = runs.map(|run| {
                    let (at, newest) = run[run.len() - 1];
                    let turn = InputEvent::Wheel {
                        x: newest.clamped.0,
                        y: newest.clamped.1,
                        dx: 0.0,
                        dy: -f64::from(TURN) * per_point * run.len() as f64,
                        held: held.clone(),
                        mods: newest.mods,
                    };
                    (at, turn)
                });
                let mut events: Vec<(usize, InputEvent)> =
                    moved.into_iter().chain(turned).collect();
                events.sort_by_key(|(at, _)| *at);
                let live = self.stretches.of_the_view;
                let in_order = events.into_iter();
                in_order
                    .map(|(_, event)| Request::Input { live, event })
                    .collect()
            }

            fn sent_since_it_began(&self) -> impl DoubleEndedIterator<Item = &Request> {
                self.log[self.beginning(self.log.len())..]
                    .iter()
                    .filter_map(|heard| match heard {
                        Heard::Sending(request) => Some(request),
                        _ => None,
                    })
            }

            fn last_point(&self) -> (f64, f64) {
                self.sent_since_it_began()
                    .rev()
                    .find_map(|request| match request {
                        Request::Input {
                            event:
                                InputEvent::Move { x, y, .. }
                                | InputEvent::Press { x, y, .. }
                                | InputEvent::Release { x, y, .. }
                                | InputEvent::Wheel { x, y, .. },
                            ..
                        } => Some((*x, *y)),
                        _ => None,
                    })
                    .unwrap()
            }

            fn count_of(&self, press: usize) -> u32 {
                let Heard::Press(button, place, time, _) = &self.log[press] else {
                    unreachable!();
                };
                let earlier = (self.beginning(press)..press)
                    .rev()
                    .find(|earlier| matches!(self.log[*earlier], Heard::Press(..)));
                let goes_on = |earlier: &usize| match &self.log[*earlier] {
                    Heard::Press(other, before, then, to) => {
                        other == button
                            && *to == To::TheArea
                            && before.is_inside
                            && time - then <= 0.4
                            && (place.at.x - before.at.x).abs() <= 4.0
                            && (place.at.y - before.at.y).abs() <= 4.0
                    }
                    _ => false,
                };
                match earlier.filter(goes_on) {
                    Some(earlier) => self.count_of(earlier) + 1,
                    None => 1,
                }
            }

            fn flush(&mut self) -> Vec<Request> {
                let waited = self.what_waits();
                let sent = self.send(waited);
                self.log.push(Heard::Frame);
                sent
            }

            fn key(&mut self, focus: Option<Focus>) -> Vec<Request> {
                let sent = self.flush();
                self.log.push(Heard::Key(focus));
                self.mods = NO_MODS;
                sent
            }

            fn send(&mut self, requests: Vec<Request>) -> Vec<Request> {
                self.log
                    .extend(requests.iter().cloned().map(Heard::Sending));
                requests
            }

            fn release(
                &self,
                press: usize,
                button: MouseButton,
                css: (f64, f64),
                mods: Mods,
                held: Vec<MouseButton>,
            ) -> Request {
                Request::Input {
                    live: self.stretches.of_the_view,
                    event: InputEvent::Release {
                        x: css.0,
                        y: css.1,
                        button,
                        count: self.count_of(press),
                        held,
                        mods,
                    },
                }
            }

            fn press(
                &mut self,
                button: MouseButton,
                place: Place,
                time: f64,
                to: To,
            ) -> Vec<Request> {
                let mut sent = self.flush();
                let gets_input = self.gets(self.log.len()) == Gets::Input;
                let unseen = self
                    .counting()
                    .into_iter()
                    .find(|(_, held)| *held == button);
                if let Some((press, _)) = unseen.filter(|_| gets_input) {
                    let held = self.counting_beside(button);
                    let release = self.release(press, button, self.last_point(), place.mods, held);
                    sent.extend(self.send(vec![release]));
                }
                self.log.push(Heard::Press(button, place, time, to));
                if to == To::AWidgetThatTakesThePointer && self.is_captured() {
                    sent.extend(self.lose_the_capture());
                }
                if to == To::TheArea && gets_input && place.is_inside {
                    let event = InputEvent::Press {
                        x: place.clamped.0,
                        y: place.clamped.1,
                        button,
                        count: self.count_of(self.log.len() - 1),
                        held: self.counting_beside(button),
                        mods: place.mods,
                    };
                    let live = self.stretches.of_the_view;
                    sent.extend(self.send(vec![Request::Input { live, event }]));
                }
                sent
            }

            fn let_go(&mut self, button: MouseButton, place: Place) -> Vec<Request> {
                let mut sent = self.flush();
                let counting = self.counting();
                let counted = counting.into_iter().find(|(_, held)| *held == button);
                match (counted, self.gets(self.log.len())) {
                    (Some((press, _)), Gets::Input) => {
                        let held = self.counting_beside(button);
                        let release = self.release(press, button, place.clamped, place.mods, held);
                        sent.extend(self.send(vec![release]));
                        self.log.push(Heard::Release(button, place));
                    }
                    (Some((press, _)), Gets::Marks) => {
                        self.log.push(Heard::Frame);
                        self.log.push(Heard::Move(place));
                        self.log.push(Heard::Release(button, place));
                        sent.extend(self.pick(press));
                    }
                    _ => self.log.push(Heard::Release(button, place)),
                }
                sent
            }

            fn dragged_to(&self, press: usize) -> Option<CssRect> {
                let Heard::Press(_, from, ..) = &self.log[press] else {
                    unreachable!();
                };
                let mut newest = None;
                let mut drawn = None;
                let mut is_region = false;
                for heard in &self.log[press + 1..] {
                    if let Heard::Move(place) = heard {
                        newest = Some(place);
                    }
                    if heard.sends_what_waits()
                        && let Some(place) = newest.take()
                    {
                        let moved = (place.at.x - from.at.x).hypot(place.at.y - from.at.y);
                        is_region |= moved > 4.0;
                        drawn = Some(self.region_between(from.clamped, place.clamped));
                    }
                }
                drawn.filter(|_| is_region)
            }

            fn region_between(&self, a: (f64, f64), b: (f64, f64)) -> CssRect {
                region_with_a_line_on_the_picture(self.css, a, b)
            }

            fn pick(&mut self, press: usize) -> Vec<Request> {
                let Heard::Press(_, from, ..) = self.log[press] else {
                    unreachable!();
                };
                let region = self.dragged_to(press);
                let (x, y) = from.clamped;
                let mark = match region {
                    Some(rect) => MarkRequest::Region(rect),
                    None => MarkRequest::Element(Target::Point { x, y }),
                };
                self.log.push(Heard::Pick(Picked {
                    frame: self.picture,
                    mark,
                }));
                if region.is_some() {
                    return Vec::new();
                }
                self.ask_about((x, y))
            }

            fn ask_about(&mut self, (x, y): (f64, f64)) -> Vec<Request> {
                let target = Target::Point { x, y };
                let question = Request::Inspect { target };
                let last = self
                    .sent_since_it_began()
                    .rfind(|request| matches!(request, Request::Inspect { .. }));
                if last == Some(&question) {
                    return Vec::new();
                }
                self.send(vec![question])
            }

            fn wait(&mut self) -> Vec<Request> {
                let mut sent = self.flush();
                if let Some(place) = self.hovered(self.log.len())
                    && self.is_in_sight()
                    && !self.is_covered
                    && self.gets(self.log.len()) == Gets::Marks
                    && self.picked().is_none()
                {
                    sent.extend(self.ask_about(place.clamped));
                }
                self.log.push(Heard::Wait);
                sent
            }

            fn lose_the_capture(&mut self) -> Vec<Request> {
                let mut sent = self.flush();
                if self.gets(self.log.len()) == Gets::Input {
                    let mut held: Vec<_> =
                        self.counting().into_iter().map(|(_, held)| held).collect();
                    for (press, button) in self.counting() {
                        held.remove(0);
                        let left = held.clone();
                        let release = self.release(press, button, self.last_point(), NO_MODS, left);
                        sent.extend(self.send(vec![release]));
                    }
                }
                self.log.push(Heard::Loss);
                sent
            }

            fn is_captured(&self) -> bool {
                let decides = |heard: &Heard| {
                    matches!(
                        heard,
                        Heard::Press(_, _, _, To::TheArea) | Heard::Release(..) | Heard::Loss
                    )
                };
                let Some(last) = self.log.iter().rposition(decides) else {
                    return false;
                };
                match self.log[last] {
                    Heard::Press(..) => true,
                    Heard::Release(..) => !self.counting_until(last + 1).is_empty(),
                    _ => false,
                }
            }

            fn press_elsewhere(
                &mut self,
                button: PointerButton,
                at: Point,
                time: f64,
                to: To,
            ) -> Vec<Request> {
                let place = self.place(at);
                let sent = self.press(mouse_button(button), place, time, to);
                self.log.push(Heard::Focus(match to {
                    To::Nothing => Focus::Nowhere,
                    _ => Focus::InTheAddress,
                }));
                sent
            }

            fn take(&mut self, step: Step, time: f64) -> Vec<Request> {
                let mut sent = Vec::new();
                let is_captured = self.is_captured();
                let is_in_sight = self.is_in_sight();
                let hits = |spot: Spot| is_in_sight && spot != Spot::Outside;
                match step {
                    Step::Press(button, spot) => {
                        self.is_hovered = true;
                        let place = self.place(spot.on(self.page));
                        let button = mouse_button(button);
                        sent.extend(self.press(button, place, time, To::TheArea));
                    }
                    Step::PressBesideTheArea(button) => {
                        let at = Spot::Outside.on(self.page);
                        sent.extend(self.press_elsewhere(button, at, time, To::Nothing));
                    }
                    Step::PressTheAddress => {
                        let (at, to) = (self.address, To::AWidgetThatTakesThePointer);
                        sent.extend(self.press_elsewhere(PRIMARY, at, time, to));
                    }
                    Step::PressThatClosesAMenu(button, spot) => {
                        let place = self.place(spot.on(self.page));
                        let button = mouse_button(button);
                        sent.extend(self.press(button, place, time, To::Nothing));
                    }
                    Step::Release(button, spot) => {
                        let place = self.place(spot.on(self.page));
                        sent.extend(self.let_go(mouse_button(button), place));
                    }
                    Step::Move(spot) => {
                        if std::mem::replace(&mut self.is_hovered, hits(spot)) && !hits(spot) {
                            sent.extend(self.flush());
                            self.log.push(Heard::Leave);
                        }
                        let place = self.place(spot.on(self.page));
                        self.log.push(if is_captured || hits(spot) {
                            Heard::Move(place)
                        } else {
                            Heard::PointerElsewhere(place)
                        });
                    }
                    Step::Wheel(spot) => {
                        if hits(spot) {
                            let place = self.place(spot.on(self.page));
                            self.log.push(Heard::Wheel(place));
                        }
                    }
                    Step::KeyWithoutAMessage(focus) => sent.extend(self.key(Some(focus))),
                    Step::FocusByAssistiveTechnology(focus) => {
                        if focus != Focus::OnThePage || is_in_sight {
                            self.log.push(Heard::Focus(focus));
                        }
                    }
                    Step::GoBackByAssistiveTechnology => {
                        if self.can_go_back() {
                            sent.extend(self.flush());
                            self.log.push(Heard::Focus(Focus::Nowhere));
                            let step = HistoryStep::Back;
                            sent.extend(self.send(vec![Request::History { step }]));
                        }
                    }
                    Step::HoldCommand => self.mods.meta = true,
                    Step::LetGoOfCommand => self.mods = NO_MODS,
                    Step::Wait(_) => sent.extend(self.wait()),
                    Step::SwitchByAssistiveTechnology(Pane::Page) => {
                        self.log.push(Heard::Focus(Focus::Nowhere));
                        self.pane = Pane::Page;
                    }
                    Step::Hide
                    | Step::SwitchToTheOtherPane
                    | Step::SwitchByAssistiveTechnology(Pane::Side) => {
                        if matches!(step, Step::SwitchToTheOtherPane) {
                            sent.extend(self.key(None));
                        }
                        if is_captured {
                            sent.extend(self.lose_the_capture());
                        }
                        self.log.push(Heard::HideOfTheArea);
                        self.is_hovered = false;
                        if matches!(step, Step::Hide) {
                            self.is_hidden = true;
                        } else {
                            self.pane = Pane::Side;
                        }
                    }
                    Step::Show => self.is_hidden = false,
                    Step::CoverAPart => self.is_covered = true,
                    Step::Uncover => self.is_covered = false,
                    Step::SwitchBack => {
                        sent.extend(self.key(None));
                        self.pane = Pane::Page;
                    }
                    Step::Change(change, next) => {
                        self.stretches.take(change, self.scene, self.last_change);
                        self.last_change = Some(change);
                        self.is_hovered &= next != Scene::Gone;
                        let is_another_picture =
                            !matches!(change, Change::Browse | Change::Rescale);
                        let shows_the_next_stretch = change
                            == Change::ShowThePictureOfTheNextStretch
                            || (self.scene, change)
                                == (Scene::BeforeThePicture, Change::ShowALivePicture);
                        let keeps_the_focus = change == Change::HearOfTheNextStretch
                            || shows_the_next_stretch && self.css == CSS;
                        self.scene = next;
                        match change {
                            Change::Rescale if self.css == CSS => self.css = WIDE_CSS,
                            Change::Rescale
                            | Change::ShowALivePicture
                            | Change::ShowThePictureOfTheNextStretch
                            | Change::ShowTheFrozenPicture => self.css = CSS,
                            _ => {}
                        }
                        self.log.push(Heard::Beginning {
                            gets: next.gets(),
                            is_another_picture,
                            keeps_the_focus,
                        });
                        if next == Scene::Gone {
                            self.log.push(Heard::Loss);
                        }
                    }
                }
                sent
            }

            fn picked(&self) -> Option<&Picked> {
                self.log.iter().rev().find_map(|heard| match heard {
                    Heard::Pick(picked) => Some(Some(picked)),
                    Heard::Beginning {
                        is_another_picture: true,
                        ..
                    } => Some(None),
                    _ => None,
                })?
            }

            fn region_on_show(&self) -> Option<CssRect> {
                if self.gets(self.log.len()) != Gets::Marks || !self.is_in_sight() {
                    return None;
                }
                let dragged = self
                    .counting()
                    .first()
                    .and_then(|(press, _)| self.dragged_to(*press));
                dragged.or_else(|| match self.picked()?.mark {
                    MarkRequest::Region(rect) => Some(rect),
                    MarkRequest::Element(_) => None,
                })
            }

            fn has_the_focus(&self) -> bool {
                let decides = |heard: &&Heard| {
                    matches!(
                        heard,
                        Heard::Press(_, _, _, To::TheArea)
                            | Heard::Key(_)
                            | Heard::Focus(_)
                            | Heard::HideOfTheArea
                            | Heard::Beginning {
                                keeps_the_focus: false,
                                ..
                            }
                            | Heard::Pick(_)
                    )
                };
                let last = self.log.iter().rfind(decides);
                matches!(
                    last,
                    Some(
                        Heard::Press(..)
                            | Heard::Key(Some(Focus::OnThePage))
                            | Heard::Focus(Focus::OnThePage)
                    )
                )
            }

            fn input_method(&self, area: Point) -> Option<Point> {
                if !self.has_the_focus() || self.gets(self.log.len()) != Gets::Input {
                    return None;
                }
                let last = self.log[self.beginning(self.log.len())..]
                    .iter()
                    .rev()
                    .find_map(|heard| match heard {
                        Heard::Press(_, place, _, To::TheArea) if place.is_inside => Some(place.at),
                        _ => None,
                    });
                Some(last.unwrap_or(area))
            }
        }

        struct Host {
            window: Window,
            stretches: Stretches,
            freezes: u64,
            cover: Option<WidgetId>,
        }

        impl Host {
            fn new(text: TextStore) -> Self {
                Self {
                    window: Window::browsing_with(text, ONE_PANE),
                    stretches: Stretches::default(),
                    freezes: 0,
                    cover: None,
                }
            }

            fn state(&mut self) -> &mut UiState {
                &mut self.window.screen.state
            }

            fn preview(&mut self) -> &mut Preview {
                &mut self.window.screen.panels.preview
            }

            fn tree(&mut self) -> &mut UiTree {
                &mut self.window.screen.tree
            }

            fn tell_the_view_its_stretch(&mut self) {
                let live = self.stretches.of_the_view;
                self.state().view.as_mut().unwrap().live = live;
            }

            fn name_the_next_picture(&mut self) {
                self.freezes += 1;
                let named = Some(frozen(self.freezes));
                self.state().view.as_mut().unwrap().frozen = named;
                self.window.settle();
            }

            fn change(&mut self, change: Change) {
                let ended = |phase: Phase| Some(SessionView { phase, ..view() });
                let reason = || "終了しました".to_owned();
                match change {
                    Change::Freeze => return self.name_the_next_picture(),
                    Change::Annotate => self.state().mode = Mode::Annotate,
                    Change::Browse => self.state().mode = Mode::Browse,
                    Change::Rescale => {
                        let shown = self
                            .preview()
                            .display
                            .picture
                            .as_ref()
                            .unwrap()
                            .meta
                            .clone();
                        let (css_width, css_height) = if shown.css_width == CSS.0 {
                            WIDE_CSS
                        } else {
                            CSS
                        };
                        let next = FrameMeta {
                            css_width,
                            css_height,
                            ..shown
                        };
                        self.preview().receive(Ok((next, picture())));
                    }
                    Change::GetAFrameOfANewConnection => {
                        self.preview().display.arrive(&meta(2, None));
                        self.preview().display.arrive(&meta(1, None));
                    }
                    Change::DisconnectAndConnectInOnePoll => {
                        self.window.receive(lost_and_back(1));
                        self.tell_the_view_its_stretch();
                    }
                    Change::HearOfTheNextStretch => self.tell_the_view_its_stretch(),
                    Change::ShowThePictureOfTheNextStretch => {
                        let live = self.stretches.of_the_picture;
                        return self.window.show_of_the_stretch(None, live);
                    }
                    Change::ShowTheFrozenPicture => {
                        let view = self.state().view.as_ref().unwrap();
                        let named = view.frozen.as_ref().map(|frozen| frozen.id);
                        if self.preview().display.frozen_frame() == named {
                            self.name_the_next_picture();
                        }
                        return self.window.show(Some(self.freezes));
                    }
                    Change::ShowALivePicture => {
                        let state = self.state();
                        (state.view, state.lost) = (Some(view()), None);
                        state.mode = Mode::Browse;
                        self.tell_the_view_its_stretch();
                        self.window.settle();
                        let live = self.stretches.of_the_picture;
                        return self.window.show_of_the_stretch(None, live);
                    }
                    _ => {
                        let state = self.state();
                        state.mode = Mode::Browse;
                        state.view = match change {
                            Change::FailToLoad => Some(SessionView {
                                load: refused(),
                                ..view()
                            }),
                            Change::GoBlank => Some(SessionView {
                                load: Load::Blank,
                                ..view()
                            }),
                            Change::Start => ended(Phase::Starting),
                            Change::FindNoBrowser => ended(Phase::NoBrowser {
                                searched: Vec::new(),
                            }),
                            Change::Crash => ended(Phase::Crashed { reason: reason() }),
                            Change::Close => ended(Phase::Closed { reason: reason() }),
                            _ => None,
                        };
                        state.lost = (change == Change::Disconnect).then(reason);
                        return self.window.receive(Vec::new());
                    }
                }
                self.window.settle();
            }

            fn address(&self) -> Point {
                let field = self.widget_of(Focus::InTheAddress).unwrap();
                let field = self.window.screen.tree.window_rect(field).unwrap();
                Point::new(field.x + 5.0, field.y + field.height / 2.0)
            }

            fn press_on_a_menu_over(&mut self, page: Rect, button: PointerButton, at: Point) {
                let centre = Point::new(page.x + page.width * 0.5, page.y + page.height * 0.5);
                let menu = self.window.cover(centre, OverlayOptions::MENU);
                self.window.hold(button, at);
                assert!(!self.window.screen.tree.contains(menu));
            }

            fn uncover(&mut self) {
                if let Some(cover) = self.cover.take() {
                    let focused = self.tree().focused();
                    self.window.uncover(cover);
                    self.tree().set_focus(focused);
                }
            }

            fn switch_by_keys(&mut self, pane: Pane) {
                let switch = self.window.screen.pane_switch;
                self.tree().set_focus(Some(switch));
                self.window.press_key(match pane {
                    Pane::Page => Key::ArrowLeft,
                    Pane::Side => Key::ArrowRight,
                });
                self.window.press_key(Key::Space);
                assert_eq!(self.window.screen.pane, pane);
            }

            fn widget_of(&self, focus: Focus) -> Option<WidgetId> {
                let is_the_address =
                    |tree: &UiTree, id| tree.accessible_label(id) == Some("アドレス");
                match focus {
                    Focus::OnThePage => Some(self.window.screen.panels.preview.area),
                    Focus::InTheAddress => Some(self.window.find(is_the_address)),
                    Focus::Nowhere => None,
                }
            }

            fn focus(&mut self, focus: Focus) {
                let target = self.widget_of(focus);
                self.tree().set_focus(target);
                assert_eq!(self.tree().focused(), target);
            }

            fn sent_while(&mut self, act: impl FnOnce(&mut Self)) -> Vec<Request> {
                let earlier = self.window.requests().len();
                act(self);
                self.window.requests()[earlier..].to_vec()
            }

            fn take(&mut self, step: Step, page: Rect, scene: Scene, last_change: Option<Change>) {
                let window = &mut self.window;
                match step {
                    Step::Press(button, spot) => window.hold(button, spot.on(page)),
                    Step::PressBesideTheArea(button) => {
                        window.hold(button, Spot::Outside.on(page));
                    }
                    Step::PressTheAddress => {
                        let address = self.address();
                        self.window.hold(PRIMARY, address);
                    }
                    Step::PressThatClosesAMenu(button, spot) => {
                        self.press_on_a_menu_over(page, button, spot.on(page));
                    }
                    Step::Release(button, spot) => window.let_go(button, spot.on(page)),
                    Step::Move(spot) => window.send(Event::PointerMove { pos: spot.on(page) }),
                    Step::Wheel(spot) => window.send(Event::Wheel {
                        pos: spot.on(page),
                        delta: Point::new(0.0, TURN),
                        glide: false,
                    }),
                    Step::KeyWithoutAMessage(focus) => {
                        self.focus(focus);
                        self.window.send(focus.key_without_a_message());
                    }
                    Step::FocusByAssistiveTechnology(focus) => {
                        let target = self.widget_of(focus).unwrap();
                        self.window.focus_by_assistive_technology(target);
                    }
                    Step::GoBackByAssistiveTechnology => {
                        let back = access_id(window.button("戻る"));
                        window.click_by_assistive_technology(back);
                    }
                    Step::SwitchByAssistiveTechnology(pane) => {
                        let switch = window.screen.pane_switch;
                        let target = access_item_id(switch, usize::from(pane == Pane::Side));
                        window.click_by_assistive_technology(target);
                        assert_eq!(window.screen.pane, pane);
                    }
                    Step::HoldCommand => window.send(Event::ModifiersChanged(COMMAND)),
                    Step::LetGoOfCommand => {
                        window.send(Event::ModifiersChanged(Modifiers::on_apple()));
                    }
                    Step::Wait(seconds) => window.wait(seconds),
                    Step::SwitchToTheOtherPane => self.switch_by_keys(Pane::Side),
                    Step::SwitchBack => self.switch_by_keys(Pane::Page),
                    Step::Hide | Step::Show => {
                        let area = window.screen.panels.preview.area;
                        self.tree().set_hidden(area, matches!(step, Step::Hide));
                        self.window.settle();
                    }
                    Step::CoverAPart => {
                        self.uncover();
                        let corner =
                            Point::new(page.x + page.width * 0.5, page.y + page.height * 0.5);
                        self.cover = Some(self.window.cover(corner, OverlayOptions::TOOLTIP));
                    }
                    Step::Uncover => self.uncover(),
                    Step::Change(change, _) => {
                        self.stretches.take(change, scene, last_change);
                        self.change(change);
                    }
                }
            }
        }

        fn rounded(value: f64) -> f64 {
            (value * 100.0).round() / 100.0 + 0.0
        }

        fn in_words(request: &Request) -> String {
            let at = |x: &f64, y: &f64| format!("at {}, {}", rounded(*x), rounded(*y));
            let keys = |mods: &Mods| match *mods {
                NO_MODS => "",
                Mods { meta: true, .. } => " under ⌘",
                _ => " under another key",
            };
            let words = match request {
                Request::Input { event, .. } => match event {
                    InputEvent::Move { x, y, held, mods } => {
                        format!("move {} with {held:?}{}", at(x, y), keys(mods))
                    }
                    InputEvent::Press {
                        x,
                        y,
                        button,
                        count,
                        held,
                        mods,
                    } => {
                        let at = at(x, y);
                        let keys = keys(mods);
                        format!("press {button:?} {at} for the {count}. with {held:?}{keys}")
                    }
                    InputEvent::Release {
                        x,
                        y,
                        button,
                        count,
                        held,
                        mods,
                    } => {
                        let at = at(x, y);
                        let keys = keys(mods);
                        format!("release {button:?} {at} for the {count}. with {held:?}{keys}")
                    }
                    InputEvent::Wheel {
                        x,
                        y,
                        dx,
                        dy,
                        held,
                        mods,
                    } => {
                        let by = [rounded(*dx), rounded(*dy)];
                        format!("turn {} by {by:?} with {held:?}{}", at(x, y), keys(mods))
                    }
                    other => format!("{other:?}"),
                },
                Request::Inspect {
                    target: Target::Point { x, y },
                } => format!("ask {}", at(x, y)),
                other => format!("{other:?}"),
            };
            match request {
                Request::Input { live, .. } => format!("{words} in stretch {live}"),
                _ => words,
            }
        }

        fn area_in_words(rect: &CssRect) -> String {
            let CssRect {
                x,
                y,
                width,
                height,
            } = rect;
            let sides = [x, y, width, height].map(|side| rounded(*side));
            format!("region {sides:?}")
        }

        fn mark_in_words(frame: u64, mark: &MarkRequest) -> String {
            let mark = match mark {
                MarkRequest::Region(rect) => area_in_words(rect),
                MarkRequest::Element(Target::Point { x, y }) => {
                    format!("element at {}, {}", rounded(*x), rounded(*y))
                }
                other => format!("{other:?}"),
            };
            format!("{mark} of picture {frame}")
        }

        #[derive(Debug, PartialEq)]
        struct Outcome {
            sent: Vec<String>,
            region: Option<String>,
            draft: Option<String>,
            has_the_focus: bool,
            input_method: Option<Point>,
        }

        fn outcome_of(window: &Window, sent: &[Request]) -> Outcome {
            let (tree, preview) = (&window.screen.tree, &window.screen.panels.preview);
            let area = preview.area;
            let has_the_focus = tree.focused() == Some(area);
            let input_method = tree.text_input_area().filter(|_| has_the_focus);
            let draft = preview.display.draft.as_ref();
            let region = preview.marks.drag.as_ref();
            Outcome {
                sent: sent.iter().map(in_words).collect(),
                region: region.filter(|_| tree.is_visible(area)).map(area_in_words),
                draft: draft.map(|draft| mark_in_words(draft.frame, &draft.mark)),
                has_the_focus,
                input_method: input_method.map(|at| Point::new(at.x, at.y)),
            }
        }

        fn outcome_expected(model: &Model, sent: &[Request], area: Point) -> Outcome {
            Outcome {
                sent: sent.iter().map(in_words).collect(),
                region: model.region_on_show().as_ref().map(area_in_words),
                draft: model.picked().map(|p| mark_in_words(p.frame, &p.mark)),
                has_the_focus: model.has_the_focus(),
                input_method: model.input_method(area),
            }
        }

        #[test]
        fn a_random_sequence_of_events_does_what_the_list_of_them_says() {
            let mut text = TextStore::new(Default::default());
            for seed in 0..SEEDS {
                let mut dice = Dice::new(seed);
                let mut host = Host::new(text);
                let page = host.window.map().unwrap().rect();
                let mut model = Model::new(page, host.address());
                let mut steps = Vec::new();
                let mut is_over_the_page = false;
                let mut next = Vec::new().into_iter();
                for _ in 0..STEPS_OF_A_SEED {
                    let step = next.next().unwrap_or_else(|| {
                        next = Step::next(&mut dice, &model).into_iter();
                        next.next().unwrap()
                    });
                    steps.push(step);
                    let (scene, last_change) = (model.scene, model.last_change);
                    let expected = model.take(step, host.window.now);
                    let mut sent =
                        host.sent_while(|host| host.take(step, model.page, scene, last_change));
                    sent.retain(|request| {
                        let leaves = leaves_the_page(request);
                        assert!(!leaves || is_over_the_page, "seed {seed} after {steps:#?}");
                        let event = match request {
                            Request::Input { event, .. } => Some(event),
                            _ => None,
                        };
                        if matches!(event, Some(InputEvent::Move { .. })) {
                            is_over_the_page = !leaves;
                        }
                        !leaves
                    });
                    let window = &host.window;
                    let (tree, area) = (&window.screen.tree, window.screen.panels.preview.area);
                    model.picture = host.freezes;
                    model.is_hovered = tree.hovered() == Some(area);
                    if model.is_in_sight() {
                        model.page = window.map().unwrap().rect();
                    }
                    assert_eq!(
                        outcome_of(window, &sent),
                        outcome_expected(&model, &expected, tree.window_origin(area).unwrap()),
                        "seed {seed} after {steps:#?}"
                    );
                }
                text = host.window.text;
            }
        }
    }

    mod outlines {
        use super::*;

        const SEEDS: u64 = 600;
        const SEEDS_OF_A_CLICK_BESIDE_A_NEW_PICTURE: [u64; 2] = [2_000_070, 7_000_417];
        const STEPS_OF_A_SEED: usize = 60;
        const BEYOND: f32 = 12.0;
        const COMMENT: &str = "余白";

        #[derive(Clone, Copy, Debug)]
        enum Spot {
            Child,
            Parent,
            EdgeOfTheChild,
            EdgeOfTheParent,
            Outside,
        }

        const SPOTS: [Spot; 5] = [
            Spot::Child,
            Spot::Parent,
            Spot::EdgeOfTheChild,
            Spot::EdgeOfTheParent,
            Spot::Outside,
        ];

        impl Spot {
            fn on(self, page: Rect) -> Point {
                let (css_x, css_y) = match self {
                    Spot::Child => (160.0, 70.0),
                    Spot::Parent => (280.0, 60.0),
                    Spot::EdgeOfTheChild => (140.0, 60.0),
                    Spot::EdgeOfTheParent => (300.0, 80.0),
                    Spot::Outside => (500.0, 300.0),
                };
                let points_per_css = page.width / CSS.0 as f32;
                Point::new(
                    page.x + css_x * points_per_css,
                    page.y + css_y * points_per_css,
                )
            }
        }

        #[derive(Clone, Copy, Debug)]
        enum Side {
            Left,
            Right,
            Top,
            Bottom,
        }

        const SIDES: [Side; 4] = [Side::Left, Side::Right, Side::Top, Side::Bottom];

        impl Side {
            fn beside(self, page: Rect, from: Point, beyond: f32) -> Point {
                match self {
                    Side::Left => Point::new(page.x - beyond, from.y),
                    Side::Right => Point::new(page.right() + beyond, from.y),
                    Side::Top => Point::new(from.x, page.y - beyond),
                    Side::Bottom => Point::new(from.x, page.bottom() + beyond),
                }
            }
        }

        #[derive(Clone, Copy, Debug)]
        enum Drag {
            Between(Spot, Spot),
            Over(Spot, Side),
            Along(Spot, Side),
        }

        impl Drag {
            fn on(self, page: Rect) -> (Point, Point) {
                match self {
                    Drag::Between(from, to) => (from.on(page), to.on(page)),
                    Drag::Over(from, side) => {
                        let from = from.on(page);
                        (from, side.beside(page, from, BEYOND))
                    }
                    Drag::Along(from, side) => {
                        let on_the_edge = side.beside(page, from.on(page), 0.0);
                        let beyond = side.beside(page, from.on(page), BEYOND);
                        let centre =
                            Point::new(page.x + page.width / 2.0, page.y + page.height * 0.6);
                        let end = match side {
                            Side::Left | Side::Right => Point::new(beyond.x, centre.y),
                            Side::Top | Side::Bottom => Point::new(centre.x, beyond.y),
                        };
                        (on_the_edge, end)
                    }
                }
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum By {
            Button,
            Key,
            AssistiveTechnology,
        }

        const WAYS: [By; 3] = [By::Button, By::Key, By::AssistiveTechnology];
        const WIDTHS: [f32; 4] = [WINDOW.width, 830.0, 770.0, 360.0];
        const HEIGHTS: [f32; 2] = [WINDOW.height, 340.0];

        #[derive(Clone, Copy, Debug)]
        enum Step {
            Pick(Spot),
            Rest(Spot),
            Drag(Drag),
            Type,
            Add,
            EndTheAdd { is_refused: bool },
            GiveUp(By),
            Settle { is_newest: bool, is_refused: bool },
            LetAnotherPanelAsk(By),
            PressAButtonThatAsksNothing,
            FreezeAgain,
            ShowThePictureOfTheFreeze,
            LoseTheConnection,
            ResizeTo(Size),
            HoldAButtonThatMarksNothing(PointerButton, Spot, Size),
            CoverAPart,
            Uncover,
            PointAtTheComment,
            FocusByAssistiveTechnology,
            SwitchToTheOtherPane,
            SwitchBack,
            Wait,
        }

        struct Story {
            seed: u64,
            steps: Vec<Step>,
        }

        impl std::fmt::Display for Story {
            fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(out, "seed {} after {:#?}", self.seed, self.steps)
            }
        }

        impl Step {
            fn thrown(dice: &mut Dice, shown: Pane) -> Step {
                if shown == Pane::Side && dice.below(2) == 0 {
                    return Step::SwitchBack;
                }
                match dice.below(73) {
                    0..7 => Step::Pick(dice.one_of(&SPOTS)),
                    7..14 => Step::Rest(dice.one_of(&SPOTS)),
                    14 => {
                        let to = [Spot::Outside, Spot::Parent];
                        Step::Drag(Drag::Between(Spot::Child, dice.one_of(&to)))
                    }
                    15 => Step::Drag(Drag::Over(dice.one_of(&SPOTS), dice.one_of(&SIDES))),
                    16 => Step::Drag(Drag::Along(dice.one_of(&SPOTS), dice.one_of(&SIDES))),
                    17..22 => Step::Type,
                    22..27 => Step::Add,
                    27..29 => Step::EndTheAdd {
                        is_refused: dice.below(3) == 0,
                    },
                    29..32 => Step::GiveUp(dice.one_of(&WAYS)),
                    32..41 => Step::Settle {
                        is_newest: dice.below(3) > 0,
                        is_refused: dice.below(4) == 0,
                    },
                    41..44 => Step::LetAnotherPanelAsk(dice.one_of(&WAYS)),
                    44..46 => Step::PressAButtonThatAsksNothing,
                    46 => Step::FreezeAgain,
                    47 => Step::ShowThePictureOfTheFreeze,
                    48 if dice.below(3) == 0 => Step::LoseTheConnection,
                    49..54 => Step::ResizeTo(any_size(dice)),
                    54..57 => Step::PointAtTheComment,
                    57..60 => Step::SwitchToTheOtherPane,
                    60..62 => Step::HoldAButtonThatMarksNothing(
                        dice.one_of(&[SECONDARY, MIDDLE]),
                        dice.one_of(&SPOTS),
                        any_size(dice),
                    ),
                    62 => Step::CoverAPart,
                    63 => Step::Uncover,
                    64..=65 => Step::FocusByAssistiveTechnology,
                    67..70 => Step::Type,
                    70..73 => Step::Add,
                    _ => Step::Wait,
                }
            }
        }

        fn any_size(dice: &mut Dice) -> Size {
            Size::new(dice.one_of(&WIDTHS), dice.one_of(&HEIGHTS))
        }

        fn element_under((x, y): (f64, f64)) -> CssRect {
            let is_under = |rect: &CssRect| covers(rect, (x.round(), y.round()));
            [ICON, BOX, PAGE].into_iter().find(is_under).unwrap()
        }

        #[derive(Clone, Copy, Debug)]
        struct Asked {
            number: u64,
            of_the_preview: Option<(f64, f64)>,
        }

        #[derive(Clone, Copy, Debug)]
        enum Heard {
            APictureIsShown(u64),
            AnotherIsFrozen,
            PointerOnTheArea(Point),
            PointerElsewhere(Point),
            ClickElsewhere(Point),
            Placed(Rect),
            Covered(Option<Rect>),
            Held(bool),
            Switched(Pane),
            Pick((f64, f64)),
            Region(CssRect),
            EndOfTheMark,
            Asked(Asked),
            Settled(u64, Option<CssRect>),
            Comment,
            Adding,
            Added,
            Wait,
        }

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Mark {
            Element((f64, f64)),
            Region(CssRect),
        }

        struct Model {
            log: Vec<Heard>,
            last_number: u64,
        }

        impl Model {
            fn new(picture: u64, page: Rect) -> Self {
                Self {
                    log: vec![Heard::Placed(page), Heard::APictureIsShown(picture)],
                    last_number: 0,
                }
            }

            fn beginning(&self) -> usize {
                let begins = |heard: &Heard| matches!(heard, Heard::APictureIsShown(_));
                self.log.iter().rposition(begins).unwrap()
            }

            fn picture(&self) -> u64 {
                match self.log[self.beginning()] {
                    Heard::APictureIsShown(picture) => picture,
                    _ => unreachable!(),
                }
            }

            fn latest<T>(&self, told: impl Fn(&Heard) -> Option<T>) -> Option<T> {
                self.log[self.beginning()..].iter().rev().find_map(told)
            }

            fn is_the_newest_picture(&self) -> bool {
                self.latest(|heard| matches!(heard, Heard::AnotherIsFrozen).then_some(()))
                    .is_none()
            }

            fn mark(&self) -> Option<Mark> {
                self.latest(|heard| match heard {
                    Heard::Pick(point) => Some(Some(Mark::Element(*point))),
                    Heard::Region(rect) => Some(Some(Mark::Region(*rect))),
                    Heard::EndOfTheMark => Some(None),
                    _ => None,
                })?
            }

            fn page(&self, until: usize) -> Rect {
                let placed = self.log[..until]
                    .iter()
                    .rev()
                    .find_map(|heard| match heard {
                        Heard::Placed(page) => Some(*page),
                        _ => None,
                    });
                placed.unwrap()
            }

            fn place(&mut self, page: Rect) {
                if self.page(self.log.len()) != page {
                    self.log.push(Heard::Placed(page));
                }
            }

            fn cover(&self) -> Option<Rect> {
                let cover = self.log.iter().rev().find_map(|heard| match heard {
                    Heard::Covered(cover) => Some(*cover),
                    _ => None,
                });
                cover.flatten()
            }

            fn shown_pane(&self) -> Pane {
                let switched = self.log.iter().rev().find_map(|heard| match heard {
                    Heard::Switched(pane) => Some(*pane),
                    _ => None,
                });
                switched.unwrap_or(Pane::Page)
            }

            fn is_covered(&self) -> bool {
                let page = self.page(self.log.len());
                self.cover().is_some_and(|cover| cover.intersects(&page))
            }

            fn is_held(&self) -> bool {
                let is_held = self.log.iter().rev().find_map(|heard| match heard {
                    Heard::Held(is_held) => Some(*is_held),
                    _ => None,
                });
                is_held == Some(true)
            }

            fn under_the_pointer(&self) -> Option<(f64, f64)> {
                let is_hidden = self.shown_pane() != Pane::Page || self.is_covered();
                if is_hidden || self.is_held() || !self.is_the_newest_picture() {
                    return None;
                }
                let tells_the_area = |heard: &Heard| {
                    matches!(heard, Heard::PointerOnTheArea(_) | Heard::ClickElsewhere(_))
                };
                self.latest(|heard| tells_the_area(heard).then_some(()))?;
                let at = self.latest(|heard| match heard {
                    Heard::PointerOnTheArea(at)
                    | Heard::PointerElsewhere(at)
                    | Heard::ClickElsewhere(at) => Some(*at),
                    _ => None,
                })?;
                css_on(self.page(self.log.len()), at)
            }

            fn own_question(&self) -> Option<(u64, (f64, f64))> {
                self.latest(|heard| match heard {
                    Heard::Asked(asked) => Some((asked.number, asked.of_the_preview?)),
                    _ => None,
                })
            }

            fn newest_question(&self, until: usize) -> Option<Asked> {
                self.log[..until]
                    .iter()
                    .rev()
                    .find_map(|heard| match heard {
                        Heard::Asked(asked) => Some(*asked),
                        _ => None,
                    })
            }

            fn is_open(&self, number: u64) -> bool {
                let settles = |heard: &Heard| matches!(heard, Heard::Settled(n, _) if *n == number);
                !self.log.iter().any(settles)
            }

            fn answer_about(&self, point: (f64, f64)) -> Option<CssRect> {
                if !self.is_the_newest_picture() {
                    return None;
                }
                let (own, _) = self.own_question().filter(|(_, at)| *at == point)?;
                self.log.iter().enumerate().find_map(|(at, heard)| {
                    let was_the_newest = self.newest_question(at)?.number == own;
                    match heard {
                        Heard::Settled(number, rect) if *number == own => {
                            rect.filter(|_| was_the_newest)
                        }
                        _ => None,
                    }
                })
            }

            fn outline(&self) -> (Option<CssRect>, Option<CssRect>) {
                match self.mark() {
                    Some(Mark::Region(rect)) => (None, Some(rect)),
                    Some(Mark::Element(point)) => (self.answer_about(point), None),
                    None => {
                        let point = self.under_the_pointer();
                        (point.and_then(|point| self.answer_about(point)), None)
                    }
                }
            }

            fn ask(&mut self, of_the_preview: Option<(f64, f64)>) {
                self.last_number += 1;
                self.log.push(Heard::Asked(Asked {
                    number: self.last_number,
                    of_the_preview,
                }));
            }

            fn look_at(&mut self, point: (f64, f64)) -> Vec<(f64, f64)> {
                let newest = self.newest_question(self.log.len());
                let is_awaited = self.own_question().is_some_and(|(own, at)| {
                    at == point && self.is_open(own) && newest.is_some_and(|n| n.number == own)
                });
                if is_awaited || self.answer_about(point).is_some() || !self.is_the_newest_picture()
                {
                    return Vec::new();
                }
                self.ask(Some(point));
                vec![point]
            }

            fn look_again(&mut self) -> Vec<(f64, f64)> {
                let Some(Mark::Element(point)) = self.mark() else {
                    return Vec::new();
                };
                let own = self.own_question().map(|(own, _)| own);
                let newest = self.newest_question(self.log.len()).map(|n| n.number);
                let is_free = newest.is_none_or(|newest| !self.is_open(newest));
                if is_free && (own.is_none() || own != newest) {
                    self.look_at(point)
                } else {
                    Vec::new()
                }
            }

            fn rest(&mut self) -> Vec<(f64, f64)> {
                match (self.mark(), self.under_the_pointer()) {
                    (None, Some(css)) => self.look_at(css),
                    _ => Vec::new(),
                }
            }

            fn something_else_may_be_hovered_since_the_last_wait(&self) -> bool {
                let latest = self.log.iter().rev().find_map(|heard| match heard {
                    Heard::EndOfTheMark
                    | Heard::Placed(_)
                    | Heard::Covered(_)
                    | Heard::Switched(_) => Some(true),
                    Heard::Wait => Some(false),
                    _ => None,
                });
                latest == Some(true)
            }

            fn since_the_open_add(&self) -> Option<&[Heard]> {
                let sent = |heard: &Heard| matches!(heard, Heard::Adding | Heard::Added);
                let latest = self.log.iter().rposition(sent)?;
                matches!(self.log[latest], Heard::Adding).then_some(&self.log[latest..])
            }

            fn goes_on_with_another_mark(since: &[Heard]) -> bool {
                since.iter().any(|heard| {
                    matches!(
                        heard,
                        Heard::Comment | Heard::Pick(_) | Heard::Region(_) | Heard::EndOfTheMark
                    )
                })
            }

            fn can_add(&self, has_a_comment: bool) -> bool {
                let is_free = self
                    .since_the_open_add()
                    .is_none_or(Self::goes_on_with_another_mark);
                has_a_comment && self.mark().is_some() && is_free
            }

            fn end_the_add(&mut self, is_refused: bool, comment: &str) -> String {
                let since = self.since_the_open_add().unwrap();
                let writes_the_next =
                    |heard: &Heard| matches!(heard, Heard::Comment | Heard::EndOfTheMark);
                let keeps_the_comment = is_refused || since.iter().any(writes_the_next);
                let ends_the_mark = !is_refused && !Self::goes_on_with_another_mark(since);
                self.log.push(Heard::Added);
                if ends_the_mark {
                    self.log.push(Heard::EndOfTheMark);
                }
                let left = if keeps_the_comment { comment } else { "" };
                left.to_owned()
            }

            fn open_questions(&self, of_this_connection: usize) -> Vec<Asked> {
                self.log[of_this_connection..]
                    .iter()
                    .filter_map(|heard| match heard {
                        Heard::Asked(asked) if self.is_open(asked.number) => Some(*asked),
                        _ => None,
                    })
                    .collect()
            }
        }

        fn css_on(page: Rect, at: Point) -> Option<(f64, f64)> {
            let (x, y) = (at.x - page.x, at.y - page.y);
            let is_inside = (0.0..=page.width).contains(&x) && (0.0..=page.height).contains(&y);
            is_inside.then(|| clamped_on(page, at))
        }

        fn clamped_on(page: Rect, at: Point) -> (f64, f64) {
            let share =
                |along: f32, length: f32| (f64::from(along) / f64::from(length)).clamp(0.0, 1.0);
            (
                share(at.x - page.x, page.width) * CSS.0,
                share(at.y - page.y, page.height) * CSS.1,
            )
        }

        fn region_on(page: Rect, from: Point, to: Point) -> CssRect {
            region_with_a_line_on_the_picture(CSS, clamped_on(page, from), clamped_on(page, to))
        }

        struct Stage {
            bench: Bench,
            model: Model,
            asks: WidgetId,
            asks_nothing: WidgetId,
            selector: WidgetId,
            connected_since: usize,
            added: usize,
        }

        impl Stage {
            fn new(text: TextStore) -> Self {
                let mut bench = Bench::live_with(text);
                bench.insert_the_other_pane();
                let selector = TextField::new("CSS セレクター", 200.0);
                let selector = bench.tree.insert(bench.tree.root(), selector);
                let asks = bench.insert_button("調べる");
                let asks_nothing = bench.insert_button("ペインを選ぶ");
                bench.state.mode = Mode::Annotate;
                bench.name_picture(1);
                bench.receive(Some(1));
                bench.freezes = 1;
                let model = Model::new(1, bench.page());
                Self {
                    bench,
                    model,
                    asks,
                    asks_nothing,
                    selector,
                    connected_since: 0,
                    added: 0,
                }
            }

            fn page(&self) -> Rect {
                self.model.page(self.model.log.len())
            }

            fn look_where_the_page_is(&mut self) {
                let cover = self.bench.covered();
                if self.model.cover() != cover {
                    self.model.log.push(Heard::Covered(cover));
                }
                if self.model.shown_pane() == Pane::Page {
                    self.model.place(self.bench.page());
                }
            }

            fn point_to(&mut self, at: Point) {
                self.model.log.push(match self.model.shown_pane() {
                    Pane::Page => Heard::PointerOnTheArea(at),
                    Pane::Side => Heard::PointerElsewhere(at),
                });
            }

            fn switch(&mut self, pane: Pane) -> Vec<Action> {
                if self.model.shown_pane() == pane {
                    return Vec::new();
                }
                self.model.log.push(Heard::Switched(pane));
                self.bench.switch_by_keys(pane)
            }

            fn click_on(&mut self, target: WidgetId) -> Vec<Action> {
                let rect = self.bench.tree.window_rect(target).unwrap();
                let centre = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
                self.model.log.push(Heard::ClickElsewhere(centre));
                self.bench.click(centre)
            }

            fn check(&self, dragged: Option<CssRect>, story: &Story) {
                let marks = &self.bench.preview.marks;
                let expected = match dragged {
                    Some(rect) => (None, Some(rect)),
                    None => self.model.outline(),
                };
                assert_eq!(rounded(marks.hover), rounded(expected.0), "{story}");
                assert_eq!(rounded(marks.drag), rounded(expected.1), "{story}");
                if !marks.annotations.is_empty() && expected != (None, None) {
                    assert!(self.bench.has_its_outline_in_front(), "{story}");
                }
            }

            fn check_what_was_added(&self, actions: Vec<Action>, before: &Marks, story: &Story) {
                for (frame, mark, _) in adds(actions) {
                    let shown = (before.hover, before.drag);
                    let is_outlined = match (&mark, shown) {
                        (MarkRequest::Region(sent), (None, Some(drawn))) => *sent == drawn,
                        (MarkRequest::Element(Target::Point { x, y }), (Some(drawn), None)) => {
                            element_under((*x, *y)) == drawn
                        }
                        (MarkRequest::Element(Target::Point { x, y }), (None, None)) => {
                            self.model.answer_about((*x, *y)).is_none()
                        }
                        _ => false,
                    };
                    assert!(is_outlined, "{mark:?} {shown:?} {story}");
                    let expected = match self.model.mark().unwrap() {
                        Mark::Element((x, y)) => MarkRequest::Element(Target::Point { x, y }),
                        Mark::Region(_) => MarkRequest::Region(before.drag.unwrap()),
                    };
                    assert_eq!((frame, mark), (self.model.picture(), expected), "{story}");
                }
            }

            fn freeze_again(&mut self) -> Vec<Action> {
                self.bench.freezes += 1;
                let id = self.bench.freezes;
                self.bench.view().frozen = Some(frozen(id));
                self.model.log.push(Heard::AnotherIsFrozen);
                self.bench.wake()
            }

            fn show_the_picture(&mut self) -> Vec<Action> {
                let id = self.bench.freezes;
                self.bench.receive(Some(id));
                self.model.log.push(Heard::APictureIsShown(id));
                self.bench.wake()
            }

            fn settle(&mut self, asked: Asked, is_refused: bool) -> Vec<Action> {
                let rect = asked.of_the_preview.map_or(BOX, element_under);
                let rect = Some(rect).filter(|_| !is_refused);
                self.model.log.push(Heard::Settled(asked.number, rect));
                let state = &mut self.bench.state;
                if state.inspected == super::Asked::Open(asked.number) {
                    state.inspected = match rect {
                        Some(_) => super::Asked::Done(asked.number),
                        None => super::Asked::Refused(asked.number),
                    };
                    state.element = rect.map(element).or(state.element.take());
                }
                self.bench.wake()
            }

            fn lose_the_connection(&mut self, story: &Story) -> Vec<Action> {
                let state = &mut self.bench.state;
                (state.view, state.lost) = (None, Some("切れました".into()));
                state.mode = Mode::Browse;
                state.inspected = super::Asked::Never;
                state.added = super::Asked::Never;
                self.model.log.push(Heard::Added);
                assert_eq!(self.bench.wake(), [], "{story}");
                assert_eq!(self.bench.preview.marks, Marks::default(), "{story}");
                let state = &mut self.bench.state;
                (state.view, state.lost) = (Some(view()), None);
                (state.element, state.selected) = (None, None);
                state.feedback = Feedback::default();
                assert_eq!(self.bench.wake(), [], "{story}");
                self.bench.state.mode = Mode::Annotate;
                self.connected_since = self.model.log.len();
                let mut actions = self.freeze_again();
                actions.extend(self.show_the_picture());
                actions
            }

            fn drag(&mut self, drag: Drag, story: &Story) -> Vec<Action> {
                let page = self.bench.page();
                let (from, to) = drag.on(page);
                let mut actions = self.bench.press(from);
                actions.extend(self.bench.move_to(to));
                actions.extend(self.bench.wait(0.02));
                if !self.model.is_the_newest_picture() {
                    self.check(None, story);
                    actions.extend(self.bench.release(to));
                    return actions;
                }
                let region = region_on(page, from, to);
                self.check(Some(region), story);
                self.bench
                    .tree
                    .set_focus(Some(self.bench.preview.editor.comment));
                let added = adds(self.bench.return_key());
                assert_eq!(added, [], "{story}");
                actions.extend(self.bench.release(to));
                self.model.log.push(Heard::Region(region));
                self.point_to(to);
                self.model.log.push(Heard::Wait);
                actions.extend(self.bench.wait(0.1));
                actions
            }

            fn hold(
                &mut self,
                button: PointerButton,
                at: Point,
                window: Size,
                story: &Story,
            ) -> Vec<Action> {
                self.model.log.push(Heard::Held(true));
                let mut while_held = self.bench.move_to(at);
                while_held.extend(self.bench.hold(button, at));
                self.check(None, story);
                while_held.extend(self.bench.wait(0.1));
                self.bench.resize_to(window);
                while_held.extend(self.bench.wait(0.1));
                self.check(None, story);
                assert_eq!(questions(&while_held), [], "{story}");
                self.model.log.push(Heard::Held(false));
                self.bench.let_go(button, at)
            }

            fn take(&mut self, step: Step, story: &Story) {
                let before = self.bench.preview.marks.clone();
                let comment = self.bench.preview.editor.comment;
                let is_writing = !self.bench.tree.is_hidden(self.bench.preview.editor.row);
                let shows_the_page = self.model.shown_pane() == Pane::Page;
                let mut expected = Vec::new();
                let actions = match step {
                    Step::Pick(spot) if shows_the_page => {
                        let at = spot.on(self.page());
                        if self.model.is_the_newest_picture() {
                            let css = css_on(self.page(), at).unwrap();
                            self.model.log.push(Heard::Pick(css));
                            self.point_to(at);
                            expected = self.model.look_at(css);
                        }
                        self.bench.click(at)
                    }
                    Step::Rest(spot) => {
                        let at = spot.on(self.page());
                        self.point_to(at);
                        expected = self.model.rest();
                        self.model.log.push(Heard::Wait);
                        self.bench.rest(at)
                    }
                    Step::Drag(drag) if shows_the_page => self.drag(drag, story),
                    Step::Type if is_writing => {
                        self.bench.tree.set_focus(Some(comment));
                        self.model.log.push(Heard::Comment);
                        expected = self.model.look_again();
                        self.bench.write(COMMENT)
                    }
                    Step::Add if is_writing => {
                        let can_add = self.model.can_add(!self.bench.comment().is_empty());
                        self.bench.tree.set_focus(Some(comment));
                        let actions = self.bench.return_key();
                        let added = adds(actions.clone()).len();
                        assert_eq!(added, usize::from(can_add), "{story}");
                        self.added += added;
                        self.check_what_was_added(actions, &before, story);
                        if can_add {
                            self.model.log.push(Heard::Adding);
                        }
                        Vec::new()
                    }
                    Step::EndTheAdd { is_refused } if self.model.since_the_open_add().is_some() => {
                        let left = self.model.end_the_add(is_refused, self.bench.comment());
                        let end = if is_refused {
                            super::Asked::Refused
                        } else {
                            super::Asked::Done
                        };
                        self.bench.end_the_add(self.bench.last_add, end);
                        assert_eq!(self.bench.comment(), left, "{story}");
                        if !is_refused {
                            let id = self.model.log.len() as u64;
                            let mark = marked_element(ICON);
                            self.bench.state.selected = Some(id);
                            self.bench.list(id, self.model.picture(), mark, COMMENT);
                        }
                        self.bench.wake()
                    }
                    Step::GiveUp(way) if is_writing => {
                        self.model.log.push(Heard::EndOfTheMark);
                        let cancel = self.bench.preview.editor.cancel;
                        match way {
                            By::Button => self.click_on(cancel),
                            By::Key => self.bench.key(Key::Escape, Modifiers::on_apple()),
                            By::AssistiveTechnology => self.bench.click_by_technology(cancel),
                        }
                    }
                    Step::Settle {
                        is_newest,
                        is_refused,
                    } => {
                        let open = self.model.open_questions(self.connected_since);
                        let asked = if is_newest { open.last() } else { open.first() };
                        match asked.copied() {
                            Some(asked) => {
                                let actions = self.settle(asked, is_refused);
                                expected = self.model.look_again();
                                actions
                            }
                            None => Vec::new(),
                        }
                    }
                    Step::LetAnotherPanelAsk(way) => {
                        let mut actions = match way {
                            By::Button => self.click_on(self.asks),
                            By::Key => {
                                self.bench.tree.set_focus(Some(self.selector));
                                let mut actions = self.bench.write("#buy");
                                actions.extend(self.bench.return_key());
                                actions
                            }
                            By::AssistiveTechnology => self.bench.click_by_technology(self.asks),
                        };
                        self.bench.another_panel_asks();
                        self.model.ask(None);
                        actions.extend(self.bench.wake());
                        actions
                    }
                    Step::PressAButtonThatAsksNothing => self.click_on(self.asks_nothing),
                    Step::PointAtTheComment if is_writing => self.click_on(comment),
                    Step::FocusByAssistiveTechnology => {
                        let target = if is_writing { comment } else { self.selector };
                        self.bench.focus_by_technology(target)
                    }
                    Step::FreezeAgain => self.freeze_again(),
                    Step::ShowThePictureOfTheFreeze => {
                        let mut actions = Vec::new();
                        if self.model.is_the_newest_picture() {
                            actions = self.freeze_again();
                        }
                        actions.extend(self.show_the_picture());
                        actions
                    }
                    Step::LoseTheConnection => self.lose_the_connection(story),
                    Step::ResizeTo(window) => {
                        self.bench.resize_to(window);
                        Vec::new()
                    }
                    Step::HoldAButtonThatMarksNothing(button, spot, window) if shows_the_page => {
                        let at = spot.on(self.page());
                        let mut actions = self.hold(button, at, window, story);
                        self.point_to(at);
                        self.look_where_the_page_is();
                        expected = self.model.rest();
                        self.model.log.push(Heard::Wait);
                        actions.extend(self.bench.wait(0.1));
                        actions
                    }
                    Step::CoverAPart => {
                        self.bench.uncover();
                        self.bench.cover_a_part_of(self.page());
                        Vec::new()
                    }
                    Step::Uncover => {
                        self.bench.uncover();
                        Vec::new()
                    }
                    Step::SwitchToTheOtherPane => self.switch(Pane::Side),
                    Step::SwitchBack => self.switch(Pane::Page),
                    Step::Wait => {
                        if self
                            .model
                            .something_else_may_be_hovered_since_the_last_wait()
                        {
                            expected = self.model.rest();
                        }
                        self.model.log.push(Heard::Wait);
                        self.bench.wait(0.1)
                    }
                    Step::Pick(_)
                    | Step::Drag(_)
                    | Step::Type
                    | Step::Add
                    | Step::EndTheAdd { .. }
                    | Step::GiveUp(_)
                    | Step::HoldAButtonThatMarksNothing(..)
                    | Step::PointAtTheComment => Vec::new(),
                };
                self.look_where_the_page_is();
                assert_eq!(questions(&actions), expected, "{story}");
                assert_eq!(self.bench.last_question, self.model.last_number, "{story}");
                self.check(None, story);
            }
        }

        fn rounded(rect: Option<CssRect>) -> Option<[f64; 4]> {
            rect.map(|rect| {
                [rect.x, rect.y, rect.width, rect.height]
                    .map(|side| (side * 100.0).round() / 100.0 + 0.0)
            })
        }

        #[test]
        fn one_element_or_region_is_outlined_after_any_random_sequence_and_added_as_it_is() {
            let mut text = TextStore::new(Default::default());
            let mut added = 0;
            for seed in (0..SEEDS).chain(SEEDS_OF_A_CLICK_BESIDE_A_NEW_PICTURE) {
                let mut dice = Dice::new(seed);
                let mut stage = Stage::new(text);
                let mut story = Story {
                    seed,
                    steps: Vec::new(),
                };
                for _ in 0..STEPS_OF_A_SEED {
                    let awaits_a_picture = !stage.model.is_the_newest_picture();
                    let step = if awaits_a_picture && dice.below(4) == 0 {
                        Step::ShowThePictureOfTheFreeze
                    } else {
                        Step::thrown(&mut dice, stage.model.shown_pane())
                    };
                    story.steps.push(step);
                    stage.take(step, &story);
                }
                added += stage.added;
                text = stage.bench.text;
            }
            assert!(added > SEEDS as usize, "{added}");
        }
    }
}
