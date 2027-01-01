use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_gpui_core::style::{
    FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Container, ControlSize, SegmentMode, SegmentStyle, SegmentedControl, SelectionChanged,
    SplitPane, SplitView, TextArea, TextField, TextView, Tone,
};
use noa_gpui_core::{
    Appearance, DragData, Event, Key, Message, Modifiers, Role, Style, Theme, UiTree, Widget,
    WidgetId,
};
use noa_gpui_platform::{FileDialogRequest, FileDialogResult, Screen};
use noa_gpui_scene::{ImageId, Size};
use noa_gpui_text::TextStore;
use web_preview::error::{Error, ErrorCode, Result};
use web_preview::frame::Rgba;
use web_preview::host_noa::{
    Cargo, Porter, PorterNews, can_move_what_the_page_shows, dismissal_of_the_chooser,
    name_the_paths_of_the_host,
};
use web_preview::limits::{MAX_CONSOLE, MAX_NETWORK};
use web_preview::link::{HostLink, LinkEvent};
use web_preview::model::{
    Annotation, Connection, ConsoleFilter, Feedback, FileChooser, Load, NetworkEntry,
    NetworkFilter, Phase, PromptDraft, SessionView,
};
use web_preview::proposal::Trial;
use web_preview::review::{Progress, Speaker};
use web_preview::steps::{Progress as Replayed, Steps};
use web_preview::wire::{InputEvent, Reply, Request, UploadTo, replaced_by_another_open};

use crate::chrome::controls::control_size;
use crate::chrome::header::{self, Header};
use crate::chrome::status::{Presence, StatusBar, show_status, status_bar};

mod debug;
#[cfg(test)]
mod far;
mod feedback;
mod geometry;
pub(crate) mod mobile;
pub(crate) mod panel;
mod preview;
mod review;
mod steps;
mod still;
mod surface;
mod tabs;
mod toolbar;
mod ways;

use debug::DebugPanel;
use feedback::FeedbackPanel;
use panel::{
    Action, Asked, BodyOnShow, FarHost, Mode, Panel, Side as StillSide, UiState,
    reaches_the_panels_first,
};
use preview::Preview;
use steps::StepsPanel;
use tabs::TabStrip;
use toolbar::Toolbar;

pub(crate) use surface::CAN_SHOW_PAGES;

pub(crate) const MIN_WINDOW: (f64, f64) = (560.0, 480.0);

pub(crate) const SCREEN_NAME: &str = "Web Preview";

pub(crate) fn title_with(place: &str) -> String {
    format!("Noa · {SCREEN_NAME} — {place}")
}

const TWO_PANES_MIN_WINDOW: f32 = 900.0;
const PAGE_MIN: f32 = 320.0;
const SIDE_MIN: f32 = 280.0;
const FEEDBACK: &str = "フィードバック";
const SIDE_MARGIN: f32 = 12.0;
const SIDE_WIDTH: f32 = 380.0;
const HEADER_FIT_PASSES: usize = 4;
const PRESENCE_WIDTHS: (f32, f32) = (0.0, 420.0);
const SIDE_TABS: [&str; 3] = ["デバッグ", FEEDBACK, "操作"];
const FEEDBACK_TAB: usize = 1;
const STEPS_TAB: usize = 2;
const NO_FILES_TO_ANOTHER_MAC: &str = "この Mac のファイルは、別の Mac のページにはまだ渡せません";
const DROP_GIVEN_UP: &str =
    "送っている間にページが操作されたため、ファイルは渡していません。もう一度ドロップしてください";
const SENT_NOTHING_IN_A_DEMO: &str = "デモ表示では操作を送信できません";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Demo {
    Preview,
    Debug,
    Feedback,
    Review,
    Options,
    Steps,
    Raised,
    Missing,
    Crashed,
    Failed,
}

impl Demo {
    pub(crate) const ALL: [Demo; 10] = [
        Demo::Preview,
        Demo::Debug,
        Demo::Feedback,
        Demo::Review,
        Demo::Options,
        Demo::Steps,
        Demo::Raised,
        Demo::Missing,
        Demo::Crashed,
        Demo::Failed,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Demo::Preview => "preview",
            Demo::Debug => "debug",
            Demo::Feedback => "feedback",
            Demo::Review => "review",
            Demo::Options => "options",
            Demo::Steps => "steps",
            Demo::Raised => "raised",
            Demo::Missing => "missing",
            Demo::Crashed => "crashed",
            Demo::Failed => "failed",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Demo> {
        Demo::ALL.into_iter().find(|demo| demo.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Page,
    Side,
}

impl Pane {
    const ALL: [Pane; 2] = [Pane::Page, Pane::Side];

    fn label(self) -> &'static str {
        match self {
            Pane::Page => "ページ",
            Pane::Side => "パネル",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    Both,
    Only(Pane),
}

impl Layout {
    fn shows(self, pane: Pane) -> bool {
        self == Layout::Both || self == Layout::Only(pane)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Console {
        after: Option<u64>,
    },
    Network {
        after: Option<u64>,
    },
    Feedback,
    FeedbackBeforeAdd,
    Prompt {
        newest_before: u64,
        was_outdated_once: bool,
    },
    Freeze,
    FreezeGivenUp,
    Element {
        is_of_a_selector: bool,
    },
    Steps,
    Body {
        seq: u64,
        is_finished: bool,
    },
    Connection,
    Appearance,
    Annotation {
        after: u64,
        editing: Option<u64>,
        select: bool,
        was_left: bool,
    },
    Deletion,
    Resize,
    TypedAddress,
    OfTheSession,
    Review,
    Trial,
    Other {
        is_deliberate: bool,
    },
}

impl Waiting {
    fn asked_in(self, state: &mut UiState) -> Option<&mut Asked> {
        match self {
            Waiting::Resize => Some(&mut state.resized),
            Waiting::Annotation { editing: None, .. } => Some(&mut state.added),
            Waiting::Element { .. } => Some(&mut state.inspected),
            Waiting::Freeze => Some(&mut state.frozen),
            Waiting::TypedAddress => Some(&mut state.opened),
            _ => None,
        }
    }

    fn is_a_change_of_marks(self) -> bool {
        matches!(self, Waiting::Annotation { .. } | Waiting::Deletion)
    }
}

struct Carried {
    request: Request,
    is_given_up: bool,
}

impl Carried {
    fn is_a_drop(&self) -> bool {
        matches!(
            self.request.inside(),
            Request::Input {
                event: InputEvent::Drop { .. },
                ..
            }
        )
    }

    fn is_a_waiting_drop(&self) -> bool {
        self.is_a_drop() && !self.is_given_up
    }
}

fn moves_the_pointer(action: &Action) -> bool {
    let Action::Request(request) = action else {
        return false;
    };
    matches!(
        request.inside(),
        Request::Input {
            event: InputEvent::Move { .. },
            ..
        }
    )
}

#[derive(Default)]
struct Pending {
    replies: HashMap<u64, Waiting>,
    composed_feedback: u64,
    last_stored_change: u64,
    last_answered_prompt: u64,
    has_an_outdated_prompt_behind_changes: bool,
    carried: BTreeMap<u64, Carried>,
    move_after_the_drop: Option<Action>,
    slow: Option<u64>,
}

impl Pending {
    fn has(&self, kind: Waiting) -> bool {
        self.replies.values().any(|waiting| *waiting == kind)
    }

    fn newest_feedback(&self, state: &UiState) -> u64 {
        let announced = state.view.as_ref().map_or(0, |view| view.feedback_revision);
        let listed = state.feedback.revision;
        self.composed_feedback.max(listed).max(announced)
    }

    fn forget_the_tab_that_was_left(&mut self, mode: Mode) {
        for waiting in self.replies.values_mut() {
            if let Waiting::Annotation {
                editing: None,
                was_left,
                ..
            } = waiting
            {
                *was_left = true;
            }
            if *waiting == Waiting::Freeze && mode == Mode::Browse {
                *waiting = Waiting::FreezeGivenUp;
            }
        }
        self.replies.retain(|_, waiting| {
            !matches!(
                waiting,
                Waiting::Console { .. }
                    | Waiting::Network { .. }
                    | Waiting::Element { .. }
                    | Waiting::Steps
                    | Waiting::Body { .. }
                    | Waiting::Connection
                    | Waiting::Appearance
                    | Waiting::Freeze
                    | Waiting::Resize
                    | Waiting::TypedAddress
                    | Waiting::Trial
                    | Waiting::Other { .. }
            )
        });
    }

    fn has_an_open_change_of_marks(&self) -> bool {
        let mut waiting = self.replies.values();
        waiting.any(|waiting| waiting.is_a_change_of_marks())
    }

    fn count_outdated_prompts_anew(&mut self) {
        for waiting in self.replies.values_mut() {
            if let Waiting::Prompt {
                was_outdated_once, ..
            } = waiting
            {
                *was_outdated_once = false;
            }
        }
    }

    fn supersede(&mut self, action: &Action) {
        let asked = action.asked();
        if asked == Some(&Request::FeedbackPrompt) {
            self.has_an_outdated_prompt_behind_changes = false;
        }
        let chooses_another_mark = matches!(action, Action::Select(_))
            || matches!(
                asked,
                Some(
                    Request::FeedbackAdd { .. }
                        | Request::FeedbackEdit { .. }
                        | Request::FeedbackClear
                )
            );
        self.replies.retain(|_, waiting| {
            match (waiting, asked) {
                (Waiting::Prompt { .. }, Some(Request::FeedbackPrompt))
                | (Waiting::Element { .. }, Some(Request::Inspect { .. })) => return false,
                (
                    Waiting::Annotation {
                        editing: Some(target),
                        select,
                        ..
                    },
                    Some(Request::FeedbackDelete { id }),
                ) if *target == *id => *select = false,
                (Waiting::Annotation { select, .. }, _) if chooses_another_mark => {
                    *select = false;
                }
                _ => {}
            }
            true
        });
    }

    fn annotation_succeeded(
        &mut self,
        state: &mut UiState,
        id: u64,
        editing: Option<u64>,
        after: u64,
        select: bool,
    ) -> Option<Request> {
        let listed = contains_annotation(&state.feedback, id);
        if !select || (editing.is_some() && state.feedback.revision > after && !listed) {
            return None;
        }
        state.selected = Some(id);
        if editing.is_some() || listed {
            return None;
        }
        for waiting in self.replies.values_mut() {
            if *waiting == Waiting::Feedback {
                *waiting = Waiting::FeedbackBeforeAdd;
            }
        }
        Some(Request::FeedbackList)
    }

    fn reconcile_list(state: &mut UiState, waiting: Waiting, feedback: Feedback) {
        if let Some(id) = state.selected
            && (waiting == Waiting::Feedback || contains_annotation(&state.feedback, id))
            && !contains_annotation(&feedback, id)
        {
            state.selected = None;
        }
        state.feedback = feedback;
    }

    fn has_a_prompt_under_way(&self) -> bool {
        let mut waiting = self.replies.values();
        self.has_an_outdated_prompt_behind_changes
            || waiting.any(|waiting| matches!(waiting, Waiting::Prompt { .. }))
    }

    fn reconcile_prompt(&self, state: &mut UiState, newest_before: u64) {
        let newest = self.newest_feedback(state);
        let is_outdated = match &state.prompt {
            Some(Ok(draft)) => draft.revision < newest,
            Some(Err(_)) => newest_before < newest,
            None => false,
        };
        if is_outdated {
            state.prompt = None;
        }
    }

    fn reconcile_freeze(&self, state: &mut UiState) {
        if self.has(Waiting::Freeze) {
            return;
        }
        let Some(view) = &state.view else {
            return;
        };
        if view.phase != Phase::Ready || view.frozen.is_none() {
            state.mode = Mode::Browse;
        }
    }
}

fn changed_again() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "注釈が再び変更されました。プロンプトを作り直してください",
    )
}

fn ends_an_accepted_open(error: &Error) -> bool {
    let has_a_code_of_its_own = [ErrorCode::LoadFailed, ErrorCode::BrowserCrashed];
    has_a_code_of_its_own.contains(&error.code) || *error == replaced_by_another_open()
}

fn composition_of(tree: &UiTree, field: WidgetId) -> Option<&str> {
    let line = tree.get::<TextField>(field).map(TextField::composition);
    line.or_else(|| tree.get::<TextArea>(field).map(TextArea::composition))
        .or_else(|| tree.get::<TextView>(field).map(TextView::composition))
}

fn composition_that_a_press_ends(event: &Event, tree: &UiTree) -> Option<String> {
    let Event::PointerDown { pos, .. } = event else {
        return None;
    };
    let focused = tree.focused()?;
    let composed = composition_of(tree, focused).filter(|composed| !composed.is_empty())?;
    (tree.hit_test(*pos) != Some(focused)).then(|| composed.to_owned())
}

fn contains_annotation(feedback: &Feedback, id: u64) -> bool {
    feedback.annotations.iter().any(|a| a.id == id)
}

#[derive(Debug, Default)]
struct Counter {
    seen: u64,
    asking: bool,
}

impl Counter {
    fn starts_asking(&mut self, counted: u64) -> bool {
        let rose = !self.asking && counted > self.seen;
        if rose {
            self.seen = counted;
            self.asking = true;
        }
        rose
    }
}

#[derive(Debug, Default)]
struct Counters {
    console: Counter,
    network: Counter,
    feedback: u64,
    steps: u64,
}

struct Panels {
    tabs: TabStrip,
    toolbar: Toolbar,
    preview: Preview,
    debug: DebugPanel,
    feedback: FeedbackPanel,
    steps: StepsPanel,
}

impl Panels {
    fn each(&mut self) -> [&mut dyn Panel; 6] {
        [
            &mut self.tabs,
            &mut self.toolbar,
            &mut self.preview,
            &mut self.debug,
            &mut self.feedback,
            &mut self.steps,
        ]
    }
}

pub(crate) struct WebPreview {
    tree: UiTree,
    header: Header,
    place: String,
    pane_switch: WidgetId,
    split: WidgetId,
    page_pane: WidgetId,
    side_pane: WidgetId,
    tabs: WidgetId,
    side_pages: [WidgetId; SIDE_TABS.len()],
    status: StatusBar,
    panels: Panels,
    state: UiState,
    link: Option<Box<dyn HostLink>>,
    porter: Option<Porter>,
    pending: Pending,
    counters: Counters,
    notice: String,
    is_notice_of_a_selector: bool,
    is_notice_of_a_failed_load: bool,
    pane: Pane,
    layout: Option<Layout>,
    side_width: f32,
    synced: bool,
    awaits_a_layout: bool,
    last_choosers: HashMap<u64, u64>,
    chooser_to_show: Option<(u64, FileChooser)>,
    choosers_on_show: VecDeque<(u64, u64)>,
    before_the_loss: Option<(Feedback, PromptDraft)>,
    awaits_a_new_tab: bool,
    waiting: usize,
    is_pressed: bool,
}

/// The two panes a narrow window switches between; the panel's says how many annotations wait.
fn pane_switch(waiting: usize, pane: Pane) -> SegmentedControl {
    let labels = Pane::ALL.map(|pane| match pane {
        Pane::Page => pane.label().to_owned(),
        Pane::Side => with_a_count(pane.label(), waiting),
    });
    SegmentedControl::new(labels, SegmentMode::SelectOne)
        .control_size(control_size(ControlSize::Small))
        .with_selected(&[usize::from(pane == Pane::Side)])
}

fn side_tabs(waiting: usize, tab: usize) -> SegmentedControl {
    let mut labels = SIDE_TABS.map(str::to_owned);
    labels[FEEDBACK_TAB] = with_a_count(FEEDBACK, waiting);
    SegmentedControl::new(labels, SegmentMode::SelectOne)
        .style(SegmentStyle::Underline)
        .control_size(control_size(ControlSize::Small))
        .with_selected(&[tab])
}

fn with_a_count(name: &str, count: usize) -> String {
    match count {
        0 => name.to_owned(),
        count => format!("{name}（{count}）"),
    }
}

fn chosen_in(tree: &UiTree, control: WidgetId) -> usize {
    let control = tree.get::<SegmentedControl>(control);
    let chosen = control.and_then(|control| control.selected().iter().position(|chosen| *chosen));
    chosen.unwrap_or_default()
}

impl WebPreview {
    pub(crate) fn live(
        identity: &Path,
        link: Box<dyn HostLink>,
        can_show_pages: bool,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let state = Self::unconnected(None, can_show_pages, wake);
        Self::build(&identity.display().to_string(), state, Some(link))
    }

    pub(crate) fn far(
        host: FarHost,
        link: Box<dyn HostLink>,
        can_show_pages: bool,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let name = host.name.clone();
        let porter = host.noa.clone().map(|noa| Porter::start(noa, wake.clone()));
        let state = Self::unconnected(Some(host), can_show_pages, wake);
        let mut screen = Self::build(&name, state, Some(link));
        screen.porter = porter;
        screen
    }

    fn unconnected(
        far_host: Option<FarHost>,
        can_show_pages: bool,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> UiState {
        UiState {
            far_host,
            view: None,
            lost: None,
            mode: Mode::Browse,
            demo: false,
            can_show_pages,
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
        }
    }

    pub(crate) fn demo(demo: Demo) -> Self {
        let state = canned::state(demo);
        let mut screen = Self::build(canned::IDENTITY, state, None);
        if let Some((meta, picture)) = canned::frame(demo) {
            screen.panels.preview.frame(meta, picture);
        }
        if matches!(demo, Demo::Review | Demo::Options | Demo::Raised)
            || screen.state.mode == Mode::Annotate
        {
            screen.show_tab(FEEDBACK_TAB);
        } else if demo == Demo::Steps {
            screen.show_tab(STEPS_TAB);
        }
        screen
    }

    pub(crate) fn picture(&self) -> Option<Rgba> {
        self.panels.preview.picture()
    }

    pub(crate) fn show_uploaded(&mut self, picture: ImageId) {
        self.panels.preview.show_uploaded(&mut self.tree, picture);
    }

    fn build(place: &str, state: UiState, link: Option<Box<dyn HostLink>>) -> Self {
        let mut tree = UiTree::new();
        crate::appearance::install(&mut tree, Theme::dark());
        let root = tree.insert(
            None,
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                size: whole(),
                ..Default::default()
            })
            .background(Role::Background),
        );

        let header = header::header(&mut tree, root, SCREEN_NAME);
        header::set_context(&mut tree, &header, place);

        let toolbar_row = tree.insert(
            Some(root),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            })
            .background(Role::Surface),
        );
        let tab_strip = TabStrip::build(&mut tree, toolbar_row, &state);
        let pane_switch = tree.insert(Some(header.actions), pane_switch(0, Pane::Page));
        tree.set_accessible_label(pane_switch, "表示するペイン");
        let toolbar = Toolbar::build_with_sizes_in(&mut tree, toolbar_row, header.actions);

        let body = tree.insert(
            Some(root),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: length(0.0),
                min_size: LayoutSize {
                    width: length(0.0),
                    height: length(0.0),
                },
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            }),
        );
        let split = tree.insert(Some(body), two_panes(SIDE_WIDTH));
        let page_pane = tree.insert(Some(split), column());
        let preview = Preview::build(&mut tree, page_pane, &state);
        let side_pane = tree.insert(Some(split), column());
        let tab_row = tree.insert(
            Some(side_pane),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                flex_shrink: 0.0,
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                padding: LayoutRect {
                    left: length(SIDE_MARGIN),
                    right: length(SIDE_MARGIN),
                    top: length(crate::appearance::space(4.0)),
                    bottom: length(0.0),
                },
                ..Default::default()
            })
            .background(Role::Surface)
            .border(1.0, Role::Separator),
        );
        let tabs = tree.insert(Some(tab_row), side_tabs(0, 0));
        tree.set_accessible_label(tabs, "パネルの表示");
        let side_page = |tree: &mut UiTree| tree.insert(Some(side_pane), side_page());
        let debug_page = side_page(&mut tree);
        let debug = DebugPanel::build(&mut tree, debug_page, &state);
        let feedback_page = side_page(&mut tree);
        let feedback = FeedbackPanel::build(&mut tree, feedback_page, &state);
        let steps_page = side_page(&mut tree);
        let steps = StepsPanel::build(&mut tree, steps_page, &state);

        let side_pages = [debug_page, feedback_page, steps_page];
        let (status, _) = status_bar(&mut tree, root, PRESENCE_WIDTHS);
        let mut screen = Self {
            tree,
            header,
            place: place.to_owned(),
            pane_switch,
            split,
            page_pane,
            side_pane,
            tabs,
            side_pages,
            status,
            panels: Panels {
                tabs: tab_strip,
                toolbar,
                preview,
                debug,
                feedback,
                steps,
            },
            state,
            link,
            porter: None,
            pending: Pending::default(),
            counters: Counters::default(),
            notice: String::new(),
            is_notice_of_a_selector: false,
            is_notice_of_a_failed_load: false,
            pane: Pane::Page,
            layout: None,
            side_width: SIDE_WIDTH,
            synced: false,
            awaits_a_layout: true,
            last_choosers: HashMap::new(),
            chooser_to_show: None,
            choosers_on_show: VecDeque::new(),
            before_the_loss: None,
            awaits_a_new_tab: false,
            waiting: 0,
            is_pressed: false,
        };
        screen.show_the_chosen_page();
        screen
    }

    fn sync(&mut self, text: &mut TextStore) {
        self.state.forget_a_still_that_is_gone();
        self.name_the_directory_of_the_other_mac();
        self.show_how_many_wait_for_the_person(text);
        for panel in self.panels.each() {
            panel.sync(&mut self.tree, text, &self.state);
        }
        let notice = match self.told_of_what_is_carried() {
            Some(told) => told,
            None if self.notice.is_empty() => what_the_page_does(&self.state),
            None => self.notice.clone(),
        };
        self.read_the_body_on_show(text);
        let presence = presence(&self.state);
        show_status(&mut self.tree, &self.status, Some(&presence), &notice);
        self.synced = true;
        self.awaits_a_layout = true;
    }

    fn name_the_directory_of_the_other_mac(&mut self) {
        if let (Some(host), Some(view)) = (&self.state.far_host, &self.state.view) {
            let place = format!("{host}: {}", view.identity.display());
            if self.place != place {
                header::set_context(&mut self.tree, &self.header, &place);
                surface::name_the_window(&title_with(&place));
                self.place = place;
            }
        }
    }

    /// Asks once for the body that the panel shows, and forgets the one it left.
    fn read_the_body_on_show(&mut self, text: &mut TextStore) {
        let wanted = self.panels.debug.wants_the_body_of();
        let held = self.state.body.as_ref();
        let held = held.map(|body| (body.seq, body.is_finished));
        if wanted == held || (self.state.lost.is_some() && wanted.is_some()) {
            return;
        }
        self.state.body = wanted.map(|(seq, is_finished)| BodyOnShow {
            seq,
            is_finished,
            read: None,
        });
        if let Some((seq, is_finished)) = wanted {
            let tab = self.state.view.as_ref().map_or(0, |view| view.tab);
            let request = Request::ResponseBody { seq };
            let request = if tab == 0 {
                request
            } else {
                request.in_tab(tab)
            };
            if !self.ask(request, Waiting::Body { seq, is_finished }) {
                let read = Some(canned::body(seq));
                self.state.body = Some(BodyOnShow {
                    seq,
                    is_finished,
                    read,
                });
            }
        }
        let debug = &mut self.panels.debug;
        debug.sync(&mut self.tree, text, &self.state);
    }

    fn adapt_layout(&mut self, viewport: Size) {
        let layout = if viewport.width < TWO_PANES_MIN_WINDOW {
            Layout::Only(self.pane)
        } else {
            Layout::Both
        };
        if self.layout == Some(layout) {
            return;
        }
        if self.layout == Some(Layout::Both) {
            let dragged = self
                .tree
                .get::<SplitView>(self.split)
                .and_then(|split| split.sizes().get(1).copied().flatten());
            self.side_width = dragged.unwrap_or(self.side_width);
        }
        self.layout = Some(layout);
        let focused = self.tree.focused();
        let view = match layout {
            Layout::Both => two_panes(self.side_width),
            Layout::Only(_) => Pane::ALL
                .iter()
                .fold(SplitView::horizontal(), |view, &pane| {
                    view.pane(if layout.shows(pane) {
                        SplitPane::flexible()
                    } else {
                        SplitPane::fixed(0.0).collapsed(true)
                    })
                }),
        };
        self.tree.update::<SplitView, _>(self.split, |split, cx| {
            *split = view;
            cx.request_layout();
        });
        self.tree
            .set_hidden(self.page_pane, !layout.shows(Pane::Page));
        self.tree
            .set_hidden(self.side_pane, !layout.shows(Pane::Side));
        self.tree
            .set_hidden(self.pane_switch, layout == Layout::Both);
        let toolbar = &self.panels.toolbar;
        toolbar.offer_sizes(&mut self.tree, layout.shows(Pane::Page));
        let chosen = usize::from(self.pane == Pane::Side);
        self.tree
            .update::<SegmentedControl, _>(self.pane_switch, |switch, cx| {
                switch.set_selected(cx, &[chosen]);
            });
        if focused.is_some_and(|id| self.is_hidden_within(id)) {
            self.tree.set_focus(Some(self.pane_switch));
        }
    }

    fn is_hidden_within(&self, id: WidgetId) -> bool {
        self.tree
            .ancestors(id)
            .any(|ancestor| self.tree.is_hidden(ancestor))
    }

    /// The arrow keys turn the tabs at once, as they do in a tab view.
    fn turns_a_tab(&self, event: &Event) -> bool {
        let focused = self.tree.focused();
        let is_tab = [self.tabs, self.pane_switch].map(Some).contains(&focused);
        is_tab
            && matches!(
                event,
                Event::KeyDown {
                    key: Key::ArrowLeft | Key::ArrowRight,
                    modifiers,
                } if *modifiers == Modifiers::default()
            )
    }

    fn show_tab(&mut self, tab: usize) {
        self.tree
            .update::<SegmentedControl, _>(self.tabs, |tabs, cx| {
                tabs.set_selected(cx, &[tab]);
            });
        self.show_the_chosen_page();
    }

    fn show_the_chosen_page(&mut self) {
        let chosen = chosen_in(&self.tree, self.tabs);
        for (tab, page) in self.side_pages.into_iter().enumerate() {
            self.tree.set_hidden(page, tab != chosen);
        }
    }

    fn show_how_many_wait_for_the_person(&mut self, text: &mut TextStore) {
        let waits = |a: &&Annotation| a.review.progress.waits_for_the_person();
        let annotations = &self.state.feedback.annotations;
        let waiting = annotations.iter().filter(waits).count();
        // A press on a tab would be lost with the control it began on.
        if self.waiting == waiting || self.is_pressed {
            return;
        }
        self.waiting = waiting;
        let tabs = side_tabs(waiting, chosen_in(&self.tree, self.tabs));
        let switch = pane_switch(waiting, self.pane);
        for (id, control) in [(self.tabs, tabs), (self.pane_switch, switch)] {
            self.tree.update::<SegmentedControl, _>(id, |shown, cx| {
                shown.removed(text);
                *shown = control;
                cx.request_layout();
            });
        }
    }

    fn tell_what_the_agent_said(&mut self, before: &Feedback) {
        let listed = &self.state.feedback;
        let news = listed.annotations.iter().filter(|new| {
            let known = before.annotations.iter().find(|a| a.id == new.id);
            let is_new = match known {
                Some(old) => old.review.changed < new.review.changed,
                None => new.review.awaits_a_decision(),
            };
            is_new && new.review.progress.waits_for_the_person()
        });
        let news: Vec<_> = news.collect();
        let notice = match news.as_slice() {
            [] => return,
            [annotation] if annotation.review.awaits_a_decision() => {
                let number = feedback::number_of(listed, annotation.id).unwrap_or_default();
                format!("エージェントが注釈 {number} を付けました。直すかどうかを選んでください")
            }
            several if several.iter().all(|a| a.review.awaits_a_decision()) => format!(
                "エージェントが {} 件の注釈を付けました。直すかどうかを選んでください",
                several.len()
            ),
            [annotation] => {
                let what = match annotation.review.progress {
                    Progress::Asked => "質問",
                    _ => "報告",
                };
                let number = feedback::number_of(listed, annotation.id).unwrap_or_default();
                format!("エージェントから、注釈 {number} の{what}が届きました")
            }
            several => format!(
                "エージェントから {} 件の注釈に返事が届きました",
                several.len()
            ),
        };
        self.say(notice);
    }

    fn ask(&mut self, request: Request, waiting: Waiting) -> bool {
        if can_move_what_the_page_shows(&request) {
            self.give_the_waiting_drops_up();
        }
        let Some(link) = &self.link else {
            return false;
        };
        let id = link.request(request);
        self.pending.replies.insert(id, waiting);
        if let Some(asked) = waiting.asked_in(&mut self.state) {
            *asked = Asked::Open(id);
        }
        true
    }

    fn give_the_waiting_drops_up(&mut self) {
        let mut gave_up = false;
        for carried in self.pending.carried.values_mut() {
            if carried.is_a_waiting_drop() {
                carried.is_given_up = true;
                gave_up = true;
            }
        }
        if gave_up {
            self.say(DROP_GIVEN_UP.into());
        }
        if let Some(moved) = self.pending.move_after_the_drop.take() {
            self.perform(moved);
        }
    }

    fn ask_what_is_new(&mut self) {
        let Some(view) = &self.state.view else {
            return;
        };
        let (console, network, feedback) =
            (view.console_seq, view.network_seq, view.feedback_revision);
        let steps = view.steps.map_or(0, |glance| glance.revision);
        if self.counters.console.starts_asking(console) {
            let after = self.state.console.last().map(|entry| entry.seq);
            let filter = ConsoleFilter {
                after,
                ..Default::default()
            };
            self.ask(Request::Console { filter }, Waiting::Console { after });
        }
        if self.counters.network.starts_asking(network) {
            let after = last_settled(&self.state.network);
            let filter = NetworkFilter {
                after,
                ..Default::default()
            };
            self.ask(Request::Network { filter }, Waiting::Network { after });
        }
        if feedback > self.counters.feedback && !self.pending.has(Waiting::Feedback) {
            self.counters.feedback = feedback;
            self.ask(Request::FeedbackList, Waiting::Feedback);
        }
        if steps > self.counters.steps && !self.pending.has(Waiting::Steps) {
            self.counters.steps = steps;
            self.ask(Request::Steps, Waiting::Steps);
        }
    }

    fn on_link(&mut self, event: LinkEvent) {
        let newest_before = self.pending.newest_feedback(&self.state);
        match event {
            LinkEvent::Connected => {
                let asked_meanwhile = std::mem::take(&mut self.pending.replies);
                let opened = self.state.opened;
                let was_without_a_session = self.state.view.is_none();
                self.forget_requests();
                if was_without_a_session {
                    self.pending.replies = asked_meanwhile;
                    self.state.opened = opened;
                }
                self.notice.clear();
                self.state.lost = None;
                self.state.console.clear();
                self.state.network.clear();
                self.state.body = None;
                self.state.element = None;
                self.state.steps = Steps::default();
                let feedback = std::mem::take(&mut self.state.feedback);
                let is_edited = self.panels.feedback.has_an_edited_prompt(&self.tree);
                if let Some(Ok(draft)) = self.state.prompt.take().filter(|_| is_edited) {
                    self.before_the_loss = Some((feedback, draft));
                }
                self.state.selected = None;
            }
            LinkEvent::Lost { reason } => {
                self.forget_requests();
                self.state.lost = Some(reason);
            }
            LinkEvent::Reply { id, result } => self.on_reply(id, result),
            _ if self.state.lost.is_some() => return,
            LinkEvent::Session(view) => {
                self.follow_the_file_chooser(view.tab, view.file_chooser);
                self.on_view(*view);
            }
            LinkEvent::Frame(meta, bytes) => return self.panels.preview.frame(meta, bytes),
        }
        self.pending.reconcile_freeze(&mut self.state);
        self.pending
            .reconcile_prompt(&mut self.state, newest_before);
        self.ask_what_is_new();
    }

    fn forget_requests(&mut self) {
        self.pending = Pending::default();
        self.counters = Counters::default();
        self.state.view = None;
        self.chooser_to_show = None;
        self.last_choosers.clear();
        self.awaits_a_new_tab = false;
        let is_read = |body: &mut BodyOnShow| body.read.is_some();
        self.state.body = self.state.body.take_if(is_read);
        self.state.connecting = None;
        self.state.appearing = None;
        self.state.mode = Mode::Browse;
        self.state.resized = Asked::Never;
        self.state.added = Asked::Never;
        self.state.inspected = Asked::Never;
        self.state.frozen = Asked::Never;
        self.state.opened = Asked::Never;
        self.state.wish = None;
    }

    fn on_view(&mut self, view: SessionView) {
        if self
            .state
            .view
            .as_ref()
            .is_none_or(|last| view.order() > last.order())
        {
            if view.load == Load::Loaded && self.is_notice_of_a_failed_load {
                self.say(String::new());
            }
            let is_replaying = view.steps.is_some_and(|steps| steps.replaying.is_some());
            let last = self.state.view.replace(view);
            self.follow_the_tab(last.map(|last| (last.tab, last.turn)));
            if is_replaying {
                self.give_the_waiting_drops_up();
            }
        }
    }

    fn follow_the_tab(&mut self, last: Option<(u64, u64)>) {
        let Some(view) = self.state.view.as_ref() else {
            return;
        };
        if last.is_none_or(|last| last == (view.tab, view.turn)) {
            return;
        }
        let is_blank = view.url.is_empty();
        if self.panels.toolbar.composes(&self.tree) {
            self.panels.preview.end_the_session_of_the_input_method();
        }
        self.pending.forget_the_tab_that_was_left(self.state.mode);
        self.counters.console = Counter::default();
        self.counters.network = Counter::default();
        self.counters.steps = 0;
        self.state.console.clear();
        self.state.network.clear();
        self.state.body = None;
        self.state.connecting = None;
        self.state.appearing = None;
        self.state.element = None;
        self.state.steps = Steps::default();
        self.state.mode = Mode::Browse;
        self.state.resized = Asked::Never;
        self.state.inspected = Asked::Never;
        self.state.frozen = Asked::Never;
        self.state.opened = Asked::Never;
        self.state.wish = None;
        self.say(String::new());
        if let Some(taken) = self.panels.preview.leave_the_tab() {
            self.perform(taken);
        }
        if std::mem::take(&mut self.awaits_a_new_tab) && is_blank {
            self.panels.toolbar.edit_address(&mut self.tree);
        }
    }

    fn is_of_another_tab(&self, view: &SessionView) -> bool {
        let shown = self.state.view.as_ref();
        shown.is_some_and(|shown| shown.tab != view.tab)
    }

    fn follow_the_file_chooser(&mut self, tab: u64, chooser: Option<FileChooser>) {
        let is_gone = |shown: &mut (u64, FileChooser)| (shown.0, Some(shown.1)) != (tab, chooser);
        if let Some((of, unseen)) = self.chooser_to_show.take_if(is_gone)
            && of != tab
        {
            self.last_choosers.insert(of, unseen.id - 1);
        }
        let last = self.last_choosers.entry(tab).or_default();
        let Some(chooser) = chooser.filter(|chooser| chooser.id > *last) else {
            return;
        };
        *last = chooser.id;
        let was_open_before_this_window = self.state.view.is_none();
        if chooser.is_for_the_window && !was_open_before_this_window {
            self.chooser_to_show = Some((tab, chooser));
        }
    }

    fn take_the_open_chooser(&mut self) -> Option<(u64, FileChooser)> {
        let view = self.state.view.as_ref();
        let open = view.and_then(|view| view.file_chooser).map(|open| open.id);
        let is_open = |(_, chooser): &(u64, FileChooser)| Some(chooser.id) == open;
        self.chooser_to_show.take().filter(is_open)
    }

    fn answer_the_chooser(&mut self, tab: u64, answer: Request) {
        let request = match tab {
            0 => answer,
            tab => answer.in_tab(tab),
        };
        self.carry_out(vec![Action::Request(request)]);
    }

    fn turn_the_chooser_of_another_mac_away(&mut self) {
        if self.state.host_without_its_noa().is_none() {
            return;
        }
        if let Some((tab, FileChooser { id, .. })) = self.take_the_open_chooser() {
            self.answer_the_chooser(tab, Request::DismissChooser { id });
            self.say(NO_FILES_TO_ANOTHER_MAC.into());
        }
    }

    fn on_reply(&mut self, id: u64, result: Result<Reply>) {
        let Some(waiting) = self.pending.replies.remove(&id) else {
            return;
        };
        match waiting {
            Waiting::Console { .. } => self.counters.console.asking = false,
            Waiting::Network { .. } => self.counters.network.asking = false,
            Waiting::Connection if !self.pending.has(waiting) => self.state.connecting = None,
            Waiting::Appearance if !self.pending.has(waiting) => self.state.appearing = None,
            Waiting::OfTheSession if result.is_err() => self.awaits_a_new_tab = false,
            _ => {}
        }
        if let Some(asked) = waiting.asked_in(&mut self.state)
            && *asked == Asked::Open(id)
        {
            let is_typed = waiting == Waiting::TypedAddress;
            *asked = match &result {
                Err(error) if is_typed && ends_an_accepted_open(error) => Asked::Done(id),
                Err(_) => Asked::Refused(id),
                Ok(_) => Asked::Done(id),
            };
        }
        if waiting.is_a_change_of_marks() {
            self.on_change_of_marks(id, result.is_ok());
        }
        match (waiting, result) {
            (Waiting::Console { after }, Ok(Reply::Console(new))) => {
                follow(&mut self.state.console, after, new, |e| e.seq, MAX_CONSOLE);
            }
            (Waiting::Network { after }, Ok(Reply::Network(new))) => {
                follow(&mut self.state.network, after, new, |e| e.seq, MAX_NETWORK);
            }
            (Waiting::Feedback | Waiting::FeedbackBeforeAdd, Ok(Reply::Feedback(feedback))) => {
                if feedback.revision >= self.pending.newest_feedback(&self.state) {
                    self.counters.feedback = feedback.revision;
                    let before = self.state.feedback.clone();
                    Pending::reconcile_list(&mut self.state, waiting, feedback);
                    self.tell_what_the_agent_said(&before);
                    if let Some((listed, draft)) = self.before_the_loss.take()
                        && listed == self.state.feedback
                        && self.state.prompt.is_none()
                    {
                        self.state.prompt = Some(Ok(draft));
                    }
                }
            }
            (
                Waiting::Prompt {
                    newest_before,
                    was_outdated_once,
                },
                result,
            ) => self.on_prompt(id, newest_before, was_outdated_once, result),
            (Waiting::Freeze, result) => self.on_freeze(result),
            (Waiting::Trial, result) => self.on_tried(result),
            (Waiting::FreezeGivenUp, Ok(Reply::Session(frozen))) => {
                self.unfreeze((frozen.tab, frozen.target), false)
            }
            (Waiting::FreezeGivenUp, _) => {}
            (Waiting::Steps, Ok(Reply::Steps(steps))) => {
                let last = std::mem::replace(&mut self.state.steps, *steps);
                if newest_act_of_an_agent(&self.state.steps) > newest_act_of_an_agent(&last) {
                    self.give_the_waiting_drops_up();
                }
            }
            (Waiting::Body { seq, is_finished }, result) => {
                let is_it = |body: &&mut BodyOnShow| {
                    (body.seq, body.is_finished) == (seq, is_finished) && body.read.is_none()
                };
                if let Some(body) = self.state.body.as_mut().filter(is_it) {
                    body.read = Some(result.and_then(|reply| match reply {
                        Reply::ResponseBody(read) => Ok(*read),
                        _ => Err(Error::new(ErrorCode::Unavailable, "応答の形式が違います")),
                    }));
                }
            }
            (Waiting::Element { .. }, Ok(Reply::Element(element))) => {
                self.state.element = Some(*element);
            }
            (
                Waiting::Annotation {
                    after,
                    editing,
                    select,
                    ..
                },
                Ok(Reply::Annotation(annotation)),
            ) => {
                if let Some(request) = self.pending.annotation_succeeded(
                    &mut self.state,
                    annotation.id,
                    editing,
                    after,
                    select,
                ) {
                    self.ask(request, Waiting::Feedback);
                }
            }
            (_, Ok(Reply::Session(view))) if self.is_of_another_tab(&view) => {}
            (_, Ok(Reply::Session(view))) => self.on_view(*view),
            (_, Ok(Reply::Copied(text))) if !text.is_empty() => {
                self.tree.clipboard().write_text(&text);
            }
            (_, Ok(_)) => {}
            (
                Waiting::Element {
                    is_of_a_selector: true,
                },
                Err(error),
            ) => {
                self.say(error.message);
                self.is_notice_of_a_selector = true;
            }
            (
                Waiting::Element {
                    is_of_a_selector: false,
                }
                | Waiting::Other {
                    is_deliberate: false,
                },
                Err(_),
            ) => {}
            (Waiting::Annotation { was_left: true, .. }, Err(error)) => self.say(format!(
                "前のタブに付けていた注釈は追加されませんでした: {error}"
            )),
            (_, Err(error)) => {
                self.say(error.message);
                self.is_notice_of_a_failed_load = error.code == ErrorCode::LoadFailed;
            }
        }
    }

    fn on_freeze(&mut self, result: Result<Reply>) {
        let is_given_up = self.state.mode == Mode::Browse;
        match result {
            Ok(Reply::Session(frozen)) => {
                let target = frozen.target;
                let shown = (frozen.tab, target);
                self.on_view(*frozen);
                let is_on_show = |view: &SessionView| view.target == target;
                if !self.state.view.as_ref().is_some_and(is_on_show) {
                    self.state.mode = Mode::Browse;
                } else if is_given_up {
                    self.unfreeze(shown, false);
                }
            }
            Err(error) if !is_given_up => {
                self.state.mode = Mode::Browse;
                self.say(error.message);
            }
            _ => {}
        }
    }

    fn ask_for_a_prompt(&mut self, was_outdated_once: bool) -> bool {
        let newest_before = self.pending.newest_feedback(&self.state);
        self.ask(
            Request::FeedbackPrompt,
            Waiting::Prompt {
                newest_before,
                was_outdated_once,
            },
        )
    }

    fn say(&mut self, notice: String) {
        self.notice = notice;
        self.is_notice_of_a_selector = false;
        self.is_notice_of_a_failed_load = false;
    }

    fn on_change_of_marks(&mut self, id: u64, is_stored: bool) {
        let pending = &mut self.pending;
        if is_stored {
            pending.last_stored_change = pending.last_stored_change.max(id);
            pending.count_outdated_prompts_anew();
            let lacks_the_change = pending.last_answered_prompt < id;
            let ends_the_prompt = self.state.prompt.is_some() && lacks_the_change;
            let was_waiting = std::mem::take(&mut pending.has_an_outdated_prompt_behind_changes);
            if ends_the_prompt {
                self.state.prompt = None;
            }
            if was_waiting || (ends_the_prompt && !pending.has_a_prompt_under_way()) {
                self.ask_for_a_prompt(false);
            }
        } else if pending.has_an_outdated_prompt_behind_changes
            && !pending.has_an_open_change_of_marks()
        {
            pending.has_an_outdated_prompt_behind_changes = false;
            self.state.prompt = Some(Err(changed_again()));
        }
    }

    fn on_prompt(
        &mut self,
        id: u64,
        newest_before: u64,
        was_outdated_once: bool,
        result: Result<Reply>,
    ) {
        let pending = &mut self.pending;
        if let Ok(Reply::Prompt(draft)) = &result {
            pending.composed_feedback = pending.composed_feedback.max(draft.revision);
        }
        if id < pending.last_stored_change {
            self.ask_for_a_prompt(false);
            return;
        }
        pending.last_answered_prompt = id;
        let newest = pending.newest_feedback(&self.state);
        self.state.prompt = match result {
            Ok(Reply::Prompt(draft)) if draft.revision >= newest => Some(Ok(draft)),
            Ok(Reply::Prompt(_)) if !was_outdated_once => {
                self.ask_for_a_prompt(true);
                None
            }
            Ok(Reply::Prompt(_)) if pending.has_an_open_change_of_marks() => {
                pending.has_an_outdated_prompt_behind_changes = true;
                None
            }
            Ok(Reply::Prompt(_)) => Some(Err(changed_again())),
            Ok(_) => Some(Err(Error::new(
                ErrorCode::Unavailable,
                "プロンプトを受け取れませんでした",
            ))),
            Err(_) if newest_before < newest => {
                self.ask_for_a_prompt(was_outdated_once);
                None
            }
            Err(error) => Some(Err(error)),
        };
    }

    fn perform(&mut self, action: Action) {
        let mut carried = self.pending.carried.values();
        if moves_the_pointer(&action) && carried.any(Carried::is_a_waiting_drop) {
            self.pending.move_after_the_drop = Some(action);
            return;
        }
        if let (Some(porter), Action::Request(request)) = (&self.porter, &action)
            && let Some(cargo) = Cargo::of(request)
        {
            let id = porter.carry(cargo);
            let carried = Carried {
                request: request.clone(),
                is_given_up: false,
            };
            self.pending.carried.insert(id, carried);
            return;
        }
        self.perform_at_once(action);
    }

    fn told_of_what_is_carried(&self) -> Option<String> {
        let pending = &self.pending;
        let slow = pending.slow.filter(|id| pending.carried.contains_key(id))?;
        let mut waiting = pending.carried.range(slow..).map(|(_, carried)| carried);
        let carried = waiting.find(|carried| !carried.is_given_up)?;
        let host = self.state.far_host.as_ref()?;
        Some(match Cargo::of(&carried.request)? {
            Cargo::Files(files) => {
                format!("{host} へファイルを送っています（{} 件）", files.len())
            }
            Cargo::Browser(_) => format!("{host} でブラウザの場所を確かめています"),
        })
    }

    fn hear_the_porter(&mut self) {
        let news = self.porter.as_ref().map(Porter::poll);
        for news in news.unwrap_or_default() {
            match news {
                PorterNews::IsSlow(id) => self.pending.slow = Some(id),
                PorterNews::Done { id, paths } => self.on_carried(id, paths),
            }
        }
    }

    fn on_carried(&mut self, id: u64, paths: Result<Vec<PathBuf>>) {
        let Some(carried) = self.pending.carried.remove(&id) else {
            return self.say("接続が切れたため、ページには何も渡していません".into());
        };
        if carried.is_given_up {
            if !self.pending.carried.values().any(Carried::is_a_drop) {
                self.say(DROP_GIVEN_UP.into());
            }
            return;
        }
        let moved = self.pending.move_after_the_drop.take();
        let mut request = carried.request;
        match paths {
            Ok(paths) => {
                name_the_paths_of_the_host(&mut request, paths);
                self.perform_at_once(Action::Request(request));
            }
            Err(error) => {
                let failed = match Cargo::of(&request) {
                    Some(Cargo::Browser(_)) => "ブラウザの場所を確かめられませんでした",
                    _ => "ファイルをページに渡せませんでした",
                };
                if let Some(dismissal) = dismissal_of_the_chooser(&request) {
                    self.perform_at_once(Action::Request(dismissal));
                }
                self.say(format!("{failed}: {error}"));
            }
        }
        if let Some(moved) = moved {
            self.perform(moved);
        }
    }

    fn perform_at_once(&mut self, action: Action) {
        if action == Action::SetMode(self.state.mode) {
            return;
        }
        self.pending.supersede(&action);
        let is_deliberate = action.is_deliberate();
        let is_of_a_selector = action.is_about_a_selector();
        if is_of_a_selector && self.is_notice_of_a_selector {
            self.say(String::new());
        }
        match action {
            Action::Request(request) => {
                self.awaits_a_new_tab |= matches!(request, Request::TabNew { .. });
                let newest_before = self.pending.newest_feedback(&self.state);
                let shown = self.state.view.as_ref().map(|view| view.tab);
                let waiting = match request.inside() {
                    _ if matches!(&request, Request::InTab { tab, .. } if Some(*tab) != shown) => {
                        Waiting::Other {
                            is_deliberate: false,
                        }
                    }
                    _ if matches!(request, Request::Open { .. }) => Waiting::TypedAddress,
                    Request::FeedbackList => Waiting::Feedback,
                    Request::FeedbackPrompt => Waiting::Prompt {
                        newest_before,
                        was_outdated_once: false,
                    },
                    Request::Inspect { .. } => Waiting::Element { is_of_a_selector },
                    Request::Steps
                    | Request::StepsReplay { .. }
                    | Request::StepsStop
                    | Request::StepsClear => Waiting::Steps,
                    Request::SetConnection { connection } => {
                        self.state.connecting = Some(*connection);
                        Waiting::Connection
                    }
                    Request::SetAppearance { colors, motion } => {
                        let last = self.state.appearance();
                        self.state.appearing = Some(last.with(*colors, *motion));
                        Waiting::Appearance
                    }
                    Request::SetViewport { .. } | Request::Resize { .. } => Waiting::Resize,
                    Request::FeedbackAdd { .. } => Waiting::Annotation {
                        after: newest_before,
                        editing: None,
                        select: true,
                        was_left: false,
                    },
                    Request::FeedbackEdit { id, .. } => Waiting::Annotation {
                        after: newest_before,
                        editing: Some(*id),
                        select: true,
                        was_left: false,
                    },
                    Request::FeedbackDelete { .. } => Waiting::Deletion,
                    Request::FeedbackHand { .. }
                    | Request::FeedbackReply { .. }
                    | Request::FeedbackChoose { .. }
                    | Request::FeedbackAccept { .. }
                    | Request::FeedbackDecide { .. }
                    | Request::FeedbackPutAway { .. } => Waiting::Review,
                    Request::FeedbackClear
                    | Request::TabNew { .. }
                    | Request::TabSelect { .. }
                    | Request::TabClose { .. } => Waiting::OfTheSession,
                    _ => Waiting::Other { is_deliberate },
                };
                if !self.ask(request, waiting) && (is_deliberate || is_of_a_selector) {
                    self.state.connecting = None;
                    self.state.appearing = None;
                    self.say(SENT_NOTHING_IN_A_DEMO.into());
                }
            }
            Action::FrameTaken(seq) => {
                if let Some(link) = &self.link {
                    link.frame_taken(seq);
                }
            }
            Action::SetMode(mode) => self.set_mode(mode),
            Action::Select(annotation) => {
                let is_another = self.state.selected != annotation;
                self.state.selected = annotation;
                let is_undecided = |a: &Annotation| a.review.awaits_a_decision();
                if is_another
                    && self.state.mode == Mode::Browse
                    && self.state.chosen().is_some_and(is_undecided)
                {
                    self.state.still = annotation.map(|id| (id, StillSide::Before));
                }
                let of_another = |trial: &Trial| Some(trial.annotation) != annotation;
                if self.state.trial().is_some_and(of_another) {
                    self.try_on(None);
                }
            }
            Action::Try(trial) => {
                let option = |trial: Option<&Trial>| trial.map(|trial| trial.option);
                if option(self.state.trial()) != option(trial.as_ref()) {
                    self.pane = Pane::Page;
                }
                self.try_on(trial);
            }
            Action::Show(side) => {
                self.state.still = self.state.selected.zip(side);
                if side.is_some() {
                    self.pane = Pane::Page;
                }
            }
            Action::Copy(copied) => {
                self.tree.clipboard().write_text(&copied);
                self.say("コピーしました".into());
            }
            Action::Notice(notice) => self.say(notice),
            Action::Reconnect => match &self.link {
                Some(link) => link.reconnect(),
                None => self.say(SENT_NOTHING_IN_A_DEMO.into()),
            },
        }
    }

    /// Asks for one trial at a time, and after it for the newest of what was wanted meanwhile.
    fn try_on(&mut self, trial: Option<Trial>) {
        self.state.wish = Some(trial.clone());
        if self.pending.has(Waiting::Trial) {
            return;
        }
        if !self.ask(Request::FeedbackTry { trial }, Waiting::Trial) {
            self.state.wish = None;
            self.say(SENT_NOTHING_IN_A_DEMO.into());
        }
    }

    fn on_tried(&mut self, result: Result<Reply>) {
        match result {
            Ok(Reply::Session(view)) => {
                let on_the_page = view.trial.clone();
                if !self.is_of_another_tab(&view) {
                    self.on_view(*view);
                }
                match self.state.wish.take() {
                    Some(wish) if wish != on_the_page => self.try_on(wish),
                    _ => {}
                }
            }
            Ok(_) => self.state.wish = None,
            Err(error) => {
                self.state.wish = None;
                self.say(error.message);
            }
        }
    }

    fn carry_out(&mut self, actions: Vec<Action>) {
        if actions.iter().any(Action::is_deliberate) {
            self.notice.clear();
        }
        for action in actions {
            self.perform(action);
        }
    }

    fn act_on(&mut self, message: &Message) {
        if message.source == self.pane_switch
            && let Some(SelectionChanged(chosen)) = message.downcast_ref::<SelectionChanged>()
            && let Some(&pane) = Pane::ALL.get(*chosen)
        {
            self.pane = pane;
            return;
        }
        if message.source == self.tabs {
            self.show_the_chosen_page();
            return;
        }
        let mut actions = Vec::new();
        for panel in self.panels.each() {
            actions.extend(panel.handle(message, &mut self.tree, &self.state));
        }
        self.carry_out(actions);
    }

    fn handle_messages(&mut self, text: &mut TextStore) -> bool {
        let messages = self.tree.take_messages();
        let has_any = !messages.is_empty();
        for message in messages {
            self.handle(message, text);
        }
        has_any
    }

    fn lay_out(&mut self, viewport: Size, text: &mut TextStore) -> bool {
        let mut changed = self.tree.prepare(viewport, text).is_some();
        while self.handle_messages(text) {
            changed |= self.tree.prepare(viewport, text).is_some();
        }
        changed
    }

    fn wake_the_panels(&mut self, text: &mut TextStore) {
        let mut actions = Vec::new();
        for panel in self.panels.each() {
            actions.extend(panel.woken(&mut self.tree, &self.state));
        }
        for action in actions {
            let is_a_prompt = action == Action::Request(Request::FeedbackPrompt);
            let is_settled = matches!(self.state.prompt, Some(Err(_)));
            if !(is_a_prompt && (is_settled || self.pending.has_a_prompt_under_way())) {
                self.perform(action);
            }
        }
        self.sync(text);
    }

    fn set_mode(&mut self, mode: Mode) {
        self.state.mode = mode;
        match mode {
            Mode::Annotate => self.begin_annotating(),
            Mode::Browse => self.end_annotating(),
        }
    }

    fn begin_annotating(&mut self) {
        self.show_tab(FEEDBACK_TAB);
        if !self.pending.has(Waiting::Freeze) {
            self.ask(Request::Freeze, Waiting::Freeze);
        }
    }

    fn end_annotating(&mut self) {
        let shown = self.state.view.as_ref().map(|view| (view.tab, view.target));
        if let Some(shown) = shown.filter(|_| !self.pending.has(Waiting::Freeze)) {
            self.unfreeze(shown, true);
        }
    }

    fn unfreeze(&mut self, (tab, target): (u64, u64), is_deliberate: bool) {
        let end = Request::Unfreeze.at(target);
        let end = if tab == 0 { end } else { end.in_tab(tab) };
        self.ask(end, Waiting::Other { is_deliberate });
    }

    fn follow_the_end_of_a_composition(&self) {
        let preview = &self.panels.preview;
        if preview.has_ended_a_composition() {
            preview.end_the_session_of_the_input_method();
        }
    }
}

