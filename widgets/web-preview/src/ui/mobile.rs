use std::path::PathBuf;
use std::time::Duration;

use noa_gpui_core::style::{
    FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, LogLine, LogView, PopUpButton,
    ScrollView, SegmentMode, SegmentedControl, SelectionChanged, SplitPane, SplitView, TextArea,
    TextChanged, TextField, TextSubmitted, Tone,
};
use noa_gpui_core::{Appearance, Message, Role, Style, Theme, UiTree, WidgetId};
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

use super::feedback::{actions, group};
use super::geometry::PageMap;
use super::surface::Surface;
use crate::appearance::space;
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::header::{self, Header};
use crate::chrome::status::{Presence, StatusBar, show_status, status_bar};
use crate::chrome::text::Text;

mod area;
mod canned;

use area::{AreaNews, ScreenArea};

pub(crate) const TITLE: &str = "Mobile Preview";
const CONTROL: &str = "mobile-preview-control";
const SCREEN_MIN: f32 = 240.0;
const SIDE_WIDTH: f32 = 380.0;
const SIDE_MIN: f32 = 280.0;
const ROOMY: f32 = 760.0;
const MOST_PANE_NAME_CHARS: usize = 20;
const MARGIN: f32 = 12.0;
const HEADER_FIT_PASSES: usize = 4;
const NO_PANES: &str = "この Noa にエージェントのペインがありません";
const LOGS_OF: Duration = Duration::from_secs(60);
const MOST_LINES: usize = 2_000;
const LEAST_DRAG: f64 = 6.0;
const PAGES: [&str; 2] = ["注釈", "ログ"];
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

struct Shown {
    device: String,
    viewer: Viewer,
    size: Option<(f64, f64)>,
    trouble: Option<String>,
}

struct Still {
    image: Rgba,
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
    hint: WidgetId,
    area: WidgetId,
    pages: WidgetId,
    notes_page: WidgetId,
    logs_page: WidgetId,
    target: WidgetId,
    comment: WidgetId,
    length: WidgetId,
    add: WidgetId,
    list: WidgetId,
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
    picture: Option<Rgba>,
    surface: Surface,
    mode: Mode,
    still: Option<Still>,
    hover: Option<CssRect>,
    drag: Option<((f64, f64), CssRect)>,
    picked: Option<Place>,
    notes: Vec<Note>,
    deletes: Vec<WidgetId>,
    panes: Vec<AgentPane>,
    sending: Option<Vec<Note>>,
    touched_at: Option<(f64, f64)>,
    of: Option<String>,
    has_a_window: bool,
    is_drawn: bool,
    page: usize,
    is_roomy: bool,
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
        let power = add(small("起動", Emphasis::Normal));
        let home = add(small("ホーム", Emphasis::Normal));
        let back = add(small("戻る", Emphasis::Normal));
        let lock = add(small("ロック", Emphasis::Normal));
        let annotate = add(small("注釈を付ける", Emphasis::Primary));
        let reload = add(small("再取得", Emphasis::Normal));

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
        let below = tree.insert(
            Some(left),
            Container::new(Style {
                padding: LayoutRect {
                    left: length(MARGIN),
                    right: length(MARGIN),
                    top: length(0.0),
                    bottom: length(space(8.0)),
                },
                flex_shrink: 0.0,
                ..Default::default()
            }),
        );
        let hint = tree.insert(Some(below), Text::Note.label("").wrap(true));

        let side = tree.insert(
            Some(split),
            Container::new(Style {
                size: whole(),
                ..column(MARGIN)
            })
            .clip(true),
        );
        let pages = tree.insert(
            Some(side),
            SegmentedControl::new(PAGES, SegmentMode::SelectOne)
                .control_size(control_size(ControlSize::Small))
                .with_selected(&[0]),
        );
        let notes_page = tree.insert(Some(side), ScrollView::new(column(0.0)));
        let target = tree.insert(Some(notes_page), Text::Note.label("").wrap(true));
        let comment = tree.insert(
            Some(notes_page),
            TextArea::new("直してほしいこと").min_lines(3),
        );
        tree.set_accessible_label(comment, "選んだ場所へのコメント");
        let length = tree.insert(Some(notes_page), Text::Note.label("").wrap(true));
        let row = tree.insert(Some(notes_page), actions());
        let add_note = tree.insert(Some(row), small("注釈を追加", Emphasis::Primary));
        let clear = tree.insert(Some(row), small("すべて消す", Emphasis::Quiet));
        let list = tree.insert(Some(notes_page), group());
        tree.insert(Some(notes_page), Text::Heading.label("エージェントに渡す"));
        let pane_slot = tree.insert(Some(notes_page), Container::row());
        let panes = tree.insert(Some(pane_slot), PopUpButton::new([""]));
        let pane_state = tree.insert(Some(notes_page), Text::Note.label("").wrap(true));
        let row = tree.insert(Some(notes_page), actions());
        let send = tree.insert(Some(row), small("送信", Emphasis::Primary));
        let copy = tree.insert(Some(row), small("プロンプトをコピー", Emphasis::Normal));
        let reload_panes = tree.insert(Some(row), small("送信先を再取得", Emphasis::Quiet));

