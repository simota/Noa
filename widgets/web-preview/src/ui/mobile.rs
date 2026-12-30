use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, FlexWrap, Rect as LayoutRect, Size as LayoutSize, auto, length,
    percent,
};
use noa_gpui_core::widgets::{
    Alert, AlertResponse, AlertStyle, Button, ButtonClicked, Container, ControlSize, Label,
    LogLine, LogView, PopUpButton, ScrollView, SegmentMode, SegmentStyle, SegmentedControl,
    SelectionChanged, Separator, SplitPane, SplitView, TextArea, TextChanged, TextField,
    TextSubmitted, Tone, Truncation,
};
use noa_gpui_core::{
    Appearance, Event, Key as WindowKey, Message, Role, Shortcut, Style, Theme, UiTree, WidgetId,
};
use noa_gpui_platform::Screen;
use noa_gpui_scene::{ImageId, Rect, Size};
use noa_gpui_text::TextStore;
use web_preview::error::{Error, ErrorCode, Result};
use web_preview::feedback::send::{AgentPane, Courier, CourierEvent};
use web_preview::frame::Rgba;
use web_preview::limits::{MAX_ANNOTATIONS, MAX_COMMENT_CHARS};
use web_preview::mobile::live::{Desk, Done, Errand, Input, Viewer, ViewerNews, Wake};
use web_preview::mobile::phone::element_at;
use web_preview::mobile::prompt::{self, Note, Place};
use web_preview::mobile::{
    Button as Press, Device, Element, Found, Key, LogEntry, LogQuery, Platform, Power, Touch, shots,
};
use web_preview::model::{CssRect, Level};

use super::Demo;
use super::feedback::{actions, group, outcome, set_label};
use super::geometry::PageMap;
use super::surface::Surface;
use crate::appearance::{self, space};
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::header::{self, Header};
use crate::chrome::look::{Look, tone_ink};
use crate::chrome::status::{Presence, StatusBar, show_status, status_bar};
use crate::chrome::tag::Tag;
use crate::chrome::text::Text;

mod area;
mod canned;
mod card;

use area::{AreaNews, RING_GAP, ScreenArea};
use card::{Card, CardWidgets, Way};

pub(crate) const TITLE: &str = "Mobile Preview";
const CONTROL: &str = "mobile-preview-control";
const SCREEN_MIN: f32 = 240.0;
const SIDE_WIDTH: f32 = 380.0;
const SIDE_MIN: f32 = 280.0;
const ROOMY: f32 = 760.0;
const SHORT: f32 = 560.0;
const PLACE_MIN: f32 = 110.0;
const MOST_PANE_NAME_CHARS: usize = 20;
const MARGIN: f32 = 12.0;
const HEADER_FIT_PASSES: usize = 4;
const TAG_HEIGHT: f32 = 24.0;
const HINT_MIN: f32 = 220.0;
const NO_PANES: &str = "この Noa にエージェントのペインがありません。コピーは使えます";
const HOW_TO_MARK: &str = "「注釈を付ける」で画面を止め、直したい場所を選んでコメントを書きます。書いた注釈は、まとめてエージェントに渡せます";
const HOW_TO_PICK: &str = "矢印キーと Return でも選べます";
const KEEPS_ITS_STILL: &str =
    "注釈を付けた画面を残しています。別の画面に付けるときは、先に送信するか消してください";
const LOGS_OF: Duration = Duration::from_secs(60);
const MOST_LINES: usize = 2_000;
const NEXT_LOOK: Duration = Duration::from_secs(2);
const LEAST_DRAG: f64 = 6.0;
const NOTES_PAGE: usize = 0;
const LOG_PAGE: usize = 1;
const LEVELS: [(&str, Level); 3] = [
    ("すべて", Level::Debug),
    ("情報以上", Level::Info),
    ("エラー", Level::Error),
];
const FIRST_LEVEL: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Task {
    Boot,
    ShutDown,
}

/// What the open alert asks about.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Question {
    ShutDown(String),
    Switch(String),
}

const YES: usize = 1;

struct Shown {
    device: String,
    viewer: Viewer,
    size: Option<(f64, f64)>,
    trouble: Option<String>,
}

struct Still {
    image: Arc<Rgba>,
    size: (f64, f64),
    elements: Vec<Element>,
    trouble: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Use,
    Freezing,
    Annotate,
}

struct Live {
    desk: Desk,
    courier: Courier,
    wake: Wake,
    identity: PathBuf,
}

struct Widgets {
    header: Header,
    device_slot: WidgetId,
    devices: WidgetId,
    power: WidgetId,
    home: WidgetId,
    back: WidgetId,
    lock: WidgetId,
    annotate: WidgetId,
    reload: WidgetId,
    split: WidgetId,
    card: CardWidgets,
    below: WidgetId,
    stopped: WidgetId,
    hint: WidgetId,
    pointed: WidgetId,
    under: WidgetId,
    area: WidgetId,
    pages: WidgetId,
    notes_page: WidgetId,
    composer: WidgetId,
    logs_page: WidgetId,
    target: WidgetId,
    comment: WidgetId,
    length: WidgetId,
    add: WidgetId,
    give_up: WidgetId,
    noted: WidgetId,
    count: WidgetId,
    kept: WidgetId,
    list: WidgetId,
    undo_row: WidgetId,
    removed: WidgetId,
    undo: WidgetId,
    handing: WidgetId,
    handing_title: WidgetId,
    pane_row: WidgetId,
    send_row: WidgetId,
    outcome: WidgetId,
    pane_slot: WidgetId,
    panes: WidgetId,
    pane_state: WidgetId,
    reload_panes: WidgetId,
    send: WidgetId,
    copy: WidgetId,
    clear: WidgetId,
    app: WidgetId,
    level: WidgetId,
    reload_logs: WidgetId,
    logs_state: WidgetId,
    logs: WidgetId,
    status: StatusBar,
}

pub(crate) struct MobilePreview {
    tree: UiTree,
    ids: Widgets,
    live: Option<Live>,
    found: Option<Found>,
    chosen: Option<String>,
    tasks: Vec<(String, Task)>,
    shown: Option<Shown>,
    size: (f64, f64),
    picture: Option<Arc<Rgba>>,
    surface: Surface,
    mode: Mode,
    still: Option<Still>,
    hover: Option<usize>,
    drag: Option<((f64, f64), CssRect)>,
    picked: Option<Place>,
    notes: Vec<Note>,
    editing: Option<u64>,
    removed: Vec<(usize, Note)>,
    edits: Vec<WidgetId>,
    deletes: Vec<WidgetId>,
    panes: Vec<AgentPane>,
    no_panes: Option<String>,
    sending: Option<(String, Vec<Note>)>,
    outcome: Option<Look>,
    question: Option<(WidgetId, Question)>,
    boot_failure: Option<(String, String)>,
    offered: Vec<String>,
    told_count: usize,
    touched_at: Option<(f64, f64)>,
    of: Option<String>,
    has_a_window: bool,
    is_drawn: bool,
    page: usize,
    is_roomy: bool,
    is_short: bool,
    asked_logs_of: Option<String>,
    last_asked_logs: u64,
    last_asked_devices: u64,
    last_listed: u64,
    last_note: u64,
    notice: String,
}

fn whole() -> LayoutSize<noa_gpui_core::style::Dimension> {
    LayoutSize {
        width: percent(1.0),
        height: percent(1.0),
    }
}

fn column(padding: f32) -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize::length(0.0),
        gap: LayoutSize::length(space(8.0)),
        padding: LayoutRect::length(padding),
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        ..Default::default()
    }
}

fn two_panes(is_roomy: bool) -> SplitView {
    let side = if is_roomy { SIDE_WIDTH } else { SIDE_MIN };
    SplitView::horizontal()
        .pane(SplitPane::flexible().min(SCREEN_MIN))
        .pane(SplitPane::fixed(side).min(SIDE_MIN))
}

fn pages(notes: usize, page: usize) -> SegmentedControl {
    let marked = super::with_a_count("注釈", notes);
    SegmentedControl::new([marked, "ログ".into()], SegmentMode::SelectOne)
        .style(SegmentStyle::Underline)
        .control_size(control_size(ControlSize::Small))
        .with_selected(&[page])
}

fn spread_row() -> Container {
    Container::new(Style {
        align_items: AlignItems::CENTER,
        gap: LayoutSize::length(space(8.0)),
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        flex_shrink: 0.0,
        ..Default::default()
    })
}

/// Gives its row's next line to what follows it when it would be narrower than `least`.
fn growing_from(least: f32) -> Container {
    Container::new(Style {
        flex_grow: 1.0,
        flex_basis: length(appearance::font(least)),
        min_size: LayoutSize::length(0.0),
        ..Default::default()
    })
}

