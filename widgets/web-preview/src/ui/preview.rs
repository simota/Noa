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
use web_preview::model::{Annotation, CssRect, ElementInfo, FrameMeta, Load, Mark, Phase, Target};
use web_preview::wire::{
    Button as MouseButton, HistoryStep, InputEvent, MarkRequest, Mods, Request,
};

use super::geometry::PageMap;
use super::panel::{Action, Mode, Panel, UiState};
use super::surface::Surface;
use super::toolbar::{full_width_field, is_live, reopen};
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
    Wheeled {
        pos: Point,
        delta: Point,
        mods: Mods,
    },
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

#[derive(Default)]
struct PageArea {
    annotating: bool,
    live: bool,
    uploaded: Option<(ImageId, Rect)>,
    moved: Option<(Point, Mods)>,
    wheeled: Option<(Point, Point, Mods)>,
    hover_is_due: bool,
    pressed_at: Point,
}

impl PageArea {
    fn serve(&mut self, annotating: bool, live: bool) {
        if (self.annotating, self.live) != (annotating, live) {
            self.annotating = annotating;
            self.live = live;
            self.moved = None;
            self.wheeled = None;
        }
    }

    fn flush(&mut self, cx: &mut EventCx) {
        if let Some((pos, mods)) = self.moved.take() {
            cx.emit(PageInput::Moved { pos, mods });
        }
        if let Some((pos, delta, mods)) = self.wheeled.take() {
            cx.emit(PageInput::Wheeled { pos, delta, mods });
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
            Event::PointerMove { .. } if !self.annotating && !self.live => cx.set_handled(),
            Event::PointerMove { pos } => {
                self.moved = Some((*pos, mods(cx.modifiers())));
                cx.request_animation_frame();
                if self.annotating && !self.hover_is_due {
                    self.hover_is_due = true;
                    cx.request_timer(HOVER_INTERVAL);
                }
                cx.set_handled();
            }
            Event::PointerDown { pos, button } => {
                self.flush(cx);
                self.pressed_at = cx.local(*pos);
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
                cx.emit(PageInput::Released {
                    pos: *pos,
                    button: mouse_button(*button),
                    mods: mods(cx.modifiers()),
                });
                cx.set_handled();
            }
            Event::CaptureLost => {
                self.flush(cx);
                cx.emit(PageInput::CaptureLost);
            }
            Event::HoverChanged(false) => {
                self.flush(cx);
                cx.emit(PageInput::Left);
            }
            Event::Wheel { .. } if !self.live => cx.set_handled(),
            Event::Wheel { pos, delta } => {
                let before = self.wheeled.map_or(Point::default(), |(_, sum, _)| sum);
                let sum = Point::new(before.x + delta.x, before.y + delta.y);
                self.wheeled = Some((*pos, sum, mods(cx.modifiers())));
                cx.request_animation_frame();
                cx.set_handled();
            }
            Event::AnimationFrame { .. } => self.flush(cx),
            Event::Timer { .. } => {
                self.hover_is_due = false;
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
        let Point { x, y } = self.pressed_at;
        (!self.annotating).then(|| Rect::new(x, y, 1.0, CARET_HEIGHT))
    }

    fn accessibility_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::WebView)
    }
}

struct Picture {
    meta: FrameMeta,
    size: (u32, u32),
    natural: (f64, f64),
    image: Option<Rgba>,
    shown: Option<Marks>,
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
    decoder: Option<Decoder>,
    decoding: Option<u64>,
    trouble: Option<String>,
    picture: Option<Picture>,
    map: Option<PageMap>,
    marks: Marks,
    held: Vec<(MouseButton, u32)>,
    last_css: (f64, f64),
    composition: String,
    pointer: Option<(f64, f64)>,
    asked: Option<(f64, f64)>,
    outdated_element: Option<ElementInfo>,
    marking: Option<Marking>,
    draft: Option<Draft>,
    submitted: Option<Submitted>,
    sent_earlier: Vec<SentMark>,
    newest_listed: u64,
}

fn input(event: InputEvent) -> Action {
    Action::Request(Request::Input { event })
}

fn has_browser(state: &UiState) -> bool {
    state
        .view
        .as_ref()
        .is_some_and(|view| view.phase == Phase::Ready)
}

fn say(tree: &mut UiTree, label: WidgetId, text: &str) {
    tree.update::<Label, _>(label, |label, cx| label.set_text(cx, text));
}