impl Screen for WebPreview {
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
        self.act_on(&message);
        self.sync(text);
    }

    fn take_file_dialogs(&mut self) -> Vec<FileDialogRequest> {
        let to_show = self.take_the_open_chooser();
        let dialogs = to_show.into_iter().map(|(tab, chooser)| {
            self.choosers_on_show.push_back((tab, chooser.id));
            let title = if chooser.multiple {
                "ページに渡すファイルを選択"
            } else {
                "ページに渡すファイルを 1 件選択"
            };
            FileDialogRequest {
                save: false,
                title: title.into(),
                file_name: String::new(),
                filters: Vec::new(),
            }
        });
        dialogs.collect()
    }

    fn file_dialog_finished(&mut self, result: FileDialogResult, text: &mut TextStore) {
        let Some((tab, id)) = self.choosers_on_show.pop_front() else {
            return;
        };
        let request = match result {
            FileDialogResult::Opened(files) => Request::Upload {
                to: UploadTo::Chooser(id),
                files,
            },
            FileDialogResult::Saved(_) | FileDialogResult::Cancelled => {
                Request::DismissChooser { id }
            }
        };
        self.answer_the_chooser(tab, request);
        self.sync(text);
    }

    fn dispatch(&mut self, event: Event, text: &mut TextStore) {
        let event = match event {
            Event::DragOver {
                data: DragData::Files(_),
                ..
            } if self.state.host_without_its_noa().is_some() => return,
            Event::Drop {
                data: DragData::Files(_),
                ..
            } if self.state.host_without_its_noa().is_some() => {
                self.say(NO_FILES_TO_ANOTHER_MAC.into());
                return self.sync(text);
            }
            Event::Drop {
                pos,
                data: data @ DragData::Files(_),
            } => {
                // winit 0.30 on macOS reports no pointer moves while files are dragged.
                let pos = self.panels.preview.pointer_in_the_window().unwrap_or(pos);
                let data_over = data.clone();
                self.tree.dispatch(
                    Event::DragOver {
                        pos,
                        data: data_over,
                    },
                    text,
                );
                Event::Drop { pos, data }
            }
            event => event,
        };
        if let Some(composed) = composition_that_a_press_ends(&event, &self.tree) {
            self.dispatch(Event::Text(composed), text);
            self.panels.preview.end_the_session_of_the_input_method();
        }
        if reaches_the_panels_first(&event) {
            let mut actions = Vec::new();
            for panel in self.panels.each() {
                actions.extend(panel.before_input(&event, &mut self.tree, &self.state));
            }
            self.carry_out(actions);
            self.sync(text);
        }
        match event {
            Event::KeyDown { .. } => self.panels.feedback.by_keyboard = true,
            Event::PointerDown { .. } => {
                self.panels.feedback.by_keyboard = false;
                self.is_pressed = true;
            }
            Event::PointerUp { .. } => self.is_pressed = false,
            _ => {}
        }
        let turns_a_tab = self.turns_a_tab(&event);
        self.tree.dispatch(event, text);
        if turns_a_tab {
            let (key, modifiers) = (Key::Space, Modifiers::default());
            self.tree.dispatch(Event::KeyDown { key, modifiers }, text);
        }
        self.handle_messages(text);
        self.after_input();
        if !self.is_pressed {
            self.show_how_many_wait_for_the_person(text);
        }
        self.follow_the_end_of_a_composition();
    }

    fn woken(&mut self, text: &mut TextStore) {
        let events = self
            .link
            .as_ref()
            .map(|link| link.poll())
            .unwrap_or_default();
        let mut taken = None;
        for event in events {
            self.on_link(event);
            let preview = &mut self.panels.preview;
            let dropped = preview.drop_the_frame_of_a_page_that_is_gone(&self.state);
            let is_connected = self.state.view.is_some();
            taken = dropped.or(taken.filter(|_| is_connected));
            self.sync(text);
        }
        if let Some(taken) = taken {
            self.perform(taken);
        }
        self.hear_the_porter();
        self.turn_the_chooser_of_another_mac_away();
        self.wake_the_panels(text);
    }

    fn needs_update(&self, viewport: Size) -> bool {
        self.awaits_a_layout
            || self.tree.needs_update(viewport)
            || self.tree.wants_animation_frame()
    }

    fn prepare(&mut self, viewport: Size, text: &mut TextStore) -> bool {
        self.follow_the_end_of_a_composition();
        if !self.synced {
            self.sync(text);
        }
        self.adapt_layout(viewport);
        let toolbar = &self.panels.toolbar;
        toolbar.keep_a_composition_without_the_focus(&mut self.tree);
        for panel in self.panels.each() {
            panel.before_layout(&self.tree);
        }
        let mut changed = self.lay_out(viewport, text);
        for _ in 0..HEADER_FIT_PASSES {
            if !header::fit(&mut self.tree, &self.header) {
                break;
            }
            changed |= self.lay_out(viewport, text);
        }
        if self.panels.preview.tell_the_scale(&mut self.tree) {
            changed |= self.lay_out(viewport, text);
        }
        if self.panels.feedback.fit(&mut self.tree) {
            changed |= self.lay_out(viewport, text);
        }
        if self.panels.feedback.bring_up_the_talk(&mut self.tree) {
            changed |= self.lay_out(viewport, text);
        }
        for panel in self.panels.each() {
            panel.placed(&self.tree);
        }
        self.awaits_a_layout = false;
        changed
    }
}

fn whole() -> LayoutSize<noa_gpui_core::style::Dimension> {
    LayoutSize {
        width: percent(1.0),
        height: percent(1.0),
    }
}

fn column() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        size: whole(),
        ..Default::default()
    })
    .clip(true)
}

fn side_page() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize::length(0.0),
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        ..Default::default()
    })
    .clip(true)
}

fn two_panes(side_width: f32) -> SplitView {
    SplitView::horizontal()
        .pane(SplitPane::flexible().min(PAGE_MIN))
        .pane(SplitPane::fixed(side_width).min(SIDE_MIN))
}

fn last_settled(entries: &[NetworkEntry]) -> Option<u64> {
    entries
        .iter()
        .take_while(|entry| entry.duration_ms.is_some() || entry.failure.is_some())
        .last()
        .map(|entry| entry.seq)
}

fn follow<T>(
    entries: &mut Vec<T>,
    after: Option<u64>,
    new: Vec<T>,
    seq: impl Fn(&T) -> u64,
    most: usize,
) {
    entries.retain(|entry| after.is_some_and(|after| seq(entry) <= after));
    entries.extend(new);
    entries.drain(..entries.len().saturating_sub(most));
}

fn presence(state: &UiState) -> Presence {
    if state.demo {
        return Presence::demo("サンプルデータ。ブラウザは起動しません");
    }
    if let Some(reason) = &state.lost {
        let reason = match &state.far_host {
            Some(host) => format!("{host}: {reason}"),
            None => reason.clone(),
        };
        return Presence::new("接続が切れました", Tone::Critical, reason);
    }
    let Some(view) = &state.view else {
        return Presence::new("接続中…", Tone::Neutral, "");
    };
    let browser = view.browser.as_deref().unwrap_or_default();
    match &view.phase {
        Phase::Starting => Presence::new("起動中…", Tone::Neutral, browser),
        Phase::Ready => presence_of_a_page(view),
        Phase::NoBrowser { .. } => Presence::new("ブラウザなし", Tone::Warning, ""),
        Phase::Crashed { .. } => Presence::new("異常終了", Tone::Critical, browser),
        Phase::Closed { .. } => Presence::new("終了", Tone::Neutral, ""),
    }
}

fn presence_of_a_page(view: &SessionView) -> Presence {
    let connection = match view.connection {
        Connection::Online => None,
        Connection::Slow4g => Some(("低速 4G を再現中", "低速 4G")),
        Connection::Slow3g => Some(("3G を再現中", "3G")),
        Connection::Offline => Some(("オフラインを再現中", "オフライン")),
    };
    let mut told = view.appearance.told();
    let word = match connection {
        Some((word, _)) if told.is_empty() => word,
        Some(_) => "回線と表示条件を再現中",
        None if told.is_empty() => {
            let browser = view.browser.as_deref().unwrap_or_default();
            return Presence::new("プレビュー中", Tone::Neutral, browser);
        }
        None => "表示条件を再現中",
    };
    told.extend(connection.map(|(_, name)| name));
    Presence::new(word, Tone::Warning, told.join("、"))
}

fn gives_a_freeze_up(state: &UiState) -> bool {
    state.mode == Mode::Browse && matches!(state.frozen, Asked::Open(_))
}

fn told_of_a_trial(state: &UiState) -> Option<String> {
    let told = match (state.wish.is_some(), state.trial()) {
        (true, None) => "案を外しています".into(),
        (true, Some(trial)) => format!("案 {} をページに当てています", trial.option),
        (false, trial) => format!(
            "案 {} を試しています。ソースは変わっていません",
            trial?.option
        ),
    };
    Some(told)
}

fn newest_act_of_an_agent(steps: &Steps) -> Option<u64> {
    let mut newest_first = steps.steps.iter().rev();
    let act = newest_first.find(|step| step.by == Speaker::Agent)?;
    Some(act.seq)
}

fn what_the_page_does(state: &UiState) -> String {
    let Some(view) = &state.view else {
        return String::new();
    };
    if view.phase == Phase::Ready
        && let Some(Replayed { done, of }) = view.steps.and_then(|steps| steps.replaying)
    {
        return format!("手順をたどっています（{done}/{of}）。ページを操作すると止まります");
    }
    if (&view.phase, &view.load) == (&Phase::Ready, &Load::Loaded)
        && state.mode == Mode::Browse
        && !gives_a_freeze_up(state)
        && let Some(told) = told_of_a_trial(state)
    {
        return told;
    }
    match (&view.phase, &view.load) {
        (Phase::NoBrowser { searched }, _) => {
            format!(
                "ブラウザが見つかりません。探した場所: {}",
                searched.join("、")
            )
        }
        (Phase::Crashed { reason }, _) => reason.clone(),
        (Phase::Closed { reason }, _) => format!("プレビューを終了しました: {reason}"),
        (Phase::Starting, _) => "ブラウザを起動しています".into(),
        (Phase::Ready, Load::Failed { reason }) => {
            format!("ページを読み込めませんでした: {reason}")
        }
        (Phase::Ready, _) if gives_a_freeze_up(state) => "注釈の取り消しを待っています".into(),
        (Phase::Ready, Load::Loading) => "ページを読み込んでいます".into(),
        (Phase::Ready, _) if state.mode == Mode::Annotate && view.frozen.is_some() => {
            "注釈モード: ページは止まっています".into()
        }
        (Phase::Ready, _) if state.mode == Mode::Annotate => "ページの停止を待っています".into(),
        (Phase::Ready, Load::Blank) => "アドレスを入力してください".into(),
        (Phase::Ready, Load::Loaded) => match state.steps.steps.last() {
            Some(step) if step.by == Speaker::Agent && !step.deed.begins_a_run() => {
                let what = [step.deed.told(), step.target()];
                format!("エージェントの操作: {}", what.join(" ").trim_end())
            }
            _ => view.title.clone(),
        },
    }
}