/// Every label in it gets the whole width, whichever of them are shown.
fn growing_down() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize::length(0.0),
        ..Default::default()
    })
}

fn growing() -> Container {
    Container::new(Style {
        flex_grow: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize::length(0.0),
        ..Default::default()
    })
}

fn small(label: &str, emphasis: Emphasis) -> Button {
    button(label, emphasis).control_size(ControlSize::Small)
}

fn name_of(device: &Device) -> String {
    let running = match device.power {
        Power::On => "● ",
        Power::Starting | Power::Ending => "◌ ",
        Power::Off => "",
    };
    format!("{running}{}", full_name_of(device))
}

fn title_of(pane: &AgentPane) -> String {
    let (name, _) = web_preview::redact::clip(&pane.name, MOST_PANE_NAME_CHARS);
    format!("{name}（{}）", pane.kind)
}

fn full_name_of(device: &Device) -> String {
    let Device { id, name, os, .. } = device;
    match device.platform {
        Platform::Android if id != name => format!("{name}（{os}、{id}）"),
        _ => format!("{name}（{os}）"),
    }
}

impl Widgets {
    fn build(tree: &mut UiTree) -> Widgets {
        let root = tree.insert(
            None,
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                size: whole(),
                ..Default::default()
            })
            .background(Role::Background),
        );
        let header = header::header(tree, root, TITLE);
        let device_slot = tree.insert(Some(header.actions), Container::row());
        let devices = tree.insert(Some(device_slot), PopUpButton::new([""]));
        let mut add = |button: Button| tree.insert(Some(header.actions), button);
        let power = add(small("終了…", Emphasis::Normal));
        let reload = add(small("再取得", Emphasis::Normal).tooltip("デバイスの一覧を調べ直す"));
        let annotate = add(small("注釈を付ける", Emphasis::Primary));
        tree.set_accessible_label(power, "デバイスを終了…");
        tree.set_accessible_label(reload, "デバイスの一覧を再取得");

        let split = tree.insert(Some(root), two_panes(true));
        let left = tree.insert(
            Some(split),
            Container::new(Style {
                size: whole(),
                ..column(0.0)
            })
            .clip(true),
        );
        let area = tree.insert(Some(left), ScreenArea::default());
        tree.set_accessible_label(area, "デバイスの画面");
        let card = CardWidgets::build(tree, left);
        let below = tree.insert(
            Some(left),
            Container::new(Style {
                flex_wrap: FlexWrap::Wrap,
                align_items: AlignItems::CENTER,
                gap: LayoutSize {
                    width: length(space(12.0)),
                    height: length(space(6.0)),
                },
                padding: LayoutRect {
                    left: length(MARGIN),
                    right: length(MARGIN),
                    top: length(space(8.0)),
                    bottom: length(space(8.0)),
                },
                flex_shrink: 0.0,
                ..Default::default()
            }),
        );
        let keys = tree.insert(Some(below), Container::row().gap(space(8.0)));
        let mut add = |label| tree.insert(Some(keys), small(label, Emphasis::Normal));
        let (back, home, lock) = (add("戻る"), add("ホーム"), add("ロック"));
        let told = tree.insert(
            Some(below),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_basis: length(HINT_MIN),
                min_size: LayoutSize::length(0.0),
                gap: LayoutSize::length(space(2.0)),
                ..Default::default()
            }),
        );
        let as_tall_as_the_tag = LayoutSize {
            width: auto(),
            height: length(appearance::font(TAG_HEIGHT)),
        };
        let row = tree.insert(
            Some(told),
            Container::new(Style {
                align_items: AlignItems::CENTER,
                gap: LayoutSize::length(space(8.0)),
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                min_size: as_tall_as_the_tag,
                ..Default::default()
            }),
        );
        let stopped = tree.insert(Some(row), Tag::new("停止中").tone(Tone::Accent));
        let slot = tree.insert(Some(row), growing_down());
        let hint = tree.insert(Some(slot), Text::Note.label("").wrap(true));
        let pointed = tree.insert(
            Some(slot),
            Text::Note.label("").truncation(Truncation::Tail),
        );
        let under = tree.insert(
            Some(told),
            Text::Note.label("").truncation(Truncation::Tail),
        );

        let side = tree.insert(
            Some(split),
            Container::new(Style {
                size: whole(),
                ..column(MARGIN)
            })
            .clip(true),
        );
        let pages = tree.insert(Some(side), pages(0, NOTES_PAGE));
        let notes_page = tree.insert(Some(side), Container::new(column(0.0)));
        let scrolled = tree.insert(Some(notes_page), ScrollView::new(column(0.0)));
        let target = tree.insert(Some(scrolled), Text::Note.label("").wrap(true));
        let composer = tree.insert(Some(scrolled), group());
        let comment = tree.insert(
            Some(composer),
            TextArea::new("直してほしいこと").min_lines(3),
        );
        tree.set_accessible_label(comment, "選んだ場所へのコメント");
        let length_ = tree.insert(Some(composer), Text::Note.label("").wrap(true));
        let row = tree.insert(Some(composer), actions());
        let add_note = tree.insert(
            Some(row),
            small("注釈を追加", Emphasis::Primary)
                .shortcut(add_shortcut())
                .tooltip("⌘Return でも追加できます"),
        );
        let give_up = tree.insert(Some(row), small("やめる", Emphasis::Quiet));
        tree.set_accessible_label(give_up, "コメントを書くのをやめる");
        let noted = tree.insert(Some(scrolled), group());
        let row = tree.insert(Some(noted), spread_row());
        let slot = tree.insert(Some(row), growing());
        let count = tree.insert(Some(slot), Text::Heading.label(""));
        let clear = tree.insert(Some(row), small("すべて消す", Emphasis::Quiet));
        let kept = tree.insert(Some(noted), Text::Note.label(KEEPS_ITS_STILL).wrap(true));
        let list = tree.insert(Some(noted), Container::column().gap(space(12.0)));
        let undo_row = tree.insert(Some(notes_page), spread_row());
        let slot = tree.insert(Some(undo_row), growing());
        let removed = tree.insert(Some(slot), Text::Note.label("").wrap(true));
        let undo = tree.insert(Some(undo_row), small("元に戻す", Emphasis::Normal));
        tree.set_accessible_label(undo, "消した注釈を元に戻す");

        let handing = tree.insert(Some(notes_page), group());
        tree.insert(Some(handing), Separator::horizontal());
        let row = tree.insert(Some(handing), actions());
        let handing_title = tree.insert(Some(row), growing_from(PLACE_MIN));
        tree.insert(
            Some(handing_title),
            Text::Heading.label("エージェントに渡す"),
        );
        let reload_panes = tree.insert(Some(row), small("送信先を再取得", Emphasis::Quiet));
        let pane_row = tree.insert(Some(handing), actions());
        let pane_slot = tree.insert(Some(pane_row), Container::row());
        let panes = tree.insert(Some(pane_slot), PopUpButton::new([""]));
        let pane_state = tree.insert(Some(handing), Text::Note.label("").wrap(true));
        let send_row = tree.insert(Some(handing), actions());
        let send = tree.insert(Some(send_row), small("送信", Emphasis::Primary));
        let copy = tree.insert(Some(send_row), small("コピー", Emphasis::Normal));
        tree.set_accessible_label(copy, "プロンプトをコピー");
        let outcome = tree.insert(
            Some(handing),
            Text::Note.label("").wrap(true).selectable(true),
        );

        let logs_page = tree.insert(Some(side), Container::new(column(0.0)));
        let app = tree.insert(
            Some(logs_page),
            TextField::new("アプリの ID で絞り込む（Return）", SIDE_MIN - 2.0 * MARGIN),
        );
        tree.set_accessible_label(app, "ログを絞り込むアプリの ID");
        let row = tree.insert(Some(logs_page), actions());
        let level = tree.insert(
            Some(row),
            PopUpButton::new(LEVELS.map(|(name, _)| name))
                .control_size(control_size(ControlSize::Small))
                .selected_index(FIRST_LEVEL),
        );
        tree.set_accessible_label(level, "ログのレベル");
        let reload_logs = tree.insert(Some(row), small("直近 60 秒を取得", Emphasis::Normal));
        let logs_state = tree.insert(Some(logs_page), Text::Note.label("").wrap(true));
        let logs = tree.insert(
            Some(logs_page),
            LogView::new().max_lines(MOST_LINES).fill_height(),
        );
        tree.set_accessible_label(logs, "デバイスのログ");
        let (status, _) = status_bar(tree, root, (0.0, 460.0));
        Widgets {
            header,
            device_slot,
            devices,
            power,
            home,
            back,
            lock,
            annotate,
            reload,
            split,
            card,
            below,
            stopped,
            hint,
            pointed,
            under,
            area,
            pages,
            notes_page,
            composer,
            logs_page,
            target,
            comment,
            length: length_,
            add: add_note,
            give_up,
            noted,
            count,
            kept,
            list,
            undo_row,
            removed,
            undo,
            handing,
            handing_title,
            pane_row,
            send_row,
            outcome,
            pane_slot,
            panes,
            pane_state,
            reload_panes,
            send,
            copy,
            clear,
            app,
            level,
            reload_logs,
            logs_state,
            logs,
            status,
        }
    }
}