impl Preview {
    pub fn picture(&self) -> Option<Rgba> {
        let picture = self.picture.as_ref()?;
        let image = picture.image.as_ref()?;
        let marked = self.marks.drawn_on(image, picture.meta.css_width);
        Some(marked.unwrap_or_else(|| image.clone()))
    }

    pub fn show_uploaded(&mut self, tree: &mut UiTree, picture: ImageId) {
        let (Some(map), Some(origin)) = (self.map, tree.window_origin(self.area)) else {
            return;
        };
        let page = map.rect().translate(-origin.x, -origin.y);
        tree.update::<PageArea, _>(self.area, |area, cx| {
            area.uploaded = Some((picture, page));
            cx.request_paint();
        });
    }

    fn frozen_frame(&self) -> Option<u64> {
        self.picture.as_ref()?.meta.frozen
    }

    fn leave_picture(&mut self) {
        self.pointer = None;
        self.asked = None;
        self.marking = None;
        self.draft = None;
    }

    fn drop_picture(&mut self) {
        self.leave_picture();
        self.picture = None;
        self.map = None;
        self.held.clear();
    }

    fn drop_undecoded(&mut self, state: &UiState) -> Option<Action> {
        let seq = self.decoding.take()?;
        self.decoder = Some(Decoder::start(state.wake.clone()));
        Some(Action::FrameTaken(seq))
    }

    fn adopt(&mut self, meta: FrameMeta, image: Rgba) {
        if self.picture.is_none() || self.frozen_frame() != meta.frozen {
            self.leave_picture();
        }
        let size = (image.width, image.height);
        self.picture = Some(Picture {
            meta,
            size,
            natural: (size.0.into(), size.1.into()),
            image: Some(image),
            shown: None,
        });
    }