mod canned {
    use std::sync::Arc;

    use web_preview::error::{Error, ErrorCode, Result};
    use web_preview::model::{
        Annotation, ConsoleEntry, ConsoleSource, CssRect, ElementInfo, Feedback, FrameMeta,
        FrozenFrame, Header, ImageFormat, Level, Load, Mark, NetworkEntry, Phase, PromptDraft,
        ResponseBody, SessionView, TabView, Viewport,
    };
    use web_preview::proposal::{Adjustment, Proposal, Trial};
    use web_preview::review::{After, Progress, Review, Said, Speaker};
    use web_preview::steps::{
        Deed, Obstacle, Replay, ReplayState, Replayed, Span, Step, StepElement, StepOutcome, Steps,
    };
    use web_preview::wire::Button;

    use super::Demo;
    use super::panel::{Asked, Mode, Side, UiState};

    pub(super) const IDENTITY: &str = "/Users/demo/src/shop";
    const URL: &str = "http://localhost:3000/items";
    const TITLE: &str = "サンプルストア";
    const FROZEN: u64 = 1;
    const BUTTON: CssRect = CssRect {
        x: 80.0,
        y: 420.0,
        width: 240.0,
        height: 56.0,
    };
    const CARDS: CssRect = CssRect {
        x: 80.0,
        y: 540.0,
        width: 1120.0,
        height: 200.0,
    };

    pub(super) fn state(demo: Demo) -> UiState {
        let shows_a_page = matches!(
            demo,
            Demo::Preview
                | Demo::Debug
                | Demo::Feedback
                | Demo::Review
                | Demo::Options
                | Demo::Steps
                | Demo::Raised
        );
        let annotates = demo == Demo::Feedback;
        let is_annotated = annotates || matches!(demo, Demo::Review | Demo::Options | Demo::Raised);
        UiState {
            far_host: None,
            view: Some(view(demo)),
            lost: None,
            mode: if annotates {
                Mode::Annotate
            } else {
                Mode::Browse
            },
            demo: true,
            can_show_pages: true,
            console: if shows_a_page { console() } else { Vec::new() },
            network: match demo {
                Demo::Failed => vec![refused_page()],
                _ if shows_a_page => network(),
                _ => Vec::new(),
            },
            element: (demo == Demo::Debug).then(button),
            steps: match demo {
                Demo::Steps => steps(),
                _ => Steps::default(),
            },
            feedback: match demo {
                Demo::Feedback => feedback(),
                Demo::Review => reviewed(),
                Demo::Options => offered(),
                Demo::Raised => raised(),
                _ => Feedback::default(),
            },
            prompt: is_annotated.then(|| Ok(prompt())),
            selected: is_annotated.then_some(match demo {
                Demo::Options => 2,
                Demo::Raised => 4,
                _ => 1,
            }),
            still: match demo {
                Demo::Review => Some((1, Side::After)),
                Demo::Raised => Some((4, Side::Before)),
                _ => None,
            },
            body: None,
            connecting: None,
            appearing: None,
            wish: None,
            resized: Asked::Never,
            added: Asked::Never,
            inspected: Asked::Never,
            frozen: Asked::Never,
            opened: Asked::Never,
            wake: Arc::new(|| {}),
        }
    }

    fn view(demo: Demo) -> SessionView {
        let phase = match demo {
            Demo::Missing => Phase::NoBrowser {
                searched: vec!["/Applications".into(), "~/Applications".into()],
            },
            Demo::Crashed => Phase::Crashed {
                reason: "ブラウザが終了しました（シグナル 9）".into(),
            },
            _ => Phase::Ready,
        };
        let load = match demo {
            Demo::Missing => Load::Blank,
            Demo::Failed => Load::Failed {
                reason: "net::ERR_CONNECTION_REFUSED（接続を拒否されました）".into(),
            },
            _ => Load::Loaded,
        };
        let missing = demo == Demo::Missing;
        SessionView {
            appearance: Default::default(),
            now: None,
            load_since: None,
            connection: Default::default(),
            agent_waits: Some(matches!(demo, Demo::Review | Demo::Options | Demo::Raised)),
            steps: None,
            trial: (demo == Demo::Options).then(|| Trial {
                annotation: 2,
                option: 2,
                values: vec![28.0, 12.0],
            }),
            revision: 1,
            identity: IDENTITY.into(),
            phase,
            browser: (!missing).then(|| "Chrome/159.0.8154.113".into()),
            url: if missing { "" } else { URL }.into(),
            title: if matches!(demo, Demo::Missing | Demo::Failed) {
                ""
            } else {
                TITLE
            }
            .into(),
            load,
            can_go_back: !missing,
            can_go_forward: false,
            viewport: Viewport {
                custom: demo == Demo::Preview,
                ..Viewport::DESKTOP
            },
            frozen: (demo == Demo::Feedback).then(frozen),
            console_seq: 4,
            network_seq: 4,
            feedback_revision: 2,
            live: 1,
            target: 1,
            file_chooser: None,
            recording: None,
            tab: 1,
            turn: 0,
            tabs: tabs(demo),
        }
    }

    fn tabs(demo: Demo) -> Vec<TabView> {
        let tab = |id: u64, title: &str, url: &str| TabView {
            appearance: Default::default(),
            id,
            opener: (id > 1).then_some(1),
            is_active: id == 1,
            is_frozen: id == 1 && demo == Demo::Feedback,
            is_down: false,
            url: url.into(),
            title: title.into(),
            load: Load::Loaded,
            viewport: Viewport::DESKTOP,
            connection: Default::default(),
        };
        match demo {
            Demo::Preview => vec![
                tab(1, TITLE, URL),
                tab(2, "お支払い", "http://localhost:3000/pay"),
                tab(
                    3,
                    "管理画面: 注文の一覧と在庫の状況",
                    "http://localhost:3001/",
                ),
            ],
            Demo::Debug
            | Demo::Feedback
            | Demo::Review
            | Demo::Options
            | Demo::Steps
            | Demo::Raised => {
                vec![tab(1, TITLE, URL)]
            }
            Demo::Missing | Demo::Crashed | Demo::Failed => Vec::new(),
        }
    }

    fn console() -> Vec<ConsoleEntry> {
        [
            (
                Level::Info,
                ConsoleSource::Console,
                "商品を 12 件読み込みました",
                18,
                9,
            ),
            (
                Level::Debug,
                ConsoleSource::Console,
                "cache hit: /api/items",
                31,
                5,
            ),
            (
                Level::Warning,
                ConsoleSource::Browser,
                "画像に width と height がありません",
                44,
                1,
            ),
            (
                Level::Error,
                ConsoleSource::Exception,
                "TypeError: Cannot read properties of undefined (reading 'price')",
                72,
                21,
            ),
        ]
        .into_iter()
        .zip(1..)
        .map(|((level, source, text, line, column), seq)| ConsoleEntry {
            seq,
            level,
            source,
            text: text.into(),
            url: Some("http://localhost:3000/assets/app.js".into()),
            line: Some(line),
            column: Some(column),
            at_ms: 1_798_000_000_000 + seq * 40,
        })
        .collect()
    }

    fn request(seq: u64, path: &str, kind: &str, mime: &str, status: u16) -> NetworkEntry {
        NetworkEntry {
            seq,
            method: "GET".into(),
            url: format!("http://localhost:3000{path}"),
            kind: kind.into(),
            status: Some(status),
            mime: Some(mime.into()),
            started_ms: 1_798_000_000_000 + seq * 15,
            duration_ms: Some(12.5 * seq as f64),
            size: Some(2_480 * seq),
            failure: None,
            request_headers: vec![Header {
                name: "Accept".into(),
                value: "*/*".into(),
            }],
            response_headers: vec![Header {
                name: "Content-Type".into(),
                value: mime.into(),
            }],
        }
    }

    fn network() -> Vec<NetworkEntry> {
        vec![
            request(1, "/items", "Document", "text/html", 200),
            request(2, "/assets/app.js", "Script", "text/javascript", 200),
            request(3, "/api/items", "Fetch", "application/json", 200),
            request(4, "/api/recommendations", "Fetch", "application/json", 500),
        ]
    }

    pub(super) fn body(seq: u64) -> Result<ResponseBody> {
        let entry = network().into_iter().find(|entry| entry.seq == seq);
        let entry = entry.ok_or_else(|| Error::new(ErrorCode::NotFound, "通信はありません"))?;
        let text = match seq {
            1 => "<!doctype html>\n<html lang=\"ja\">\n  <title>サンプルストア</title>\n</html>\n",
            2 => "document.querySelector('#buy').addEventListener('click', add);\n",
            3 => r#"{"items":[{"id":1,"name":"マグカップ","price":1800}],"total":1}"#,
            _ => {
                r#"{"error":{"code":"upstream_timeout","message":"おすすめ商品を取得できませんでした","retryable":true},"session_token":"[非表示]"}"#
            }
        };
        Ok(ResponseBody {
            seq,
            method: entry.method,
            url: entry.url,
            status: entry.status,
            mime: entry.mime,
            bytes: text.len() as u64,
            is_finished: true,
            text: Some(text.into()),
            is_cut: false,
            is_redacted: seq == 4,
        })
    }

    fn refused_page() -> NetworkEntry {
        NetworkEntry {
            status: None,
            mime: None,
            size: None,
            failure: Some("net::ERR_CONNECTION_REFUSED".into()),
            response_headers: Vec::new(),
            ..request(1, "/items", "Document", "text/html", 200)
        }
    }

    fn button() -> ElementInfo {
        ElementInfo {
            selector: "#buy".into(),
            tag: "button".into(),
            text: "カートに入れる".into(),
            html: r#"<button id="buy" class="primary">カートに入れる</button>"#.into(),
            rect: BUTTON,
            styles: [
                ("display", "inline-flex"),
                ("color", "rgb(255, 255, 255)"),
                ("background-color", "rgb(37, 99, 235)"),
                ("font-size", "16px"),
                ("padding-left", "24px"),
            ]
            .map(|(name, value)| (name.into(), value.into()))
            .into(),
        }
    }

    fn steps() -> Steps {
        let click = || Deed::Click {
            button: Button::Left,
            count: 1,
        };
        let step = |seq, by, deed, element: Option<(&str, &str, &str)>| Step {
            seq,
            by,
            deed,
            element: element.map(|(role, name, selector)| StepElement {
                role: role.into(),
                name: name.into(),
                tag: "input".into(),
                selector: selector.into(),
            }),
            url: URL.into(),
            viewport: Viewport::DESKTOP,
            outcome: StepOutcome::default(),
            obstacle: None,
        };
        let (person, agent) = (Speaker::Person, Speaker::Agent);
        let size = Deed::Choose { option: "L".into() };
        let long = "この商品を選んだ色と大きさでカートに入れて、お支払いへ進む";
        let mut steps = vec![
            step(1, agent, Deed::Open, None),
            step(2, person, size, Some(("combobox", "サイズ", "#size"))),
            step(3, person, click(), Some(("button", long, "#buy"))),
            step(4, person, click(), Some(("link", "ログイン", "#login"))),
            step(
                5,
                person,
                Deed::Enter,
                Some(("textbox", "パスワード", "#pass")),
            ),
            step(6, person, click(), Some(("button", "送信", "#send"))),
        ];
        steps[2].outcome = StepOutcome {
            errors: 1,
            failed_requests: 1,
            led_to: None,
        };
        steps[4].obstacle = Some(Obstacle::Secret);
        let span = Span { from: 1, to: 6 };
        let done = steps[..4].iter().map(|step| Replayed {
            seq: step.seq,
            before: step.outcome.clone(),
            now: StepOutcome::default(),
        });
        let replay = Replay {
            number: 1,
            by: agent,
            span,
            state: ReplayState::Stopped {
                at: 5,
                go_on_from: Some(6),
                reason: Error::new(ErrorCode::ConditionUnmet, Obstacle::Secret.told()),
            },
            steps: done.collect(),
        };
        Steps {
            run: Some(span),
            replay: Some(replay),
            steps,
        }
    }

    fn frozen() -> FrozenFrame {
        FrozenFrame {
            appearance: Default::default(),
            id: FROZEN,
            url: URL.into(),
            title: TITLE.into(),
            viewport: Viewport::DESKTOP,
            css_width: f64::from(Viewport::DESKTOP.width),
            css_height: f64::from(Viewport::DESKTOP.height),
            path: "/Users/demo/shots/1.png".into(),
            scroll: None,
            trail: None,
        }
    }

    fn feedback() -> Feedback {
        Feedback {
            revision: 2,
            frames: vec![frozen()],
            annotations: vec![
                Annotation {
                    id: 1,
                    frame: FROZEN,
                    mark: Mark::Element(Box::new(button())),
                    comment: "ボタンの高さを 48px にそろえてください".into(),
                    review: Default::default(),
                },
                Annotation {
                    id: 2,
                    frame: FROZEN,
                    mark: Mark::Region(CARDS),
                    comment: "カードの間隔を広げてください".into(),
                    review: Default::default(),
                },
            ],
        }
    }

    fn reviewed() -> Feedback {
        let said = |by, text: &str| Said {
            by,
            text: text.into(),
        };
        let mut feedback = feedback();
        let [button, cards] = &mut feedback.annotations[..] else {
            return feedback;
        };
        button.review = Review {
            progress: Progress::Reported,
            talk: vec![
                said(Speaker::Agent, "高さを 48px にしました"),
                said(Speaker::Person, "色も緑にしてください"),
                said(Speaker::Agent, "高さ 48px、背景を緑（#16a34a）にしました"),
            ],
            after: Some(After {
                frame: FrozenFrame { id: 9, ..frozen() },
                errors: 0,
                failed_requests: 1,
                comparison: None,
            }),
            ..Review::default()
        };
        cards.review = Review {
            progress: Progress::Asked,
            talk: vec![said(
                Speaker::Agent,
                "間隔は 24px と 32px のどちらにしますか",
            )],
            ..Review::default()
        };
        feedback.annotations.push(Annotation {
            id: 3,
            comment: "見出しを大きくしてください".into(),
            mark: Mark::Region(CssRect {
                x: 80.0,
                y: 140.0,
                width: 620.0,
                height: 44.0,
            }),
            ..feedback.annotations[1].clone()
        });
        feedback.annotations[2].review = Review::default();
        feedback
    }

    fn raised() -> Feedback {
        let mut feedback = reviewed();
        let link = CssRect {
            x: 80.0,
            y: 200.0,
            width: 620.0,
            height: 30.0,
        };
        feedback.annotations.push(Annotation {
            id: 4,
            mark: Mark::Element(Box::new(ElementInfo {
                selector: "main > p".into(),
                tag: "p".into(),
                rect: link,
                ..button()
            })),
            comment: "説明文の色が薄く、背景とのコントラストが 3.1:1 しかありません。4.5:1 以上になるように濃くしますか".into(),
            review: Review::raised(),
            ..feedback.annotations[0].clone()
        });
        feedback
    }

    fn offered() -> Feedback {
        let adjustment = |property: &str, label: &str, max, value| Adjustment {
            property: property.into(),
            label: label.into(),
            min: 0.0,
            max,
            step: 2.0,
            unit: "px".into(),
            value,
        };
        let proposal = |name: &str, adjust| Proposal {
            name: name.into(),
            css: ".cards { gap: var(--gap) }".into(),
            adjust,
        };
        let mut feedback = reviewed();
        let cards = &mut feedback.annotations[1].review;
        cards.talk[0].text =
            "カードの間隔は、どちらがよいですか\n案 1: 線で区切る\n案 2: 間隔を広げて角を丸める"
                .into();
        cards.proposals = vec![
            proposal("線で区切る", Vec::new()),
            proposal(
                "間隔を広げて角を丸める",
                vec![
                    adjustment("--gap", "間隔", 48.0, 24.0),
                    adjustment("--round", "角の丸み", 24.0, 12.0),
                ],
            ),
        ];
        feedback
    }

    fn prompt() -> PromptDraft {
        PromptDraft {
            revision: 2,
            text: "次のページの見た目を直してください。\n\n1. ボタンの高さを 48px にそろえてください\n2. カードの間隔を広げてください\n".into(),
            screenshots: vec!["/Users/demo/shots/1-annotated.png".into()],
            shortened: false,
        }
    }

    pub(super) fn frame(demo: Demo) -> Option<(FrameMeta, Vec<u8>)> {
        let frozen = match demo {
            Demo::Preview
            | Demo::Debug
            | Demo::Review
            | Demo::Options
            | Demo::Steps
            | Demo::Raised => None,
            Demo::Feedback => Some(FROZEN),
            Demo::Missing | Demo::Crashed | Demo::Failed => return None,
        };
        let meta = FrameMeta {
            seq: 1,
            format: ImageFormat::Png,
            css_width: f64::from(Viewport::DESKTOP.width),
            css_height: f64::from(Viewport::DESKTOP.height),
            frozen,
            live: 1,
        };
        Some((meta, picture()))
    }

    pub(super) fn still(side: Side) -> Vec<u8> {
        drawn(side != Side::Before)
    }

    fn picture() -> Vec<u8> {
        drawn(false)
    }

    fn drawn(is_after_the_change: bool) -> Vec<u8> {
        const WHITE: [u8; 3] = [255, 255, 255];
        let area = |x: f64, y: f64, width: f64, height: f64| CssRect {
            x,
            y,
            width,
            height,
        };
        let mut shapes = vec![
            (area(0.0, 0.0, 1280.0, 72.0), [24, 34, 56]),
            (area(80.0, 26.0, 160.0, 20.0), WHITE),
            (area(80.0, 140.0, 620.0, 44.0), [30, 41, 59]),
            (area(80.0, 212.0, 520.0, 18.0), [148, 163, 184]),
            (area(80.0, 246.0, 460.0, 18.0), [148, 163, 184]),
            (area(760.0, 120.0, 440.0, 360.0), [191, 219, 254]),
            (
                BUTTON,
                match is_after_the_change {
                    true => [22, 163, 74],
                    false => [37, 99, 235],
                },
            ),
            (area(120.0, 440.0, 160.0, 16.0), WHITE),
        ];
        for column in 0..4 {
            let x = CARDS.x + 290.0 * f64::from(column);
            shapes.push((area(x, CARDS.y, 250.0, CARDS.height), [226, 232, 240]));
            shapes.push((area(x + 16.0, CARDS.y + 150.0, 140.0, 16.0), [71, 85, 105]));
        }
        let (width, height) = (Viewport::DESKTOP.width, Viewport::DESKTOP.height);
        let mut pixels = Vec::with_capacity((width * height * 3) as usize);
        for y in 0..height {
            for x in 0..width {
                let (x, y) = (f64::from(x), f64::from(y));
                let covers = |rect: &CssRect| {
                    (rect.x..rect.x + rect.width).contains(&x)
                        && (rect.y..rect.y + rect.height).contains(&y)
                };
                let color = shapes
                    .iter()
                    .rfind(|(rect, _)| covers(rect))
                    .map_or(WHITE, |(_, color)| *color);
                pixels.extend_from_slice(&color);
            }
        }
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder
            .write_header()
            .and_then(|mut writer| writer.write_image_data(&pixels))
            .expect("a picture of the stated size is written to memory");
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::panel::Side;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;
    use web_preview::review::Said;

    use noa_gpui_core::widgets::{Button, PopUpButton};
    use web_preview::model::{
        Annotation, Appearance, Colors, ConsoleEntry, ConsoleSource, CssRect, ElementInfo,
        FrozenFrame, Level, Mark, Motion, PromptDraft, ResponseBody, Target, Viewport,
    };
    use web_preview::wire::{Button as MouseButton, HistoryStep, InputEvent, MarkRequest, Mods};

    use super::*;
    use noa_gpui_core::PointerButton;
    use noa_gpui_scene::Point;

    const WIDE: Size = Size::new(1280.0, 860.0);
    const NARROW: Size = Size::new(720.0, 640.0);

    #[derive(Default)]
    struct Peer {
        requests: RefCell<Vec<Request>>,
        events: RefCell<Vec<LinkEvent>>,
        taken: RefCell<Vec<u64>>,
        reconnects: RefCell<usize>,
    }

    struct FakeLink(Rc<Peer>);

    impl HostLink for FakeLink {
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

        fn reconnect(&self) {
            *self.0.reconnects.borrow_mut() += 1;
        }
    }

    struct Window {
        screen: WebPreview,
        peer: Rc<Peer>,
        text: TextStore,
        now: f64,
    }

    impl Window {
        fn open() -> Self {
            Self::open_with(TextStore::new(Default::default()))
        }

        fn open_with(text: TextStore) -> Self {
            let peer = Rc::new(Peer::default());
            let mut window = Self {
                screen: WebPreview::live(
                    Path::new("/repo"),
                    Box::new(FakeLink(peer.clone())),
                    true,
                    Arc::new(|| {}),
                ),
                peer,
                text,
                now: 0.0,
            };
            window.receive([LinkEvent::Connected]);
            window
        }

        fn receive(&mut self, events: impl IntoIterator<Item = LinkEvent>) {
            self.peer.events.borrow_mut().extend(events);
            self.screen.woken(&mut self.text);
        }

        fn last_id(&self) -> u64 {
            self.peer.requests.borrow().len() as u64
        }

        fn reply(&mut self, id: u64, result: Result<Reply>) {
            self.receive([LinkEvent::Reply { id, result }]);
        }

        fn answer(&mut self, asked: &Request, result: Result<Reply>) {
            let newest = self
                .peer
                .requests
                .borrow()
                .iter()
                .rposition(|request| request == asked)
                .unwrap();
            self.reply(newest as u64 + 1, result);
        }

        fn requests(&self) -> Vec<Request> {
            let mut requests = self.peer.requests.borrow().clone();
            requests.retain(|request| *request != Request::FeedbackPrompt);
            requests
        }

        fn prompts_asked_for(&self) -> usize {
            let requests = self.peer.requests.borrow();
            let is_a_prompt = |request: &&Request| **request == Request::FeedbackPrompt;
            requests.iter().filter(is_a_prompt).count()
        }

        fn state(&self) -> &UiState {
            &self.screen.state
        }
    }

    fn view(revision: u64, change: impl FnOnce(&mut SessionView)) -> LinkEvent {
        let mut view = SessionView {
            appearance: Default::default(),
            now: None,
            load_since: None,
            connection: Default::default(),
            agent_waits: Some(false),
            steps: None,
            trial: None,
            revision,
            identity: "/repo".into(),
            phase: Phase::Ready,
            browser: None,
            url: "http://localhost:3000/".into(),
            title: "Fixture".into(),
            load: Load::Loaded,
            can_go_back: false,
            can_go_forward: false,
            viewport: Viewport::DESKTOP,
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
        };
        change(&mut view);
        LinkEvent::Session(Box::new(view))
    }

    pub(super) fn plain_view() -> SessionView {
        match view(1, |_| {}) {
            LinkEvent::Session(view) => *view,
            _ => unreachable!(),
        }
    }

    fn body(seq: u64, text: &str) -> Result<Reply> {
        Ok(Reply::ResponseBody(Box::new(ResponseBody {
            seq,
            method: "GET".into(),
            url: String::new(),
            status: Some(500),
            mime: None,
            text: Some(text.into()),
            bytes: text.len() as u64,
            is_finished: true,
            is_cut: false,
            is_redacted: false,
        })))
    }

    fn asked_for_the_body_of(seq: u64) -> Request {
        Request::ResponseBody { seq }
    }

    /// A window on the body of the first of two requests, which was not answered yet.
    fn on_the_body_of_a_request() -> Window {
        let mut window = Window::open();
        window.receive([view(1, |view| view.network_seq = 2)]);
        let both = vec![network(1, Some(5.0)), network(2, Some(5.0))];
        window.answer(&requests_after(None), Ok(Reply::Network(both)));
        window
            .screen
            .panels
            .debug
            .choose_the_body_of(&mut window.screen.tree, 0);
        window.screen.sync(&mut window.text);
        assert_eq!(window.requests().last(), Some(&asked_for_the_body_of(1)));
        window
    }

    fn read(window: &Window) -> Option<(u64, Option<String>)> {
        let body = window.state().body.as_ref()?;
        let read = body.read.as_ref();
        let text = read.map(|read| match read {
            Ok(read) => read.text.clone().unwrap_or_default(),
            Err(error) => error.message.clone(),
        });
        Some((body.seq, text))
    }

    #[test]
    fn a_body_is_asked_for_once_and_a_late_one_of_another_request_is_dropped() {
        let mut window = on_the_body_of_a_request();
        let asked = window.requests().len();
        window.receive([view(2, |view| view.network_seq = 2)]);
        assert_eq!(window.requests().len(), asked);

        window
            .screen
            .panels
            .debug
            .choose_the_body_of(&mut window.screen.tree, 1);
        window.screen.sync(&mut window.text);
        window.answer(&asked_for_the_body_of(1), body(1, "late"));
        assert_eq!(read(&window), Some((2, None)));
        window.answer(&asked_for_the_body_of(2), body(2, "own"));
        assert_eq!(read(&window), Some((2, Some("own".into()))));
        assert_eq!(window.screen.notice, "");
    }

    #[test]
    fn a_body_that_was_still_loading_is_asked_for_again_at_its_end() {
        let mut window = Window::open();
        window.receive([view(1, |view| view.network_seq = 1)]);
        let loads = NetworkEntry {
            status: Some(200),
            ..network(1, None)
        };
        window.answer(&requests_after(None), Ok(Reply::Network(vec![loads])));
        let debug = &mut window.screen.panels.debug;
        debug.choose_the_body_of(&mut window.screen.tree, 0);
        window.screen.sync(&mut window.text);
        window.answer(&asked_for_the_body_of(1), Err(refusal(ErrorCode::Conflict)));

        window.receive([view(2, |view| view.network_seq = 2)]);
        let ended = network(1, Some(9.0));
        window.answer(&requests_after(None), Ok(Reply::Network(vec![ended])));
        assert_eq!(read(&window), Some((1, None)));
        window.answer(&asked_for_the_body_of(1), body(1, "all of it"));
        assert_eq!(read(&window), Some((1, Some("all of it".into()))));
    }

    #[test]
    fn a_body_that_could_not_be_read_says_why_in_its_place() {
        let mut window = on_the_body_of_a_request();
        window.answer(&asked_for_the_body_of(1), Err(refusal(ErrorCode::NotFound)));
        let refused = refusal(ErrorCode::NotFound).message;
        assert_eq!(read(&window), Some((1, Some(refused))));
        assert_eq!(window.screen.notice, "");
    }

    #[test]
    fn a_body_does_not_outlive_its_tab_or_its_session() {
        let mut window = on_the_body_of_a_request();
        window.answer(&asked_for_the_body_of(1), body(1, "kept"));
        window.receive([LinkEvent::Lost {
            reason: "gone".into(),
        }]);
        assert_eq!(read(&window), Some((1, Some("kept".into()))));
        window.receive([LinkEvent::Connected]);
        assert_eq!(read(&window), None);

        let mut window = on_the_body_of_a_request();
        window.receive([in_tab(2, 9, &[4, 9])]);
        window.answer(&asked_for_the_body_of(1), body(1, "of the first tab"));
        assert_eq!(read(&window), None);
    }

    #[test]
    fn a_body_that_was_lost_on_its_way_is_asked_for_by_nobody_until_there_is_a_host() {
        let mut window = on_the_body_of_a_request();
        window.receive([LinkEvent::Lost {
            reason: "gone".into(),
        }]);
        let asked = window.requests().len();
        window.screen.sync(&mut window.text);
        assert_eq!(read(&window), None);
        assert_eq!(window.requests().len(), asked);
    }

    fn connect(window: &mut Window, connection: Connection) -> u64 {
        let request = Request::SetConnection { connection };
        window.screen.carry_out(vec![Action::Request(request)]);
        window.last_id()
    }

    #[test]
    fn a_connection_is_shown_as_chosen_until_the_answer_to_the_last_choice() {
        let mut window = Window::open();
        window.receive([view(1, |_| {})]);
        let first = connect(&mut window, Connection::Slow3g);
        let last = connect(&mut window, Connection::Offline);
        assert_eq!(window.state().connection(), Connection::Offline);
        let answered = |revision, connection| match view(revision, |v| v.connection = connection) {
            LinkEvent::Session(view) => Ok(Reply::Session(view)),
            _ => unreachable!(),
        };
        window.reply(first, answered(2, Connection::Slow3g));
        assert_eq!(window.state().connection(), Connection::Offline);
        window.reply(last, answered(3, Connection::Offline));
        assert_eq!(window.state().connecting, None);
        assert_eq!(window.state().connection(), Connection::Offline);
        assert_eq!(presence(window.state()).word, "オフラインを再現中");

        let refused = connect(&mut window, Connection::Online);
        window.reply(refused, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.state().connection(), Connection::Offline);
        assert_eq!(window.screen.notice, refusal(ErrorCode::Conflict).message);
    }

    #[test]
    fn a_connection_that_was_chosen_does_not_go_over_to_another_tab() {
        let mut window = Window::open();
        window.receive([in_tab(1, 4, &[4, 9])]);
        connect(&mut window, Connection::Offline);
        window.receive([in_tab(2, 9, &[4, 9])]);
        assert_eq!(window.state().connection(), Connection::Online);
        let shown = "プレビュー中";
        assert_eq!(presence(window.state()).word, shown);
    }

    #[test]
    fn an_appearance_is_shown_as_chosen_and_named_with_the_connection() {
        let mut window = Window::open();
        window.receive([view(1, |_| {})]);
        let choose = |window: &mut Window, colors, motion| {
            let request = Request::SetAppearance { colors, motion };
            window.screen.carry_out(vec![Action::Request(request)]);
            window.last_id()
        };
        let dark = Appearance {
            colors: Colors::Dark,
            motion: Motion::Auto,
        };
        let both = Appearance {
            motion: Motion::Reduced,
            ..dark
        };
        let first = choose(&mut window, Some(Colors::Dark), None);
        let last = choose(&mut window, None, Some(Motion::Reduced));
        assert_eq!(window.state().appearance(), both);
        let answered = |revision, appearance| match view(revision, |v| v.appearance = appearance) {
            LinkEvent::Session(view) => Ok(Reply::Session(view)),
            _ => unreachable!(),
        };
        window.reply(first, answered(2, dark));
        assert_eq!(window.state().appearance(), both);
        window.reply(last, answered(3, both));
        assert_eq!(window.state().appearing, None);
        let told = presence(window.state());
        assert_eq!(told.word, "表示条件を再現中");
        assert_eq!(told.sentence, "ダーク配色、動きを減らす設定");

        let refused = choose(&mut window, Some(Colors::Light), None);
        window.reply(refused, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.state().appearance(), both);

        window.receive([view(4, |v| {
            v.appearance = dark;
            v.connection = Connection::Offline;
        })]);
        let told = presence(window.state());
        assert_eq!(told.word, "回線と表示条件を再現中");
        assert_eq!(told.sentence, "ダーク配色、オフライン");

        choose(&mut window, Some(Colors::Light), None);
        window.receive([in_tab(5, 9, &[4, 9])]);
        assert_eq!(window.state().appearance(), Appearance::default());
    }

    fn tab_view(id: u64, active: u64, title: &str) -> web_preview::model::TabView {
        web_preview::model::TabView {
            appearance: Default::default(),
            id,
            opener: None,
            is_active: id == active,
            is_frozen: false,
            is_down: false,
            url: format!("http://localhost:3000/{id}"),
            title: title.into(),
            load: Load::Loaded,
            connection: Connection::Online,
            viewport: Viewport::DESKTOP,
        }
    }

    fn in_tab(revision: u64, tab: u64, of: &[u64]) -> LinkEvent {
        let tabs = of
            .iter()
            .map(|&id| tab_view(id, tab, &format!("tab {id}")))
            .collect();
        view(revision, |view| {
            (view.tab, view.tabs) = (tab, tabs);
            view.turn = if tab == 9 { 1 } else { 0 };
            (view.live, view.target) = (revision, revision);
            view.url = format!("http://localhost:3000/{tab}");
        })
    }

    fn press_the_key(window: &mut Window, key: char) {
        window.screen.prepare(WIDE, &mut window.text);
        let event = Event::KeyDown {
            key: Key::Char(key),
            modifiers: Modifiers {
                meta: true,
                command: true,
                ..Modifiers::on_apple()
            },
        };
        window.screen.dispatch(event, &mut window.text);
    }

    #[test]
    fn a_tab_is_chosen_opened_and_closed_by_its_key() {
        let mut window = Window::open();
        window.receive([in_tab(1, 4, &[4, 9])]);
        press_the_key(&mut window, '2');
        press_the_key(&mut window, 'w');
        press_the_key(&mut window, 't');
        let new = Request::TabNew {
            url: None,
            viewport: None,
            background: false,
        };
        let asked = [
            Request::TabSelect { tab: 9 },
            Request::TabClose { tab: 4 },
            new,
        ];
        assert_eq!(window.requests(), asked);
    }

    #[test]
    fn the_picture_of_the_tab_that_was_left_is_not_shown_under_the_next_one() {
        let mut window = Window::open();
        let (meta, bytes) = canned::frame(Demo::Preview).unwrap();
        window.receive([in_tab(1, 4, &[4, 9]), LinkEvent::Frame(meta, bytes)]);
        window.receive([in_tab(2, 4, &[4, 9])]);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while window.screen.picture().is_none() {
            assert!(std::time::Instant::now() < until);
            window.receive([]);
        }
        window.receive([in_tab(3, 9, &[4, 9])]);
        assert!(window.screen.picture().is_none());
    }

    #[test]
    fn a_picture_that_is_decoded_late_is_not_shown_in_the_next_tab() {
        let mut window = Window::open();
        let (meta, bytes) = canned::frame(Demo::Preview).unwrap();
        let seq = meta.seq;
        window.receive([in_tab(1, 4, &[4, 9]), LinkEvent::Frame(meta, bytes)]);
        window.receive([in_tab(3, 9, &[4, 9])]);
        std::thread::sleep(std::time::Duration::from_millis(500));
        window.receive([]);
        assert!(window.screen.picture().is_none());
        assert_eq!(*window.peer.taken.borrow(), [seq]);
    }

    #[test]
    fn what_a_tab_that_was_left_answers_late_is_neither_copied_nor_said() {
        let mut window = Window::open();
        window.receive([in_tab(1, 4, &[4, 9])]);
        window.screen.tree.clipboard().write_text("before");
        let text = "x".to_owned();
        let event = InputEvent::Insert { text };
        let ids = [(); 2].map(|()| {
            let live = 1;
            let event = event.clone();
            window
                .screen
                .perform(Action::Request(Request::Input { live, event }));
            window.last_id()
        });
        window
            .screen
            .perform(Action::Request(Request::TabClose { tab: 4 }));
        let about_the_tabs = window.last_id();
        window.receive([in_tab(2, 9, &[4, 9])]);
        window.reply(ids[0], Ok(Reply::Copied("late".into())));
        window.reply(ids[1], Err(refusal(ErrorCode::Conflict)));
        let clipboard = window.screen.tree.clipboard().read_text();
        assert_eq!(clipboard.as_deref(), Some("before"));
        assert_eq!(window.screen.notice, "");
        window.reply(about_the_tabs, Err(refusal(ErrorCode::Conflict)));
        assert_ne!(window.screen.notice, "");
    }

    #[test]
    fn a_mark_that_a_tab_refused_after_it_was_left_is_not_told_as_an_error_of_the_next() {
        for is_left in [false, true] {
            let mut window = Window::open();
            window.receive([in_tab(1, 4, &[4, 9])]);
            let asked = send(&mut window, add());
            if is_left {
                window.receive([in_tab(2, 9, &[4, 9])]);
            }
            window.reply(asked, Err(refusal(ErrorCode::Conflict)));
            let expected = if is_left {
                "前のタブに付けていた注釈は追加されませんでした: 理由"
            } else {
                "理由"
            };
            assert_eq!(window.screen.notice, expected);
        }
    }

    #[test]
    fn a_freeze_that_was_given_up_is_ended_in_the_tab_that_was_left() {
        for is_answered_first in [false, true] {
            let mut window = Window::open();
            window.receive([in_tab(1, 4, &[4, 9])]);
            window.screen.perform(Action::SetMode(Mode::Annotate));
            let asked = window.last_id();
            window.screen.perform(Action::SetMode(Mode::Browse));
            let LinkEvent::Session(mut stopped) = in_tab(2, 4, &[4, 9]) else {
                unreachable!()
            };
            stopped.frozen = Some(frozen());
            let answer = LinkEvent::Reply {
                id: asked,
                result: Ok(Reply::Session(stopped)),
            };
            let turned = in_tab(3, 9, &[4, 9]);
            window.receive(if is_answered_first {
                [answer, turned]
            } else {
                [turned, answer]
            });
            let end = Request::Unfreeze.at(2).in_tab(4);
            assert!(window.requests().contains(&end), "{:?}", window.requests());
        }
    }

    #[test]
    fn a_file_chooser_of_the_window_is_shown_when_it_turns_back_to_its_tab() {
        let mut window = Window::open();
        window.receive([view(1, |view| view.tab = 9)]);
        window.receive([view(2, |view| {
            (view.tab, view.file_chooser) = (4, chooser(7, true));
        })]);
        assert_eq!(window.screen.take_file_dialogs().len(), 1);
    }

    #[test]
    fn a_file_chooser_is_shown_although_a_later_one_was_shown_in_another_tab() {
        let mut window = Window::open();
        window.receive([view(1, |view| view.tab = 4)]);
        window.receive([view(2, |view| {
            (view.tab, view.file_chooser) = (9, chooser(6, true));
        })]);
        assert_eq!(window.screen.take_file_dialogs().len(), 1);
        for (revision, dialogs) in [(3, 1), (4, 0)] {
            window.receive([view(revision, |view| {
                (view.tab, view.file_chooser) = (4, chooser(5, true));
            })]);
            assert_eq!(window.screen.take_file_dialogs().len(), dialogs);
        }
    }

    #[test]
    fn a_new_tab_that_was_refused_or_lost_leaves_the_focus_alone_later() {
        for is_lost in [false, true] {
            let mut window = Window::open();
            window.receive([in_tab(1, 4, &[4, 9])]);
            press_the_key(&mut window, 't');
            if is_lost {
                let reason = "切れました".into();
                window.receive([LinkEvent::Lost { reason }, LinkEvent::Connected]);
                window.receive([in_tab(1, 4, &[4, 9])]);
            } else {
                let id = window.last_id();
                window.reply(id, Err(refusal(ErrorCode::TooLarge)));
            }
            window.screen.tree.set_focus(None);
            window.receive([view(2, |view| (view.tab, view.url) = (9, String::new()))]);
            assert_eq!(window.screen.tree.focused(), None, "{is_lost}");
        }
    }

    #[test]
    fn an_answer_of_the_tab_that_is_left_does_not_keep_the_window_there() {
        let mut window = Window::open();
        window.receive([in_tab(5, 4, &[4, 9])]);
        let viewport = Viewport::MOBILE;
        window
            .screen
            .perform(Action::Request(Request::SetViewport { viewport }));
        let id = window.last_id();
        let LinkEvent::Session(late) = in_tab(9, 4, &[4, 9]) else {
            unreachable!()
        };
        window.reply(id, Ok(Reply::Session(late)));
        window.receive([in_tab(8, 9, &[4, 9])]);
        assert_eq!(window.state().view.as_ref().unwrap().tab, 9);
        window.receive([in_tab(7, 4, &[4, 9])]);
        assert_eq!(window.state().view.as_ref().unwrap().tab, 9);
    }

    #[test]
    fn a_file_dialog_that_was_not_shown_yet_is_shown_once_its_tab_is_back() {
        let mut window = Window::open();
        let with_a_chooser = |revision| {
            view(revision, |view| {
                (view.tab, view.file_chooser) = (4, chooser(7, true));
            })
        };
        window.receive([view(1, |view| view.tab = 4)]);
        window.receive([with_a_chooser(2), view(3, |view| view.tab = 9)]);
        assert_eq!(window.screen.take_file_dialogs().len(), 0);
        window.receive([with_a_chooser(4)]);
        assert_eq!(window.screen.take_file_dialogs().len(), 1);
        window.receive([view(5, |view| view.tab = 9), with_a_chooser(6)]);
        assert_eq!(window.screen.take_file_dialogs().len(), 0);
    }

    #[test]
    fn a_file_dialog_answers_the_tab_that_opened_it() {
        for result in [
            FileDialogResult::Opened(vec!["/a.png".into()]),
            FileDialogResult::Cancelled,
        ] {
            let mut window = Window::open();
            window.receive([view(1, |view| view.tab = 4)]);
            window.receive([view(2, |view| {
                (view.tab, view.file_chooser) = (4, chooser(7, true));
            })]);
            assert_eq!(window.screen.take_file_dialogs().len(), 1);
            window.receive([view(3, |view| view.tab = 9)]);
            window.screen.file_dialog_finished(result, &mut window.text);
            let asked = window.requests().pop().unwrap();
            assert!(matches!(asked, Request::InTab { tab: 4, .. }), "{asked:?}");
        }
    }

    #[test]
    fn a_tab_that_was_left_and_is_back_starts_over_although_the_other_was_never_seen() {
        let mut window = Window::open();
        let shown = |revision, turn| {
            view(revision, |view| {
                (view.tab, view.turn, view.console_seq) = (4, turn, 1);
            })
        };
        window.receive([shown(1, 1)]);
        let first = window.last_id();
        window.reply(first, Ok(Reply::Console(vec![console(1)])));
        let text = "x".to_owned();
        let event = InputEvent::Insert { text };
        let late = Request::Input { live: 1, event };
        window.screen.perform(Action::Request(late));
        let late = window.last_id();
        window.receive([shown(2, 3)]);
        assert_eq!(window.state().console, []);
        window.reply(late, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.screen.notice, "");
    }

    #[test]
    fn a_file_that_a_hidden_tab_refuses_is_not_told_in_the_tab_on_show() {
        let mut window = Window::open();
        window.receive([view(1, |view| view.tab = 4)]);
        window.receive([view(2, |view| {
            (view.tab, view.file_chooser) = (4, chooser(7, true));
        })]);
        assert_eq!(window.screen.take_file_dialogs().len(), 1);
        window.receive([view(3, |view| view.tab = 9)]);
        let opened = FileDialogResult::Opened(vec!["/a.png".into()]);
        window.screen.file_dialog_finished(opened, &mut window.text);
        window.reply(window.last_id(), Err(refusal(ErrorCode::NotFound)));
        assert_eq!(window.screen.notice, "");
    }

    fn stepped(revision: u64, steps: u64, replaying: Option<Replayed>) -> LinkEvent {
        let glance = web_preview::steps::StepsGlance {
            revision: steps,
            replaying,
        };
        view(revision, |view| view.steps = Some(glance))
    }

    #[test]
    fn the_steps_are_asked_for_when_they_changed_and_the_last_of_the_agent_is_told() {
        let mut window = Window::open();
        window.receive([view(1, |_| {})]);
        assert!(!window.requests().contains(&Request::Steps));
        window.receive([stepped(2, 1, None)]);
        window.receive([stepped(3, 2, None)]);
        let asked = |window: &Window| {
            let requests = window.requests();
            requests.iter().filter(|r| **r == Request::Steps).count()
        };
        assert_eq!(asked(&window), 1);
        let mut steps = canned::state(Demo::Steps).steps;
        steps.steps.truncate(3);
        steps.steps[2].by = Speaker::Agent;
        let listed = Reply::Steps(Box::new(steps.clone()));
        window.answer(&Request::Steps, Ok(listed));
        assert_eq!(asked(&window), 2);
        assert_eq!(window.state().steps, steps);
        assert!(what_the_page_does(window.state()).starts_with("エージェントの操作: クリック"));
        window.receive([stepped(4, 3, Some(Replayed { done: 1, of: 3 }))]);
        assert!(what_the_page_does(window.state()).contains("（1/3）"));
        window.receive([in_tab(5, 9, &[4, 9])]);
        assert_eq!(window.state().steps, Steps::default());
    }

    #[test]
    fn the_only_tab_has_no_way_to_be_closed() {
        let mut window = Window::open();
        window.receive([in_tab(1, 4, &[4])]);
        press_the_key(&mut window, 'w');
        press_the_key(&mut window, '2');
        assert_eq!(window.requests(), []);
    }

    #[test]
    fn another_tab_brings_its_own_lists_and_drops_answers_for_the_one_that_was_left() {
        let mut window = Window::open();
        window.receive([view(1, |view| (view.tab, view.console_seq) = (4, 1))]);
        let first = window.last_id();
        window.reply(first, Ok(Reply::Console(vec![console(1)])));
        window.receive([view(2, |view| (view.tab, view.console_seq) = (4, 2))]);
        let late = window.last_id();
        window.receive([view(3, |view| (view.tab, view.console_seq) = (9, 1))]);
        assert_eq!(window.state().console, []);
        assert_eq!(window.requests().last(), Some(&seqs_after(None)));
        window.reply(late, Ok(Reply::Console(vec![console(2)])));
        assert_eq!(window.state().console, []);
        window.reply(window.last_id(), Ok(Reply::Console(vec![console(1)])));
        assert_eq!(window.state().console, [console(1)]);
    }

    #[test]
    fn an_answer_with_the_view_of_another_tab_does_not_turn_the_window() {
        let mut window = Window::open();
        window.receive([in_tab(1, 4, &[4, 9])]);
        let id = window.last_id() + 1;
        window
            .screen
            .perform(Action::Request(Request::TabSelect { tab: 9 }));
        let LinkEvent::Session(other) = in_tab(8, 9, &[4, 9]) else {
            unreachable!()
        };
        window.reply(id, Ok(Reply::Session(other)));
        assert_eq!(window.state().view.as_ref().unwrap().tab, 4);
        window.receive([in_tab(9, 9, &[4, 9])]);
        assert_eq!(window.state().view.as_ref().unwrap().tab, 9);
    }

    fn frozen() -> FrozenFrame {
        FrozenFrame {
            appearance: Default::default(),
            id: 7,
            url: "http://localhost:3000/".into(),
            title: "Fixture".into(),
            viewport: Viewport::DESKTOP,
            css_width: 1280.0,
            css_height: 800.0,
            path: "/shots/7.png".into(),
            scroll: None,
            trail: None,
        }
    }

    fn console(seq: u64) -> ConsoleEntry {
        ConsoleEntry {
            seq,
            level: Level::Info,
            source: ConsoleSource::Console,
            text: seq.to_string(),
            url: None,
            line: None,
            column: None,
            at_ms: 0,
        }
    }

    fn network(seq: u64, duration_ms: Option<f64>) -> NetworkEntry {
        NetworkEntry {
            seq,
            method: "GET".into(),
            url: "http://localhost:3000/".into(),
            kind: "Document".into(),
            status: None,
            mime: None,
            started_ms: 0,
            duration_ms,
            size: None,
            failure: None,
            request_headers: Vec::new(),
            response_headers: Vec::new(),
        }
    }

    fn seqs_after(after: Option<u64>) -> Request {
        Request::Console {
            filter: ConsoleFilter {
                after,
                ..Default::default()
            },
        }
    }

    fn requests_after(after: Option<u64>) -> Request {
        Request::Network {
            filter: NetworkFilter {
                after,
                ..Default::default()
            },
        }
    }

    fn refusal(code: ErrorCode) -> Error {
        Error::new(code, "理由")
    }

    #[test]
    fn the_console_is_asked_for_what_follows_the_last_entry() {
        let mut window = Window::open();
        window.receive([version(1, false)]);
        assert_eq!(window.requests(), []);
        window.receive([view(2, |v| v.console_seq = 2)]);
        assert_eq!(window.requests(), [seqs_after(None)]);
        window.receive([view(3, |v| v.console_seq = 3)]);
        assert_eq!(window.requests().len(), 1, "one question at a time");

        window.answer(
            &seqs_after(None),
            Ok(Reply::Console(vec![console(1), console(2)])),
        );
        assert_eq!(window.requests()[1..], [seqs_after(Some(2))]);
        window.answer(&seqs_after(Some(2)), Ok(Reply::Console(vec![console(3)])));
        let seqs: Vec<u64> = window.state().console.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, [1, 2, 3]);
        window.receive([view(3, |v| v.console_seq = 3)]);
        assert_eq!(window.requests().len(), 2);
    }