fn set_button(tree: &mut UiTree, id: WidgetId, text: &str) {
    tree.update::<Button, _>(id, |button, cx| button.set_label(cx, text));
}

fn between((x0, y0): (f64, f64), (x1, y1): (f64, f64)) -> CssRect {
    CssRect {
        x: x0.min(x1),
        y: y0.min(y1),
        width: (x1 - x0).abs(),
        height: (y1 - y0).abs(),
    }
}

impl MobilePreview {
    pub(crate) fn live(identity: PathBuf, wake: Wake) -> MobilePreview {
        let live = Live {
            desk: Desk::new(wake.clone()),
            courier: Courier::start(wake.clone()),
            wake,
            identity,
        };
        live.courier.list(&live.identity);
        let mut screen = Self::new(Some(live));
        screen.ask_for_the_devices();
        screen
    }

    pub(crate) fn demo(demo: Demo, text: &mut TextStore) -> MobilePreview {
        let mut screen = Self::new(None);
        screen.listed(canned::found(demo), text);
        match demo {
            Demo::Missing => {}
            Demo::Failed => {
                let of = canned::found(demo).devices.remove(0).instance();
                screen.boot_failure = Some((of, canned::BOOT_FAILURE.into()));
            }
            _ => {
                screen.size = canned::SIZE;
                screen.picture = Some(Arc::new(canned::picture()));
            }
        }
        if demo == Demo::Feedback {
            screen.still = Some(canned::still());
            screen.mode = Mode::Annotate;
            screen.notes = vec![canned::note()];
            screen.list_the_notes(text);
        }
        screen.sync();
        screen
    }

    fn new(live: Option<Live>) -> MobilePreview {
        let mut tree = UiTree::new();
        crate::appearance::install(&mut tree, Theme::for_appearance(Appearance::Dark));
        let ids = Widgets::build(&mut tree);
        if let Some(live) = &live {
            header::set_context(&mut tree, &ids.header, &live.identity.to_string_lossy());
        }
        let has_a_window = live.is_some();
        let mut screen = MobilePreview {
            tree,
            ids,
            live,
            found: None,
            chosen: None,
            tasks: Vec::new(),
            shown: None,
            size: (0.0, 0.0),
            picture: None,
            surface: Surface::new(),
            mode: Mode::Use,
            still: None,
            hover: None,
            drag: None,
            picked: None,
            notes: Vec::new(),
            editing: None,
            removed: Vec::new(),
            edits: Vec::new(),
            deletes: Vec::new(),
            panes: Vec::new(),
            no_panes: None,
            sending: None,
            outcome: None,
            question: None,
            boot_failure: None,
            offered: Vec::new(),
            told_count: 0,
            touched_at: None,
            of: None,
            has_a_window,
            is_drawn: false,
            page: 0,
            is_roomy: true,
            is_short: false,
            asked_logs_of: None,
            last_asked_logs: 0,
            last_asked_devices: 0,
            last_listed: 0,
            last_note: 0,
            notice: String::new(),
        };
        screen.sync();
        screen
    }

    pub(crate) fn in_a_window(mut self) -> MobilePreview {
        self.has_a_window = true;
        self
    }

    fn device(&self) -> Option<&Device> {
        let chosen = self.chosen.as_ref()?;
        let mut devices = self.found.as_ref()?.devices.iter();
        devices.find(|device| device.id == *chosen)
    }

    fn task(&self) -> Option<Task> {
        let device = self.device()?;
        let mut tasks = self.tasks.iter();
        let of_it = tasks.find(|(instance, _)| device.is_still(instance));
        of_it.map(|(_, task)| *task)
    }

    fn is_connected(&self) -> bool {
        let shown = self.shown.as_ref();
        shown.is_some_and(|shown| shown.size.is_some() && shown.trouble.is_none())
    }

    fn say(&mut self, notice: impl Into<String>) {
        self.notice = notice.into();
    }

    fn listed(&mut self, found: Found, text: &mut TextStore) {
        if !found.unlisted.is_empty() && self.trouble().is_none() {
            self.say(format!(
                "調べられなかったデバイスがあります: {}",
                found.missing.join(" / ")
            ));
        }
        let mut found = found.after(self.found.as_ref());
        found.devices.sort_by_key(|device| {
            (
                device.power != Power::On,
                std::cmp::Reverse(device.os.clone()),
            )
        });
        let was = self.device().map(Device::instance);
        let is_the_same = |device: &Device| Some(device.instance()) == was;
        let is_called_the_same = |device: &Device| Some(&device.id) == self.chosen.as_ref();
        let devices = &found.devices;
        let at = devices
            .iter()
            .position(is_the_same)
            .or_else(|| devices.iter().position(is_called_the_same))
            .or((!devices.is_empty()).then_some(0));
        self.chosen = at.map(|at| devices[at].id.clone());
        let names: Vec<String> = found.devices.iter().map(name_of).collect();
        self.offer_the_devices(names, at.unwrap_or_default(), text);
        self.found = Some(found);
        self.follow_the_choice(text);
    }

    fn offer_the_devices(&mut self, names: Vec<String>, at: usize, text: &mut TextStore) {
        if self.offered != names {
            let had_the_focus = self.tree.focused() == Some(self.ids.devices);
            self.tree.remove(self.ids.devices, text);
            let popup = PopUpButton::new(names.clone())
                .control_size(control_size(ControlSize::Small))
                .selected_index(at);
            self.ids.devices = self.tree.insert(Some(self.ids.device_slot), popup);
            self.tree.set_accessible_label(self.ids.devices, "デバイス");
            if had_the_focus {
                self.tree.set_focus(Some(self.ids.devices));
            }
            self.offered = names;
        }
        self.tree
            .update::<PopUpButton, _>(self.ids.devices, |popup, cx| popup.set_selected(cx, at));
    }

    fn follow_the_choice(&mut self, text: &mut TextStore) {
        let device = self.device().filter(|device| device.power == Power::On);
        let device = device.filter(|_| self.task() != Some(Task::Boot)).cloned();
        if self.asked_logs_of.is_some() && !self.has_the_logs_of_the_choice() {
            self.forget_the_logs();
        }
        let wanted = device.as_ref().map(Device::instance);
        let is_shown = |shown: &Shown| Some(&shown.device) == wanted.as_ref();
        if self.shown.as_ref().is_some_and(is_shown) {
            return;
        }
        if let (Some(shown), Some(at)) = (self.shown.take(), self.touched_at.take()) {
            shown.viewer.input(Input::Touch(Touch::Up, at));
        }
        if self.mode == Mode::Freezing {
            self.mode = Mode::Use;
        }
        if self.of != wanted {
            self.of = wanted;
            self.picture = None;
            self.still = None;
            self.mode = Mode::Use;
            self.drop_the_notes(text);
        }
        if let (Some(device), Some(live)) = (device, &self.live) {
            self.shown = Some(Shown {
                device: device.instance(),
                viewer: Viewer::start(device, live.wake.clone()),
                size: None,
                trouble: None,
            });
        }
    }

    fn run(&mut self, task: Task) {
        self.boot_failure = None;
        let (Some(device), Some(live)) = (self.device().cloned(), &self.live) else {
            return;
        };
        live.desk.run(match task {
            Task::Boot => Errand::Boot(device),
            Task::ShutDown => Errand::ShutDown(device),
        });
        self.begun(task);
    }

    fn begun(&mut self, task: Task) {
        if let Some(device) = self.device() {
            self.tasks.push((device.instance(), task));
        }
    }

    fn finished(&mut self, instance: &str, task: Task, result: Result<()>) {
        self.tasks
            .retain(|(of, running)| (of.as_str(), *running) != (instance, task));
        if let Err(error) = result {
            match task {
                Task::Boot => self.boot_failure = Some((instance.into(), error.message)),
                Task::ShutDown => {
                    self.say(format!("終了できませんでした: {}", error.message));
                }
            }
        }
        self.ask_for_the_devices();
    }

    fn ask_for_the_devices(&mut self) {
        self.look_for_devices_after(Duration::ZERO);
    }

    fn look_for_devices_after(&mut self, pause: Duration) {
        let asked = self.expect_the_devices();
        if let Some(live) = &self.live {
            live.desk.run(Errand::List(asked, pause));
        }
    }

    fn is_on_its_way(&self) -> bool {
        let power = self.device().map(|device| device.power);
        self.task().is_none() && matches!(power, Some(Power::Starting | Power::Ending))
    }