        let logs_page = tree.insert(Some(side), Container::new(column(0.0)));
        let app = tree.insert(
            Some(logs_page),
            TextField::new("アプリの ID で絞り込む", SIDE_MIN - 2.0 * MARGIN),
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
            hint,
            area,
            pages,
            notes_page,
            logs_page,
            target,
            comment,
            length,
            add: add_note,
            list,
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

fn set_label(tree: &mut UiTree, id: WidgetId, text: impl Into<String>) {
    tree.update::<Label, _>(id, |label, cx| label.set_text(cx, text));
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

    pub(crate) fn demo(has_a_note: bool, text: &mut TextStore) -> MobilePreview {
        let mut screen = Self::new(None);
        screen.size = canned::SIZE;
        screen.listed(canned::found(), text);
        screen.picture = Some(canned::picture());
        if has_a_note {
            screen.still = Some(Still {
                image: canned::picture(),
                size: canned::SIZE,
                elements: canned::elements(),
                trouble: None,
            });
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
            deletes: Vec::new(),
            panes: Vec::new(),
            sending: None,
            touched_at: None,
            of: None,
            has_a_window,
            is_drawn: false,
            page: 0,
            is_roomy: true,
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
        self.tree.remove(self.ids.devices, text);
        let popup = PopUpButton::new(found.devices.iter().map(name_of))
            .control_size(control_size(ControlSize::Small))
            .selected_index(at.unwrap_or_default());
        self.ids.devices = self.tree.insert(Some(self.ids.device_slot), popup);
        self.tree.set_accessible_label(self.ids.devices, "デバイス");
        self.found = Some(found);
        self.follow_the_choice(text);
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
            self.say(error.message);
        }
        self.ask_for_the_devices();
    }

    fn ask_for_the_devices(&mut self) {
        let asked = self.expect_the_devices();
        if let Some(live) = &self.live {
            live.desk.run(Errand::List(asked));
        }
    }

    fn expect_the_devices(&mut self) -> u64 {
        self.last_asked_devices += 1;
        self.last_asked_devices
    }

    fn devices_came(&mut self, asked: u64, found: Found, text: &mut TextStore) {
        if asked >= self.last_listed {
            self.last_listed = asked;
            self.listed(found, text);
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
                ViewerNews::Refused(error) => self.notice = error.message,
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
                    self.mode = Mode::Annotate;
                }
                ViewerNews::Frozen(Err(error)) => {
                    self.mode = Mode::Use;
                    self.notice = error.message;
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
                let at = self.panes.iter().position(|pane| Some(pane.id) == chosen);
                let names = self.panes.iter().map(|pane| {
                    let (name, _) = web_preview::redact::clip(&pane.name, MOST_PANE_NAME_CHARS);
                    format!("{name}（{}）", pane.kind)
                });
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
                self.say(error.message);
            }
            CourierEvent::Sent { result, .. } => {
                let sent = self.sending.take().unwrap_or_default();
                match result {
                    Ok(()) => {
                        self.say("エージェントに送信しました");
                        self.take_off(&sent, text);
                    }
                    Err(error) => self.say(error.message),
                }
            }
        }
    }

    fn take_off(&mut self, sent: &[Note], text: &mut TextStore) {
        let before = self.notes.len();
        self.notes.retain(|note| !sent.contains(note));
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
            Ok(entries) if entries.is_empty() => ("直近 60 秒のログはありません".into(), entries),
            Ok(entries) if entries.len() > MOST_LINES => {
                let told = format!("{} 件のうち新しい {MOST_LINES} 件", entries.len());
                (told, entries)
            }
            Ok(entries) => (format!("{} 件", entries.len()), entries),
            Err(error) => (error.message, Vec::new()),
        };
        set_label(&mut self.tree, self.ids.logs_state, told);
        let danger = self.tree.theme().critical;
        let newest = entries.len().saturating_sub(MOST_LINES);
        let lines = entries[newest..].iter().map(|entry| {
            let line = format!("{} {}: {}", entry.at, entry.process, entry.text);
            let line = LogLine::new(line.replace('\n', " ⏎ "));
            match entry.level {
                Level::Error => line.color(danger),
                Level::Debug => line.color(Role::Muted),
                Level::Info | Level::Warning => line,
            }
        });
        let lines: Vec<LogLine> = lines.collect();
        self.tree
            .update::<LogView, _>(self.ids.logs, |view, cx| view.set_lines(cx, lines));
    }