    fn change_width(window: &mut Window, width: u32) -> u64 {
        window.screen.perform(Action::Request(Request::Resize {
            width: Some(width),
            height: None,
        }));
        window.last_id()
    }

    fn session_with(revision: u64, viewport: Viewport) -> Result<Reply> {
        match view(revision, |v| v.viewport = viewport) {
            LinkEvent::Session(session) => Ok(Reply::Session(session)),
            _ => unreachable!(),
        }
    }

    fn chooser(id: u64, is_for_the_window: bool) -> Option<FileChooser> {
        Some(FileChooser {
            id,
            multiple: true,
            is_for_the_window,
        })
    }

    #[test]
    fn a_file_chooser_that_a_person_opened_is_shown_once_and_its_files_are_sent() {
        let mut window = Window::open();
        window.receive([view(1, |_| {})]);
        for revision in 2..=3 {
            window.receive([view(revision, |view| view.file_chooser = chooser(7, true))]);
        }
        assert_eq!(window.screen.take_file_dialogs().len(), 1);
        assert_eq!(window.screen.take_file_dialogs().len(), 0);
        let files = vec!["/a.png".into()];
        let opened = FileDialogResult::Opened(files.clone());
        window.screen.file_dialog_finished(opened, &mut window.text);
        let to = UploadTo::Chooser(7);
        let upload = Request::Upload { to, files };
        assert_eq!(window.requests().last(), Some(&upload));

        window.receive([view(4, |view| view.file_chooser = chooser(8, true))]);
        assert_eq!(window.screen.take_file_dialogs().len(), 1);
        let cancelled = FileDialogResult::Cancelled;
        window
            .screen
            .file_dialog_finished(cancelled, &mut window.text);
        let dismissed = Request::DismissChooser { id: 8 };
        assert_eq!(window.requests().last(), Some(&dismissed));
    }

    #[test]
    fn an_answer_that_tells_of_a_file_chooser_neither_hides_nor_shows_it() {
        let told = |revision| view(revision, |view| view.file_chooser = chooser(7, true));
        let answered = |revision| {
            let view = view(revision, |view| view.file_chooser = chooser(7, false));
            let LinkEvent::Session(view) = view else {
                panic!("{view:?}");
            };
            LinkEvent::Reply {
                id: 1,
                result: Ok(Reply::Session(view)),
            }
        };
        for (events, dialogs) in [
            (vec![answered(2), told(2)], 1),
            (vec![told(2), answered(3)], 1),
            (vec![answered(2)], 0),
        ] {
            let mut window = Window::open();
            window.receive([view(1, |_| {})]);
            let viewport = Viewport::MOBILE;
            let asked = send(&mut window, Request::SetViewport { viewport });
            assert_eq!(asked, 1);
            window.receive(events);
            assert_eq!(window.screen.take_file_dialogs().len(), dialogs);
        }
    }

    #[test]
    fn a_file_chooser_that_a_newer_answer_does_not_tell_of_is_not_shown() {
        let told = || view(2, |view| view.file_chooser = chooser(7, true));
        let answered = || LinkEvent::Reply {
            id: 1,
            result: session_with(3, Viewport::MOBILE),
        };
        for events in [[told(), answered()], [answered(), told()]] {
            let mut window = Window::open();
            window.receive([view(1, |_| {})]);
            let viewport = Viewport::MOBILE;
            send(&mut window, Request::SetViewport { viewport });
            window.receive(events);
            assert_eq!(window.screen.take_file_dialogs().len(), 0);
        }
    }

    #[test]
    fn a_new_session_may_count_its_file_choosers_from_a_lower_number() {
        let mut window = Window::open();
        for (id, start) in [(7, None), (5, Some(LinkEvent::Connected))] {
            window.receive(start);
            window.receive([view(1, |_| {})]);
            window.receive([view(2, |view| view.file_chooser = chooser(id, true))]);
            assert_eq!(window.screen.take_file_dialogs().len(), 1, "{id}");
        }
    }

    #[test]
    fn a_file_chooser_that_ended_before_it_was_shown_is_not_shown() {
        let ended = [
            LinkEvent::Lost {
                reason: "gone".into(),
            },
            view(3, |_| {}),
            view(3, |view| view.file_chooser = chooser(8, false)),
        ];
        for ended in ended {
            let mut window = Window::open();
            window.receive([view(1, |_| {})]);
            window.receive([view(2, |view| view.file_chooser = chooser(7, true)), ended]);
            assert_eq!(window.screen.take_file_dialogs().len(), 0);
        }
    }

    #[test]
    fn a_file_chooser_of_the_command_line_or_from_before_the_window_is_not_shown() {
        let mut window = Window::open();
        window.receive([view(1, |view| view.file_chooser = chooser(7, true))]);
        window.receive([view(2, |view| view.file_chooser = chooser(8, false))]);
        assert_eq!(window.screen.take_file_dialogs().len(), 0);
    }

    #[test]
    fn a_change_of_size_is_open_until_its_own_answer() {
        let mut window = Window::open();
        window.receive([view(1, |_| {})]);
        assert_eq!(window.state().resized, Asked::Never);
        let first = change_width(&mut window, 500);
        assert_eq!(window.state().resized, Asked::Open(first));
        let viewport = Viewport::MOBILE;
        let preset = Request::SetViewport { viewport };
        window.screen.perform(Action::Request(preset));
        let second = window.last_id();
        assert_eq!(window.state().resized, Asked::Open(second));

        window.receive([view(2, |v| v.viewport = viewport)]);
        assert_eq!(window.state().resized, Asked::Open(second));
        let custom = Viewport::custom(500, 800).unwrap();
        window.reply(first, session_with(3, custom));
        assert_eq!(window.state().resized, Asked::Open(second));
        window.reply(second, session_with(4, viewport));
        assert_eq!(window.state().resized, Asked::Done(second));
        assert_eq!(window.state().view.as_ref().unwrap().viewport, viewport);
    }

    #[test]
    fn a_refused_change_of_size_is_told_apart_from_an_older_refusal() {
        let mut window = Window::open();
        window.receive([view(1, |_| {})]);
        let older = change_width(&mut window, 1);
        let latest = change_width(&mut window, 600);
        window.reply(older, Err(refusal(ErrorCode::InvalidRequest)));
        assert_eq!(window.state().resized, Asked::Open(latest));
        assert_eq!(window.screen.notice, "理由");
        window.reply(latest, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.state().resized, Asked::Refused(latest));

        window.screen.perform(Action::Request(Request::Status));
        let other = window.last_id();
        window.reply(other, session_with(2, Viewport::DESKTOP));
        assert_eq!(window.state().resized, Asked::Refused(latest));
    }

    #[test]
    fn a_lost_connection_leaves_no_change_of_size() {
        for is_answered in [false, true] {
            let mut window = Window::open();
            window.receive([view(1, |_| {})]);
            let asked = change_width(&mut window, 500);
            if is_answered {
                window.reply(asked, session_with(2, Viewport::DESKTOP));
            }
            assert_ne!(window.state().resized, Asked::Never);
            let reason = "切れました".into();
            window.receive([LinkEvent::Lost { reason }]);
            assert_eq!(window.state().resized, Asked::Never);
        }
    }

    fn send(window: &mut Window, request: Request) -> u64 {
        window.screen.perform(Action::Request(request));
        window.last_id()
    }

    #[test]
    fn an_added_mark_is_open_until_its_own_answer() {
        for refused in [false, true] {
            let mut window = Window::open();
            window.receive([feedback_view(1)]);
            assert_eq!(window.state().added, Asked::Never);
            let first = send(&mut window, add());
            assert_eq!(window.state().added, Asked::Open(first));
            let second = send(&mut window, add());
            let changed = send(&mut window, edit());
            window.receive([feedback_view(2)]);
            window.answer(&Request::FeedbackList, list(2, &[1, 2]));
            for (id, answer) in [
                (first, Err(refusal(ErrorCode::TooLarge))),
                (changed, added(1)),
            ] {
                window.reply(id, answer);
                assert_eq!(window.state().added, Asked::Open(second));
            }
            assert_eq!(window.screen.notice, "理由");
            let (answer, expected) = if refused {
                let answer = Err(refusal(ErrorCode::Conflict));
                (answer, Asked::Refused(second))
            } else {
                (added(2), Asked::Done(second))
            };
            window.reply(second, answer);
            assert_eq!(window.state().added, expected);
        }
    }

    #[test]
    fn a_lost_connection_leaves_no_added_mark() {
        for is_answered in [false, true] {
            let mut window = Window::open();
            window.receive([feedback_view(1)]);
            let asked = send(&mut window, add());
            if is_answered {
                window.reply(asked, added(1));
            }
            assert_ne!(window.state().added, Asked::Never);
            let reason = "切れました".into();
            window.receive([LinkEvent::Lost { reason }]);
            assert_eq!(window.state().added, Asked::Never);
            window.receive([LinkEvent::Connected]);
            window.reply(asked, added(1));
            assert_eq!(window.state().added, Asked::Never);
        }
    }

    #[test]
    fn an_unfinished_request_is_asked_for_again() {
        let mut window = Window::open();
        window.receive([view(2, |v| v.network_seq = 2)]);
        let entries = vec![
            network(1, Some(4.0)),
            network(2, None),
            network(3, Some(1.0)),
        ];
        window.answer(&requests_after(None), Ok(Reply::Network(entries)));
        window.receive([view(4, |v| v.network_seq = 4)]);
        assert_eq!(
            window.requests(),
            [requests_after(None), requests_after(Some(1))]
        );
        let settled = vec![network(2, Some(9.0)), network(3, Some(1.0))];
        window.answer(
            &requests_after(Some(1)),
            Ok(Reply::Network(settled.clone())),
        );
        assert_eq!(window.state().network[0], network(1, Some(4.0)));
        assert_eq!(window.state().network[1..], settled);
    }

    #[test]
    fn a_list_keeps_its_newest_entries_within_the_limit() {
        let mut entries = vec![1, 2, 3];
        follow(&mut entries, Some(2), vec![3, 4, 5], |seq| *seq, 4);
        assert_eq!(entries, [2, 3, 4, 5]);
    }