    fn expect_the_devices(&mut self) -> u64 {
        self.last_asked_devices += 1;
        self.last_asked_devices
    }

    fn devices_came(&mut self, asked: u64, found: Found, text: &mut TextStore) {
        if asked >= self.last_listed {
            self.last_listed = asked;
            self.listed(found, text);
            if asked == self.last_asked_devices && self.is_on_its_way() {
                self.look_for_devices_after(NEXT_LOOK);
            }
        }
    }

    fn take_what_came(&mut self, text: &mut TextStore) {
        let done = self.live.as_ref().map(|live| live.desk.poll());
        for done in done.into_iter().flatten() {
            match done {
                Done::Listed(asked, found) => self.devices_came(asked, found, text),
                Done::Booted(of, result) => self.finished(&of, Task::Boot, result),
                Done::ShutDown(of, result) => self.finished(&of, Task::ShutDown, result),
                Done::Logs(asked, logs) => self.logs_came(asked, logs),
            }
        }
        let posted = self.live.as_ref().map(|live| live.courier.poll());
        for event in posted.into_iter().flatten() {
            self.on_courier(event, text);
        }
        self.look_at_the_viewer();
    }

    fn look_at_the_viewer(&mut self) {
        let Some(shown) = &mut self.shown else { return };
        let mut is_lost = false;
        let news = shown.viewer.poll();
        let picture = shown.viewer.take_picture();
        for news in news {
            match news {
                ViewerNews::Connected { size } => {
                    shown.size = Some(size);
                    self.size = size;
                }
                ViewerNews::Refused(error) => {
                    self.notice = format!("操作が届きませんでした: {}", error.message);
                }
                ViewerNews::Lost(error) => {
                    shown.trouble = Some(error.message);
                    if self.mode == Mode::Freezing {
                        self.mode = Mode::Use;
                    }
                    is_lost = true;
                }
                ViewerNews::Frozen(_) if self.mode != Mode::Freezing => {}
                ViewerNews::Frozen(Ok(frozen)) => {
                    let (elements, trouble) = match frozen.elements {
                        Ok(elements) => (elements, None),
                        Err(error) => (Vec::new(), Some(error.message)),
                    };
                    self.still = Some(Still {
                        image: frozen.image,
                        size: frozen.size,
                        elements,
                        trouble,
                    });
                    self.picked = None;
                    self.hover = None;
                    self.removed.clear();
                    self.mode = Mode::Annotate;
                }
                ViewerNews::Frozen(Err(error)) => {
                    self.mode = Mode::Use;
                    self.notice = format!("画面を止められませんでした: {}", error.message);
                }
            }
        }
        if is_lost {
            self.ask_for_the_devices();
        }
        if let Some(shot) = picture {
            self.picture = Some(shot.image);
            self.size = shot.size;
            if self.mode != Mode::Annotate {
                self.draw();
                return;
            }
        }
        if self.mode == Mode::Annotate {
            self.draw();
        }
    }

    fn on_courier(&mut self, event: CourierEvent, text: &mut TextStore) {
        match event {
            CourierEvent::Panes(Ok(panes)) => {
                let chosen = self.pane().map(|pane| pane.id);
                self.panes = panes;
                self.no_panes = None;
                let is_ready = |pane: &AgentPane| pane.here && pane.refusal.is_none();
                let mut offered = self.panes.iter();
                let at = offered
                    .position(|pane| Some(pane.id) == chosen)
                    .or_else(|| self.panes.iter().position(is_ready));
                let names = self.panes.iter().map(title_of);
                let popup = PopUpButton::new(names)
                    .control_size(control_size(ControlSize::Small))
                    .selected_index(at.unwrap_or_default());
                self.tree.remove(self.ids.panes, text);
                self.ids.panes = self.tree.insert(Some(self.ids.pane_slot), popup);
                self.tree
                    .set_accessible_label(self.ids.panes, "送信先のペイン");
            }
            CourierEvent::Panes(Err(error)) => {
                self.panes.clear();
                self.no_panes = Some(error.message);
            }
            CourierEvent::Sent { result, .. } => {
                let (title, sent) = self.sending.take().unwrap_or_default();
                self.outcome = Some(match &result {
                    Ok(()) => Look::new(
                        Tone::Success,
                        format!("{title}に {} 件を送信しました", sent.len()),
                    ),
                    Err(_) => outcome(&title, &result),
                });
                if result.is_ok() {
                    self.take_off(&sent, text);
                }
            }
        }
    }

    fn take_off(&mut self, sent: &[Note], text: &mut TextStore) {
        let before = self.notes.len();
        self.notes.retain(|note| !sent.contains(note));
        self.removed.clear();
        if self.notes.len() == before {
            return;
        }
        let is_writing = self.picked.is_some() || !self.comment().is_empty();
        if self.notes.is_empty() && !is_writing {
            self.leave_the_still();
        }
        self.list_the_notes(text);
        self.draw();
    }

    fn pane(&self) -> Option<&AgentPane> {
        let popup = self.tree.get::<PopUpButton>(self.ids.panes)?;
        self.panes.get(popup.selected())
    }

    fn ask_for_logs(&mut self) {
        if !self.is_connected() {
            return;
        }
        let (Some(device), Some(live)) = (self.device().cloned(), &self.live) else {
            return;
        };
        let app = self.tree.get::<TextField>(self.ids.app);
        let app = app.map(|field| field.text().trim().to_owned());
        let level = self.tree.get::<PopUpButton>(self.ids.level);
        let query = LogQuery {
            last: LOGS_OF,
            min_level: LEVELS[level.map_or(FIRST_LEVEL, PopUpButton::selected)].1,
            app: app.filter(|app| !app.is_empty()),
        };
        live.desk
            .run(Errand::Logs(self.last_asked_logs + 1, device, query));
        self.expect_logs();
        set_label(&mut self.tree, self.ids.logs_state, "取得しています…");
    }

    fn has_the_logs_of_the_choice(&self) -> bool {
        let both = self.device().zip(self.asked_logs_of.as_ref());
        both.is_some_and(|(device, asked)| device.is_still(asked))
    }

    fn expect_logs(&mut self) -> u64 {
        self.asked_logs_of = self.device().map(Device::instance);
        self.last_asked_logs += 1;
        self.last_asked_logs
    }

    fn logs_came(&mut self, asked: u64, logs: Result<Vec<LogEntry>>) {
        if self.asked_logs_of.is_some() && self.last_asked_logs == asked {
            self.show_logs(logs);
        }
    }

    fn forget_the_logs(&mut self) {
        self.asked_logs_of = None;
        set_label(&mut self.tree, self.ids.logs_state, "");
        self.tree
            .update::<LogView, _>(self.ids.logs, |view, cx| view.clear(cx));
    }

    fn show_logs(&mut self, logs: Result<Vec<LogEntry>>) {
        let (told, entries) = match logs {
            Ok(entries) if entries.is_empty() => {
                ("直近 60 秒に、条件に合うログはありません".into(), entries)
            }
            Ok(entries) if entries.len() > MOST_LINES => {
                let told = format!("{} 件のうち新しい {MOST_LINES} 件", entries.len());
                (told, entries)
            }
            Ok(entries) => (format!("{} 件", entries.len()), entries),
            Err(error) => (error.message, Vec::new()),
        };
        set_label(&mut self.tree, self.ids.logs_state, told);
        let ink = |tone| tone_ink(self.tree.theme(), tone);
        let (danger, caution) = (ink(Tone::Critical), ink(Tone::Warning));
        let newest = entries.len().saturating_sub(MOST_LINES);
        let lines = entries[newest..].iter().map(|entry| {
            let at = entry.at.rsplit(' ').next().unwrap_or_default();
            let level = match entry.level {
                Level::Error => "[エラー] ",
                Level::Warning => "[警告] ",
                Level::Debug | Level::Info => "",
            };
            let line = format!("{at} {level}{}: {}", entry.process, entry.text);
            let line = LogLine::new(line.replace('\n', " ⏎ "));
            match entry.level {
                Level::Error => line.color(danger),
                Level::Debug => line.color(Role::Muted),
                Level::Warning => line.color(caution),
                Level::Info => line,
            }
        });
        let lines: Vec<LogLine> = lines.collect();
        self.tree
            .update::<LogView, _>(self.ids.logs, |view, cx| view.set_lines(cx, lines));
    }

    fn drop_the_notes(&mut self, text: &mut TextStore) {
        self.notes.clear();
        self.removed.clear();
        self.outcome = None;
        self.unpick();
        self.list_the_notes(text);
    }

    fn unpick(&mut self) {
        self.picked = None;
        self.editing = None;
        self.drag = None;
        self.hover = None;
        self.tree
            .update::<TextArea, _>(self.ids.comment, |area, cx| area.set_text(cx, ""));
    }