    fn drop_the_notes(&mut self, text: &mut TextStore) {
        self.notes.clear();
        self.unpick();
        self.list_the_notes(text);
    }

    fn unpick(&mut self) {
        self.picked = None;
        self.drag = None;
        self.hover = None;
        self.tree
            .update::<TextArea, _>(self.ids.comment, |area, cx| area.set_text(cx, ""));
    }

    fn list_the_notes(&mut self, text: &mut TextStore) {
        for row in self.tree.children(self.ids.list).to_vec() {
            self.tree.remove(row, text);
        }
        self.deletes.clear();
        for (note, number) in self.notes.iter().zip(1..) {
            let row = self.tree.insert(Some(self.ids.list), group());
            let title = format!("{number}. {}", note.comment);
            self.tree
                .insert(Some(row), Text::Body.label(title).wrap(true));
            let place = note.place.summary();
            self.tree
                .insert(Some(row), Text::Note.label(place).wrap(true));
            let buttons = self.tree.insert(Some(row), actions());
            let delete = self
                .tree
                .insert(Some(buttons), small("削除", Emphasis::Quiet));
            self.tree
                .set_accessible_label(delete, format!("注釈 {number} を削除"));
            self.deletes.push(delete);
        }
    }

    fn begin_to_annotate(&mut self) {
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
            && self.notes.len() < MAX_ANNOTATIONS
    }