    #[test]
    fn feedback_is_asked_for_when_its_revision_rises_and_a_lost_selection_ends() {
        let mut window = Window::open();
        window.screen.perform(Action::Select(Some(4)));
        window.receive([view(1, |v| v.feedback_revision = 1)]);
        assert_eq!(window.requests(), [Request::FeedbackList]);
        let mut feedback = Feedback {
            revision: 1,
            frames: vec![frozen()],
            annotations: vec![Annotation {
                id: 4,
                frame: 7,
                mark: Mark::Region(CssRect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                }),
                comment: "広げる".into(),
                review: Default::default(),
            }],
        };
        window.answer(
            &Request::FeedbackList,
            Ok(Reply::Feedback(feedback.clone())),
        );
        assert_eq!(window.state().feedback, feedback);
        assert_eq!(window.state().selected, Some(4));
        window.receive([view(2, |v| v.feedback_revision = 2)]);
        feedback.revision = 2;
        feedback.annotations.clear();
        window.answer(&Request::FeedbackList, Ok(Reply::Feedback(feedback)));
        assert_eq!(window.state().selected, None);
    }

    #[test]
    fn a_refused_question_shows_its_cause_and_is_not_repeated() {
        let mut window = Window::open();
        window.receive([view(1, |v| v.console_seq = 1)]);
        window.answer(&seqs_after(None), Err(refusal(ErrorCode::Timeout)));
        assert_eq!(window.screen.notice, "理由");
        assert_eq!(window.requests().len(), 1);
        window.receive([view(2, |v| v.console_seq = 2)]);
        assert_eq!(window.requests().len(), 2);
    }

    #[test]
    fn a_new_connection_starts_over() {
        let mut window = Window::open();
        window.receive([view(5, |v| v.console_seq = 5)]);
        window.answer(&seqs_after(None), Ok(Reply::Console(vec![console(5)])));
        window.receive([LinkEvent::Lost {
            reason: "終了しました".into(),
        }]);
        assert_eq!(window.state().lost.as_deref(), Some("終了しました"));
        window.screen.perform(Action::Reconnect);
        assert_eq!(*window.peer.reconnects.borrow(), 1);
        window.receive([LinkEvent::Connected, view(1, |v| v.console_seq = 1)]);
        assert_eq!(window.state().lost, None);
        assert_eq!(window.state().console, []);
        assert_eq!(window.requests()[1..], [seqs_after(None)]);
    }

    #[test]
    fn annotating_freezes_the_page_and_browsing_releases_it() {
        for is_given_up in [false, true] {
            let mut window = Window::open();
            window.receive([version(1, false)]);
            window.screen.perform(Action::SetMode(Mode::Annotate));
            window.screen.perform(Action::SetMode(Mode::Annotate));
            window.receive([version(1, false), version(2, true)]);
            if !is_given_up {
                window.answer(&Request::Freeze, session(2, true));
            }
            assert_eq!(window.state().mode, Mode::Annotate);
            assert_eq!(window.requests(), [Request::Freeze]);
            window.screen.perform(Action::SetMode(Mode::Browse));
            if is_given_up {
                assert_eq!(window.requests(), [Request::Freeze]);
                window.answer(&Request::Freeze, session(2, true));
            }
            let ended = Request::Unfreeze.at(1);
            assert_eq!(window.requests(), [Request::Freeze, ended]);
            assert_eq!(window.state().mode, Mode::Browse);
        }
    }

    #[test]
    fn a_freeze_that_was_given_up_is_named_in_the_status_line_until_its_answer() {
        for load in [Load::Loaded, Load::Loading] {
            for answer in [session(2, true), Err(refusal(ErrorCode::Timeout))] {
                let mut window = Window::open();
                window.receive([view(1, |view| view.load = load.clone())]);
                let says_so = |window: &Window| {
                    let line = window.screen.status.notice;
                    let line = window.screen.tree.accessible_label(line);
                    line == Some("注釈の取り消しを待っています")
                };
                window.screen.perform(Action::SetMode(Mode::Annotate));
                window.receive([]);
                assert!(!says_so(&window));
                window.screen.perform(Action::SetMode(Mode::Browse));
                window.receive([view(1, |_| {})]);
                assert!(says_so(&window));
                window.answer(&Request::Freeze, answer);
                assert!(!says_so(&window));
            }
        }
    }

    #[test]
    fn a_refused_freeze_returns_to_browsing_with_its_cause() {
        let mut window = Window::open();
        window.screen.perform(Action::SetMode(Mode::Annotate));
        window.answer(&Request::Freeze, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.state().mode, Mode::Browse);
        assert_eq!(window.screen.notice, "理由");
    }

    #[test]
    fn annotating_ends_when_the_host_releases_the_page_or_the_browser_is_gone() {
        for ending in [
            version(2, false),
            view(2, |v| {
                v.phase = Phase::Crashed {
                    reason: "signal 9".into(),
                }
            }),
        ] {
            let mut window = Window::open();
            window.screen.perform(Action::SetMode(Mode::Annotate));
            window.answer(&Request::Freeze, session(1, true));
            window.receive([version(1, true)]);
            assert_eq!(window.state().mode, Mode::Annotate);
            window.receive([ending]);
            assert_eq!(window.state().mode, Mode::Browse);
            assert_eq!(window.requests(), [Request::Freeze]);
        }
    }

    #[test]
    fn only_the_newest_prompt_is_kept_and_a_refusal_is_its_reason() {
        let draft = |text| draft(1, text);
        let mut window = Window::open();
        for _ in 0..2 {
            window
                .screen
                .perform(Action::Request(Request::FeedbackPrompt));
        }
        let newest = window.last_id();
        window.reply(newest, Ok(Reply::Prompt(draft("new"))));
        window.reply(newest - 1, Ok(Reply::Prompt(draft("old"))));
        assert_eq!(window.state().prompt, Some(Ok(draft("new"))));
        window
            .screen
            .perform(Action::Request(Request::FeedbackPrompt));
        window.answer(&Request::FeedbackPrompt, Err(refusal(ErrorCode::TooLarge)));
        assert_eq!(
            window.state().prompt,
            Some(Err(refusal(ErrorCode::TooLarge)))
        );
        assert_eq!(window.screen.notice, "");
    }

    fn version(revision: u64, stopped: bool) -> LinkEvent {
        view(revision, |v| {
            v.frozen = stopped.then(frozen);
        })
    }

    fn session(revision: u64, stopped: bool) -> Result<Reply> {
        let LinkEvent::Session(view) = version(revision, stopped) else {
            unreachable!()
        };
        Ok(Reply::Session(view))
    }

    #[test]
    fn an_update_before_freeze_succeeds_is_not_a_thaw() {
        for reenter in [false, true] {
            for view_first in [false, true] {
                let mut window = Window::open();
                window.receive([version(1, false)]);
                window.screen.perform(Action::SetMode(Mode::Annotate));
                let mut revision = 2;
                if reenter {
                    window.answer(&Request::Freeze, session(2, true));
                    window.screen.perform(Action::SetMode(Mode::Browse));
                    window.screen.perform(Action::SetMode(Mode::Annotate));
                    window.answer(&Request::Unfreeze.at(1), Ok(Reply::Done));
                    revision = 3;
                }
                window.receive([version(revision, false)]);
                if view_first {
                    window.receive([version(revision + 1, true)]);
                }
                window.answer(&Request::Freeze, session(revision + 1, true));
                assert_eq!(window.state().mode, Mode::Annotate);
                if !view_first {
                    window.receive([version(revision + 1, true)]);
                }
                assert_eq!(window.state().mode, Mode::Annotate);
                assert!(what_the_page_does(window.state()).contains("止まっています"));
            }
        }
    }

    #[test]
    fn the_answer_to_a_freeze_obeys_the_newest_view_and_the_last_mode_change() {
        for (later, expected) in [
            (None, Mode::Annotate),
            (Some(version(5, false)), Mode::Browse),
            (Some(version(5, true)), Mode::Annotate),
        ] {
            let mut window = Window::open();
            window.receive([version(1, false)]);
            window.screen.perform(Action::SetMode(Mode::Annotate));
            window.receive([version(3, false)]);
            window.receive(later);
            window.answer(&Request::Freeze, session(4, true));
            assert_eq!(window.requests(), [Request::Freeze]);
            assert_eq!(window.state().mode, expected);
            window.receive([version(6, false)]);
            assert_eq!(window.state().mode, Mode::Browse);
        }

        let mut window = Window::open();
        window.receive([version(1, false)]);
        window.screen.perform(Action::SetMode(Mode::Annotate));
        window.receive([version(3, false)]);
        window.screen.perform(Action::SetMode(Mode::Browse));
        window.answer(&Request::Freeze, session(4, true));
        window.receive([version(4, true)]);
        assert_eq!(window.state().mode, Mode::Browse);
        assert_eq!(window.requests().last(), Some(&Request::Unfreeze.at(1)));
    }

    #[test]
    fn a_freeze_that_is_wanted_again_before_its_answer_is_asked_for_once() {
        for is_wanted_again in [false, true] {
            for is_done in [false, true] {
                let mut window = Window::open();
                window.receive([version(1, false)]);
                window.screen.perform(Action::SetMode(Mode::Annotate));
                if is_wanted_again {
                    window.screen.perform(Action::SetMode(Mode::Browse));
                    window.screen.perform(Action::SetMode(Mode::Annotate));
                }
                if is_done {
                    window.answer(&Request::Freeze, session(2, true));
                    assert_eq!(window.state().mode, Mode::Annotate);
                    assert!(window.screen.notice.is_empty());
                } else {
                    window.answer(&Request::Freeze, Err(refusal(ErrorCode::Timeout)));
                    assert_eq!(window.state().mode, Mode::Browse);
                    assert_eq!(window.screen.notice, "理由");
                }
                assert_eq!(window.requests(), [Request::Freeze]);
            }
        }
    }

    #[test]
    fn a_coalesced_thaw_settles_a_freeze_on_either_side_of_its_reply() {
        use web_preview::outbox::{Outbox, Outgoing};

        for reply_first in [true, false] {
            let mut window = Window::open();
            window.receive([version(1, false)]);
            window.screen.perform(Action::SetMode(Mode::Annotate));
            let outbox = Outbox::new();
            for event in [version(2, true), version(3, false)] {
                let LinkEvent::Session(view) = event else {
                    unreachable!()
                };
                outbox.put_session(*view);
            }
            let Some(Outgoing::Session(latest)) = outbox.next(std::time::Duration::ZERO) else {
                panic!("missing coalesced session");
            };
            assert_eq!(latest.revision, 3);
            let mut events = [
                LinkEvent::Reply {
                    id: 1,
                    result: session(2, true),
                },
                LinkEvent::Session(latest),
            ];
            if !reply_first {
                events.reverse();
            }
            window.receive(events);
            assert_eq!(window.state().mode, Mode::Browse);
            assert!(!what_the_page_does(window.state()).contains("止まっています"));
            window.receive([version(2, true)]);
            assert_eq!(window.state().view.as_ref().unwrap().revision, 3);
            window.receive([version(4, true)]);
            assert_eq!(window.state().mode, Mode::Browse);
        }
    }

    #[test]
    fn only_a_frozen_view_confirms_the_latest_freeze() {
        for reply_first in [true, false] {
            let mut window = Window::open();
            window.receive([version(3, false)]);
            window.screen.perform(Action::SetMode(Mode::Annotate));
            assert!(!what_the_page_does(window.state()).contains("止まっています"));
            if reply_first {
                window.reply(1, session(4, true));
            }
            window.receive([version(3, false), version(4, true), version(2, false)]);
            if !reply_first {
                window.reply(1, session(4, true));
            }
            assert_eq!(window.state().mode, Mode::Annotate);
            assert!(what_the_page_does(window.state()).contains("止まっています"));
            window.receive([version(5, false)]);
            assert_eq!(window.state().mode, Mode::Browse);
        }
    }

    fn annotation(id: u64) -> Annotation {
        Annotation {
            id,
            frame: 7,
            mark: Mark::Region(CssRect {
                x: 1.0,
                y: 1.0,
                width: 2.0,
                height: 2.0,
            }),
            comment: "広げる".into(),
            review: Default::default(),
        }
    }

    fn edit() -> Request {
        Request::FeedbackEdit {
            id: 1,
            comment: "広げる".into(),
        }
    }

    fn add() -> Request {
        Request::FeedbackAdd {
            frame: 7,
            mark: MarkRequest::Element(Target::Selector("#a".into())),
            comment: "広げる".into(),
        }
    }

    fn add_a_region() -> Request {
        Request::FeedbackAdd {
            frame: 1,
            mark: MarkRequest::Region(CssRect {
                x: 1.0,
                y: 2.0,
                width: 3.0,
                height: 4.0,
            }),
            comment: "追加".into(),
        }
    }

    fn list(revision: u64, ids: &[u64]) -> Result<Reply> {
        Ok(Reply::Feedback(Feedback {
            revision,
            frames: vec![frozen()],
            annotations: ids.iter().copied().map(annotation).collect(),
        }))
    }

    fn feedback_view(revision: u64) -> LinkEvent {
        view(revision, |v| {
            v.feedback_revision = revision;
        })
    }

    fn added(id: u64) -> Result<Reply> {
        Ok(Reply::Annotation(Box::new(annotation(id))))
    }

    #[test]
    fn a_list_between_two_adds_cannot_deselect_the_second_annotation() {
        for notice_first in [false, true] {
            for list_first in [false, true] {
                let mut window = Window::open();
                window.receive([feedback_view(1)]);
                window.reply(1, list(1, &[]));
                window.screen.perform(Action::Request(add()));
                window.screen.perform(Action::Request(add()));
                window.reply(2, added(1));
                window.receive([feedback_view(2)]);
                let between = window.last_id();
                if list_first {
                    window.reply(between, list(2, &[1]));
                }
                if notice_first {
                    window.receive([feedback_view(3)]);
                }
                window.reply(3, added(2));
                if !list_first {
                    window.reply(between, list(2, &[1]));
                }
                assert_eq!(window.state().selected, Some(2));
                if !notice_first {
                    window.receive([feedback_view(3)]);
                }
                window.answer(&Request::FeedbackList, list(3, &[1, 2]));
                assert_eq!(window.state().feedback.revision, 3);
                assert_eq!(window.state().selected, Some(2));
                window.receive([feedback_view(4)]);
                window.answer(&Request::FeedbackList, list(4, &[1]));
                assert_eq!(window.state().selected, None);
            }
        }
    }

    #[test]
    fn an_add_checks_for_deletion_even_if_the_list_arrived_before_success() {
        let mut window = Window::open();
        window.receive([feedback_view(1)]);
        window.reply(1, list(1, &[1]));
        window.screen.perform(Action::Request(add()));
        window.receive([feedback_view(3)]);
        window.reply(3, list(3, &[1]));
        window.reply(2, added(2));
        assert_eq!(window.state().selected, Some(2));
        assert_eq!(window.requests()[3..], [Request::FeedbackList]);
        window.reply(4, list(3, &[1]));
        assert_eq!(window.state().selected, None);
    }

    #[test]
    fn a_failed_list_after_an_add_does_not_turn_an_older_list_into_a_deletion() {
        let mut window = Window::open();
        window.receive([feedback_view(1)]);
        window.screen.perform(Action::Request(add()));
        window.receive([feedback_view(2)]);
        window.reply(2, added(2));
        let check = window.last_id();
        window.reply(1, list(2, &[1]));
        window.reply(check, Err(refusal(ErrorCode::Timeout)));
        assert_eq!(window.screen.notice, "理由");
        assert_eq!(window.state().selected, Some(2));
        window.receive([feedback_view(3)]);
        window.answer(&Request::FeedbackList, list(3, &[1]));
        assert_eq!(window.state().selected, None);
    }

    #[test]
    fn manual_selection_supersedes_a_pending_edit_or_add_but_keeps_its_error() {
        for request in [edit(), add()] {
            for selected in [Some(2), None] {
                for refused in [false, true] {
                    let mut window = Window::open();
                    window.screen.perform(Action::Request(request.clone()));
                    window.screen.perform(Action::Select(selected));
                    if refused {
                        window.reply(1, Err(refusal(ErrorCode::Conflict)));
                        assert_eq!(window.screen.notice, "理由");
                    } else {
                        window.reply(1, Ok(Reply::Annotation(Box::new(annotation(1)))));
                    }
                    assert_eq!(window.state().selected, selected);
                }
            }
        }
    }

    #[test]
    fn a_list_from_before_an_add_cannot_clear_its_selection() {
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let mut window = Window::open();
            window.receive([feedback_view(1)]);
            window.screen.perform(Action::Request(add()));
            for event in order {
                match event {
                    0 => window.receive([feedback_view(2)]),
                    1 => window.reply(2, Ok(Reply::Annotation(Box::new(annotation(2))))),
                    _ => window.reply(1, list(1, &[1])),
                }
            }
            assert_eq!(window.state().selected, Some(2), "{order:?}");
            assert_eq!(window.requests().last(), Some(&Request::FeedbackList));
            window.reply(3, list(2, &[1, 2]));
            assert_eq!(window.state().feedback.revision, 2);
            assert_eq!(window.state().selected, Some(2));
            window.receive([feedback_view(3)]);
            window.reply(4, list(3, &[1]));
            assert_eq!(window.state().selected, None);
        }
    }

    #[test]
    fn a_deleted_annotation_stays_deleted_when_its_edit_arrives_last() {
        let mut window = Window::open();
        window.receive([feedback_view(1)]);
        window.reply(1, list(1, &[1]));
        window.screen.perform(Action::Select(Some(1)));
        window.screen.perform(Action::Request(edit()));
        window.receive([feedback_view(3)]);
        window.reply(3, list(3, &[]));
        assert_eq!(window.state().selected, None);
        window.reply(2, Ok(Reply::Annotation(Box::new(annotation(1)))));
        assert_eq!(window.state().selected, None);
    }

    #[test]
    fn deleting_the_edit_target_or_clearing_the_list_supersedes_an_edit() {
        for (next, selected) in [
            (Request::FeedbackDelete { id: 1 }, None),
            (Request::FeedbackClear, None),
            (Request::FeedbackDelete { id: 2 }, Some(1)),
        ] {
            let mut window = Window::open();
            window.screen.perform(Action::Request(edit()));
            window.screen.perform(Action::Request(next));
            window.reply(1, Ok(Reply::Annotation(Box::new(annotation(1)))));
            assert_eq!(window.state().selected, selected);
        }
    }

    #[test]
    fn a_newer_list_can_precede_its_notification_and_an_earlier_list() {
        let mut window = Window::open();
        window.receive([feedback_view(1)]);
        window
            .screen
            .perform(Action::Request(Request::FeedbackList));
        window.reply(2, list(2, &[1, 2]));
        window.screen.perform(Action::Select(Some(2)));
        window.reply(1, list(1, &[1]));
        assert_eq!(window.state().feedback.revision, 2);
        assert_eq!(window.state().selected, Some(2));
        window.receive([feedback_view(2)]);
        assert_eq!(window.last_id(), 2);
    }

    fn all_pending() -> Window {
        let mut window = Window::open();
        window.receive([view(5, |v| {
            v.console_seq = 1;
            v.network_seq = 1;
            v.feedback_revision = 1;
        })]);
        for request in [
            Request::FeedbackPrompt,
            inspect("#a"),
            edit(),
            Request::Status,
        ] {
            window.screen.perform(Action::Request(request));
        }
        window.screen.perform(Action::SetMode(Mode::Annotate));
        assert_eq!(window.last_id(), 8);
        window
    }

    #[test]
    fn only_the_matching_reply_settles_each_request() {
        let mut window = all_pending();
        let pending = window.screen.pending.replies.clone();
        assert_eq!(pending.len(), 8);
        let (meta, _) = canned::frame(Demo::Preview).unwrap();
        window.receive([
            LinkEvent::Frame(meta, vec![]),
            view(6, |v| {
                v.console_seq = 2;
                v.network_seq = 2;
                v.feedback_revision = 1;
                v.frozen = Some(frozen());
            }),
            feedback_view(4),
        ]);
        window.reply(99, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.screen.pending.replies, pending);
        assert_eq!(window.state().view.as_ref().unwrap().revision, 6);
        assert_eq!(window.screen.notice, "");
        for id in (1..=8).rev() {
            window.reply(id, Err(refusal(ErrorCode::Timeout)));
            for other in 1..=8 {
                assert_eq!(
                    window.screen.pending.replies.contains_key(&other),
                    other < id
                );
            }
        }
        assert_eq!(window.state().mode, Mode::Browse);
        assert_eq!(
            window.state().prompt,
            Some(Err(refusal(ErrorCode::Timeout)))
        );
        assert_eq!(window.screen.notice, "理由");
        assert_eq!(
            window.requests()[7..],
            [requests_after(None), seqs_after(None)]
        );
    }

    #[test]
    fn changing_connections_invalidates_every_pending_request_and_revision() {
        for lost in [true, false] {
            let mut window = all_pending();
            if lost {
                window.receive([
                    LinkEvent::Lost {
                        reason: "終了".into(),
                    },
                    version(7, true),
                ]);
            } else {
                window.receive([LinkEvent::Connected]);
            }
            assert!(window.screen.pending.replies.is_empty());
            assert!(window.state().view.is_none());
            for id in 1..=8 {
                window.reply(id, Err(refusal(ErrorCode::Conflict)));
            }
            assert_eq!(window.screen.notice, "");
            assert!(window.state().prompt.is_none());
            assert_eq!(window.state().mode, Mode::Browse);
            if lost {
                window.receive([LinkEvent::Connected]);
            }
            window.receive([feedback_view(1)]);
            assert_eq!(window.state().view.as_ref().unwrap().revision, 1);
            assert_eq!(window.last_id(), 9);
        }
    }

    #[test]
    fn a_session_reply_and_a_notification_share_one_revision_order() {
        for reply_first in [true, false] {
            let mut window = Window::open();
            window.screen.perform(Action::Request(Request::Status));
            let LinkEvent::Session(view) = version(4, false) else {
                unreachable!()
            };
            let mut events = [
                LinkEvent::Reply {
                    id: 1,
                    result: Ok(Reply::Session(view)),
                },
                version(3, true),
            ];
            if !reply_first {
                events.reverse();
            }
            window.receive(events);
            assert_eq!(window.state().view.as_ref().unwrap().revision, 4);
        }
    }

    #[test]
    fn a_new_feedback_revision_invalidates_an_older_prompt_in_either_order() {
        for reply_first in [false, true] {
            let mut window = Window::open();
            window
                .screen
                .perform(Action::Request(Request::FeedbackPrompt));
            let mut events = [
                LinkEvent::Reply {
                    id: 1,
                    result: Err(refusal(ErrorCode::TooLarge)),
                },
                feedback_view(2),
            ];
            if !reply_first {
                events.reverse();
            }
            window.receive(events);
            assert!(window.state().prompt.is_none());
        }
    }

    fn draft(revision: u64, text: &str) -> PromptDraft {
        PromptDraft {
            revision,
            text: text.into(),
            screenshots: Vec::new(),
            shortened: false,
        }
    }

    fn made(revision: u64) -> Result<Reply> {
        Ok(Reply::Prompt(draft(revision, "本文")))
    }

    fn says_changed_again(window: &Window) -> bool {
        matches!(&window.state().prompt, Some(Err(error)) if error.message.starts_with(CHANGED_AGAIN))
    }

    #[test]
    fn a_prompt_requested_after_an_add_survives_its_delayed_notice() {
        for reply_first in [false, true] {
            for list_first in [false, true] {
                let mut window = Window::open();
                window.receive([feedback_view(1)]);
                window.reply(1, list(1, &[]));
                window.screen.perform(Action::Request(add()));
                window.reply(2, added(1));
                window
                    .screen
                    .perform(Action::Request(Request::FeedbackPrompt));
                let prompt = window.last_id();
                let result = Ok(Reply::Prompt(draft(2, "with a")));
                if reply_first {
                    window.reply(prompt, result.clone());
                }
                if list_first {
                    window.answer(&Request::FeedbackList, list(2, &[1]));
                }
                window.receive([feedback_view(2)]);
                if !reply_first {
                    window.reply(prompt, result);
                }
                if !list_first {
                    window.answer(&Request::FeedbackList, list(2, &[1]));
                }
                assert_eq!(window.state().prompt, Some(Ok(draft(2, "with a"))));
                assert_eq!(window.last_id(), prompt);
                window.receive([feedback_view(3)]);
                assert!(window.state().prompt.is_none());
            }
        }
    }

    fn on_screen_with_a_prompt() -> Window {
        let mut window = Window::open();
        window.screen.show_tab(FEEDBACK_TAB);
        window.screen.prepare(WIDE, &mut window.text);
        window.receive([feedback_view(1)]);
        window.answer(&Request::FeedbackList, list(1, &[1]));
        window.answer(&Request::FeedbackPrompt, Ok(Reply::Prompt(draft(1, "one"))));
        assert_eq!(window.state().prompt, Some(Ok(draft(1, "one"))));
        window
    }

    #[test]
    fn a_stored_change_ends_the_prompt_that_was_made_before_it() {
        let delete = Request::FeedbackDelete { id: 1 };
        for (change, stored) in [
            (add(), added(2)),
            (edit(), added(1)),
            (delete, Ok(Reply::Done)),
        ] {
            for notice_first in [false, true] {
                let mut window = on_screen_with_a_prompt();
                let asked = send(&mut window, change.clone());
                assert_eq!(window.state().prompt, Some(Ok(draft(1, "one"))));
                if notice_first {
                    window.receive([feedback_view(2)]);
                }
                window.reply(asked, stored.clone());
                assert_eq!(window.state().prompt, None, "{change:?}");
                if !notice_first {
                    window.receive([feedback_view(2)]);
                }
                window.answer(&Request::FeedbackList, list(2, &[2]));
                window.answer(&Request::FeedbackPrompt, Ok(Reply::Prompt(draft(2, "two"))));
                assert_eq!(window.state().prompt, Some(Ok(draft(2, "two"))));
                let settled = window.last_id();
                window.receive([feedback_view(2)]);
                assert_eq!(window.state().prompt, Some(Ok(draft(2, "two"))));
                assert_eq!(window.last_id(), settled);
            }
        }
    }

    #[test]
    fn each_stored_change_ends_a_prompt_that_holds_only_the_ones_before_it() {
        for later_first in [false, true] {
            let mut window = on_screen_with_a_prompt();
            let first = send(&mut window, add());
            let prompt = send(&mut window, Request::FeedbackPrompt);
            let second = send(&mut window, add());
            if later_first {
                window.reply(second, added(3));
            } else {
                window.reply(first, added(2));
            }
            window.reply(prompt, Ok(Reply::Prompt(draft(2, "two"))));
            let offered = Some(Ok(draft(2, "two"))).filter(|_| !later_first);
            assert_eq!(window.state().prompt, offered);
            if later_first {
                window.reply(first, added(2));
            } else {
                window.reply(second, added(3));
            }
            assert_eq!(window.state().prompt, None);
            window.answer(&Request::FeedbackPrompt, made(3));
            assert_eq!(window.state().prompt, Some(Ok(draft(3, "本文"))));
        }
    }

    #[test]
    fn a_stored_change_ends_a_prompt_that_holds_only_unseen_changes_of_another_window() {
        let delete = Request::FeedbackDelete { id: 1 };
        for (change, stored) in [
            (add(), added(2)),
            (edit(), added(1)),
            (delete, Ok(Reply::Done)),
        ] {
            for prompt_first in [false, true] {
                let mut window = on_screen_with_a_prompt();
                window.receive([feedback_view(2)]);
                window.answer(&Request::FeedbackList, list(2, &[1]));
                let prompt = window.last_id();
                let changed = send(&mut window, change.clone());
                window.receive([feedback_view(3)]);
                if prompt_first {
                    window.reply(prompt, made(3));
                    assert_eq!(window.state().prompt, Some(Ok(draft(3, "本文"))));
                }
                window.answer(&Request::FeedbackList, list(3, &[1]));
                window.reply(changed, stored.clone());
                if !prompt_first {
                    window.reply(prompt, made(3));
                }
                assert_eq!(window.state().prompt, None, "{change:?}");

                window.answer(&Request::FeedbackPrompt, made(4));
                let whole = Some(Ok(draft(4, "本文")));
                assert_eq!(window.state().prompt, whole);
                let asked = window.prompts_asked_for();
                window.receive([feedback_view(4)]);
                window.answer(&Request::FeedbackList, list(4, &[1, 2]));
                assert_eq!(window.state().prompt, whole);
                assert_eq!(window.prompts_asked_for(), asked);
            }
        }
    }

    #[test]
    fn a_prompt_that_the_list_came_before_is_asked_for_again_after_a_stored_change() {
        let mut window = on_screen_with_a_prompt();
        let lookup = send(&mut window, add());
        let prompt = send(&mut window, Request::FeedbackPrompt);
        let changed = send(&mut window, edit());
        window.receive([feedback_view(3)]);
        window.answer(&Request::FeedbackList, list(3, &[1, 3]));
        window.reply(prompt, made(3));
        window.reply(lookup, added(3));
        window.reply(changed, added(1));
        window.answer(&Request::FeedbackPrompt, made(3));
        assert_eq!(window.state().prompt, Some(Ok(draft(3, "本文"))));
    }

    #[test]
    fn only_a_stored_change_starts_the_count_of_outdated_prompts_anew() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Answered {
            BeforeThePrompt,
            AfterThePrompt,
        }
        for change in [add(), edit(), Request::FeedbackDelete { id: 1 }] {
            for answered in [Answered::BeforeThePrompt, Answered::AfterThePrompt] {
                for is_stored in [false, true] {
                    let context = format!("{change:?}, {answered:?}, stored: {is_stored}");
                    let mut window = on_screen_with_a_prompt();
                    let first = send(&mut window, Request::FeedbackPrompt);
                    let asked = window.prompts_asked_for();
                    window.receive([feedback_view(2)]);
                    window.reply(first, made(1));
                    let second = window.last_id();
                    assert_eq!(window.prompts_asked_for(), asked + 1);
                    window.answer(&Request::FeedbackList, list(2, &[1]));

                    let changed = send(&mut window, change.clone());
                    let answer = match (&change, is_stored) {
                        (_, false) => Err(refusal(ErrorCode::Conflict)),
                        (Request::FeedbackDelete { .. }, true) => Ok(Reply::Done),
                        (_, true) => added(1),
                    };
                    if answered == Answered::BeforeThePrompt {
                        window.reply(changed, answer.clone());
                    }
                    window.receive([feedback_view(3)]);
                    window.reply(second, made(2));
                    if answered == Answered::AfterThePrompt {
                        assert_eq!(window.state().prompt, None, "{context}");
                        window.answer(&Request::FeedbackList, list(3, &[1]));
                        assert_eq!(window.prompts_asked_for(), asked + 1, "{context}");
                        window.reply(changed, answer);
                    }
                    assert_eq!(says_changed_again(&window), !is_stored, "{context}");
                    let more = usize::from(is_stored);
                    assert_eq!(window.prompts_asked_for(), asked + 1 + more, "{context}");
                    if !is_stored {
                        continue;
                    }
                    window.answer(&Request::FeedbackPrompt, made(4));
                    let whole = Some(Ok(draft(4, "本文")));
                    assert_eq!(window.state().prompt, whole, "{context}");
                }
            }
        }
    }

    #[test]
    fn a_prompt_waits_for_the_last_of_several_changes_before_it_is_given_up() {
        for ends_by in ["refusals", "a prompt of the person", "a lost connection"] {
            let mut window = on_screen_with_a_prompt();
            let first = send(&mut window, Request::FeedbackPrompt);
            window.receive([feedback_view(2)]);
            window.reply(first, made(1));
            let second = window.last_id();
            let changes = [add(), add()];
            let changes = changes.map(|change| send(&mut window, change));
            window.receive([feedback_view(3)]);
            window.reply(second, made(2));
            window.reply(changes[0], Err(refusal(ErrorCode::Timeout)));
            assert_eq!(window.state().prompt, None);
            match ends_by {
                "refusals" => {
                    window.reply(changes[1], Err(refusal(ErrorCode::Timeout)));
                    assert!(says_changed_again(&window));
                }
                "a prompt of the person" => {
                    let prompt = send(&mut window, Request::FeedbackPrompt);
                    window.reply(changes[1], Err(refusal(ErrorCode::Timeout)));
                    assert_eq!(window.state().prompt, None);
                    window.reply(prompt, made(3));
                    assert_eq!(window.state().prompt, Some(Ok(draft(3, "本文"))));
                }
                _ => {
                    let reason = "切れました".into();
                    window.receive([LinkEvent::Lost { reason }, LinkEvent::Connected]);
                    window.reply(changes[1], Err(refusal(ErrorCode::Timeout)));
                    assert_eq!(window.state().prompt, None);
                    window.receive([feedback_view(3)]);
                    window.answer(&Request::FeedbackList, list(3, &[1]));
                    window.answer(&Request::FeedbackPrompt, made(3));
                    assert_eq!(window.state().prompt, Some(Ok(draft(3, "本文"))));
                }
            }
        }
    }

    #[test]
    fn a_refused_change_leaves_the_prompt() {
        for change in [add(), edit(), Request::FeedbackDelete { id: 1 }] {
            let mut window = on_screen_with_a_prompt();
            let asked = send(&mut window, change);
            window.reply(asked, Err(refusal(ErrorCode::Conflict)));
            assert_eq!(window.state().prompt, Some(Ok(draft(1, "one"))));
            assert_eq!(window.last_id(), asked);
        }
    }

    #[test]
    fn an_answer_that_overtakes_another_never_makes_the_newest_prompt_look_old() {
        for id_of_the_last in [2, 3] {
            let mut window = on_screen_with_a_prompt();
            let first = send(&mut window, add());
            let second = send(&mut window, add());
            window.receive([feedback_view(3)]);
            window.answer(&Request::FeedbackList, list(3, &[1, 2, 3]));
            window.answer(&Request::FeedbackPrompt, Ok(Reply::Prompt(draft(3, "all"))));
            let asked = window.last_id();
            let mut late = [(first, added(2)), (second, added(3))];
            if id_of_the_last == 2 {
                late.reverse();
            }
            for (id, answer) in late {
                window.reply(id, answer);
                assert_eq!(window.state().prompt, Some(Ok(draft(3, "all"))));
            }
            assert_eq!(window.last_id(), asked);
        }
    }

    #[test]
    fn a_prompt_crossing_a_change_is_requested_once_more() {
        for refused in [false, true] {
            let mut window = Window::open();
            window
                .screen
                .perform(Action::Request(Request::FeedbackPrompt));
            window.receive([feedback_view(1)]);
            window.reply(1, Ok(Reply::Prompt(draft(0, "old"))));
            assert!(window.state().prompt.is_none());
            let expected = if refused {
                Err(refusal(ErrorCode::TooLarge))
            } else {
                Ok(draft(1, "new"))
            };
            window.answer(
                &Request::FeedbackPrompt,
                expected.clone().map(Reply::Prompt),
            );
            assert_eq!(window.state().prompt, Some(expected));
            assert_eq!(window.last_id(), 3);
        }
    }

    #[test]
    fn another_change_during_prompt_refresh_gives_a_reason_and_stops() {
        let mut window = Window::open();
        window
            .screen
            .perform(Action::Request(Request::FeedbackPrompt));
        window.receive([feedback_view(1), feedback_view(2)]);
        window.answer(&Request::FeedbackPrompt, Ok(Reply::Prompt(draft(1, "old"))));
        assert_eq!(window.state().prompt, None);
        assert_eq!(window.last_id(), 3);
        window.receive([feedback_view(3)]);
        window.answer(&Request::FeedbackPrompt, Ok(Reply::Prompt(draft(2, "old"))));
        let Some(Err(error)) = &window.state().prompt else {
            panic!("expected a reason to request a new prompt");
        };
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(!error.message.is_empty());
        assert_eq!(window.last_id(), 3);
        window
            .screen
            .perform(Action::Request(Request::FeedbackPrompt));
        window.answer(&Request::FeedbackPrompt, Ok(Reply::Prompt(draft(3, "new"))));
        assert_eq!(window.state().prompt, Some(Ok(draft(3, "new"))));
    }

    const CHANGED_AGAIN: &str = "注釈が再び変更されました";

    #[derive(Clone, Copy, Debug)]
    enum Act {
        Edit,
        Add,
        AddAnElement,
        AnotherWindowEdits,
        AnotherWindowClears,
        Prompt,
    }

    #[derive(Clone, Copy, Debug)]
    enum Step {
        Act(Act),
        Answer,
        Notice { merges: bool },
        LookupEnds { is_refused: bool },
        Reconnect,
    }

    struct Exchange {
        window: Window,
        heard: usize,
        answers: std::collections::VecDeque<(u64, Result<Reply>)>,
        notices: std::collections::VecDeque<u64>,
        views: u64,
        revision: u64,
        ids: Vec<u64>,
        too_large_at: Option<u64>,
        said_changed_again: bool,
        lookups: Vec<u64>,
        behind_lookups: Vec<(u64, Vec<u64>)>,
        stored: HashMap<u64, u64>,
        known_as_stored: u64,
    }

    impl Exchange {
        fn with_one_annotation(is_on_screen: bool, text: TextStore) -> Self {
            let mut window = Window::open_with(text);
            if is_on_screen {
                window.screen.show_tab(FEEDBACK_TAB);
                window.screen.prepare(WIDE, &mut window.text);
            }
            let mut exchange = Self {
                window,
                heard: 0,
                answers: Default::default(),
                notices: [1].into(),
                views: 0,
                revision: 1,
                ids: vec![1],
                too_large_at: None,
                said_changed_again: false,
                lookups: Vec::new(),
                behind_lookups: Vec::new(),
                stored: HashMap::new(),
                known_as_stored: 0,
            };
            exchange.deliver_everything();
            exchange
        }

        fn change(&mut self) {
            self.revision += 1;
            self.notices.push_back(self.revision);
        }

        fn change_by_the_window(&mut self, request: u64) {
            self.change();
            self.stored.insert(request, self.revision);
        }

        fn add_a_mark(&mut self, request: u64) {
            self.change_by_the_window(request);
            self.ids.push(self.revision);
            self.answers.push_back((request, added(self.revision)));
        }

        fn never_offers_a_prompt_without_a_stored_change(&self, context: &str) {
            if let Some(Ok(draft)) = &self.window.state().prompt {
                assert!(draft.revision >= self.known_as_stored, "{context}");
            }
        }

        fn hear_the_window(&mut self) {
            let requests = self.window.peer.requests.borrow().clone();
            for request in &requests[self.heard..] {
                self.heard += 1;
                let asked = self.heard as u64;
                let answer = match request {
                    Request::FeedbackEdit { id, .. } if self.ids.contains(id) => {
                        self.change_by_the_window(asked);
                        added(*id)
                    }
                    Request::FeedbackEdit { .. } => Err(refusal(ErrorCode::NotFound)),
                    Request::FeedbackAdd {
                        mark: MarkRequest::Element(_),
                        ..
                    } => {
                        self.lookups.push(asked);
                        continue;
                    }
                    Request::FeedbackAdd { .. } => {
                        self.add_a_mark(asked);
                        continue;
                    }
                    Request::FeedbackPrompt if !self.lookups.is_empty() => {
                        self.behind_lookups.push((asked, self.lookups.clone()));
                        continue;
                    }
                    Request::FeedbackList => list(self.revision, &self.ids),
                    Request::FeedbackPrompt => self.composed(),
                    other => panic!("{other:?}"),
                };
                self.answers.push_back((asked, answer));
            }
        }

        fn end_a_lookup(&mut self, is_refused: bool) {
            let ended = self.lookups.remove(0);
            if is_refused {
                let refused = Err(refusal(ErrorCode::Timeout));
                self.answers.push_back((ended, refused));
            } else {
                self.add_a_mark(ended);
            }
            let has_waited = |(_, lookups): &mut (u64, Vec<u64>)| {
                lookups.retain(|&lookup| lookup != ended);
                lookups.is_empty()
            };
            let ready: Vec<_> = self.behind_lookups.extract_if(.., has_waited).collect();
            for (prompt, _) in ready {
                let composed = self.composed();
                self.answers.push_back((prompt, composed));
            }
        }

        fn composed(&self) -> Result<Reply> {
            if self.ids.is_empty() {
                Err(refusal(ErrorCode::NotFound))
            } else if self.too_large_at == Some(self.revision) {
                Err(refusal(ErrorCode::TooLarge))
            } else {
                Ok(Reply::Prompt(draft(self.revision, "本文")))
            }
        }

        fn take(&mut self, step: Step) {
            match step {
                Step::Act(Act::AnotherWindowEdits) => self.change(),
                Step::Act(Act::AnotherWindowClears) => {
                    self.ids.clear();
                    self.change();
                }
                Step::Act(act) => {
                    let request = match act {
                        Act::Edit => edit(),
                        Act::Add => add_a_region(),
                        Act::AddAnElement => add(),
                        _ => Request::FeedbackPrompt,
                    };
                    let screen = &mut self.window.screen;
                    screen.carry_out(vec![Action::Request(request)]);
                    screen.sync(&mut self.window.text);
                }
                Step::Reconnect => {
                    self.known_as_stored = 0;
                    self.lookups.clear();
                    self.behind_lookups.clear();
                    self.answers.clear();
                    self.notices = [self.revision].into();
                    let reason = "切れました".into();
                    let events = [LinkEvent::Lost { reason }, LinkEvent::Connected];
                    self.window.receive(events);
                }
                Step::LookupEnds { is_refused } => self.end_a_lookup(is_refused),
                Step::Answer => {
                    let (id, answer) = self.answers.pop_front().unwrap();
                    let stored = self.stored.get(&id).copied().unwrap_or(0);
                    self.known_as_stored = self.known_as_stored.max(stored);
                    self.window.reply(id, answer);
                }
                Step::Notice { merges } => {
                    let kept = if merges { 1 } else { self.notices.len() };
                    let revision = self.notices.drain(..=self.notices.len() - kept).last();
                    self.views += 1;
                    let notice = view(self.views, |v| v.feedback_revision = revision.unwrap());
                    self.window.receive([notice]);
                }
            }
            self.said_changed_again |= says_changed_again(&self.window);
            self.hear_the_window();
        }

        fn deliverable(&self) -> Vec<Step> {
            let mut steps = Vec::new();
            if !self.lookups.is_empty() {
                steps.push(Step::LookupEnds { is_refused: true });
                steps.push(Step::LookupEnds { is_refused: false });
            }
            if !self.answers.is_empty() {
                steps.push(Step::Answer);
            }
            if !self.notices.is_empty() {
                steps.push(Step::Notice { merges: false });
            }
            if self.notices.len() > 1 {
                steps.push(Step::Notice { merges: true });
            }
            steps
        }

        fn deliver_everything(&mut self) {
            for _ in 0..200 {
                let Some(&step) = self.deliverable().last() else {
                    return;
                };
                self.take(step);
            }
            panic!("the window asks without an end");
        }

        fn prompts_asked_for(&self) -> usize {
            self.window.prompts_asked_for()
        }
    }

    fn every_order_of(acts: &[Act], is_on_screen: bool, check: impl Fn(&Exchange, &[Step])) {
        let mut orders = 0;
        let mut choices: Vec<(usize, usize)> = Vec::new();
        let mut text = TextStore::new(Default::default());
        loop {
            let mut exchange = Exchange::with_one_annotation(is_on_screen, text);
            let mut left = acts.iter().copied();
            let mut next_act = left.next();
            let mut taken = Vec::new();
            for turn in 0.. {
                let mut open = exchange.deliverable();
                open.extend(next_act.map(Step::Act));
                if open.is_empty() {
                    break;
                }
                if choices.len() == turn {
                    choices.push((0, open.len()));
                }
                let step = open[choices[turn].0];
                taken.push(step);
                exchange.take(step);
                if let Step::Act(_) = step {
                    next_act = left.next();
                }
                check(&exchange, &taken);
            }
            orders += 1;
            text = exchange.window.text;
            while let Some((choice, of)) = choices.pop() {
                if choice + 1 < of {
                    choices.push((choice + 1, of));
                    break;
                }
            }
            if choices.is_empty() {
                assert!(orders >= 10, "{orders}");
                return;
            }
        }
    }

    #[test]
    fn a_prompt_right_after_changes_stays_whatever_the_order_of_answers_and_notices() {
        let edits: &[Act] = &[Act::Edit, Act::Prompt];
        let additions: &[Act] = &[Act::Add, Act::Add, Act::Prompt];
        for (acts, is_on_screen) in [(edits, false), (edits, true), (additions, false)] {
            let asked = Cell::new(None);
            every_order_of(acts, is_on_screen, |exchange, taken| {
                assert!(!exchange.said_changed_again, "{taken:?}");
                exchange.never_offers_a_prompt_without_a_stored_change(&format!("{taken:?}"));
                if taken.len() == 1 {
                    asked.set(None);
                }
                if let Some(Step::Act(Act::Prompt)) = taken.last() {
                    asked.set(Some(exchange.prompts_asked_for()));
                }
                let Some(asked) = asked.get() else {
                    return;
                };
                assert_eq!(exchange.prompts_asked_for(), asked, "{taken:?}");
                if exchange.deliverable().is_empty() {
                    let whole = Some(Ok(draft(acts.len() as u64, "本文")));
                    assert_eq!(exchange.window.state().prompt, whole, "{taken:?}");
                }
            });
        }
    }

    #[test]
    fn the_prompt_of_random_changes_ends_at_the_newest_one() {
        let mut text = TextStore::new(Default::default());
        for seed in 0..500 {
            let mut dice = preview::dice::Dice::new(seed);
            let is_on_screen = dice.below(2) == 0;
            let is_alone = dice.below(3) == 0;
            let mut exchange = Exchange::with_one_annotation(is_on_screen, text);
            exchange.too_large_at = Some(2 + dice.below(8) as u64);
            let mut taken = Vec::new();
            for _ in 0..30 {
                let mut open = exchange.deliverable();
                let mut acts = vec![Act::Edit, Act::Add, Act::AddAnElement, Act::Prompt];
                if !is_alone {
                    acts.push(Act::AnotherWindowEdits);
                }
                if !is_alone && dice.below(8) == 0 {
                    acts.push(Act::AnotherWindowClears);
                }
                open.push(Step::Act(dice.one_of(&acts)));
                if dice.below(8) == 0 {
                    open.push(Step::Reconnect);
                }
                let step = dice.one_of(&open);
                taken.push(step);
                exchange.take(step);
                let context = format!("seed {seed}, on screen: {is_on_screen}: {taken:?}");
                exchange.never_offers_a_prompt_without_a_stored_change(&context);
                assert!(!(is_alone && exchange.said_changed_again), "{context}");
            }
            exchange.deliver_everything();
            let shown = exchange.window.state().prompt.clone();
            let context = format!("seed {seed}, on screen: {is_on_screen}: {shown:?} {taken:?}");
            match shown {
                Some(Ok(draft)) => assert_eq!(draft.revision, exchange.revision, "{context}"),
                _ if exchange.ids.is_empty() => {}
                Some(Err(error)) if error.code == ErrorCode::TooLarge => {
                    assert_eq!(exchange.too_large_at, Some(exchange.revision), "{context}");
                }
                Some(Err(error)) if error.message.starts_with(CHANGED_AGAIN) => {
                    assert!(!is_alone, "{context}");
                }
                _ => assert!(!is_on_screen, "{context}"),
            }
            text = exchange.window.text;
        }
    }

    #[test]
    fn a_change_of_another_window_asks_for_the_prompt_once_more_and_then_says_so() {
        let mut exchange = Exchange::with_one_annotation(false, TextStore::new(Default::default()));
        for act in [Act::Add, Act::Add, Act::Prompt, Act::AnotherWindowEdits] {
            exchange.take(Step::Act(act));
        }
        let asked = exchange.prompts_asked_for();
        exchange.take(Step::Notice { merges: true });
        for _ in 0..3 {
            exchange.take(Step::Answer);
        }
        assert_eq!(exchange.prompts_asked_for(), asked + 1);
        assert_eq!(exchange.window.state().prompt, None);
        assert!(!exchange.said_changed_again);

        exchange.take(Step::Act(Act::AnotherWindowEdits));
        exchange.deliver_everything();
        assert!(exchange.said_changed_again);
        assert_eq!(exchange.prompts_asked_for(), asked + 1);
    }

    #[test]
    fn a_visible_panel_also_asks_once_more_and_then_waits_for_the_next_change() {
        for list_first in [false, true] {
            let mut window = Window::open();
            window.screen.show_tab(FEEDBACK_TAB);
            window.screen.prepare(WIDE, &mut window.text);
            window.receive([feedback_view(1)]);
            window.answer(&Request::FeedbackList, list(1, &[1]));
            window.receive([feedback_view(2)]);
            window.answer(&Request::FeedbackPrompt, made(1));
            window.answer(&Request::FeedbackList, list(2, &[1]));
            assert_eq!(window.prompts_asked_for(), 2);
            window.receive([feedback_view(3)]);
            if list_first {
                window.answer(&Request::FeedbackList, list(3, &[1]));
            }
            window.answer(&Request::FeedbackPrompt, made(2));
            if !list_first {
                window.answer(&Request::FeedbackList, list(3, &[1]));
            }
            window.receive([feedback_view(3)]);
            assert_eq!(window.prompts_asked_for(), 2);
            let Some(Err(error)) = &window.state().prompt else {
                panic!("{:?}", window.state().prompt);
            };
            assert!(error.message.starts_with(CHANGED_AGAIN), "{error:?}");

            window.receive([feedback_view(4)]);
            window.answer(&Request::FeedbackList, list(4, &[1]));
            assert_eq!(window.prompts_asked_for(), 3);
            window.answer(&Request::FeedbackPrompt, made(4));
            assert_eq!(window.state().prompt, Some(Ok(draft(4, "本文"))));
        }
    }

    #[test]
    fn marks_added_while_a_prompt_is_drawn_never_leave_the_panel_without_a_prompt() {
        let text = TextStore::new(Default::default());
        let mut exchange = Exchange::with_one_annotation(true, text);
        let is_a_prompt =
            |(_, answer): &(u64, Result<Reply>)| matches!(answer, Ok(Reply::Prompt(_)));
        for _ in 0..6 {
            exchange.take(Step::Act(Act::Add));
            exchange.take(Step::Notice { merges: true });
            while let Some(at) = exchange.answers.iter().position(|a| !is_a_prompt(a)) {
                let soon = exchange.answers.remove(at).unwrap();
                exchange.answers.push_front(soon);
                exchange.take(Step::Answer);
            }
            if exchange.answers.len() == 1 && exchange.revision.is_multiple_of(2) {
                exchange.take(Step::Answer);
            }
        }
        assert!(!exchange.answers.is_empty());
        exchange.deliver_everything();
        assert!(!exchange.said_changed_again);
        let newest = draft(exchange.revision, "本文");
        assert_eq!(exchange.window.state().prompt, Some(Ok(newest)));
    }

    #[test]
    fn connection_changes_clear_checks_and_refreshes_together() {
        for lost in [true, false] {
            let mut window = Window::open();
            window.receive([feedback_view(1)]);
            window.screen.perform(Action::SetMode(Mode::Annotate));
            let freeze_id = window.last_id();
            window.screen.perform(Action::Request(add()));
            window
                .screen
                .perform(Action::Request(Request::FeedbackPrompt));
            window.receive([feedback_view(1)]);
            window.reply(freeze_id + 1, added(2));
            window.reply(freeze_id + 2, Ok(Reply::Prompt(draft(0, "older"))));
            let refresh_id = window.last_id();
            let pending = window.screen.pending.replies.clone();
            for kind in [
                Waiting::FeedbackBeforeAdd,
                Waiting::Feedback,
                Waiting::Freeze,
                Waiting::Prompt {
                    newest_before: 1,
                    was_outdated_once: true,
                },
            ] {
                assert!(window.screen.pending.has(kind));
            }
            let (meta, bytes) = canned::frame(Demo::Preview).unwrap();
            window.receive([LinkEvent::Frame(meta, bytes), feedback_view(1)]);
            window.reply(100, session(10, false));
            assert_eq!(window.screen.pending.replies, pending);
            if lost {
                window.receive([LinkEvent::Lost {
                    reason: "終了".into(),
                }]);
                assert!(window.screen.pending.replies.is_empty());
            }
            window.receive([LinkEvent::Connected, feedback_view(1)]);
            window.reply(freeze_id, session(10, true));
            window.reply(1, list(2, &[2]));
            window.reply(refresh_id - 1, list(2, &[2]));
            window.reply(refresh_id, Ok(Reply::Prompt(draft(2, "old"))));
            window.answer(&Request::FeedbackList, list(1, &[3]));
            assert_eq!(window.state().view.as_ref().unwrap().revision, 1);
            assert_eq!(window.state().feedback.revision, 1);
            assert_eq!(window.state().mode, Mode::Browse);
            assert!(window.state().selected.is_none());
            assert!(window.state().prompt.is_none());
            assert!(window.screen.pending.replies.is_empty());
        }
    }

    #[test]
    fn a_manual_prompt_request_supersedes_an_automatic_refresh() {
        let mut window = Window::open();
        window
            .screen
            .perform(Action::Request(Request::FeedbackPrompt));
        window.receive([feedback_view(1)]);
        window.reply(1, Ok(Reply::Prompt(draft(0, "old"))));
        let refresh = window.last_id();
        assert_eq!(refresh, 3);
        window
            .screen
            .perform(Action::Request(Request::FeedbackPrompt));
        window.answer(&Request::FeedbackPrompt, Ok(Reply::Prompt(draft(1, "new"))));
        window.reply(refresh, Err(refusal(ErrorCode::Timeout)));
        assert_eq!(window.state().prompt, Some(Ok(draft(1, "new"))));
        assert!(window.screen.notice.is_empty());
    }

    #[test]
    fn returning_to_browse_cancels_a_freeze_even_before_its_reply() {
        for reply in [session(1, true), Err(refusal(ErrorCode::Conflict))] {
            let ends = usize::from(reply.is_ok());
            let mut window = Window::open();
            window.screen.perform(Action::SetMode(Mode::Annotate));
            window.screen.perform(Action::SetMode(Mode::Browse));
            window.receive([version(1, true)]);
            window.reply(1, reply);
            assert_eq!(window.state().mode, Mode::Browse);
            assert!(window.screen.notice.is_empty());
            let ended = [Request::Unfreeze.at(1)];
            assert_eq!(window.requests()[1..], ended[..ends]);
        }
    }

    fn inspect(selector: &str) -> Request {
        Request::Inspect {
            target: Target::Selector(selector.into()),
        }
    }

    fn element(selector: &str) -> Result<Reply> {
        Ok(Reply::Element(Box::new(ElementInfo {
            selector: selector.into(),
            tag: "div".into(),
            text: String::new(),
            html: String::new(),
            rect: CssRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            styles: Vec::new(),
        })))
    }

    #[test]
    fn an_aimed_request_is_sorted_as_the_one_inside() {
        let at = |x: f64| Request::Inspect {
            target: Target::Point { x, y: 1.0 },
        };
        let input = |event| Request::Input { live: 1, event };
        let turn = InputEvent::Wheel {
            x: 1.0,
            y: 1.0,
            dx: 0.0,
            dy: 1.0,
            held: Vec::new(),
            mods: Mods::default(),
        };
        let text = "a".into();
        for (request, is_deliberate, is_about_a_selector) in [
            (Request::Unfreeze, true, false),
            (inspect("#a"), false, true),
            (at(1.0), false, false),
            (input(turn), false, false),
            (input(InputEvent::Insert { text }), true, false),
        ] {
            let aimed = request.clone().at(3);
            for request in [request, aimed.clone(), aimed.at(4)] {
                let story = format!("{request:?}");
                let action = Action::Request(request);
                assert_eq!(action.is_deliberate(), is_deliberate, "{story}");
                assert_eq!(action.is_about_a_selector(), is_about_a_selector, "{story}");
            }
        }

        let mut window = Window::open();
        let (width, height) = (Some(500), None);
        let asked = send(&mut window, Request::Resize { width, height }.at(1));
        assert_eq!(window.state().resized, Asked::Open(asked));
        let asked = send(&mut window, inspect("#a").at(1));
        assert_eq!(window.state().inspected, Asked::Open(asked));
        window.reply(asked, Err(refusal(ErrorCode::NotFound)));
        assert!(window.screen.is_notice_of_a_selector);
    }

    #[test]
    fn only_the_newest_inspection_is_shown() {
        let late: [Result<Reply>; 2] = [element("#a"), Err(refusal(ErrorCode::NotFound))];
        for late in late {
            for late_comes_first in [false, true] {
                let mut window = Window::open();
                for selector in ["#a", "#b"] {
                    window.screen.perform(Action::Request(inspect(selector)));
                }
                let mut replies = vec![(2, element("#b")), (1, late.clone())];
                if late_comes_first {
                    replies.reverse();
                }
                for (id, result) in replies {
                    window.reply(id, result);
                    let shown = window.state().element.as_ref();
                    assert_ne!(shown.map(|element| element.selector.as_str()), Some("#a"));
                }
                assert_eq!(window.state().element.as_ref().unwrap().selector, "#b");
                assert_eq!(window.screen.notice, "");
            }
        }
    }

    #[test]
    fn a_refused_inspection_keeps_the_element_shown_and_says_why() {
        let mut window = Window::open();
        window.screen.perform(Action::Request(inspect("#a")));
        window.answer(&inspect("#a"), element("#a"));
        window.screen.perform(Action::Request(inspect("#b")));
        window.answer(&inspect("#b"), Err(refusal(ErrorCode::NotFound)));
        assert_eq!(window.state().element.as_ref().unwrap().selector, "#a");
        assert_eq!(window.screen.notice, "理由");
    }

    fn look_up(window: &mut Window, selector: &str) -> u64 {
        window.screen.perform(Action::Request(inspect(selector)));
        window.last_id()
    }

    #[test]
    fn only_what_the_person_means_to_do_takes_the_reason_of_a_refusal_away() {
        let mods = Mods::default();
        let button = MouseButton::Left;
        let input = |event| Action::Request(Request::Input { live: 1, event });
        let (x, y) = (1.0, 2.0);
        let press = InputEvent::Press {
            x,
            y,
            button,
            count: 1,
            held: Vec::new(),
            mods,
        };
        let key = InputEvent::Key {
            key: "a".into(),
            code: "KeyA".into(),
            key_code: 65,
            text: Some("a".into()),
            command: None,
            mods,
        };
        let text = InputEvent::Insert {
            text: "日本語".into(),
        };
        let held = vec![button];
        let hover = InputEvent::Move {
            x,
            y,
            held: Vec::new(),
            mods,
        };
        let drag = InputEvent::Move {
            x,
            y,
            held: held.clone(),
            mods,
        };
        let turn = InputEvent::Wheel {
            x,
            y,
            dx: 0.0,
            dy: 1.0,
            held,
            mods,
        };
        let release = InputEvent::Release {
            x,
            y,
            button,
            count: 1,
            held: Vec::new(),
            mods,
        };
        let question = Action::Request(Request::Inspect {
            target: Target::Point { x, y },
        });
        let back = Action::Request(Request::History {
            step: HistoryStep::Back,
        });
        let selector = Action::Request(inspect("#a"));
        for (action, is_deliberate) in [
            (input(hover), false),
            (input(drag), false),
            (input(turn), false),
            (input(release), false),
            (question, false),
            (Action::FrameTaken(3), false),
            (input(press), true),
            (input(key), true),
            (input(text), true),
            (back, true),
            (selector.clone(), false),
            (Action::Select(Some(1)), true),
        ] {
            let mut window = Window::open();
            let open = Request::Open {
                url: "file:///etc/hosts".into(),
                viewport: None,
            };
            window.screen.carry_out(vec![Action::Request(open.clone())]);
            window.answer(&open, Err(refusal(ErrorCode::NavigationRefused)));
            assert_eq!(window.screen.notice, "理由");

            window.screen.carry_out(vec![action.clone()]);
            let left = if is_deliberate { "" } else { "理由" };
            assert_eq!(window.screen.notice, left, "{action:?}");
            if !matches!(action, Action::Request(_)) {
                continue;
            }
            let other = Error::new(ErrorCode::Conflict, "別の理由");
            window.reply(window.last_id(), Err(other));
            let shown = if is_deliberate || action == selector {
                "別の理由"
            } else {
                "理由"
            };
            assert_eq!(window.screen.notice, shown, "{action:?}");
        }
    }

    #[test]
    fn the_reason_of_a_refused_selector_goes_with_the_next_selector() {
        let mut window = Window::open();
        for _ in 0..2 {
            let refused = look_up(&mut window, "#a");
            assert_eq!(window.screen.notice, "");
            window.reply(refused, Err(refusal(ErrorCode::NotFound)));
            assert_eq!(window.screen.notice, "理由");
        }
        let point = Target::Point { x: 1.0, y: 2.0 };
        send(&mut window, Request::Inspect { target: point });
        assert_eq!(window.screen.notice, "理由");
        window.screen.perform(Action::Notice("開けません".into()));
        look_up(&mut window, "#b");
        assert_eq!(window.screen.notice, "開けません");
    }

    #[test]
    fn a_selector_leaves_another_reason_with_the_words_of_its_own_refusal() {
        for request in [add(), edit(), Request::Unfreeze] {
            let mut window = Window::open();
            let selector = look_up(&mut window, "#a");
            window.reply(selector, Err(refusal(ErrorCode::Timeout)));
            let request = Action::Request(request);
            window.screen.carry_out(vec![request.clone()]);
            assert_eq!(window.screen.notice, "", "{request:?}");
            window.reply(window.last_id(), Err(refusal(ErrorCode::Timeout)));
            assert_eq!(window.screen.notice, "理由", "{request:?}");
            let again = look_up(&mut window, "#a");
            assert_eq!(window.screen.notice, "理由", "{request:?}");
            window.reply(again, element("#a"));
            assert_eq!(window.screen.notice, "理由", "{request:?}");
        }
    }

    #[test]
    fn what_goes_with_a_press_does_not_keep_an_old_reason() {
        let mut window = Window::open();
        window.screen.notice = "理由".into();
        window.screen.carry_out(Vec::new());
        assert_eq!(window.screen.notice, "理由");
        let taken = Action::FrameTaken(1);
        window
            .screen
            .carry_out(vec![taken.clone(), Action::Reconnect, taken]);
        assert_eq!(window.screen.notice, "");
    }

    #[test]
    fn a_question_about_an_element_is_open_until_its_own_answer() {
        for refused in [false, true] {
            let mut window = Window::open();
            assert_eq!(window.state().inspected, Asked::Never);
            let first = look_up(&mut window, "#a");
            assert_eq!(window.state().inspected, Asked::Open(first));
            let second = look_up(&mut window, "#b");
            assert_eq!(window.state().inspected, Asked::Open(second));

            window.reply(first, element("#a"));
            assert_eq!(window.state().inspected, Asked::Open(second));
            change_width(&mut window, 500);
            window.reply(window.last_id(), Ok(Reply::Done));
            assert_eq!(window.state().inspected, Asked::Open(second));
            let (answer, expected) = if refused {
                let answer = Err(refusal(ErrorCode::NotFound));
                (answer, Asked::Refused(second))
            } else {
                (element("#b"), Asked::Done(second))
            };
            window.reply(second, answer);
            assert_eq!(window.state().inspected, expected);
            window.reply(first, Err(refusal(ErrorCode::NotFound)));
            assert_eq!(window.state().inspected, expected);
        }
    }

    #[test]
    fn a_lost_connection_leaves_no_question_about_an_element() {
        for is_answered in [false, true] {
            let mut window = Window::open();
            let asked = look_up(&mut window, "#a");
            if is_answered {
                window.reply(asked, element("#a"));
            }
            assert_ne!(window.state().inspected, Asked::Never);
            let reason = "切れました".into();
            window.receive([LinkEvent::Lost { reason }]);
            assert_eq!(window.state().inspected, Asked::Never);
        }
    }

    #[test]
    fn the_newest_annotation_stays_selected_and_every_refusal_is_shown() {
        let add = |comment: &str| {
            Action::Request(Request::FeedbackAdd {
                frame: 7,
                mark: MarkRequest::Element(Target::Selector("#a".into())),
                comment: comment.into(),
            })
        };
        let added = |id: u64| {
            Ok(Reply::Annotation(Box::new(Annotation {
                id,
                frame: 7,
                mark: Mark::Region(CssRect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                }),
                comment: String::new(),
                review: Default::default(),
            })))
        };
        let mut window = Window::open();
        window.screen.perform(add("1"));
        window.screen.perform(add("2"));
        window.reply(2, added(12));
        window.reply(1, added(11));
        assert_eq!(window.state().selected, Some(12));

        window.screen.perform(add("3"));
        let third = window.last_id();
        window.screen.perform(add("4"));
        window.reply(window.last_id(), added(14));
        window.reply(third, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.state().selected, Some(14));
        assert_eq!(window.screen.notice, "理由");
    }

    #[test]
    fn a_late_refusal_about_an_earlier_freeze_does_not_end_the_newest() {
        let mut window = Window::open();
        window.receive([version(1, false)]);
        window.screen.perform(Action::SetMode(Mode::Annotate));
        window.reply(1, session(2, true));
        for mode in [Mode::Browse, Mode::Annotate] {
            window.screen.perform(Action::SetMode(mode));
        }
        let ended = Request::Unfreeze.at(1);
        let asked = [Request::Freeze, ended, Request::Freeze];
        assert_eq!(window.requests(), asked);
        window.reply(2, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.state().mode, Mode::Annotate);
        window.reply(3, Err(refusal(ErrorCode::Conflict)));
        assert_eq!(window.state().mode, Mode::Browse);
        assert_eq!(window.screen.notice, "理由");
    }

    #[test]
    fn actions_reach_the_link_and_the_clipboard() {
        let mut window = Window::open();
        window.screen.perform(Action::FrameTaken(9));
        assert_eq!(*window.peer.taken.borrow(), [9]);
        window.screen.perform(Action::Copy("本文".into()));
        assert_eq!(
            window.screen.tree.clipboard().read_text().as_deref(),
            Some("本文")
        );
        window.screen.perform(Action::Notice("保存しました".into()));
        assert_eq!(window.screen.notice, "保存しました");
    }

    fn shown(screen: &WebPreview) -> [bool; 2] {
        [screen.page_pane, screen.side_pane].map(|pane| screen.tree.visible_rect(pane).is_some())
    }

    #[test]
    fn a_narrow_window_shows_one_pane_at_a_time() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Preview);
        screen.prepare(WIDE, &mut text);
        assert_eq!(shown(&screen), [true, true]);
        assert!(screen.tree.is_hidden(screen.pane_switch));

        screen.tree.set_focus(Some(screen.tabs));
        assert_eq!(screen.tree.focused(), Some(screen.tabs));
        screen.prepare(NARROW, &mut text);
        assert_eq!(shown(&screen), [true, false]);
        assert_eq!(screen.tree.focused(), Some(screen.pane_switch));

        for key in [Key::ArrowRight, Key::Space] {
            let press = Event::KeyDown {
                key,
                modifiers: Default::default(),
            };
            screen.dispatch(press, &mut text);
        }
        screen.prepare(NARROW, &mut text);
        assert_eq!(shown(&screen), [false, true]);

        screen.prepare(WIDE, &mut text);
        assert_eq!(shown(&screen), [true, true]);
    }

    fn inputs(window: &Window) -> Vec<InputEvent> {
        let requests = window.requests().into_iter();
        let event = |request| match request {
            Request::Input { event, .. } => Some(event),
            _ => None,
        };
        requests.filter_map(event).collect()
    }

    fn show_the_page(window: &mut Window) {
        let (meta, bytes) = canned::frame(Demo::Preview).unwrap();
        window.receive([view(1, |_| {}), LinkEvent::Frame(meta, bytes)]);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while window.peer.taken.borrow().is_empty() {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(5));
            window.receive([]);
        }
        window.screen.prepare(WIDE, &mut window.text);
    }

    fn find(tree: &UiTree, within: WidgetId, is_it: &dyn Fn(WidgetId) -> bool) -> Option<WidgetId> {
        if is_it(within) {
            return Some(within);
        }
        let mut children = tree.children(within).iter();
        children.find_map(|&child| find(tree, child, is_it))
    }

    fn button(window: &Window, label: &str) -> WidgetId {
        let tree = &window.screen.tree;
        let reads =
            |id| tree.get::<Button>(id).is_some_and(|b| b.label() == label) && !tree.is_hidden(id);
        find(tree, tree.root().unwrap(), &reads).unwrap_or_else(|| panic!("no button {label}"))
    }

    fn point_on(window: &Window, id: WidgetId) -> Point {
        let rect = window.screen.tree.window_rect(id).unwrap();
        Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)
    }

    fn take(window: &mut Window, event: Event) {
        window.screen.dispatch(event, &mut window.text);
        window.screen.prepare(WIDE, &mut window.text);
    }

    fn hold(window: &mut Window, id: WidgetId) {
        let (pos, button) = (point_on(window, id), PointerButton::Primary);
        take(window, Event::PointerDown { pos, button });
    }

    fn let_go(window: &mut Window, id: WidgetId) {
        let (pos, button) = (point_on(window, id), PointerButton::Primary);
        take(window, Event::PointerUp { pos, button });
    }

    fn click(window: &mut Window, id: WidgetId) {
        hold(window, id);
        let_go(window, id);
    }

    #[test]
    fn a_click_on_a_card_counts_for_the_way_on_that_it_began_on() {
        type Change = fn(&mut SessionView);
        let failed: Change = |view| {
            let reason = "net::ERR_CONNECTION_REFUSED".into();
            view.load = Load::Failed { reason };
            view.can_go_back = true;
        };
        let failed_otherwise: Change = |view| {
            let reason = "net::ERR_EMPTY_RESPONSE".into();
            view.load = Load::Failed { reason };
            view.can_go_back = true;
        };
        let failed_elsewhere: Change = |view| {
            let reason = "net::ERR_CONNECTION_REFUSED".into();
            view.load = Load::Failed { reason };
            view.can_go_back = true;
            view.url = "http://localhost:4000/".into();
        };
        let crashed: Change = |view| {
            let reason = "ページがクラッシュしました".into();
            view.phase = Phase::Crashed { reason };
        };
        let missing: Change = |view| {
            let searched = vec!["/Applications".into()];
            view.phase = Phase::NoBrowser { searched };
        };
        let open = |url: &str| Request::Open {
            url: url.into(),
            viewport: None,
        };
        let restart = Request::Restart { browser: None };
        let step = HistoryStep::Back;
        let back = Request::History { step };
        let here = open("http://localhost:3000/");
        let elsewhere = open("http://localhost:4000/");
        let stories = [
            (failed, "再試行", crashed, "再起動", false, &restart),
            (failed, "再試行", missing, "再試行", false, &restart),
            (
                failed,
                "再試行",
                failed_elsewhere,
                "再試行",
                false,
                &elsewhere,
            ),
            (crashed, "再起動", failed, "再試行", false, &here),
            (missing, "再試行", crashed, "再起動", false, &restart),
            (crashed, "再読み込み", failed, "戻る", false, &back),
            (failed, "戻る", crashed, "再読み込み", false, &here),
            (failed, "再試行", failed_otherwise, "再試行", true, &here),
            (failed, "戻る", failed_otherwise, "戻る", true, &back),
        ];
        for (before, held, after, then, counts, expected) in stories {
            for is_drawn in [false, true] {
                for is_by_key in [false, true] {
                    let mut window = Window::open();
                    window.receive([view(1, before)]);
                    window.screen.prepare(WIDE, &mut window.text);
                    let on_the_card = |window: &Window, label: &str| {
                        let pane = window.screen.page_pane;
                        let tree = &window.screen.tree;
                        let reads = |id| {
                            let button = tree.get::<Button>(id);
                            button.is_some_and(|b| b.label() == label) && !tree.is_hidden(id)
                        };
                        find(tree, pane, &reads).unwrap()
                    };
                    let way = on_the_card(&window, held);
                    let space = Event::KeyDown {
                        key: Key::Space,
                        modifiers: Default::default(),
                    };
                    if is_by_key {
                        window.screen.tree.set_focus(Some(way));
                    } else {
                        hold(&mut window, way);
                    }
                    window.receive([view(2, after)]);
                    if is_drawn {
                        window.screen.prepare(WIDE, &mut window.text);
                    }
                    assert_eq!(on_the_card(&window, then), way);
                    if is_by_key {
                        take(&mut window, space.clone());
                    } else {
                        let_go(&mut window, way);
                    }
                    let story = format!("{held} -> {then}, {is_drawn}, {is_by_key}");
                    let counts = counts || (is_by_key && is_drawn);
                    let sent = [match expected {
                        Request::History { .. } => expected.clone(),
                        aimed => aimed.clone().at(1),
                    }];
                    assert_eq!(window.requests(), sent[..usize::from(counts)], "{story}");
                    if !counts {
                        click(&mut window, way);
                        assert_eq!(window.requests(), sent, "{story}");
                    }
                }
            }
        }
    }

    type Change = fn(&mut SessionView);

    const ELSEWHERE: &str = "http://localhost:4000/";

    fn fails(view: &mut SessionView) {
        let reason = "ダウンロードは許可していないため、開けませんでした".into();
        view.load = Load::Failed { reason };
    }

    fn goes_on(view: &mut SessionView) {
        if view.frozen.take().is_some() {
            view.live += 1;
            view.target += 1;
        }
    }

    fn is_frozen(view: &mut SessionView) {
        view.target += 1;
        let id = view.target;
        view.frozen = Some(FrozenFrame { id, ..frozen() });
    }

    fn crashes(view: &mut SessionView) {
        goes_on(view);
        let reason = "ページがクラッシュしました".into();
        view.phase = Phase::Crashed { reason };
    }

    fn misses_the_browser(view: &mut SessionView) {
        let searched = vec!["/Applications".into()];
        view.phase = Phase::NoBrowser { searched };
    }

    fn starts(view: &mut SessionView) {
        goes_on(view);
        view.phase = Phase::Starting;
    }

    fn is_launched(view: &mut SessionView) {
        (view.phase, view.load) = (Phase::Ready, Load::Loading);
        view.live += 1;
        view.target += 2;
    }

    fn sets_out_for_an_address_that_reads_the_same(view: &mut SessionView) {
        goes_on(view);
        (view.phase, view.load) = (Phase::Ready, Load::Loading);
        view.target += 1;
    }

    fn sets_out_for_another_address(view: &mut SessionView) {
        sets_out_for_an_address_that_reads_the_same(view);
        view.url = ELSEWHERE.into();
    }

    fn sets_out_again(view: &mut SessionView) {
        goes_on(view);
        (view.phase, view.load) = (Phase::Ready, Load::Loading);
    }

    fn arrives(view: &mut SessionView) {
        view.live += 1;
        view.target += 1;
    }

    fn loads(view: &mut SessionView) {
        view.load = Load::Loaded;
    }

    fn is_refused(view: &mut SessionView) {
        fails(view);
        view.target += 1;
    }

    const REPLACEMENTS: [(&str, &[Change]); 9] = [
        (
            "another address",
            &[sets_out_for_another_address, arrives, loads],
        ),
        (
            "an address that reads the same",
            &[sets_out_for_an_address_that_reads_the_same, arrives, loads],
        ),
        (
            "another address, refused as a download",
            &[sets_out_for_another_address, is_refused],
        ),
        (
            "one that reads the same, refused as a download",
            &[sets_out_for_an_address_that_reads_the_same, is_refused],
        ),
        ("reload", &[sets_out_again, arrives, loads]),
        ("freeze", &[goes_on, is_frozen]),
        ("another freeze", &[goes_on, is_frozen, goes_on, is_frozen]),
        ("restart", &[starts, is_launched, arrives, loads]),
        (
            "crash and new launch",
            &[crashes, starts, is_launched, arrives, loads],
        ),
    ];

    #[derive(Clone, Copy, Debug)]
    enum On {
        TheToolbar,
        TheCard,
    }

    fn button_on(window: &Window, on: On, label: &str) -> WidgetId {
        let tree = &window.screen.tree;
        let reads = |id: WidgetId| {
            let is_on_the_card = tree
                .ancestors(id)
                .any(|within| within == window.screen.page_pane);
            tree.get::<Button>(id).is_some_and(|b| b.label() == label)
                && !tree.is_hidden(id)
                && is_on_the_card == matches!(on, On::TheCard)
        };
        find(tree, tree.root().unwrap(), &reads).unwrap_or_else(|| panic!("no button {label}"))
    }

    fn told(session: &SessionView) -> LinkEvent {
        LinkEvent::Session(Box::new(session.clone()))
    }

    fn froze(session: &SessionView) -> Result<Reply> {
        Ok(Reply::Session(Box::new(session.clone())))
    }

    fn begin_annotating(window: &mut Window, session: &mut SessionView) {
        window.screen.perform(Action::SetMode(Mode::Annotate));
        is_frozen(session);
        session.revision += 1;
        window.answer(&Request::Freeze, froze(session));
        window.screen.prepare(WIDE, &mut window.text);
    }

    fn first_view() -> SessionView {
        let LinkEvent::Session(first) = view(1, |_| {}) else {
            unreachable!()
        };
        *first
    }

    type Asks = fn(&SessionView) -> Request;

    fn reload_it(_: &SessionView) -> Request {
        let step = HistoryStep::Reload;
        Request::History { step }
    }

    fn open_it(view: &SessionView) -> Request {
        Request::Open {
            url: view.url.clone(),
            viewport: None,
        }
    }

    fn restart_it(_: &SessionView) -> Request {
        Request::Restart { browser: None }
    }

    fn unfreeze_it(_: &SessionView) -> Request {
        Request::Unfreeze
    }

    struct Aimed {
        state: Change,
        annotates: bool,
        on: On,
        label: &'static str,
        asks: Asks,
    }

    impl Aimed {
        const fn new(state: Change, on: On, label: &'static str, asks: Asks) -> Self {
            Self {
                state,
                annotates: false,
                on,
                label,
                asks,
            }
        }
    }

    const AIMED: [Aimed; 9] = [
        Aimed::new(loads, On::TheToolbar, "再読み込み", reload_it),
        Aimed::new(fails, On::TheToolbar, "再読み込み", open_it),
        Aimed::new(crashes, On::TheToolbar, "再読み込み", open_it),
        Aimed::new(fails, On::TheCard, "再試行", open_it),
        Aimed::new(misses_the_browser, On::TheCard, "再試行", restart_it),
        Aimed::new(crashes, On::TheCard, "再起動", restart_it),
        Aimed::new(crashes, On::TheCard, "再読み込み", open_it),
        Aimed::new(is_frozen, On::TheToolbar, "再開", unfreeze_it),
        Aimed {
            state: is_frozen,
            annotates: true,
            on: On::TheToolbar,
            label: "注釈を終える",
            asks: unfreeze_it,
        },
    ];

    fn show(text: TextStore, aimed: &Aimed) -> (Window, SessionView) {
        let mut window = Window::open_with(text);
        let mut session = first_view();
        if aimed.annotates {
            window.receive([told(&session)]);
            begin_annotating(&mut window, &mut session);
        } else {
            (aimed.state)(&mut session);
            window.receive([told(&session)]);
        }
        window.screen.prepare(WIDE, &mut window.text);
        (window, session)
    }

    fn tell(window: &mut Window, session: &mut SessionView, step: Change, is_drawn: bool) {
        step(session);
        session.revision += 1;
        window.receive([told(session)]);
        if is_drawn {
            window.screen.prepare(WIDE, &mut window.text);
        }
    }

    #[test]
    fn a_held_click_does_nothing_once_its_target_was_replaced_and_a_new_one_names_the_new_target() {
        let mut text = TextStore::new(Default::default());
        for aimed in &AIMED {
            for (replacement, steps) in REPLACEMENTS {
                for (hears_every_view, is_drawn) in [(true, true), (false, true), (false, false)] {
                    let story = format!(
                        "{} on {:?}: {replacement}, {hears_every_view}, {is_drawn}",
                        aimed.label, aimed.on
                    );
                    let (mut window, mut session) = show(text, aimed);
                    let button = button_on(&window, aimed.on, aimed.label);
                    let earlier = window.requests().len();
                    hold(&mut window, button);
                    for step in steps.iter().chain(&[goes_on, aimed.state]) {
                        if hears_every_view {
                            tell(&mut window, &mut session, *step, is_drawn);
                        } else {
                            step(&mut session);
                        }
                    }
                    tell(&mut window, &mut session, |_| {}, is_drawn);
                    let_go(&mut window, button);
                    assert_eq!(window.requests()[earlier..], [], "{story}");

                    click(&mut window, button);
                    let asked = (aimed.asks)(&session).at(session.target);
                    assert_eq!(window.requests()[earlier..], [asked], "{story}");
                    text = window.text;
                }
            }
        }
    }

    fn key(key: Key) -> Event {
        let modifiers = Default::default();
        Event::KeyDown { key, modifiers }
    }

    fn command(key: char) -> Event {
        let modifiers = noa_gpui_core::Modifiers {
            meta: true,
            command: true,
            ..Default::default()
        };
        let key = Key::Char(key);
        Event::KeyDown { key, modifiers }
    }

    #[test]
    fn a_key_acts_on_the_target_that_was_drawn_or_on_none() {
        let mut text = TextStore::new(Default::default());
        let mut keys: Vec<(&Aimed, Event)> = Vec::new();
        for aimed in &AIMED {
            keys.push((aimed, key(Key::Space)));
        }
        for by_shortcut in &AIMED[..3] {
            keys.push((by_shortcut, command('r')));
        }
        let in_the_address = Aimed::new(loads, On::TheToolbar, "再読み込み", open_it);
        let of_a_failure = Aimed::new(fails, On::TheToolbar, "再読み込み", open_it);
        let of_a_crash = Aimed::new(crashes, On::TheToolbar, "再読み込み", open_it);
        for unedited in [&in_the_address, &of_a_failure, &of_a_crash] {
            keys.push((unedited, key(Key::Enter)));
        }
        for (aimed, key_down) in &keys {
            for (replacement, steps) in REPLACEMENTS {
                for is_drawn in [false, true] {
                    let story = format!("{key_down:?}, {}, {replacement}, {is_drawn}", aimed.label);
                    let (mut window, mut session) = show(text, aimed);
                    match key_down {
                        Event::KeyDown {
                            key: Key::Enter, ..
                        } => {
                            take(&mut window, command('l'));
                        }
                        _ => {
                            let button = button_on(&window, aimed.on, aimed.label);
                            window.screen.tree.set_focus(Some(button));
                        }
                    }
                    let earlier = window.requests().len();
                    for step in steps.iter().chain(&[goes_on, aimed.state]) {
                        step(&mut session);
                    }
                    tell(&mut window, &mut session, |_| {}, is_drawn);
                    if !is_drawn {
                        take(&mut window, key_down.clone());
                        assert_eq!(window.requests()[earlier..], [], "{story}");
                    }
                    take(&mut window, key_down.clone());
                    let asked = (aimed.asks)(&session).at(session.target);
                    assert_eq!(window.requests()[earlier..], [asked], "{story}");
                    text = window.text;
                }
            }
        }
    }

    #[test]
    fn a_held_click_counts_while_the_same_page_only_says_something_else() {
        let mut text = TextStore::new(Default::default());
        let other_words: Change = |view| {
            let reason = "別の理由".to_owned();
            view.title = "別の題".into();
            match (&mut view.phase, &mut view.load) {
                (Phase::Crashed { reason: shown }, _) => *shown = reason,
                (Phase::NoBrowser { searched }, _) => searched.push(reason),
                (_, Load::Failed { reason: shown }) => *shown = reason,
                _ => {}
            }
        };
        let another_size: Change = |view| view.viewport = Viewport::MOBILE;
        for aimed in &AIMED {
            for is_drawn in [false, true] {
                let (mut window, mut session) = show(text, aimed);
                let button = button_on(&window, aimed.on, aimed.label);
                let earlier = window.requests().len();
                hold(&mut window, button);
                for change in [other_words, another_size] {
                    tell(&mut window, &mut session, change, is_drawn);
                }
                let_go(&mut window, button);
                let asked = (aimed.asks)(&session).at(session.target);
                let story = format!("{} on {:?}, {is_drawn}", aimed.label, aimed.on);
                assert_eq!(window.requests()[earlier..], [asked], "{story}");
                text = window.text;
            }
        }
    }

    #[test]
    fn a_press_on_reload_never_stops_and_a_press_on_stop_never_reloads() {
        let mut text = TextStore::new(Default::default());
        let (stop, step) = ("中止", HistoryStep::Stop);
        let stopped = Request::History { step };
        let redirected: Change = |view| {
            arrives(view);
            view.url = ELSEWHERE.into();
        };
        let stories: [(&str, Change, &[Change], bool); 7] = [
            ("再読み込み", loads, &[sets_out_again], false),
            ("再読み込み", loads, &[sets_out_again, loads], false),
            ("再読み込み", fails, &[sets_out_for_another_address], false),
            (stop, sets_out_again, &[loads], false),
            (stop, sets_out_again, &[fails], false),
            (stop, sets_out_again, &[loads, sets_out_again], false),
            (stop, sets_out_again, &[redirected], true),
        ];
        for (label, before, meanwhile, counts) in stories {
            for is_drawn in [false, true] {
                let aimed = Aimed::new(before, On::TheToolbar, label, reload_it);
                let (mut window, mut session) = show(text, &aimed);
                let button = button_on(&window, aimed.on, label);
                hold(&mut window, button);
                for step in meanwhile {
                    tell(&mut window, &mut session, *step, is_drawn);
                }
                let_go(&mut window, button);
                let sent = std::slice::from_ref(&stopped);
                let story = format!("{label}, {}, {is_drawn}", meanwhile.len());
                assert_eq!(window.requests(), sent[..usize::from(counts)], "{story}");
                text = window.text;
            }
        }
    }

    #[test]
    fn two_quick_clicks_on_back_are_two_steps() {
        let mut window = Window::open();
        let mut session = first_view();
        session.can_go_back = true;
        window.receive([told(&session)]);
        window.screen.prepare(WIDE, &mut window.text);
        let back = button(&window, "戻る");
        click(&mut window, back);
        hold(&mut window, back);
        for step in [sets_out_again, arrives, loads] {
            tell(&mut window, &mut session, step, true);
        }
        let_go(&mut window, back);
        let step = HistoryStep::Back;
        assert_eq!(
            window.requests(),
            [(); 2].map(|()| Request::History { step })
        );
    }

    #[test]
    fn a_held_click_on_back_of_the_card_leaves_no_page_that_came_since() {
        let mut text = TextStore::new(Default::default());
        let back = Aimed::new(fails, On::TheCard, "戻る", |_| {
            let step = HistoryStep::Back;
            Request::History { step }
        });
        for (replacement, steps) in REPLACEMENTS {
            let mut window = Window::open_with(text);
            let mut session = first_view();
            session.can_go_back = true;
            tell(&mut window, &mut session, back.state, true);
            let button = button_on(&window, back.on, back.label);
            hold(&mut window, button);
            for step in steps.iter().chain(&[goes_on, back.state]) {
                step(&mut session);
            }
            tell(&mut window, &mut session, |_| {}, true);
            let_go(&mut window, button);
            assert_eq!(window.requests(), [], "{replacement}");
            click(&mut window, button);
            assert_eq!(window.requests(), [(back.asks)(&session)], "{replacement}");
            text = window.text;
        }
    }

    #[test]
    fn a_typed_address_is_opened_as_it_is_whatever_the_page_became() {
        for typed in [
            "http://localhost:3000/[非表示項目]/index.html",
            "http://localhost:3000/?q=[非表示項目]",
            "http://localhost:3000/",
        ] {
            let mut window = Window::open();
            let mut session = first_view();
            window.receive([told(&session)]);
            window.screen.prepare(WIDE, &mut window.text);
            take(&mut window, command('l'));
            take(&mut window, Event::Text(typed.into()));
            tell(
                &mut window,
                &mut session,
                sets_out_for_another_address,
                false,
            );
            take(&mut window, key(Key::Enter));
            let open = Request::Open {
                url: typed.into(),
                viewport: None,
            };
            assert_eq!(window.requests(), [open]);
        }
    }

    #[test]
    fn a_refused_address_that_stays_in_the_field_is_sent_again_and_not_the_one_of_the_page() {
        for has_a_page in [false, true] {
            let mut window = Window::open();
            if has_a_page {
                window.receive([view(1, |_| {})]);
            }
            window.screen.prepare(WIDE, &mut window.text);
            take(&mut window, command('l'));
            take(&mut window, Event::Text("file:///etc/hosts".into()));
            let open = Request::Open {
                url: "file:///etc/hosts".into(),
                viewport: None,
            };
            for sent in 1..=2 {
                take(&mut window, key(Key::Enter));
                assert_eq!(window.requests(), vec![open.clone(); sent]);
                let refused = Err(refusal(ErrorCode::NavigationRefused));
                window.reply(sent as u64, refused);
            }
        }
    }

    const READS_THE_SAME: &str = "http://localhost:3000/?token=[非表示項目]";
    const TYPED: &str = "http://localhost:3000/?token=b";

    fn open_as_typed(url: &str) -> Request {
        Request::Open {
            url: url.into(),
            viewport: None,
        }
    }

    fn send_an_address(text: TextStore, typed: &str) -> (Window, SessionView) {
        let mut window = Window::open_with(text);
        let mut session = first_view();
        session.url = READS_THE_SAME.into();
        window.receive([told(&session)]);
        window.screen.prepare(WIDE, &mut window.text);
        take(&mut window, command('l'));
        take(&mut window, Event::Text(typed.into()));
        take(&mut window, key(Key::Enter));
        assert_eq!(window.requests(), [open_as_typed(typed)]);
        (window, session)
    }

    #[derive(Clone, Copy)]
    enum Hears {
        View(Change),
        NoView(Change),
        ItsPage,
        ItsError(fn() -> Error),
    }

    impl Hears {
        fn tell(self, window: &mut Window, session: &mut SessionView, asked: &Request) {
            match self {
                Hears::View(step) => tell(window, session, step, true),
                Hears::NoView(step) => {
                    step(session);
                    session.revision += 1;
                }
                Hears::ItsPage => window.answer(asked, froze(session)),
                Hears::ItsError(error) => window.answer(asked, Err(error())),
            }
        }
    }

    const ENDS_OF_AN_ACCEPTED_ADDRESS: [(&str, &[Hears]); 9] = {
        use Hears::{ItsError, ItsPage, NoView, View};
        const SETS_OUT: Change = sets_out_for_an_address_that_reads_the_same;
        const FAILED: Hears = ItsError(|| refusal(ErrorCode::LoadFailed));
        const REPLACED: Hears = ItsError(replaced_by_another_open);
        const CRASHED: Hears = ItsError(|| refusal(ErrorCode::BrowserCrashed));
        [
            ("still loads", &[View(SETS_OUT)]),
            (
                "is shown",
                &[View(SETS_OUT), View(arrives), ItsPage, View(loads)],
            ),
            (
                "is shown, the answer first",
                &[NoView(SETS_OUT), NoView(arrives), ItsPage, View(loads)],
            ),
            ("fails", &[View(SETS_OUT), View(is_refused), FAILED]),
            (
                "fails, the answer first",
                &[NoView(SETS_OUT), FAILED, View(is_refused)],
            ),
            ("is replaced", &[View(SETS_OUT), View(SETS_OUT), REPLACED]),
            (
                "is replaced, the answer before that view",
                &[View(SETS_OUT), REPLACED, View(SETS_OUT)],
            ),
            (
                "is replaced, the answer before every view",
                &[NoView(SETS_OUT), REPLACED, View(SETS_OUT)],
            ),
            (
                "ends with its browser, the answer first",
                &[NoView(SETS_OUT), CRASHED, View(crashes)],
            ),
        ]
    };

    #[test]
    fn an_accepted_address_is_the_one_of_the_session_from_then_on_although_both_read_the_same() {
        let mut text = TextStore::new(Default::default());
        let by_another_window: [Change; 3] =
            [sets_out_for_an_address_that_reads_the_same, arrives, loads];
        for (end, news) in ENDS_OF_AN_ACCEPTED_ADDRESS {
            for replacement in [&[][..], &by_another_window] {
                for goes_to_the_address in [false, true] {
                    let (mut window, mut session) = send_an_address(text, TYPED);
                    for heard in news {
                        heard.tell(&mut window, &mut session, &open_as_typed(TYPED));
                    }
                    for step in replacement {
                        tell(&mut window, &mut session, *step, true);
                    }
                    window.screen.prepare(WIDE, &mut window.text);
                    if goes_to_the_address {
                        take(&mut window, command('l'));
                    }
                    take(&mut window, key(Key::Enter));
                    let on_show = open_it(&session).at(session.target);
                    let story = format!("{end}, {}, {goes_to_the_address}", replacement.len());
                    assert_eq!(window.requests()[1..], [on_show], "{story}");
                    text = window.text;
                }
            }
        }
    }

    #[test]
    fn what_is_typed_after_an_address_was_sent_stays_whatever_becomes_of_that_address() {
        let mut text = TextStore::new(Default::default());
        for (end, news) in ENDS_OF_AN_ACCEPTED_ADDRESS {
            let (mut window, mut session) = send_an_address(text, TYPED);
            take(&mut window, Event::Text("c".into()));
            for heard in news {
                heard.tell(&mut window, &mut session, &open_as_typed(TYPED));
            }
            take(&mut window, key(Key::Enter));
            let typed_since = open_as_typed(&format!("{TYPED}c"));
            assert_eq!(window.requests()[1..], [typed_since], "{end}");
            text = window.text;
        }
    }

    #[test]
    fn a_refused_address_stays_in_the_field_whatever_replaces_the_target() {
        let mut text = TextStore::new(Default::default());
        for (typed, code) in [
            ("file:///etc/hosts", ErrorCode::NavigationRefused),
            (TYPED, ErrorCode::Conflict),
            (TYPED, ErrorCode::Unavailable),
            (TYPED, ErrorCode::NoBrowser),
        ] {
            for (replacement, steps) in REPLACEMENTS {
                let (mut window, mut session) = send_an_address(text, typed);
                window.answer(&open_as_typed(typed), Err(refusal(code)));
                for step in steps.iter().chain(&[goes_on, loads]) {
                    tell(&mut window, &mut session, *step, true);
                }
                take(&mut window, command('l'));
                take(&mut window, key(Key::Enter));
                let again = open_as_typed(typed);
                let story = format!("{code:?}, {replacement}");
                assert_eq!(window.requests()[1..], [again], "{story}");
                text = window.text;
            }
        }
    }

    #[test]
    fn a_sent_address_gives_its_place_also_when_the_connection_was_lost_before_the_answer() {
        let text = TextStore::new(Default::default());
        let (mut window, mut session) = send_an_address(text, TYPED);
        let reason = "切れました".into();
        window.receive([LinkEvent::Lost { reason }, LinkEvent::Connected]);
        for step in [sets_out_for_an_address_that_reads_the_same, arrives, loads] {
            tell(&mut window, &mut session, step, true);
        }
        take(&mut window, command('l'));
        take(&mut window, key(Key::Enter));
        let on_show = open_it(&session).at(session.target);
        assert_eq!(window.requests()[1..], [on_show]);
    }

    #[test]
    fn a_refused_address_gives_its_place_to_another_one_once_the_person_has_left_the_field() {
        let typed = "file:///etc/hosts";
        let same = sets_out_for_an_address_that_reads_the_same;
        for (step, is_kept) in [
            (same as Change, true),
            (sets_out_for_another_address, false),
        ] {
            let text = TextStore::new(Default::default());
            let (mut window, mut session) = send_an_address(text, typed);
            let refused = Err(refusal(ErrorCode::NavigationRefused));
            window.answer(&open_as_typed(typed), refused);
            window.screen.tree.set_focus(None);
            for step in [step, arrives, loads] {
                tell(&mut window, &mut session, step, true);
            }
            take(&mut window, command('l'));
            take(&mut window, key(Key::Enter));
            let on_show = open_it(&session).at(session.target);
            let sent = if is_kept {
                open_as_typed(typed)
            } else {
                on_show
            };
            assert_eq!(window.requests()[1..], [sent]);
        }
    }

    #[test]
    fn a_refused_address_stays_in_the_field_when_the_one_of_the_page_is_opened_again() {
        let typed = "file:///etc/hosts";
        let (mut window, mut session) = send_an_address(TextStore::new(Default::default()), typed);
        let refused = Err(refusal(ErrorCode::NavigationRefused));
        window.answer(&open_as_typed(typed), refused);
        tell(&mut window, &mut session, fails, true);
        let retry = button_on(&window, On::TheCard, "再試行");
        click(&mut window, retry);
        let again = open_it(&session).at(session.target);
        assert_eq!(window.requests()[1..], [again.clone()]);
        for heard in ENDS_OF_AN_ACCEPTED_ADDRESS[1].1 {
            heard.tell(&mut window, &mut session, &again);
        }
        take(&mut window, command('l'));
        take(&mut window, key(Key::Enter));
        assert_eq!(window.requests()[2..], [open_as_typed(typed)]);
    }

    #[derive(Clone, Copy)]
    enum News {
        Seen(Change),
        Unseen(Change),
        Answer,
    }

    struct Annotator {
        window: Window,
        button: WidgetId,
        session: SessionView,
        is_done: bool,
        own: Option<SessionView>,
        is_drawn: bool,
    }

    impl Annotator {
        fn asks_for_a_freeze(text: TextStore, is_done: bool, is_drawn: bool) -> Self {
            let mut window = Window::open_with(text);
            let session = first_view();
            window.receive([told(&session)]);
            window.screen.prepare(WIDE, &mut window.text);
            let button = button(&window, "注釈");
            click(&mut window, button);
            assert_eq!(window.requests(), [Request::Freeze]);
            Self {
                window,
                button,
                session,
                is_done,
                own: None,
                is_drawn,
            }
        }

        fn hear(&mut self, news: News) {
            if let News::Seen(change) | News::Unseen(change) = news {
                change(&mut self.session);
                self.session.revision += 1;
                let is_the_own = self.is_done && self.session.frozen.is_some();
                if is_the_own && self.own.is_none() {
                    self.own = Some(self.session.clone());
                }
            }
            match news {
                News::Seen(_) => self.window.receive([told(&self.session)]),
                News::Unseen(_) => {}
                News::Answer => {
                    let refused = Err(refusal(ErrorCode::Conflict));
                    let answer = self.own.as_ref().map_or(refused, froze);
                    self.window.answer(&Request::Freeze, answer);
                }
            }
            if self.is_drawn {
                self.window.screen.prepare(WIDE, &mut self.window.text);
            }
        }

        fn sent_since_the_freeze(&self) -> Vec<Request> {
            self.window.requests().split_off(1)
        }
    }

    const AWAITED: [(&str, bool, &[News], bool); 11] = {
        use News::{Answer, Seen, Unseen};
        [
            ("answered at once", true, &[Unseen(is_frozen), Answer], true),
            ("the picture first", true, &[Seen(is_frozen), Answer], true),
            (
                "after another document",
                true,
                &[Seen(arrives), Seen(loads), Seen(is_frozen), Answer],
                true,
            ),
            (
                "ended, unseen",
                true,
                &[Unseen(is_frozen), Seen(goes_on), Answer],
                false,
            ),
            (
                "ended and frozen by another window",
                true,
                &[Unseen(is_frozen), Answer, Seen(goes_on), Seen(is_frozen)],
                false,
            ),
            (
                "ended and frozen by another window before the answer",
                true,
                &[Unseen(is_frozen), Seen(goes_on), Seen(is_frozen), Answer],
                false,
            ),
            (
                "the answer between the end and the other freeze",
                true,
                &[Unseen(is_frozen), Seen(goes_on), Answer, Seen(is_frozen)],
                false,
            ),
            (
                "only the other freeze is seen",
                true,
                &[Unseen(is_frozen), Unseen(goes_on), Seen(is_frozen), Answer],
                false,
            ),
            (
                "another window was first",
                false,
                &[Seen(is_frozen), Answer],
                false,
            ),
            (
                "another window was first, unseen",
                false,
                &[Answer, Seen(is_frozen)],
                false,
            ),
            (
                "another window was first and froze again",
                false,
                &[Seen(is_frozen), Seen(goes_on), Seen(is_frozen), Answer],
                false,
            ),
        ]
    };

    #[test]
    fn a_click_that_ends_annotating_ends_the_freeze_of_its_window_and_no_other() {
        let mut text = TextStore::new(Default::default());
        for (story, is_done, news, is_own) in AWAITED {
            for is_drawn in [false, true] {
                for pressed_after in 0..=news.len() {
                    for released_after in pressed_after..=news.len() {
                        let mut a = Annotator::asks_for_a_freeze(text, is_done, is_drawn);
                        let story =
                            format!("{story}, {is_drawn}, {pressed_after}..{released_after}");
                        let mut is_held = false;
                        for heard in 0..=news.len() {
                            if heard == pressed_after && a.window.state().mode == Mode::Annotate {
                                a.window.screen.prepare(WIDE, &mut a.window.text);
                                hold(&mut a.window, a.button);
                                is_held = true;
                            }
                            if heard == released_after && is_held {
                                let_go(&mut a.window, a.button);
                            }
                            if let Some(news) = news.get(heard) {
                                a.hear(*news);
                            }
                        }
                        let own = a.own.iter().map(|own| Request::Unfreeze.at(own.target));
                        let own: Vec<_> = own.collect();
                        let sent = a.sent_since_the_freeze();
                        let is_nothing = !is_own && sent.is_empty();
                        assert!(is_nothing || sent == own, "{story}: {sent:?}");
                        assert_eq!(a.window.state().mode, Mode::Browse, "{story}");

                        if !is_own && a.session.frozen.is_some() {
                            a.window.screen.prepare(WIDE, &mut a.window.text);
                            let resume = button(&a.window, "再開");
                            click(&mut a.window, resume);
                            let resumed = Request::Unfreeze.at(a.session.target);
                            assert_eq!(a.window.requests().last(), Some(&resumed), "{story}");
                        }
                        text = a.window.text;
                    }
                }
            }
        }
    }

    #[test]
    fn a_press_after_the_own_freeze_has_ended_leaves_the_next_one_of_another_window_alone() {
        for is_drawn in [false, true] {
            let mut window = Window::open();
            let mut session = first_view();
            window.receive([told(&session)]);
            begin_annotating(&mut window, &mut session);
            tell(&mut window, &mut session, goes_on, true);
            assert_eq!(window.state().mode, Mode::Browse);
            let annotate = button(&window, "注釈");
            hold(&mut window, annotate);
            tell(&mut window, &mut session, is_frozen, is_drawn);
            let_go(&mut window, annotate);
            assert_eq!(window.requests(), [Request::Freeze]);
            let resume = button(&window, "再開");
            click(&mut window, resume);
            let resumed = Request::Unfreeze.at(session.target);
            assert_eq!(window.requests()[1..], [resumed]);
        }
    }

    struct OneOfTwo {
        window: Window,
        button: WidgetId,
        is_held: bool,
        drawn: Option<u64>,
        aimed_at: Option<u64>,
        heard: usize,
        asked: VecDeque<(u64, Request, Option<u64>)>,
        replies: VecDeque<LinkEvent>,
        news: Option<SessionView>,
    }

    impl OneOfTwo {
        fn shows(session: &SessionView, text: TextStore) -> Self {
            let mut window = Window::open_with(text);
            window.receive([told(session)]);
            window.screen.prepare(WIDE, &mut window.text);
            Self {
                button: button(&window, "注釈"),
                window,
                is_held: false,
                drawn: None,
                aimed_at: None,
                heard: 0,
                asked: VecDeque::new(),
                replies: VecDeque::new(),
                news: None,
            }
        }

        fn is_drawn(&mut self) {
            self.window.screen.prepare(WIDE, &mut self.window.text);
            let view = self.window.state().view.as_ref().unwrap();
            self.drawn = view.frozen.as_ref().map(|_| view.target);
        }

        fn presses_or_releases(&mut self) {
            if self.is_held {
                let_go(&mut self.window, self.button);
            } else {
                self.aimed_at = self.drawn;
                hold(&mut self.window, self.button);
            }
            self.is_held = !self.is_held;
            self.is_drawn();
        }

        fn hears(&mut self, is_a_reply: bool) {
            let reply = is_a_reply.then(|| self.replies.pop_front()).flatten();
            let news = self.news.take_if(|_| !is_a_reply);
            let news = news.map(|view| LinkEvent::Session(Box::new(view)));
            self.window.receive(reply.into_iter().chain(news));
        }

        fn sends(&mut self) {
            let requests = self.window.requests();
            for (place, request) in requests.iter().enumerate().skip(self.heard) {
                let id = place as u64 + 1;
                self.asked.push_back((id, request.clone(), self.aimed_at));
            }
            self.heard = requests.len();
            self.aimed_at = self.aimed_at.filter(|_| self.is_held);
        }
    }

    struct TwoWindows {
        windows: [OneOfTwo; 2],
        session: SessionView,
        awaited: Option<(usize, u64)>,
        frozen_by: Option<usize>,
        ends: [usize; 2],
        refusals: usize,
    }

    impl TwoWindows {
        fn publish(&mut self) {
            self.session.revision += 1;
            for of in &mut self.windows {
                of.news = Some(self.session.clone());
            }
        }

        fn reply(&mut self, to: usize, id: u64, result: Result<Reply>) {
            self.refusals += usize::from(result.is_err());
            let reply = LinkEvent::Reply { id, result };
            self.windows[to].replies.push_back(reply);
        }

        fn handles_a_request_of(&mut self, of: usize) {
            let Some((id, request, aimed_at)) = self.windows[of].asked.pop_front() else {
                return;
            };
            let is_free = self.awaited.is_none() && self.session.frozen.is_none();
            let shown = self.session.frozen.as_ref().map(|_| self.session.target);
            let refused = Err(refusal(ErrorCode::Conflict));
            match request {
                Request::Freeze if is_free => self.awaited = Some((of, id)),
                Request::At { target, request } if *request == Request::Unfreeze => {
                    if shown != Some(target) {
                        return self.reply(of, id, refused);
                    }
                    let is_its_own = self.frozen_by == Some(of);
                    let is_meant = aimed_at == shown;
                    assert!(is_its_own || is_meant, "{of} ends {target}");
                    self.ends[usize::from(is_its_own)] += 1;
                    self.frozen_by = None;
                    goes_on(&mut self.session);
                    self.publish();
                    self.reply(of, id, Ok(Reply::Done));
                }
                Request::Freeze => self.reply(of, id, refused),
                other => panic!("{other:?}"),
            }
        }

        fn settles_the_freeze(&mut self, is_done: bool) {
            let Some((of, id)) = self.awaited.take() else {
                return;
            };
            if !is_done {
                arrives(&mut self.session);
                self.publish();
                return self.reply(of, id, Err(refusal(ErrorCode::Timeout)));
            }
            is_frozen(&mut self.session);
            self.frozen_by = Some(of);
            self.publish();
            self.reply(of, id, froze(&self.session));
        }

        fn take(&mut self, dice: &mut preview::dice::Dice) {
            let of = dice.below(2);
            match dice.below(20) {
                0..6 => self.windows[of].presses_or_releases(),
                6..9 => self.windows[of].hears(true),
                9..12 => self.windows[of].hears(false),
                12..14 => self.windows[of].is_drawn(),
                14..17 => self.handles_a_request_of(of),
                17..19 => self.settles_the_freeze(dice.below(4) > 0),
                _ if self.session.frozen.is_none() => {
                    arrives(&mut self.session);
                    self.publish();
                }
                _ => {}
            }
            self.windows[of].sends();
        }

        fn come_to_rest(&mut self) {
            for _ in 0..6 {
                for of in 0..2 {
                    if self.windows[of].is_held {
                        self.windows[of].presses_or_releases();
                    }
                    self.windows[of].sends();
                    while !self.windows[of].asked.is_empty() {
                        self.handles_a_request_of(of);
                    }
                }
                self.settles_the_freeze(true);
                for of in &mut self.windows {
                    while !of.replies.is_empty() || of.news.is_some() {
                        of.hears(true);
                        of.hears(false);
                    }
                }
            }
        }
    }

    #[test]
    fn two_windows_in_any_order_end_their_own_freezes_and_others_only_on_purpose() {
        let mut texts = [(); 2].map(|()| TextStore::new(Default::default()));
        let (mut ends, mut refusals) = ([0; 2], 0);
        for seed in 0..300 {
            let session = first_view();
            let mut two = TwoWindows {
                windows: texts.map(|text| OneOfTwo::shows(&session, text)),
                session,
                awaited: None,
                frozen_by: None,
                ends: [0; 2],
                refusals: 0,
            };
            let mut dice = preview::dice::Dice::new(seed);
            for _ in 0..80 {
                two.take(&mut dice);
            }
            two.come_to_rest();
            for (place, of) in two.windows.iter().enumerate() {
                let is_annotating = of.window.state().mode == Mode::Annotate;
                assert!(
                    !is_annotating || two.session.frozen.is_some(),
                    "seed {seed}"
                );
                let is_its_own = two.frozen_by == Some(place);
                assert!(!is_its_own || is_annotating, "seed {seed}");
            }
            ends[0] += two.ends[0];
            ends[1] += two.ends[1];
            refusals += two.refusals;
            texts = two.windows.map(|of| of.window.text);
        }
        assert!(
            ends[0] > 30 && ends[1] > 100 && refusals > 100,
            "{ends:?}, {refusals}"
        );
    }

    fn restart_with(browser: Option<&str>) -> Request {
        let browser = browser.map(Into::into);
        Request::Restart { browser }.at(1)
    }

    fn without_a_browser() -> (Window, WidgetId, WidgetId) {
        let mut window = Window::open();
        window.receive([view(1, misses_the_browser)]);
        window.screen.prepare(WIDE, &mut window.text);
        let tree = &window.screen.tree;
        let is_the_browser = |id| tree.accessible_label(id) == Some("ブラウザの実行ファイル");
        let field = find(tree, tree.root().unwrap(), &is_the_browser).unwrap();
        let again = button_on(&window, On::TheCard, "再試行");
        window.screen.tree.set_focus(Some(field));
        (window, field, again)
    }

    #[test]
    fn a_retry_that_is_held_while_its_browser_is_changed_starts_none() {
        let text = |text: &str| Event::Text(text.into());
        let stories: [(&str, Vec<Event>, bool, Option<&str>); 6] = [
            ("", vec![text("/opt/chrome")], false, Some("/opt/chrome")),
            ("/opt/a", vec![text("b")], false, Some("/opt/ab")),
            ("/opt/a", vec![text("/")], false, Some("/opt/a/")),
            (
                "/opt/a",
                vec![text("/"), key(Key::Backspace)],
                false,
                Some("/opt/a"),
            ),
            ("", vec![text("b"), key(Key::Backspace)], false, None),
            (
                "/opt/a",
                vec![key(Key::End), text(" ")],
                true,
                Some("/opt/a"),
            ),
        ];
        for (before, meanwhile, counts, then) in stories {
            let (mut window, field, again) = without_a_browser();
            take(&mut window, text(before));
            hold(&mut window, again);
            window.screen.tree.set_focus(Some(field));
            for event in meanwhile.clone() {
                take(&mut window, event);
            }
            let_go(&mut window, again);
            let as_written = |sent: &[Request]| serde_json::to_string(sent).unwrap();
            let sent = [restart_with(then)];
            let story = format!("{before:?}, {meanwhile:?}");
            let at_the_release = as_written(&window.requests());
            assert_eq!(
                at_the_release,
                as_written(&sent[..usize::from(counts)]),
                "{story}"
            );
            if !counts {
                click(&mut window, again);
                let by_a_new_click = as_written(&window.requests());
                assert_eq!(by_a_new_click, as_written(&sent), "{story}");
            }
        }
    }

    #[test]
    fn a_browser_that_was_just_typed_counts_before_it_is_drawn() {
        for is_by_key in [false, true] {
            let (mut window, _, again) = without_a_browser();
            let typed = Event::Text("/opt/chrome".into());
            window.screen.dispatch(typed, &mut window.text);
            if is_by_key {
                window.screen.dispatch(key(Key::Enter), &mut window.text);
            } else {
                let (pos, button) = (point_on(&window, again), PointerButton::Primary);
                for event in [
                    Event::PointerDown { pos, button },
                    Event::PointerUp { pos, button },
                ] {
                    window.screen.dispatch(event, &mut window.text);
                }
            }
            let sent = [restart_with(Some("/opt/chrome"))];
            assert_eq!(window.requests(), sent, "{is_by_key}");
        }
    }

    #[test]
    fn a_click_that_began_before_a_loss_neither_opens_nor_connects() {
        let mut window = Window::open();
        window.receive([view(1, |view| {
            let reason = "net::ERR_CONNECTION_REFUSED".into();
            view.load = Load::Failed { reason };
        })]);
        window.screen.prepare(WIDE, &mut window.text);
        let again = button(&window, "再試行");
        hold(&mut window, again);
        let reason = "切れました".into();
        window.receive([LinkEvent::Lost { reason }]);
        let_go(&mut window, again);
        assert_eq!(*window.peer.reconnects.borrow(), 0);
        assert_eq!(button(&window, "再接続"), again);
        click(&mut window, again);
        assert_eq!(*window.peer.reconnects.borrow(), 1);
        assert_eq!(window.requests(), []);
    }

    #[test]
    fn the_status_line_says_what_crashed_in_the_words_of_the_host() {
        for reason in [
            "ページがクラッシュしました",
            "ブラウザが終了しました（終了コード 1）: Trace/BPT trap",
            "ブラウザを起動できません（終了コード 1）: Failed to create a ProcessSingleton",
        ] {
            let mut window = Window::open();
            let reason = reason.to_owned();
            window.receive([view(1, |view| {
                let reason = reason.clone();
                view.phase = Phase::Crashed { reason };
            })]);
            let line = window.screen.status.notice;
            assert_eq!(window.screen.tree.accessible_label(line), Some(&*reason));
        }
    }

    #[test]
    fn a_press_that_closes_a_real_menu_is_known_to_the_panels_and_not_sent_to_the_page() {
        let mut window = Window::open();
        show_the_page(&mut window);
        let tree = &window.screen.tree;
        let is_a_menu_button = |id| tree.get::<PopUpButton>(id).is_some();
        let opener = find(tree, tree.root().unwrap(), &is_a_menu_button).unwrap();
        let centre = |rect: noa_gpui_scene::Rect| {
            Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0)
        };
        let opener = centre(tree.window_rect(opener).unwrap());
        let page = centre(tree.window_rect(window.screen.page_pane).unwrap());
        let button = PointerButton::Primary;
        let take = |window: &mut Window, event: Event| {
            window.screen.dispatch(event, &mut window.text);
            window.now += 0.1;
            window.screen.animate(window.now, &mut window.text);
            window.screen.prepare(WIDE, &mut window.text);
        };
        take(
            &mut window,
            Event::PointerDown {
                pos: opener,
                button,
            },
        );
        take(
            &mut window,
            Event::PointerUp {
                pos: opener,
                button,
            },
        );
        assert_eq!(window.screen.tree.overlays().count(), 1);
        take(&mut window, Event::PointerDown { pos: page, button });
        assert_eq!(window.screen.tree.overlays().count(), 0);
        for x in [10.0, 20.0] {
            let pos = Point::new(page.x + x, page.y);
            take(&mut window, Event::PointerMove { pos });
        }
        take(&mut window, Event::PointerUp { pos: page, button });
        assert_eq!(inputs(&window), []);
        take(&mut window, Event::PointerMove { pos: page });
        let sent = inputs(&window);
        assert!(
            matches!(&sent[..], [InputEvent::Move { held, .. }] if held.is_empty()),
            "{sent:?}"
        );
    }

    #[test]
    fn a_page_of_the_side_panel_fills_its_height() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Feedback);
        for size in [WIDE, Size::new(1280.0, 500.0)] {
            screen.prepare(size, &mut text);
            let pane = screen.tree.window_rect(screen.side_pane).unwrap();
            let page = screen
                .tree
                .visible_rect(screen.side_pages[FEEDBACK_TAB])
                .unwrap();
            let below = pane.y + pane.height - (page.y + page.height);
            assert!((0.0..24.0).contains(&below), "{page:?} in {pane:?}");
        }
    }

    #[test]
    fn two_panes_start_at_900_points() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Debug);
        screen.prepare(Size::new(899.0, 640.0), &mut text);
        assert_eq!(shown(&screen), [true, false]);
        screen.prepare(Size::new(900.0, 640.0), &mut text);
        assert_eq!(shown(&screen), [true, true]);
    }

    #[test]
    fn a_still_is_chosen_for_the_selected_annotation_and_ends_with_it() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Review);
        screen.prepare(NARROW, &mut text);
        screen.pane = Pane::Side;
        screen.perform(Action::Show(Some(Side::Before)));
        assert_eq!(screen.state.still, Some((1, Side::Before)));
        assert_eq!(screen.pane, Pane::Page);
        screen.synced = false;
        screen.prepare(NARROW, &mut text);
        assert_eq!(screen.state.still, Some((1, Side::Before)));

        screen.perform(Action::Select(Some(2)));
        screen.sync(&mut text);
        assert_eq!(screen.state.still, None);
        screen.perform(Action::Show(Some(Side::After)));
        screen.sync(&mut text);
        assert_eq!(screen.state.still, None, "no picture was reported for it");
        screen.perform(Action::Show(Some(Side::Before)));
        screen.state.mode = Mode::Annotate;
        screen.sync(&mut text);
        assert_eq!(screen.state.still, None);
    }

    /// What a segment reads out, which is also what it shows.
    fn title(screen: &WebPreview, control: WidgetId, segment: usize) -> String {
        let control = screen.tree.get::<SegmentedControl>(control).unwrap();
        let items = control.accessibility_items();
        items[segment].label().unwrap().to_owned()
    }

    const DECIDED_IN: [(Demo, &[&str]); 3] = [
        (Demo::Review, &["これでよい", "差し戻す"]),
        (Demo::Options, &["案 2 にする", "回答する"]),
        (
            Demo::Raised,
            &["直してもらう", "このままでよい", "言葉で答える"],
        ),
    ];

    #[test]
    fn what_answers_the_agent_is_whole_in_sight_in_every_window() {
        let narrowest = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
        for (demo, labels) in DECIDED_IN {
            for size in [WIDE, NARROW, narrowest] {
                let mut text = TextStore::new(Default::default());
                let mut screen = WebPreview::demo(demo);
                screen.pane = Pane::Side;
                screen.prepare(size, &mut text);
                let tree = &screen.tree;
                for label in labels {
                    let reads = |id| tree.get::<Button>(id).is_some_and(|b| b.label() == *label);
                    let button = find(tree, tree.root().unwrap(), &reads).unwrap();
                    let whole = tree.window_rect(button).unwrap();
                    let seen = tree.visible_rect(button);
                    assert_eq!(seen, Some(whole), "{demo:?} {size:?} {label}");
                }
            }
        }
    }

    #[test]
    fn what_was_said_last_is_in_sight_when_it_arrives() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Review);
        screen.pane = Pane::Side;
        screen.prepare(NARROW, &mut text);
        for turn in 1..=6 {
            let review = &mut screen.state.feedback.annotations[0].review;
            review.changed += 1;
            review.talk.push(Said {
                by: Speaker::Agent,
                text: format!("{turn} 回目の返事です"),
            });
            screen.sync(&mut text);
            screen.prepare(NARROW, &mut text);
            let last = screen.panels.feedback.last_words().unwrap();
            let seen = screen.tree.visible_rect(last);
            assert_eq!(seen, screen.tree.window_rect(last), "{turn}");
        }
    }

    fn a_review(size: Size, text: &mut TextStore) -> WebPreview {
        let mut screen = WebPreview::demo(Demo::Review);
        screen.pane = Pane::Side;
        screen.prepare(size, text);
        screen
    }

    fn the_agent_says(screen: &mut WebPreview, words: &str, size: Size, text: &mut TextStore) {
        let selected = screen.state.selected;
        let annotations = &mut screen.state.feedback.annotations;
        let chosen = annotations.iter_mut().find(|a| Some(a.id) == selected);
        let review = &mut chosen.unwrap().review;
        review.changed += 1;
        review.progress = Progress::Reported;
        review.talk.push(Said {
            by: Speaker::Agent,
            text: words.into(),
        });
        screen.sync(text);
        screen.prepare(size, text);
    }

    #[test]
    fn a_long_answer_leaves_its_buttons_in_sight_in_the_smallest_window() {
        let smallest = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
        let mut text = TextStore::new(Default::default());
        let mut screen = a_review(smallest, &mut text);
        let [_, words, _, send] = screen.panels.feedback.conversation_widgets();
        screen.tree.set_focus(Some(words));
        let long = "とても長い返事です。".repeat(60);
        screen.dispatch(Event::Text(long), &mut text);
        screen.prepare(smallest, &mut text);
        let whole = screen.tree.window_rect(send);
        assert!(whole.is_some());
        assert_eq!(screen.tree.visible_rect(send), whole);
    }

    #[test]
    fn words_being_written_stay_as_they_are_when_the_agent_reports() {
        let mut text = TextStore::new(Default::default());
        let mut screen = a_review(NARROW, &mut text);
        let selected = screen.state.selected;
        let annotations = &mut screen.state.feedback.annotations;
        let chosen = annotations.iter_mut().find(|a| Some(a.id) == selected);
        chosen.unwrap().review.progress = Progress::Working;
        screen.sync(&mut text);
        screen.prepare(NARROW, &mut text);
        let [_, words, ..] = screen.panels.feedback.conversation_widgets();
        screen.tree.set_focus(Some(words));
        screen.dispatch(Event::Text("角も".into()), &mut text);
        screen.dispatch(key(Key::ArrowLeft), &mut text);
        let composition = Event::Composition {
            text: "まる".into(),
            cursor: None,
        };
        screen.dispatch(composition, &mut text);
        let written = |screen: &WebPreview| {
            let area = screen.tree.get::<TextArea>(words).unwrap();
            let composed = area.composition().to_owned();
            (area.text().to_owned(), area.caret(), composed)
        };
        let before = written(&screen);
        assert_eq!(before.2, "まる");
        the_agent_says(&mut screen, "直しました", NARROW, &mut text);
        assert_eq!(written(&screen), before);
    }

    #[test]
    fn the_view_stays_where_the_keyboard_works_in_it() {
        let short = Size::new(NARROW.width, 500.0);
        let mut text = TextStore::new(Default::default());
        let mut screen = a_review(short, &mut text);
        let table = screen.panels.feedback.list();
        screen.tree.set_focus(Some(table));
        for turn in [Key::ArrowDown, Key::ArrowUp, Key::ArrowDown] {
            screen.dispatch(key(turn), &mut text);
            screen.prepare(short, &mut text);
            assert!(screen.tree.visible_rect(table).is_some(), "{turn:?}");
        }
        let before = screen.tree.window_rect(table);
        the_agent_says(&mut screen, "直しました", short, &mut text);
        assert_eq!(screen.tree.window_rect(table), before);
    }

    #[test]
    fn the_arrow_keys_turn_the_tabs_at_once() {
        let mut text = TextStore::new(Default::default());
        let mut screen = a_review(NARROW, &mut text);
        screen.tree.set_focus(Some(screen.tabs));
        screen.dispatch(key(Key::ArrowRight), &mut text);
        assert_eq!(chosen_in(&screen.tree, screen.tabs), STEPS_TAB);
        let hidden = screen.side_pages.map(|page| screen.tree.is_hidden(page));
        assert_eq!(hidden, [true, true, false]);
    }

    #[test]
    fn a_press_on_a_tab_counts_when_the_count_changes_under_it() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Review);
        screen.prepare(NARROW, &mut text);
        let place = screen.tree.window_rect(screen.pane_switch).unwrap();
        let pos = Point::new(place.x + place.width - 12.0, place.y + place.height / 2.0);
        let button = PointerButton::Primary;
        screen.dispatch(Event::PointerDown { pos, button }, &mut text);
        for annotation in &mut screen.state.feedback.annotations {
            annotation.review.progress = Progress::Accepted;
        }
        screen.sync(&mut text);
        screen.dispatch(Event::PointerUp { pos, button }, &mut text);
        screen.prepare(NARROW, &mut text);
        assert_eq!(shown(&screen), [false, true]);
        assert_eq!(title(&screen, screen.pane_switch, 1), "パネル");
    }

    #[test]
    fn a_narrow_window_on_the_panel_keeps_its_name() {
        let smallest = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
        let mut text = TextStore::new(Default::default());
        let screen = a_review(smallest, &mut text);
        assert!(!screen.tree.is_hidden(screen.header.title));
    }

    #[test]
    fn a_narrow_window_on_the_page_says_how_many_annotations_wait() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Review);
        screen.prepare(NARROW, &mut text);
        assert_eq!(shown(&screen), [true, false]);
        assert_eq!(title(&screen, screen.pane_switch, 1), "パネル（2）");
        for annotation in &mut screen.state.feedback.annotations {
            annotation.review.progress = Progress::Accepted;
        }
        screen.sync(&mut text);
        assert_eq!(title(&screen, screen.pane_switch, 1), "パネル");
    }

    #[test]
    fn the_size_a_page_is_drawn_at_follows_the_window() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Preview);
        let mut told = |size| {
            screen.prepare(size, &mut text);
            screen.panels.preview.told_scale(&screen.tree).to_owned()
        };
        let (wide, narrow) = (told(WIDE), told(NARROW));
        assert!(wide.starts_with("1280×800 を "), "{wide}");
        assert_ne!(wide, narrow);
        assert_eq!(told(Size::new(2400.0, 1400.0)), "1280×800");
    }

    #[test]
    fn what_the_agent_answers_is_told_once_and_counted_on_the_tab() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Review);
        screen.sync(&mut text);
        assert_eq!(
            title(&screen, screen.tabs, FEEDBACK_TAB),
            "フィードバック（2）"
        );
        let before = screen.state.feedback.clone();
        screen.tell_what_the_agent_said(&before);
        assert_eq!(screen.notice, "");

        let asked = &mut screen.state.feedback.annotations[1].review;
        asked.changed += 5;
        screen.tell_what_the_agent_said(&before);
        assert_eq!(
            screen.notice,
            "エージェントから、注釈 1-2 の質問が届きました"
        );
        screen.state.feedback.annotations[0].review.changed += 6;
        screen.tell_what_the_agent_said(&before);
        assert_eq!(
            screen.notice,
            "エージェントから 2 件の注釈に返事が届きました"
        );

        for annotation in &mut screen.state.feedback.annotations {
            annotation.review.progress = Progress::Accepted;
        }
        screen.sync(&mut text);
        assert_eq!(title(&screen, screen.tabs, FEEDBACK_TAB), "フィードバック");
    }

    #[test]
    fn what_an_agent_raised_is_announced_and_shown_on_its_own_picture() {
        let mut text = TextStore::new(Default::default());
        let mut screen = WebPreview::demo(Demo::Raised);
        screen.sync(&mut text);
        assert_eq!(
            title(&screen, screen.tabs, FEEDBACK_TAB),
            "フィードバック（3）"
        );
        let all = screen.state.feedback.clone();
        let mut before = all.clone();
        let raised = before.annotations.pop().unwrap();
        screen.tell_what_the_agent_said(&before);
        assert_eq!(
            screen.notice,
            "エージェントが注釈 1-4 を付けました。直すかどうかを選んでください"
        );
        let another = Annotation { id: 9, ..raised };
        screen.state.feedback.annotations.push(another);
        screen.tell_what_the_agent_said(&before);
        assert_eq!(
            screen.notice,
            "エージェントが 2 件の注釈を付けました。直すかどうかを選んでください"
        );
        screen.notice.clear();
        screen.tell_what_the_agent_said(&screen.state.feedback.clone());
        assert_eq!(screen.notice, "");

        screen.perform(Action::Select(Some(1)));
        assert_eq!(screen.state.still, Some((4, StillSide::Before)));
        screen.sync(&mut text);
        assert_eq!(screen.state.still, None, "a report opens as it did");
        screen.perform(Action::Select(Some(4)));
        screen.sync(&mut text);
        assert_eq!(screen.state.still, Some((4, StillSide::Before)));
        screen.perform(Action::Show(None));
        screen.perform(Action::Select(Some(4)));
        assert_eq!(screen.state.still, None, "the person went back to the page");
    }

    #[test]
    fn every_demo_shows_its_own_state_without_a_link() {
        let mut text = TextStore::new(Default::default());
        for (demo, words) in [
            (Demo::Preview, "サンプルストア"),
            (Demo::Debug, "サンプルストア"),
            (Demo::Feedback, "注釈モード"),
            (Demo::Review, "サンプルストア"),
            (Demo::Raised, "サンプルストア"),
            (Demo::Missing, "ブラウザが見つかりません"),
            (Demo::Crashed, "ブラウザが終了しました（シグナル 9）"),
            (Demo::Failed, "読み込めませんでした"),
        ] {
            let mut screen = WebPreview::demo(demo);
            for size in [WIDE, NARROW] {
                screen.prepare(size, &mut text);
            }
            assert!(screen.link.is_none());
            let notice = screen.tree.accessible_label(screen.status.notice).unwrap();
            assert!(notice.contains(words), "{demo:?}: {notice}");
            screen.perform(Action::Request(Request::Close));
            assert_eq!(screen.notice, SENT_NOTHING_IN_A_DEMO);
        }
    }

    #[test]
    fn a_demo_that_shows_a_page_has_its_picture() {
        for demo in Demo::ALL {
            let shows_a_page = matches!(
                demo,
                Demo::Preview
                    | Demo::Debug
                    | Demo::Feedback
                    | Demo::Review
                    | Demo::Options
                    | Demo::Steps
                    | Demo::Raised
            );
            let frame = canned::frame(demo);
            assert_eq!(frame.is_some(), shows_a_page, "{demo:?}");
            let Some((meta, bytes)) = frame else {
                continue;
            };
            let reader = png::Decoder::new(std::io::Cursor::new(bytes))
                .read_info()
                .unwrap();
            assert_eq!(
                (
                    f64::from(reader.info().width),
                    f64::from(reader.info().height)
                ),
                (meta.css_width, meta.css_height)
            );
            assert_eq!(
                meta.frozen,
                canned::state(demo)
                    .view
                    .and_then(|view| view.frozen)
                    .map(|frozen| frozen.id)
            );
        }
    }

    fn compose(text: &str) -> Event {
        Event::Composition {
            text: text.into(),
            cursor: Some((text.len(), text.len())),
        }
    }

    fn text_of_the_focused_field(window: &Window) -> String {
        let tree = &window.screen.tree;
        let field = tree.get::<TextField>(tree.focused().unwrap());
        field.unwrap().text().to_owned()
    }

    fn find_in_the_panel(window: &Window, is_it: impl Fn(&UiTree, WidgetId) -> bool) -> WidgetId {
        let tree = &window.screen.tree;
        let mut left = vec![window.screen.side_pane];
        while let Some(id) = left.pop() {
            if tree.is_hidden(id) {
                continue;
            }
            if is_it(tree, id) {
                return id;
            }
            left.extend(tree.children(id));
        }
        panic!("the panel has no such widget");
    }

    #[test]
    fn a_comment_is_saved_with_the_composition_that_the_press_on_save_ends() {
        let mut window = Window::open();
        window.screen.show_tab(FEEDBACK_TAB);
        window.receive([feedback_view(1)]);
        window.answer(&Request::FeedbackList, list(1, &[1]));
        window.screen.carry_out(vec![Action::Select(Some(1))]);
        window.screen.sync(&mut window.text);
        window.screen.prepare(WIDE, &mut window.text);
        let area = find_in_the_panel(&window, |tree, id| tree.get::<TextArea>(id).is_some());
        let save = find_in_the_panel(&window, |tree, id| {
            let button = tree.get::<noa_gpui_core::widgets::Button>(id);
            button.is_some_and(|button| button.label() == "コメントを保存")
        });
        window.screen.tree.set_focus(Some(area));
        let before = window.screen.tree.get::<TextArea>(area).unwrap();
        let before = before.text().to_owned();
        take(&mut window, compose("ひろく"));
        let rect = window.screen.tree.window_rect(save).unwrap();
        let pos = noa_gpui_scene::Point::new(rect.x + 4.0, rect.y + 4.0);
        let button = noa_gpui_core::PointerButton::Primary;
        take(&mut window, Event::PointerDown { pos, button });
        take(&mut window, Event::PointerUp { pos, button });
        let saved = window.requests().last().cloned().unwrap();
        let Request::FeedbackEdit { id: 1, comment } = saved else {
            panic!("{saved:?}");
        };
        assert!(comment.contains("ひろく"));
        assert_eq!(comment.replace("ひろく", ""), before);
    }

    fn go_to_the_address(window: &mut Window) {
        window.screen.prepare(WIDE, &mut window.text);
        take(window, command('l'));
    }

    fn the_page_moves_on(window: &mut Window) {
        window.receive([view(2, |v| v.url = "http://localhost:3000/next".into())]);
        window.screen.prepare(WIDE, &mut window.text);
    }

    #[test]
    fn an_address_being_entered_is_not_mixed_with_the_one_the_page_moves_to() {
        for is_composed in [false, true] {
            let mut window = Window::open();
            window.receive([view(1, |_| {})]);
            go_to_the_address(&mut window);
            if is_composed {
                take(&mut window, compose("example"));
            }
            the_page_moves_on(&mut window);
            take(&mut window, Event::Text("example.com".into()));
            assert_eq!(text_of_the_focused_field(&window), "example.com");
        }
    }

    #[test]
    fn an_address_that_waited_for_the_connection_says_why_it_was_refused() {
        let mut window = Window::open();
        go_to_the_address(&mut window);
        take(&mut window, Event::Text("file:///etc/hosts".into()));
        take(&mut window, key(Key::Enter));
        let asked = window.last_id();
        window.receive([LinkEvent::Connected, view(1, |_| {})]);
        window.reply(asked, Err(refusal(ErrorCode::NavigationRefused)));
        assert_eq!(window.screen.notice, "理由");
    }

    #[test]
    fn the_reason_of_a_failed_load_goes_once_a_page_is_loaded() {
        for (code, is_kept) in [
            (ErrorCode::LoadFailed, false),
            (ErrorCode::NavigationRefused, true),
        ] {
            let mut window = Window::open();
            window.receive([view(1, |v| v.load = Load::Loading)]);
            let request = Request::Open {
                url: "http://localhost:1/".into(),
                viewport: None,
            };
            window.screen.carry_out(vec![Action::Request(request)]);
            window.reply(window.last_id(), Err(refusal(code)));
            assert_eq!(window.screen.notice, "理由");
            window.receive([view(2, |v| v.load = Load::Loaded)]);
            assert_eq!(!window.screen.notice.is_empty(), is_kept, "{code:?}");
        }
    }

    #[test]
    fn a_request_without_a_connection_says_why_nothing_happens() {
        let mut window = Window::open();
        window.receive([feedback_view(1)]);
        window.answer(&Request::FeedbackList, list(1, &[1]));
        window.receive([LinkEvent::Lost {
            reason: "切れました".into(),
        }]);
        window.screen.carry_out(vec![Action::Request(edit())]);
        window.reply(window.last_id(), Err(refusal(ErrorCode::Unavailable)));
        assert_eq!(window.screen.notice, "理由");
    }

    #[test]
    fn copied_text_reaches_the_clipboard_and_nothing_copied_leaves_it() {
        let mut window = Window::open();
        window.receive([view(1, |_| {})]);
        for (copied, held) in [("選んだ文字", "選んだ文字"), ("", "選んだ文字")] {
            let event = InputEvent::Insert { text: "x".into() };
            let request = Request::Input { live: 1, event };
            window.screen.carry_out(vec![Action::Request(request)]);
            window.reply(window.last_id(), Ok(Reply::Copied(copied.into())));
            let clipboard = window.screen.tree.clipboard().read_text();
            assert_eq!(clipboard.as_deref(), Some(held));
        }
    }

    #[test]
    fn an_edited_prompt_survives_a_reconnect_only_with_the_same_annotations() {
        for is_the_same in [true, false] {
            let mut window = Window::open();
            window.screen.show_tab(FEEDBACK_TAB);
            window.receive([feedback_view(1)]);
            window.answer(&Request::FeedbackList, list(1, &[1]));
            window.screen.prepare(WIDE, &mut window.text);
            window.receive([]);
            window.answer(
                &Request::FeedbackPrompt,
                Ok(Reply::Prompt(draft(1, "本文"))),
            );
            window.screen.prepare(WIDE, &mut window.text);
            let viewer = find_in_the_panel(&window, |tree, id| {
                let view = tree.get::<TextView>(id);
                view.is_some_and(|view| view.text() == "本文")
            });
            window.screen.tree.set_focus(Some(viewer));
            take(&mut window, Event::Text("追記".into()));
            let reason = "切れました".into();
            window.receive([
                LinkEvent::Lost { reason },
                LinkEvent::Connected,
                feedback_view(1),
            ]);
            let annotation = if is_the_same { 1 } else { 2 };
            window.answer(&Request::FeedbackList, list(1, &[annotation]));
            window.screen.prepare(WIDE, &mut window.text);
            let tree = &window.screen.tree;
            let shown = tree.get::<TextView>(viewer).unwrap().text();
            assert_eq!(shown.contains("追記"), is_the_same);
            assert_eq!(tree.is_visible(viewer), is_the_same);
        }
    }

    fn trial_of(option: usize, value: f64) -> Option<Trial> {
        Some(Trial {
            annotation: 1,
            option,
            values: vec![value],
        })
    }

    fn on_the_page(revision: u64, trial: Option<Trial>) -> Result<Reply> {
        let LinkEvent::Session(view) = view(revision, |view| view.trial = trial) else {
            unreachable!()
        };
        Ok(Reply::Session(view))
    }

    #[test]
    fn a_drag_over_many_values_asks_for_one_trial_at_a_time_and_ends_on_the_last() {
        let mut window = Window::open();
        window.receive([view(1, |_| {})]);
        window.screen.pane = Pane::Side;
        let tries = |window: &Window| -> Vec<Option<Trial>> {
            let asked = window.requests().into_iter();
            let trial = |request| match request {
                Request::FeedbackTry { trial } => Some(trial),
                _ => None,
            };
            asked.filter_map(trial).collect()
        };
        for value in [1.0, 2.0, 3.0, 4.0] {
            window.screen.perform(Action::Try(trial_of(1, value)));
        }
        assert_eq!(tries(&window), [trial_of(1, 1.0)]);
        assert_eq!(window.state().trial(), trial_of(1, 4.0).as_ref());
        assert!(window.screen.pane == Pane::Page, "a new proposal is shown");
        window.screen.pane = Pane::Side;
        window.answer(
            &Request::FeedbackTry {
                trial: trial_of(1, 1.0),
            },
            on_the_page(2, trial_of(1, 1.0)),
        );
        assert_eq!(tries(&window), [trial_of(1, 1.0), trial_of(1, 4.0)]);
        assert!(
            window.screen.pane == Pane::Side,
            "the slider stays in sight"
        );
        window.answer(
            &Request::FeedbackTry {
                trial: trial_of(1, 4.0),
            },
            on_the_page(3, trial_of(1, 4.0)),
        );
        assert_eq!(tries(&window).len(), 2);
        assert_eq!(window.state().wish, None);
        let told = what_the_page_does(window.state());
        assert_eq!(told, "案 1 を試しています。ソースは変わっていません");

        window.screen.perform(Action::Select(Some(1)));
        assert_eq!(tries(&window).len(), 2);
        window.screen.perform(Action::Select(Some(2)));
        assert_eq!(tries(&window).last(), Some(&None));
    }

    #[test]
    fn a_trial_that_is_refused_or_lost_leaves_what_is_on_the_page() {
        let mut window = Window::open();
        window.receive([view(1, |view| view.trial = trial_of(1, 1.0))]);
        window.screen.perform(Action::Try(trial_of(2, 1.0)));
        let refused = Error::new(ErrorCode::Conflict, "別のページです");
        let trial = trial_of(2, 1.0);
        window.answer(&Request::FeedbackTry { trial }, Err(refused));
        assert_eq!(window.screen.notice, "別のページです");
        assert_eq!(window.state().trial(), trial_of(1, 1.0).as_ref());

        window.screen.perform(Action::Try(trial_of(2, 1.0)));
        let reason = "切れました".into();
        window.receive([LinkEvent::Lost { reason }, LinkEvent::Connected]);
        assert_eq!(window.state().wish, None);
        window.receive([view(1, |_| {})]);
        window.screen.perform(Action::Try(trial_of(1, 5.0)));
        let asked = Request::FeedbackTry {
            trial: trial_of(1, 5.0),
        };
        assert_eq!(window.requests().last(), Some(&asked));
    }
}