    fn list_the_notes(&mut self, text: &mut TextStore) {
        for row in self.tree.children(self.ids.list).to_vec() {
            self.tree.remove(row, text);
        }
        self.edits.clear();
        self.deletes.clear();
        for (note, number) in self.notes.iter().zip(1..) {
            let tree = &mut self.tree;
            let row = tree.insert(Some(self.ids.list), Container::column().gap(space(2.0)));
            let title = format!("{number}. {}", note.comment);
            tree.insert(Some(row), Text::Body.label(title).wrap(true));
            let line = tree.insert(Some(row), actions());
            let slot = tree.insert(Some(line), growing_from(PLACE_MIN));
            let place = note.place.summary();
            tree.insert(Some(slot), Text::Note.label(place).wrap(true));
            let both = tree.insert(Some(line), Container::row().gap(space(8.0)));
            let mut add = |label, what: &str| {
                let button = tree.insert(Some(both), small(label, Emphasis::Quiet));
                tree.set_accessible_label(button, format!("注釈 {number} を{what}"));
                button
            };
            self.edits.push(add("編集", "編集"));
            self.deletes.push(add("削除", "削除"));
        }
    }

    fn remove_notes(&mut self, which: std::ops::Range<usize>, text: &mut TextStore) {
        let from = which.start;
        // What had no room to come back waits on: this removal makes the room.
        if self.notes.len() + self.removed.len() <= MAX_ANNOTATIONS {
            self.removed.clear();
        }
        self.removed.extend((from..).zip(self.notes.drain(which)));
        let is_gone = |id| self.removed.iter().any(|(_, note)| note.id == id);
        if self.editing.is_some_and(is_gone) {
            self.unpick();
        }
        self.outcome = None;
        self.list_the_notes(text);
        self.draw();
        if self.removed.is_empty() {
            return;
        }
        self.sync();
        self.tree.set_focus(Some(self.ids.undo));
    }

    fn put_back(&mut self, text: &mut TextStore) {
        let room = MAX_ANNOTATIONS.saturating_sub(self.notes.len());
        let fits = room.min(self.removed.len());
        for (at, note) in self.removed.drain(..fits) {
            self.notes.insert(at.min(self.notes.len()), note);
        }
        self.list_the_notes(text);
        self.draw();
        self.sync();
        self.tree.set_focus(self.edits.first().copied());
    }

    fn edit(&mut self, at: usize) {
        let Some(note) = self.notes.get(at).cloned() else {
            return;
        };
        self.unpick();
        self.outcome = None;
        self.editing = Some(note.id);
        self.picked = Some(note.place);
        self.mode = Mode::Annotate;
        self.tree
            .update::<TextArea, _>(self.ids.comment, |area, cx| area.set_text(cx, note.comment));
        self.write_the_comment();
        self.draw();
    }

    fn write_the_comment(&mut self) {
        self.show_page(NOTES_PAGE);
        self.sync();
        self.tree.set_focus(Some(self.ids.comment));
    }

    fn is_writing(&self) -> bool {
        self.picked.is_some() && !self.comment().is_empty()
    }

    fn begin_to_annotate(&mut self) {
        self.show_page(NOTES_PAGE);
        self.ask_for_the_panes();
        if self.still.is_some() && !self.notes.is_empty() {
            self.mode = Mode::Annotate;
            self.draw();
            return;
        }
        if let Some(shown) = &self.shown {
            if let Some(at) = self.touched_at.take() {
                shown.viewer.input(Input::Touch(Touch::Up, at));
            }
            shown.viewer.freeze();
            self.mode = Mode::Freezing;
        } else if self.live.is_none() {
            self.still = Some(canned::still());
            self.mode = Mode::Annotate;
            self.draw();
        }
    }

    fn ask_for_the_panes(&self) {
        if let Some(live) = &self.live {
            live.courier.list(&live.identity);
        }
    }

    fn leave_the_still(&mut self) {
        self.mode = Mode::Use;
        self.hover = None;
        self.drag = None;
        self.draw();
    }

    fn comment(&self) -> String {
        let area = self.tree.get::<TextArea>(self.ids.comment);
        area.map(|area| area.text().trim().to_owned())
            .unwrap_or_default()
    }

    fn can_add(&self) -> bool {
        let comment = self.comment();
        self.mode != Mode::Freezing
            && self.picked.is_some()
            && !comment.is_empty()
            && comment.chars().count() <= MAX_COMMENT_CHARS
            && (self.edited().is_some() || self.notes.len() < MAX_ANNOTATIONS)
    }

    fn edited(&self) -> Option<usize> {
        let id = self.editing?;
        self.notes.iter().position(|note| note.id == id)
    }

    /// A text area takes every Return for a line break, ⌘Return too, before the button
    /// that has it as its shortcut is asked.
    fn adds_from_the_comment(&self, event: &Event) -> bool {
        let Event::KeyDown { key, modifiers } = event else {
            return false;
        };
        let area = self.tree.get::<TextArea>(self.ids.comment);
        add_shortcut().matches(*key, *modifiers)
            && self.question.is_none()
            && self.tree.focused() == Some(self.ids.comment)
            && area.is_some_and(|area| area.composition().is_empty())
    }

    fn add_the_note(&mut self, text: &mut TextStore) {
        if !self.can_add() {
            return;
        }
        let comment = self.comment();
        let edited = self.edited();
        if let Some(place) = self.picked.take() {
            self.last_note += 1;
            let note = Note {
                id: self.last_note,
                place,
                comment,
            };
            match edited {
                Some(at) => self.notes[at] = note,
                None => self.notes.push(note),
            }
        }
        self.outcome = None;
        self.unpick();
        self.list_the_notes(text);
        self.draw();
        self.tree.set_focus(Some(self.ids.area));
    }

    fn prompt(&self) -> Result<String> {
        let nothing = || Error::new(ErrorCode::InvalidRequest, "注釈がありません");
        let (Some(still), Some(device)) = (&self.still, self.device()) else {
            return Err(nothing());
        };
        if self.notes.is_empty() {
            return Err(nothing());
        }
        let Some(live) = &self.live else {
            return Err(Error::new(
                ErrorCode::Conflict,
                super::SENT_NOTHING_IN_A_DEMO,
            ));
        };
        let marked = shots::annotated((*still.image).clone(), still.size.0, &self.notes);
        let picture = shots::keep(&live.identity, &marked)?;
        let control = std::env::current_exe()
            .map(|program| program.with_file_name(CONTROL))
            .unwrap_or_else(|_| CONTROL.into());
        let app = still.elements.first();
        prompt::compose(
            device,
            &control.to_string_lossy(),
            &picture,
            app,
            &self.notes,
        )
    }

    fn send(&mut self) {
        let Some(pane) = self.pane().cloned() else {
            return;
        };
        match (self.prompt(), &self.live) {
            (Ok(prompt), Some(live)) => {
                live.courier.send(&pane, prompt);
                self.sent_off();
            }
            (Err(error), _) => self.outcome = Some(Look::new(Tone::Critical, error.message)),
            (Ok(_), None) => {}
        }
    }

    fn sent_off(&mut self) {
        let title = self.pane().map(title_of).unwrap_or_default();
        self.sending = Some((title, self.notes.clone()));
        self.outcome = None;
    }

    fn on_area(&mut self, news: AreaNews) {
        let news = match (self.mode, self.touched_at, news) {
            (Mode::Use, None, AreaNews::Touch(Touch::Move | Touch::Up, _)) => return,
            (Mode::Use, _, news) => news,
            (_, Some(last), AreaNews::Touch(Touch::Up, _)) => AreaNews::Touch(Touch::Up, last),
            (Mode::Freezing, ..) => return,
            (Mode::Annotate, _, news) => return self.mark(news),
        };
        if let AreaNews::Touch(touch, at) = news {
            self.touched_at = Some(at).filter(|_| touch != Touch::Up);
        }
        let input = match news {
            AreaNews::Touch(touch, at) => Input::Touch(touch, at),
            AreaNews::Key(key) => Input::Key(key),
            AreaNews::Text(typed) => Input::Text(typed),
            AreaNews::Hover(_) => return,
        };
        if let (true, Some(shown)) = (self.is_connected(), &self.shown) {
            shown.viewer.input(input);
            self.notice.clear();
        }
    }