    fn add_the_note(&mut self, text: &mut TextStore) {
        if !self.can_add() {
            return;
        }
        let comment = self.comment();
        if let Some(place) = self.picked.take() {
            self.last_note += 1;
            self.notes.push(Note {
                id: self.last_note,
                place,
                comment,
            });
        }
        self.unpick();
        self.list_the_notes(text);
        self.draw();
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
        let marked = shots::annotated(still.image.clone(), still.size.0, &self.notes);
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
            self.say("送信先のエージェントがありません");
            return;
        };
        match (self.prompt(), &self.live) {
            (Ok(prompt), Some(live)) => {
                live.courier.send(&pane, prompt);
                self.sent_off();
            }
            (Err(error), _) => self.say(error.message),
            (Ok(_), None) => {}
        }
    }

    fn sent_off(&mut self) {
        self.sending = Some(self.notes.clone());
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
        }
    }

    fn mark(&mut self, news: AreaNews) {
        let Some(still) = &self.still else { return };
        let under = |at| element_at(&still.elements, at).cloned();
        match news {
            AreaNews::Hover(at) => {
                let hover = at.and_then(under).map(|element| element.rect);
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
                    false => under(at).map(Place::Element),
                };
                match picked {
                    Some(place) => {
                        self.picked = Some(place);
                        self.show_page(0);
                        self.tree.set_hidden(self.ids.notes_page, false);
                        self.tree.set_enabled(self.ids.comment, true);
                        self.tree.set_focus(Some(self.ids.comment));
                    }
                    None => self.say("ここに要素がありません。ドラッグで範囲を囲めます"),
                }
            }
            AreaNews::Key(Key::Escape) => {
                self.unpick();
                self.leave_the_still();
            }
            AreaNews::Key(_) | AreaNews::Text(_) => return,
        }
        self.draw();
    }

    fn show_page(&mut self, page: usize) {
        self.page = page;
        self.tree
            .update::<SegmentedControl, _>(self.ids.pages, |pages, cx| {
                pages.set_selected(cx, &[page]);
            });
    }

    pub(crate) fn picture(&self) -> Option<Rgba> {
        let still = self.still.as_ref().filter(|_| self.mode == Mode::Annotate);
        let Some(still) = still else {
            return self.picture.clone();
        };
        let mut marked = shots::annotated(still.image.clone(), still.size.0, &self.notes);
        let picked = self.picked.as_ref().map(Place::rect);
        let drag = self.drag.as_ref().map(|(_, rect)| *rect);
        let overlay = web_preview::feedback::annotate::Overlay {
            annotations: &[],
            hover: self.hover.filter(|_| drag.is_none()),
            drag: drag.or(picked),
        };
        web_preview::feedback::annotate::draw(&mut marked, still.size.0, &overlay);
        Some(marked)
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
        let (width, height) = match self.mode {
            Mode::Annotate => self.still.as_ref()?.size,
            Mode::Use | Mode::Freezing => self.picture.as_ref().map(|_| self.size)?,
        };
        let area = self.tree.window_rect(self.ids.area)?;
        PageMap::fit(area, width, height)
    }

    fn place_the_picture(&mut self) {
        let map = self.map();
        let page = map.map(|map| map.rect());
        let is_covered =
            page.is_some_and(|page| super::preview::is_something_in_front_of(page, &self.tree));
        self.surface.place(page.filter(|_| !is_covered));
        self.tree
            .update::<ScreenArea, _>(self.ids.area, |area, _| area.map = map);
    }

    fn hint(&self) -> String {
        if self.mode == Mode::Freezing {
            return "画面と要素を読み取っています…".into();
        }
        if let (Mode::Annotate, Some(still)) = (self.mode, &self.still) {
            return match &still.trouble {
                None => {
                    "止めた画面です。要素をクリックするか、範囲をドラッグして囲んでください".into()
                }
                Some(why) => {
                    format!("要素を読めませんでした（{why}）。範囲をドラッグして囲んでください")
                }
            };
        }
        let trouble = self.shown.as_ref().and_then(|shown| shown.trouble.as_ref());
        if let (Some(why), None) = (trouble, self.task()) {
            return why.clone();
        }
        let missing = self.found.as_ref().map(|found| found.missing.join(" / "));
        match (self.device(), self.task()) {
            (_, Some(Task::Boot)) => "起動しています。1 分ほどかかることがあります".into(),
            (_, Some(Task::ShutDown)) => "終了しています…".into(),
            (None, None) if self.found.is_none() => "デバイスを探しています…".into(),
            (None, None) => format!("デバイスがありません。{}", missing.unwrap_or_default()),
            (Some(device), None) => match device.power {
                Power::Off => format!("{} は起動していません。「起動」で始めます", device.name),
                Power::Starting => format!("{} は起動中です。「再取得」で確かめます", device.name),
                Power::Ending => {
                    format!("{} は終了処理中です。「再取得」で確かめます", device.name)
                }
                Power::On if self.picture.is_none() => "画面に接続しています…".into(),
                Power::On if self.size.0 > 0.0 && self.live.is_some() => {
                    "クリックでタップ、ドラッグとスクロールでスワイプ、キーボードで入力します"
                        .into()
                }
                Power::On => String::new(),
            },
        }
    }

    fn presence(&self) -> Presence {
        if self.live.is_none() {
            return Presence::demo("サンプルデータ。デバイスには接続しません");
        }
        let trouble = self.shown.as_ref().and_then(|shown| shown.trouble.as_ref());
        match (self.device(), trouble) {
            (_, Some(_)) => Presence::new("接続が切れました", Tone::Critical, ""),
            (Some(device), None) if self.is_connected() => {
                Presence::new("接続中", Tone::Success, full_name_of(device))
            }
            _ => Presence::new("未接続", Tone::Neutral, ""),
        }
    }

    fn sync(&mut self) {
        let (hint, presence) = (self.hint(), self.presence());
        let is_connected = self.is_connected() || self.live.is_none();
        let power = self.device().map(|device| device.power);
        let is_android = self
            .device()
            .is_some_and(|device| device.platform == Platform::Android);
        let task = self.task();
        let can_add = self.can_add();
        let count = self.comment().chars().count();
        let pane_state = match self.pane() {
            Some(pane) => pane.refusal.clone().unwrap_or_default(),
            None => NO_PANES.into(),
        };
        let ids = &self.ids;
        let tree = &mut self.tree;
        set_label(tree, ids.hint, hint);
        show_status(tree, &ids.status, Some(&presence), &self.notice);

        let is_on = power == Some(Power::On);
        set_button(tree, ids.power, if is_on { "終了" } else { "起動" });
        let can_turn = task.is_none() && matches!(power, Some(Power::On | Power::Off));
        tree.set_enabled(ids.power, can_turn);
        let is_used = is_connected && self.mode == Mode::Use;
        for button in [ids.home, ids.back, ids.lock] {
            tree.set_enabled(button, is_used);
        }
        tree.set_hidden(ids.back, !is_android);
        let annotate = match self.mode {
            Mode::Annotate => "操作に戻る",
            Mode::Use | Mode::Freezing => "注釈を付ける",
        };
        set_button(tree, ids.annotate, annotate);
        tree.set_enabled(ids.annotate, is_connected);
        let is_annotating = self.mode == Mode::Annotate;
        tree.update::<ScreenArea, _>(ids.area, |area, _| area.is_annotating = is_annotating);

        tree.set_hidden(ids.notes_page, self.page == LOG_PAGE);
        tree.set_hidden(ids.logs_page, self.page != LOG_PAGE);
        let target = match (&self.picked, self.mode) {
            (Some(place), _) => place.summary(),
            (None, Mode::Annotate) => "画面で要素か範囲を選んでください".into(),
            (None, _) => "「注釈を付ける」で画面を止め、直したい場所を選びます".into(),
        };
        set_label(tree, ids.target, target);
        tree.set_enabled(ids.comment, self.picked.is_some());
        tree.set_enabled(ids.add, can_add);
        let length = if count > MAX_COMMENT_CHARS {
            format!(
                "コメントが上限を {} 文字超えています",
                count - MAX_COMMENT_CHARS
            )
        } else if self.notes.len() >= MAX_ANNOTATIONS {
            format!("注釈は {MAX_ANNOTATIONS} 件までです")
        } else {
            String::new()
        };
        tree.set_hidden(ids.length, length.is_empty());
        set_label(tree, ids.length, length);
        let has_notes = !self.notes.is_empty();
        tree.set_enabled(ids.clear, has_notes);
        tree.set_enabled(ids.copy, has_notes);
        let can_send = has_notes && !self.panes.is_empty() && self.sending.is_none();
        tree.set_enabled(ids.send, can_send);
        set_button(
            tree,
            ids.send,
            if self.sending.is_some() {
                "送信中…"
            } else {
                "送信"
            },
        );
        tree.set_hidden(ids.pane_slot, self.panes.is_empty());
        tree.set_hidden(ids.pane_state, pane_state.is_empty());
        set_label(tree, ids.pane_state, pane_state);
        tree.set_enabled(ids.reload_logs, is_connected);
    }

    fn on(&mut self, message: &Message, text: &mut TextStore) {
        let source = message.source;
        if let Some(news) = message.downcast_ref::<AreaNews>() {
            return self.on_area(news.clone());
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
            self.chosen = device.map(|device| device.id.clone());
            self.follow_the_choice(text);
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
            match self.device().map(|device| device.power) {
                Some(Power::On) => self.run(Task::ShutDown),
                Some(Power::Off) => self.run(Task::Boot),
                Some(Power::Starting | Power::Ending) | None => {}
            }
            self.follow_the_choice(text);
        } else if source == ids.reload {
            if self
                .shown
                .as_ref()
                .is_some_and(|shown| shown.trouble.is_some())
            {
                self.shown = None;
            }
            self.ask_for_the_devices();
        } else if source == ids.annotate {
            match self.mode {
                Mode::Annotate => self.leave_the_still(),
                Mode::Use => self.begin_to_annotate(),
                Mode::Freezing => {}
            }
        } else if source == ids.add {
            self.add_the_note(text);
        } else if source == ids.clear {
            self.drop_the_notes(text);
            self.draw();
        } else if source == ids.send {
            self.send();
        } else if source == ids.copy {
            match self.prompt() {
                Ok(prompt) => {
                    self.tree.clipboard().write_text(&prompt);
                    self.say("コピーしました");
                }
                Err(error) => self.say(error.message),
            }
        } else if source == ids.reload_panes {
            if let Some(live) = &self.live {
                live.courier.list(&live.identity);
            }
        } else if source == ids.reload_logs {
            self.ask_for_logs();
        } else if let Some(at) = self.deletes.iter().position(|delete| *delete == source) {
            self.notes.remove(at);
            self.list_the_notes(text);
            self.draw();
        }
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