    fn receive(&mut self, decoded: Result<(FrameMeta, Rgba)>) {
        match decoded {
            Ok((meta, image)) => {
                self.trouble = None;
                self.adopt(meta, image);
            }
            Err(error) => self.trouble = Some(error.message),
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

    fn takes_input(&self, state: &UiState) -> bool {
        is_live(state)
            && self
                .picture
                .as_ref()
                .is_some_and(|picture| picture.meta.frozen.is_none())
    }

    fn page_is_the_picture(&self, state: &UiState) -> bool {
        let frozen = state.view.as_ref().and_then(|view| view.frozen.as_ref());
        frozen.map(|frozen| frozen.id) == self.frozen_frame()
    }

    fn element_under(&self, state: &UiState, point: (f64, f64)) -> Option<CssRect> {
        self.asked?;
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
        let Some(frame) = self.frozen_frame() else {
            self.marks = Marks::default();
            return;
        };
        let picked = match &self.draft {
            Some(Draft {
                mark: MarkRequest::Element(Target::Point { x, y }),
                ..
            }) if self.asked == Some((*x, *y)) => self.element_under(state, (*x, *y)),
            _ => None,
        };
        if let (Some(draft), Some(rect)) = (&mut self.draft, picked) {
            draft.outline = Some(rect);
        }
        let annotating = state.mode == Mode::Annotate;
        let hovered = self
            .pointer
            .filter(|_| annotating && self.marking.is_none())
            .and_then(|point| self.element_under(state, point));
        let draft = self.draft.as_ref().filter(|_| annotating);
        let dragged = self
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
        let Some(picture) = &mut self.picture else {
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
        let picture = self.picture.as_ref()?;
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
            PageInput::Composed(text) => {
                self.composition.clone_from(text);
                Vec::new()
            }
            PageInput::FocusMoved => Vec::new(),
            PageInput::FocusLeaves => {
                tree.focus_next(false);
                Vec::new()
            }
            _ if state.mode == Mode::Annotate => {
                self.held.clear();
                self.mark(page_input, tree, state)
            }
            _ if self.takes_input(state) => self.forward(page_input),
            _ => {
                self.held.clear();
                Vec::new()
            }
        }
    }

    fn forward(&mut self, page_input: &PageInput) -> Vec<Action> {
        let Some(map) = self.map else {
            return self.release_all(Mods::default());
        };
        match page_input {
            PageInput::Pressed {
                pos,
                button,
                count,
                mods,
            } => {
                let Some((x, y)) = map.to_css(*pos) else {
                    return Vec::new();
                };
                self.last_css = (x, y);
                self.held.push((*button, *count));
                vec![input(InputEvent::Press {
                    x,
                    y,
                    button: *button,
                    count: *count,
                    mods: *mods,
                })]
            }
            PageInput::Moved { pos, mods } => {
                let held = self.held.last().map(|(button, _)| *button);
                let at = match held {
                    Some(_) => Some(map.to_css_clamped(*pos)),
                    None => map.to_css(*pos),
                };
                let Some((x, y)) = at else {
                    return Vec::new();
                };
                self.last_css = (x, y);
                vec![input(InputEvent::Move {
                    x,
                    y,
                    held,
                    mods: *mods,
                })]
            }
            PageInput::Released { pos, button, mods } => {
                let Some(at) = self.held.iter().position(|(held, _)| held == button) else {
                    return Vec::new();
                };
                self.last_css = map.to_css_clamped(*pos);
                let (button, count) = self.held.remove(at);
                vec![self.release(button, count, *mods)]
            }
            PageInput::CaptureLost => self.release_all(Mods::default()),
            PageInput::Wheeled { pos, delta, mods } => {
                let Some((x, y)) = map.to_css(*pos) else {
                    return Vec::new();
                };
                let scrolled = |delta: f32| -f64::from(delta) * map.css_per_point();
                vec![input(InputEvent::Wheel {
                    x,
                    y,
                    dx: scrolled(delta.x),
                    dy: scrolled(delta.y),
                    mods: *mods,
                })]
            }
            PageInput::Typed(event) => vec![input(event.clone())],
            PageInput::Rested
            | PageInput::Left
            | PageInput::Composed(_)
            | PageInput::FocusMoved
            | PageInput::FocusLeaves => Vec::new(),
        }
    }

    fn release(&self, button: MouseButton, count: u32, mods: Mods) -> Action {
        let (x, y) = self.last_css;
        input(InputEvent::Release {
            x,
            y,
            button,
            count,
            mods,
        })
    }

    fn release_all(&mut self, mods: Mods) -> Vec<Action> {
        std::mem::take(&mut self.held)
            .into_iter()
            .map(|(button, count)| self.release(button, count, mods))
            .collect()
    }

    fn mark(&mut self, page_input: &PageInput, tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        let (Some(map), Some(frame)) = (self.map, self.frozen_frame()) else {
            self.marking = None;
            return Vec::new();
        };
        match page_input {
            PageInput::Pressed {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                self.marking = map.to_css(*pos).map(|css| Marking {
                    frame,
                    from: *pos,
                    from_css: css,
                    to_css: css,
                    is_region: false,
                });
                Vec::new()
            }
            PageInput::Moved { pos, .. } => {
                self.pointer = map.to_css(*pos);
                self.drag_to(*pos, map);
                Vec::new()
            }
            PageInput::Released {
                pos,
                button: MouseButton::Left,
                ..
            } => {
                self.drag_to(*pos, map);
                match self.marking.take() {
                    Some(marking) => self.pick(marking, tree, state),
                    None => Vec::new(),
                }
            }
            PageInput::Rested => match self.pointer {
                Some(point)
                    if self.marking.is_none()
                        && self.asked != Some(point)
                        && !self.awaits_an_add() =>
                {
                    self.inspect(point, state)
                }
                _ => Vec::new(),
            },
            PageInput::Left => {
                self.pointer = None;
                Vec::new()
            }
            PageInput::CaptureLost => {
                self.marking = None;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn drag_to(&mut self, pos: Point, map: PageMap) {
        if let Some(marking) = &mut self.marking {
            let moved = (pos.x - marking.from.x).hypot(pos.y - marking.from.y);
            marking.is_region |= moved > DRAG_THRESHOLD;
            marking.to_css = map.to_css_clamped(pos);
        }
    }

    fn inspect(&mut self, (x, y): (f64, f64), state: &UiState) -> Vec<Action> {
        if state.demo || !self.page_is_the_picture(state) {
            return Vec::new();
        }
        if self.asked.is_none() {
            self.outdated_element.clone_from(&state.element);
        }
        self.asked = Some((x, y));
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
        let looks_up = !marking.is_region && self.asked != Some((x, y));
        self.draft = Some(Draft {
            frame: marking.frame,
            mark,
            outline: None,
        });
        self.allow_another_add();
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

    fn allow_another_add(&mut self) {
        if let Some(submitted) = &mut self.submitted {
            submitted.replaced = true;
        }
    }

    fn comment<'a>(&self, tree: &'a UiTree) -> &'a str {
        tree.get::<TextField>(self.editor.comment)
            .map_or("", |field| field.text().trim())
    }

    fn can_add(&self, tree: &UiTree) -> bool {
        let written = self.comment(tree).chars().count();
        self.draft.is_some() && (1..=MAX_COMMENT_CHARS).contains(&written) && !self.awaits_an_add()
    }

    fn add(&mut self, tree: &UiTree, state: &UiState) -> Vec<Action> {
        if !self.can_add(tree) {
            return Vec::new();
        }
        let Some(draft) = &self.draft else {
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

    fn clear_comment(&mut self, tree: &mut UiTree) {
        tree.update::<TextField, _>(self.editor.comment, |field, cx| field.set_text(cx, ""));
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
        let shown = self.frozen_frame();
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
        let Some(Submitted { sent, replaced, .. }) = self.submitted.take() else {
            return;
        };
        if !replaced {
            self.draft = None;
        }
        if self.comment(tree) == sent.comment {
            self.clear_comment(tree);
        }
    }

    fn picture_changed_under_the_comment(&self, state: &UiState) -> bool {
        let frozen = state.view.as_ref().and_then(|view| view.frozen.as_ref());
        self.draft
            .as_ref()
            .is_none_or(|draft| frozen.is_none_or(|frozen| frozen.id != draft.frame))
    }

    fn hint(&self, tree: &UiTree, state: &UiState) -> String {
        if !self.composition.is_empty() {
            return format!("変換中: {}", self.composition);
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
            } else if self.frozen_frame().is_some() {
                "再開したページの表示を待っています"
            } else if tree.focused() == Some(self.area) {
                "入力はページに届きます。⇧Esc で終えます"
            } else {
                ""
            }
            .into();
        }
        if self.frozen_frame().is_none() {
            return "ページの停止を待っています".into();
        }
        let written = self.comment(tree).chars().count();
        if self.draft.is_none() && written == 0 {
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

    fn sync_editor(&self, tree: &mut UiTree, state: &UiState) {
        let subject = match self.draft.as_ref().map(|draft| &draft.mark) {
            Some(MarkRequest::Element(_)) => "選んだ要素".into(),
            Some(MarkRequest::Region(rect)) => {
                format!("範囲 {:.0} × {:.0}", rect.width, rect.height)
            }
            None => "選び直し待ち".into(),
        };
        say(tree, self.editor.subject, &subject);
        let is_open = state.mode == Mode::Annotate
            && (self.draft.is_some() || !self.comment(tree).is_empty());
        tree.set_hidden(self.editor.row, !is_open);
        tree.set_enabled(self.editor.add, self.can_add(tree));
    }

    fn sync_card(&mut self, tree: &mut UiTree, state: &UiState) {
        let card = Card::of(state, self.picture.is_some());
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
            decoder: (!state.demo).then(|| Decoder::start(state.wake.clone())),
            decoding: None,
            trouble: None,
            picture: None,
            map: None,
            marks: Marks::default(),
            held: Vec::new(),
            last_css: (0.0, 0.0),
            composition: String::new(),
            pointer: None,
            asked: None,
            outdated_element: None,
            marking: None,
            draft: None,
            submitted: None,
            sent_earlier: Vec::new(),
            newest_listed: 0,
        }
    }

    fn sync(&mut self, tree: &mut UiTree, _text: &mut TextStore, state: &UiState) {
        if !has_browser(state) {
            self.drop_picture();
        }
        if let Some(picture) = &mut self.picture {
            picture.natural = Self::natural_size(picture, state);
        }
        self.finish_listed_adds(tree, state);
        self.sync_card(tree, state);
        self.sync_editor(tree, state);
        self.show(state);
        let hint = self.hint(tree, state);
        say(tree, self.hint, &hint);
        let annotating = state.mode == Mode::Annotate;
        let live = self.takes_input(state);
        tree.update::<PageArea, _>(self.area, |area, _| area.serve(annotating, live));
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
            if source == editor.comment {
                self.allow_another_add();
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
            self.draft = None;
            self.let_go_of_the_sent_mark();
            self.clear_comment(tree);
            return Vec::new();
        }
        match widgets.ways.iter().position(|way| *way == source) {
            Some(place) => self.take_way(place, tree, state).into_iter().collect(),
            None => Vec::new(),
        }
    }

    fn woken(&mut self, _tree: &mut UiTree, state: &UiState) -> Vec<Action> {
        if !has_browser(state) {
            return self.drop_undecoded(state).into_iter().collect();
        }
        let Some(decoded) = self.decoder.as_ref().and_then(Decoder::take) else {
            return Vec::new();
        };
        let taken = match &decoded {
            Ok((meta, _)) => Some(meta.seq),
            Err(_) => self.decoding,
        };
        if taken == self.decoding {
            self.decoding = None;
        }
        self.receive(decoded);
        self.show(state);
        taken.map(Action::FrameTaken).into_iter().collect()
    }

    fn frame(&mut self, meta: FrameMeta, bytes: Vec<u8>) {
        match &self.decoder {
            Some(decoder) => {
                self.decoding = Some(meta.seq);
                decoder.put(meta, bytes);
            }
            None => {
                let decoded = decode(meta.format, &bytes).map(|image| (meta, image));
                self.receive(decoded);
            }
        }
    }

    fn placed(&mut self, tree: &UiTree) {
        self.map = self.page_map(tree);
        let page = self.map.map(|map| map.rect()).filter(|page| {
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
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use noa_gpui_core::{OverlayOptions, Placement};
    use web_preview::frame::encode_png;
    use web_preview::model::{
        ElementInfo, Feedback, FrozenFrame, ImageFormat, Mark, SessionView, Viewport,
    };

    use super::*;

    const WINDOW: Size = Size::new(900.0, 700.0);
    const PRIMARY: PointerButton = PointerButton::Primary;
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
    }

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
                wake,
            };
            let preview = Preview::build(&mut tree, root, &state);
            let mut bench = Self {
                tree,
                text: TextStore::new(Default::default()),
                preview,
                state,
                now: 0.0,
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
            self.preview.map.unwrap().rect()
        }

        fn at(&self, css_x: f32, css_y: f32) -> Point {
            let page = self.page();
            Point::new(
                page.x + css_x * page.width / CSS.0 as f32,
                page.y + css_y * page.height / CSS.1 as f32,
            )
        }

        fn press(&mut self, pos: Point) -> Vec<Action> {
            self.send(Event::PointerDown {
                pos,
                button: PRIMARY,
            })
        }

        fn release(&mut self, pos: Point) -> Vec<Action> {
            self.send(Event::PointerUp {
                pos,
                button: PRIMARY,
            })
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
        bench.view().load = Load::Failed {
            reason: "net::ERR".into(),
        };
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
            assert_eq!(bench.preview.picture.as_ref().unwrap().meta.seq, 7);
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
        assert!(bench.preview.picture.is_none());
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
        assert_eq!(bench.preview.picture.as_ref().unwrap().meta.seq, 8);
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
            bench.preview.draft.as_ref().unwrap().mark,
            MarkRequest::Element(_)
        ));
    }

    #[test]
    fn nothing_is_marked_on_a_live_picture_or_outside_the_page() {
        let mut bench = Bench::browsing();
        bench.state.mode = Mode::Annotate;
        bench.settle();
        assert_eq!(bench.click(bench.at(10.0, 10.0)), []);
        assert!(bench.preview.draft.is_none());
        assert!(bench.guidance().contains("待っています"));
        let mut bench = Bench::annotating(1);
        let page = bench.page();
        bench.click(Point::new(page.x - 20.0, page.y + 10.0));
        assert!(bench.preview.draft.is_none());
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
        assert!(bench.preview.draft.is_none());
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
        assert!(bench.preview.draft.is_some());
    }

    #[test]
    fn an_earlier_mark_that_is_listed_leaves_the_next_one_with_the_same_comment() {
        let mut bench = Bench::annotating(1);
        bench.add_region("余白");
        bench.add_element(500.0, 200.0);
        bench.list(1, 1, Mark::Region(BOX), "余白");
        assert_eq!(bench.comment(), "余白");
        assert!(bench.preview.draft.is_some());
        assert!(!bench.tree.is_hidden(bench.preview.editor.row));

        bench.name_picture(2);
        bench.receive(Some(2));
        assert_eq!(bench.comment(), "余白");
        assert_eq!(bench.guidance(), PICTURE_CHANGED);
        bench.add_element(500.0, 200.0);
        bench.list(2, 2, marked_element(PAGE), "余白");
        assert_eq!(bench.comment(), "");
        assert!(bench.preview.draft.is_none());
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
        assert!(bench.preview.draft.is_none());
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
            assert!(bench.preview.draft.is_none());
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
        assert!(bench.preview.draft.is_some());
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
        assert!(bench.preview.draft.is_some());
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
        assert!(bench.preview.draft.is_none());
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
        assert!(bench.preview.draft.is_none());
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
        bench.view().load = Load::Failed {
            reason: "net::ERR_CONNECTION_REFUSED".into(),
        };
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
        assert!(bench.tree.is_hidden(bench.preview.card_widgets.panel));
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
        assert!(bench.preview.picture.is_none());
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