    fn mark(&mut self, news: AreaNews) {
        let Some(still) = &self.still else { return };
        let under = |at| {
            let element = element_at(&still.elements, at)?;
            still.elements.iter().position(|e| std::ptr::eq(e, element))
        };
        let count = still.elements.len();
        match news {
            AreaNews::Hover(at) => {
                let hover = at.and_then(under);
                if hover == self.hover {
                    return;
                }
                self.hover = hover;
            }
            AreaNews::Touch(Touch::Down, at) => self.drag = Some((at, between(at, at))),
            AreaNews::Touch(Touch::Move, at) => {
                if let Some((from, rect)) = &mut self.drag {
                    *rect = between(*from, at);
                }
            }
            AreaNews::Touch(Touch::Up, at) => {
                let Some((from, _)) = self.drag.take() else {
                    return;
                };
                let rect = between(from, at);
                let is_a_drag = rect.width >= LEAST_DRAG && rect.height >= LEAST_DRAG;
                let picked = match is_a_drag {
                    true => Some(Place::Region(rect)),
                    false => under(at).map(|at| Place::Element(still.elements[at].clone())),
                };
                match picked {
                    Some(place) => self.pick(place),
                    None => self.say("ここに要素がありません。ドラッグで範囲を囲めます"),
                }
            }
            AreaNews::Key(Key::Escape) => self.leave_the_still(),
            AreaNews::Key(Key::Enter) => {
                let pointed = self.hover.and_then(|at| still.elements.get(at));
                if let Some(element) = pointed.cloned() {
                    self.pick(Place::Element(element));
                }
            }
            AreaNews::Key(Key::Right | Key::Down) if count > 0 => {
                self.hover = Some(self.hover.map_or(0, |at| (at + 1) % count));
            }
            AreaNews::Key(Key::Left | Key::Up) if count > 0 => {
                self.hover = Some(self.hover.map_or(count - 1, |at| (at + count - 1) % count));
            }
            AreaNews::Key(_) | AreaNews::Text(_) => return,
        }
        self.draw();
    }

    fn pick(&mut self, place: Place) {
        self.picked = Some(place);
        self.hover = None;
        self.write_the_comment();
    }

    fn show_page(&mut self, page: usize) {
        self.page = page;
        self.tree
            .update::<SegmentedControl, _>(self.ids.pages, |pages, cx| {
                pages.set_selected(cx, &[page]);
            });
    }

    pub(crate) fn picture(&self) -> Option<Arc<Rgba>> {
        let still = self.still.as_ref().filter(|_| self.mode == Mode::Annotate);
        let Some(still) = still else {
            return self.picture.clone();
        };
        let mut marked = shots::annotated((*still.image).clone(), still.size.0, &self.notes);
        let picked = self.picked.as_ref().map(Place::rect);
        let drag = self.drag.as_ref().map(|(_, rect)| *rect);
        let pointed = self.hover.and_then(|at| still.elements.get(at));
        let overlay = web_preview::feedback::annotate::Overlay {
            annotations: &[],
            hover: pointed.map(|e| e.rect).filter(|_| drag.is_none()),
            drag: drag.or(picked),
        };
        web_preview::feedback::annotate::draw(&mut marked, still.size.0, &overlay);
        Some(Arc::new(marked))
    }

    fn draw(&mut self) {
        if !self.has_a_window {
            return;
        }
        self.is_drawn = true;
        if let Some(picture) = self.picture()
            && let Err(error) = self.surface.show(&picture)
        {
            self.say(error.message);
        }
    }

    pub(crate) fn show_uploaded(&mut self, picture: ImageId) {
        let map = self.map();
        let area = self.tree.window_rect(self.ids.area);
        self.tree
            .update::<ScreenArea, _>(self.ids.area, |area_, cx| {
                area_.uploaded = map.zip(area).map(|(map, area)| {
                    let page = map.rect();
                    let local =
                        Rect::new(page.x - area.x, page.y - area.y, page.width, page.height);
                    (picture, local)
                });
                cx.request_paint();
            });
    }

    fn map(&self) -> Option<PageMap> {
        if self.card().is_some() {
            return None;
        }
        let (width, height) = match self.mode {
            Mode::Annotate => self.still.as_ref()?.size,
            Mode::Use | Mode::Freezing => self.picture.as_ref().map(|_| self.size)?,
        };
        let area = self.tree.window_rect(self.ids.area)?;
        let (width_left, height_left) = (area.width - 2.0 * MARGIN, area.height - 2.0 * MARGIN);
        let stage = Rect::new(area.x + MARGIN, area.y + MARGIN, width_left, height_left);
        PageMap::fit(stage, width, height)
    }

    fn place_the_picture(&mut self) {
        let map = self.map();
        let page = map.map(|map| map.rect());
        let is_covered =
            page.is_some_and(|page| super::preview::is_something_in_front_of(page, &self.tree));
        self.surface.place(page.filter(|_| !is_covered));
        let area = self.tree.window_rect(self.ids.area);
        let around = page.zip(area).map(|(page, area)| {
            let ring = page.translate(-area.x, -area.y);
            Rect::new(
                ring.x - RING_GAP,
                ring.y - RING_GAP,
                ring.width + 2.0 * RING_GAP,
                ring.height + 2.0 * RING_GAP,
            )
        });
        self.tree
            .update::<ScreenArea, _>(self.ids.area, |area, cx| {
                if area.map != map {
                    area.map = map;
                    area.around_the_picture = around;
                    cx.request_paint();
                }
            });
    }

    fn trouble(&self) -> Option<&String> {
        self.shown.as_ref()?.trouble.as_ref()
    }

    fn why_it_did_not_boot(&self) -> Option<&str> {
        let (of, why) = self.boot_failure.as_ref()?;
        self.device()?.is_still(of).then_some(why)
    }

    fn card(&self) -> Option<Card> {
        if self.mode != Mode::Use {
            return None;
        }
        let Some(device) = self.device() else {
            let Some(found) = &self.found else {
                return Some(Card::waiting("デバイスを探しています", ""));
            };
            let mut causes = found.missing.clone();
            causes.push(
                "Xcode でシミュレーターを、または Android Studio でエミュレーターを用意してください"
                    .into(),
            );
            let causes = causes.join("\n");
            return Some(Card::stopped(
                "デバイスがありません",
                causes,
                Way::LookAgain,
            ));
        };
        let name = &device.name;
        let booting = format!("{name} を起動しています");
        let ending = format!("{name} を終了しています");
        let goes_on_by_itself = "準備ができると、ここに画面を表示します";
        match self.task() {
            Some(Task::Boot) => {
                let time = "1 分ほどかかることがあります。";
                return Some(Card::waiting(booting, format!("{time}{goes_on_by_itself}")));
            }
            Some(Task::ShutDown) => return Some(Card::waiting(ending, "")),
            None => {}
        }
        match (device.power, self.trouble()) {
            (Power::On, Some(why)) => Some(Card::stopped("接続が切れました", why, Way::Reconnect)),
            (Power::On, None) if self.picture.is_none() => {
                Some(Card::waiting(format!("{name} の画面に接続しています"), ""))
            }
            (Power::On, None) => None,
            (Power::Starting, _) => Some(Card::waiting(booting, goes_on_by_itself)),
            (Power::Ending, _) => Some(Card::waiting(ending, "")),
            (Power::Off, _) => Some(match self.why_it_did_not_boot() {
                Some(why) => Card::stopped(
                    format!("{name} を起動できませんでした"),
                    why,
                    Way::BootAgain,
                ),
                None => Card::stopped(
                    format!("{name} は起動していません"),
                    "起動すると、ここに画面を表示して操作できます",
                    Way::Boot,
                ),
            }),
        }
    }

    fn hint(&self) -> String {
        match (self.mode, &self.still) {
            (Mode::Freezing, _) => "画面と要素を読み取っています…".into(),
            (Mode::Annotate, Some(still)) => match &still.trouble {
                None => "要素をクリックか範囲をドラッグ".into(),
                Some(_) => "要素を読めませんでした。範囲をドラッグして囲んでください".into(),
            },
            _ => "クリックでタップ、ドラッグでスワイプ".into(),
        }
    }

    /// The line under the hint, which is always there: the screen above keeps its size.
    fn under_the_hint(&self) -> String {
        let still = match (self.mode, &self.still) {
            (Mode::Use, _) => return "キーボードの入力もデバイスに届きます".into(),
            (Mode::Freezing, _) | (_, None) => return "終わるまで操作は届きません".into(),
            (Mode::Annotate, Some(still)) => still,
        };
        let pointed = self.hover.and_then(|at| still.elements.get(at));
        match (pointed, &still.trouble) {
            (Some(element), _) => element.summary(),
            (None, Some(why)) => why.replace('\n', " "),
            (None, None) => HOW_TO_PICK.into(),
        }
    }

    fn presence(&self) -> Presence {
        if self.live.is_none() {
            return Presence::demo("サンプルデータ。デバイスには接続しません");
        }
        let name = self.device().map(full_name_of).unwrap_or_default();
        let power = self.device().map(|device| device.power);
        let word = match (self.task(), power) {
            (None, _) if self.trouble().is_some() => {
                return Presence::new("接続が切れました", Tone::Critical, name);
            }
            (None, Some(Power::On)) if self.is_connected() => {
                return Presence::new("接続済み", Tone::Success, name);
            }
            (Some(Task::Boot), _) | (None, Some(Power::Starting)) => "起動中…",
            (Some(Task::ShutDown), _) | (None, Some(Power::Ending)) => "終了中…",
            (None, Some(Power::On)) => "接続中…",
            (None, Some(Power::Off) | None) => return Presence::new("未接続", Tone::Neutral, ""),
        };
        Presence::new(word, Tone::Neutral, name)
    }

    fn told_of_the_pane(&self) -> String {
        match (self.pane(), &self.no_panes) {
            (Some(pane), _) => match &pane.refusal {
                Some(why) => format!("送信できません: {why}。「送信先を再取得」で調べ直します"),
                None if !pane.here => format!("別の場所で動いています: {}", pane.cwd),
                None => String::new(),
            },
            (None, Some(why)) => format!("送信先を調べられませんでした: {why}。コピーは使えます"),
            (None, None) => NO_PANES.into(),
        }
    }

    fn sync(&mut self) {
        let card = self.card();
        let presence = self.presence();
        let power = self.device().map(|device| device.power);
        let is_android = self
            .device()
            .is_some_and(|device| device.platform == Platform::Android);
        let is_on = power == Some(Power::On);
        let is_connected = self.is_connected() || (self.live.is_none() && is_on);
        let is_annotating = self.mode == Mode::Annotate;
        let (hint, under) = (self.hint(), self.under_the_hint());
        let can_turn_off = self.task().is_none();
        let is_short = self.is_short;
        let has_trouble = is_annotating && self.still.as_ref().is_some_and(|s| s.trouble.is_some());
        let ids = &self.ids;
        let tree = &mut self.tree;
        show_status(tree, &ids.status, Some(&presence), &self.notice);

        ids.card.show(tree, card.as_ref());
        tree.set_hidden(ids.area, card.is_some());
        tree.set_hidden(ids.below, card.is_some());
        set_label(tree, ids.hint, hint);
        tree.set_hidden(ids.stopped, !is_annotating);
        // A short window keeps the room for the screen: what is pointed at takes the
        // place of the hint, and only a failure is told on a line of its own.
        let is_pointing = is_annotating && self.hover.is_some();
        let is_told = !is_short || has_trouble;
        tree.set_hidden(ids.under, !is_told);
        tree.set_hidden(ids.hint, !is_told && is_pointing);
        tree.set_hidden(ids.pointed, is_told || !is_pointing);
        set_label(tree, ids.pointed, under.clone());
        set_label(tree, ids.under, under);

        tree.set_hidden(ids.device_slot, self.offered.is_empty());
        tree.set_hidden(ids.power, !is_on);
        tree.set_enabled(ids.power, can_turn_off);
        for button in [ids.home, ids.back, ids.lock] {
            tree.set_enabled(button, is_connected && self.mode == Mode::Use);
        }
        tree.set_hidden(ids.back, !is_android);
        let annotate = match self.mode {
            Mode::Annotate => "操作に戻る",
            Mode::Freezing => "停止しています…",
            Mode::Use if self.notes.is_empty() => "注釈を付ける",
            Mode::Use => "注釈に戻る",
        };
        set_button(tree, ids.annotate, annotate);
        let can_switch = is_connected || is_annotating || !self.notes.is_empty();
        tree.set_enabled(ids.annotate, can_switch);
        tree.update::<ScreenArea, _>(ids.area, |area, _| area.is_annotating = is_annotating);

        self.sync_the_pages();
        self.sync_the_notes();
        self.sync_the_handing();
        let logs = match is_connected {
            true => "直近 60 秒を取得",
            false => "接続すると取得できます",
        };
        set_button(&mut self.tree, self.ids.reload_logs, logs);
        self.tree.set_enabled(self.ids.reload_logs, is_connected);
    }

    fn sync_the_pages(&mut self) {
        let (count, page) = (self.notes.len(), self.page);
        if self.told_count != count {
            self.told_count = count;
            self.tree
                .update::<SegmentedControl, _>(self.ids.pages, |control, cx| {
                    *control = pages(count, page);
                    cx.request_layout();
                });
        }
        self.tree
            .set_hidden(self.ids.notes_page, page != NOTES_PAGE);
        self.tree.set_hidden(self.ids.logs_page, page != LOG_PAGE);
    }

    fn sync_the_notes(&mut self) {
        let count = self.comment().chars().count();
        let (can_add, is_writing) = (self.can_add(), self.is_writing());
        let edited = self.edited();
        let is_annotating = self.mode == Mode::Annotate;
        let has_notes = !self.notes.is_empty();
        let is_picked = self.picked.is_some();
        let target = match (&self.picked, edited) {
            (Some(place), Some(at)) => format!("注釈 {} を編集: {}", at + 1, place.summary()),
            (Some(place), None) => place.summary(),
            (None, _) if is_annotating && self.notes.len() >= MAX_ANNOTATIONS => {
                format!("注釈は {MAX_ANNOTATIONS} 件までです")
            }
            (None, _) if is_annotating && !has_notes => "画面で要素か範囲を選んでください".into(),
            (None, _) if has_notes || self.mode == Mode::Freezing => String::new(),
            (None, _) => HOW_TO_MARK.into(),
        };
        let length = if count > MAX_COMMENT_CHARS {
            let over = count - MAX_COMMENT_CHARS;
            format!("コメントが上限を {over} 文字超えています")
        } else if self.notes.len() >= MAX_ANNOTATIONS && edited.is_none() {
            format!("注釈は {MAX_ANNOTATIONS} 件までです")
        } else {
            String::new()
        };
        let is_full = self.notes.len() >= MAX_ANNOTATIONS;
        let removed = match &self.removed[..] {
            left if is_full => format!(
                "消した注釈が {} 件残っています。上限の {MAX_ANNOTATIONS} 件より減らすと戻せます",
                left.len()
            ),
            [(at, _)] => format!("注釈 {} を削除しました", at + 1),
            several => format!("注釈 {} 件を消しました", several.len()),
        };
        let ids = &self.ids;
        let tree = &mut self.tree;
        tree.set_hidden(ids.target, target.is_empty());
        set_label(tree, ids.target, target);
        let is_composing = is_picked || count > 0;
        tree.set_hidden(ids.composer, !is_composing);
        tree.set_enabled(ids.comment, is_picked);
        tree.set_enabled(ids.add, can_add);
        let add = match edited {
            Some(_) => "変更を保存",
            None => "注釈を追加",
        };
        set_button(tree, ids.add, add);
        tree.set_hidden(ids.give_up, !is_picked && count == 0);
        tree.set_hidden(ids.length, length.is_empty());
        set_label(tree, ids.length, length);

        tree.set_hidden(ids.noted, !has_notes);
        set_label(tree, ids.count, format!("注釈 {} 件", self.notes.len()));
        tree.set_hidden(ids.kept, self.mode != Mode::Use);
        for edit in &self.edits {
            tree.set_enabled(*edit, !is_writing && self.mode != Mode::Freezing);
        }
        tree.set_hidden(ids.undo_row, self.removed.is_empty());
        tree.set_enabled(ids.undo, !is_full);
        set_label(tree, ids.removed, removed);
    }

    fn sync_the_handing(&mut self) {
        let has_notes = !self.notes.is_empty();
        let pane_state = self.told_of_the_pane();
        let is_ready = self.pane().is_some_and(|pane| pane.refusal.is_none());
        let is_sending = self.sending.is_some();
        let send = match is_sending {
            true => "送信中…".into(),
            false => format!("{} 件を送信", self.notes.len()),
        };
        let ids = &self.ids;
        let tree = &mut self.tree;
        tree.set_hidden(ids.handing_title, self.is_short && has_notes);
        tree.set_hidden(ids.handing, !has_notes && self.outcome.is_none());
        for row in [ids.reload_panes, ids.pane_row, ids.send_row] {
            tree.set_hidden(row, !has_notes);
        }
        set_button(tree, ids.send, &send);
        tree.set_enabled(ids.send, has_notes && is_ready && !is_sending);
        tree.set_hidden(ids.pane_slot, self.panes.is_empty());
        tree.set_hidden(ids.pane_state, !has_notes || pane_state.is_empty());
        set_label(tree, ids.pane_state, pane_state);
        tree.set_hidden(ids.outcome, self.outcome.is_none());
        if let Some(outcome) = &self.outcome {
            let ink = tone_ink(tree.theme(), outcome.tone);
            let words = outcome.label.clone();
            set_label(tree, ids.outcome, words);
            tree.update::<Label, _>(ids.outcome, |label, cx| label.set_color(cx, ink));
        }
    }

    fn what_goes_with_the_device(&self) -> Option<String> {
        match (self.notes.len(), self.is_writing()) {
            (0, false) => None,
            (0, true) => Some("書きかけのコメント".into()),
            (count, false) => Some(format!("注釈 {count} 件")),
            (count, true) => Some(format!("注釈 {count} 件と書きかけのコメント")),
        }
    }

    fn ask(&mut self, question: Question) {
        let Some(name) = self.device().map(|device| device.name.clone()) else {
            return;
        };
        if self.question.is_some() {
            return;
        }
        let lost = self.what_goes_with_the_device();
        let lost = lost.map(|lost| format!("{name} に付けた{lost}も消えます。"));
        let (message, consequence, yes) = match &question {
            Question::ShutDown(_) => (
                format!("{name} を終了しますか？"),
                "開いているアプリも閉じます。",
                "デバイスを終了",
            ),
            Question::Switch(_) => ("デバイスを切り替えますか？".into(), "", "切り替えて消す"),
        };
        let alert = Alert::new(message)
            .informative_text(format!("{consequence}{}", lost.unwrap_or_default()))
            .style(AlertStyle::Critical)
            .button("キャンセル")
            .button(yes)
            .cancel_button(0)
            .open(&mut self.tree);
        self.question = Some((alert, question));
    }

    fn answered(&mut self, answer: &AlertResponse, text: &mut TextStore) {
        let Some((_, question)) = self.question.take() else {
            return;
        };
        let is_yes = answer.button == YES;
        match question {
            Question::ShutDown(instance) => {
                let is_it = self.device().is_some_and(|d| d.instance() == instance);
                let ends = is_yes && is_it && self.task().is_none();
                if ends {
                    self.run(Task::ShutDown);
                    self.follow_the_choice(text);
                }
                // The button goes with the device.
                let next = if ends {
                    self.ids.devices
                } else {
                    self.ids.power
                };
                self.tree.set_focus(Some(next));
            }
            Question::Switch(id) => {
                let devices = self.found.iter().flat_map(|found| &found.devices);
                if is_yes && devices.into_iter().any(|device| device.id == id) {
                    self.choose(id, text);
                }
                self.tree.set_focus(Some(self.ids.devices));
            }
        }
    }

    fn choose(&mut self, id: String, text: &mut TextStore) {
        self.chosen = Some(id);
        self.point_at_the_choice();
        self.follow_the_choice(text);
        if self.is_on_its_way() {
            self.ask_for_the_devices();
        }
    }

    fn point_at_the_choice(&mut self) {
        let mut devices = self.found.iter().flat_map(|found| &found.devices);
        let at = devices.position(|device| Some(&device.id) == self.chosen.as_ref());
        if let Some(at) = at {
            self.tree
                .update::<PopUpButton, _>(self.ids.devices, |popup, cx| popup.set_selected(cx, at));
        }
    }

    fn take(&mut self, way: Way, text: &mut TextStore) {
        if way != Way::LookAgain {
            // The button goes with the card.
            self.tree.set_focus(Some(self.ids.devices));
        }
        match way {
            Way::Boot | Way::BootAgain => {
                self.run(Task::Boot);
                self.follow_the_choice(text);
            }
            Way::Reconnect | Way::LookAgain => self.look_again(),
        }
    }

    fn look_again(&mut self) {
        if self.trouble().is_some() {
            self.shown = None;
            self.picture = None;
        }
        self.ask_for_the_devices();
    }

    fn on(&mut self, message: &Message, text: &mut TextStore) {
        let source = message.source;
        if let Some(news) = message.downcast_ref::<AreaNews>() {
            return self.on_area(news.clone());
        }
        if let Some(answer) = message.downcast_ref::<AlertResponse>()
            && self.question.as_ref().is_some_and(|(id, _)| *id == source)
        {
            return self.answered(answer, text);
        }
        if let Some(&SelectionChanged(at)) = message.downcast_ref() {
            return self.on_choice(source, at, text);
        }
        if message.downcast_ref::<TextChanged>().is_some() {
            return;
        }
        if source == self.ids.app && message.downcast_ref::<TextSubmitted>().is_some() {
            return self.ask_for_logs();
        }
        if message.downcast_ref::<ButtonClicked>().is_some() {
            self.on_click(source, text);
        }
    }

    fn on_choice(&mut self, source: WidgetId, at: usize, text: &mut TextStore) {
        if source == self.ids.devices {
            let device = self.found.as_ref().and_then(|found| found.devices.get(at));
            let Some(id) = device.map(|device| device.id.clone()) else {
                return;
            };
            if Some(&id) != self.chosen.as_ref() && self.what_goes_with_the_device().is_some() {
                self.point_at_the_choice();
                self.ask(Question::Switch(id));
            } else {
                self.choose(id, text);
            }
        } else if source == self.ids.pages {
            self.page = at;
            if at == LOG_PAGE && !self.has_the_logs_of_the_choice() && self.is_connected() {
                self.ask_for_logs();
            }
        } else if source == self.ids.level && self.is_connected() {
            self.ask_for_logs();
        }
    }

    fn on_click(&mut self, source: WidgetId, text: &mut TextStore) {
        self.notice.clear();
        let ids = &self.ids;
        let pressed = [
            (ids.home, Press::Home),
            (ids.back, Press::Back),
            (ids.lock, Press::Lock),
        ];
        if let Some((_, press)) = pressed.into_iter().find(|(id, _)| *id == source) {
            if let Some(shown) = &self.shown {
                shown.viewer.input(Input::Press(press));
            }
        } else if source == ids.power {
            if let Some(instance) = self.device().map(Device::instance) {
                self.ask(Question::ShutDown(instance));
            }
        } else if source == ids.card.way {
            if let Some(way) = self.card().and_then(|card| card.way) {
                self.take(way, text);
            }
        } else if source == ids.reload {
            self.look_again();
        } else if source == ids.annotate {
            match self.mode {
                Mode::Annotate => self.leave_the_still(),
                Mode::Use => self.begin_to_annotate(),
                Mode::Freezing => {}
            }
        } else if source == ids.add {
            self.add_the_note(text);
        } else if source == ids.clear {
            self.remove_notes(0..self.notes.len(), text);
        } else if source == ids.undo {
            self.put_back(text);
        } else if source == ids.give_up {
            self.unpick();
            self.draw();
            self.tree.set_focus(Some(self.ids.area));
        } else if source == ids.send {
            self.send();
        } else if source == ids.copy {
            self.outcome = Some(match self.prompt() {
                Ok(prompt) => {
                    self.tree.clipboard().write_text(&prompt);
                    Look::new(Tone::Success, "プロンプトをコピーしました")
                }
                Err(error) => Look::new(Tone::Critical, error.message),
            });
        } else if source == ids.reload_panes {
            self.outcome = None;
            self.ask_for_the_panes();
        } else if source == ids.reload_logs {
            self.ask_for_logs();
        } else if let Some(at) = self.deletes.iter().position(|delete| *delete == source) {
            self.remove_notes(at..at + 1, text);
        } else if let Some(at) = self.edits.iter().position(|edit| *edit == source) {
            self.edit(at);
        }
    }
}

fn add_shortcut() -> Shortcut {
    Shortcut {
        command: true,
        ..Shortcut::key(WindowKey::Enter)
    }
}

impl Screen for MobilePreview {
    fn tree(&self) -> &UiTree {
        &self.tree
    }

    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }

    fn set_system_appearance(&mut self, appearance: Appearance) {
        crate::appearance::system(&mut self.tree, appearance);
    }

    fn dispatch(&mut self, event: Event, text: &mut TextStore) {
        if self.adds_from_the_comment(&event) {
            self.add_the_note(text);
            self.sync();
            return;
        }
        self.tree.dispatch(event, text);
        for message in self.tree.take_messages() {
            self.handle(message, text);
        }
        self.after_input();
    }

    fn handle(&mut self, message: Message, text: &mut TextStore) {
        self.on(&message, text);
        self.sync();
    }

    fn woken(&mut self, text: &mut TextStore) {
        self.take_what_came(text);
        self.sync();
    }

    fn prepare(&mut self, viewport: Size, text: &mut TextStore) -> bool {
        let is_roomy = viewport.width >= ROOMY;
        if self.is_roomy != is_roomy {
            self.is_roomy = is_roomy;
            self.tree
                .update::<SplitView, _>(self.ids.split, |split, cx| {
                    *split = two_panes(is_roomy);
                    cx.request_layout();
                });
        }
        let is_short = viewport.height < appearance::font(SHORT);
        if self.is_short != is_short {
            self.is_short = is_short;
            self.sync();
        }
        let mut changed = self.tree.prepare(viewport, text).is_some();
        for _ in 0..HEADER_FIT_PASSES {
            if !header::fit(&mut self.tree, &self.ids.header) {
                break;
            }
            changed |= self.tree.prepare(viewport, text).is_some();
        }
        self.place_the_picture();
        if !self.is_drawn {
            self.draw();
        }
        changed
    }
}

#[cfg(test)]
mod tests;
