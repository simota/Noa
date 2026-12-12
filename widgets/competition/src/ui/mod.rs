//! The competition window: leaderboard | compare / timeline | judge board,
//! with an intervention composer and a start view before any session exists.

mod auto;
mod compare;
mod composer;
mod confirm;
mod judge;
mod layout;
mod leaderboard;
mod map;
mod progress;
mod start;
mod timeline;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command as OsCommand;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use crate::chrome::tag::Tag;
use noa_gpui_core::style::{
    AlignItems, FlexDirection, LengthPercentage, Overflow, Point as LayoutPoint,
    Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Alert as Dialog, AlertResponse, AlertStyle, Button, ButtonClicked, Container, ControlSize,
    Label, MenuChosen, ScrollView, SegmentMode, SegmentedControl, SelectionChanged, SplitPane,
    SplitView, Switch, TextChanged, Toggled, Tone,
};
use noa_gpui_core::{Message as UiMessage, Role, Style, Theme, UiTree, WidgetId};
use noa_gpui_platform::{FileDialogRequest, FileDialogResult, Screen};
#[cfg(test)]
use noa_gpui_scene::Size;
use noa_gpui_text::TextStore;

use competition::model::export;
use competition::model::types::{
    AgentChoice, AgentKind, AgentSetup, Millis, PartId, RoundNo, Session, SessionId,
};
use competition::store;

use crate::chrome::alert::{self, Alert, show_alert};
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::header::{self, Header};
use crate::chrome::link;
use crate::chrome::look::{Look, state_mark};
use crate::chrome::status::{self, Presence, StatusBar, show_status};
use crate::chrome::text::Text;
use crate::installed::Installed;
use crate::live::{Channel, Command, Link, Snapshot};
use competition::store::Listed;

const LEFT_WIDTH: f32 = 280.0;
const LEFT_MIN: f32 = 220.0;
const RIGHT_WIDTH: f32 = 310.0;
const RIGHT_MIN: f32 = 240.0;
const CENTER_MIN: f32 = 520.0;
/// Below [`layout::THREE_PANES`] the panes are shown one at a time.
pub(crate) const MIN_WINDOW: (f64, f64) = (720.0, 640.0);

fn hold_label(on: bool) -> &'static str {
    if on {
        "ラウンドごとに停止: オン。審判の採点のあと次のラウンドを始める前に止まります"
    } else {
        "ラウンドごとに停止: オフ。オンにすると、審判の採点のあと次のラウンドを始める前に止まります"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Start,
    /// Plans the agent rows with the pull-down's `n`th planner.
    AutoAssign(usize),
    /// Stops that planning (中止).
    CancelAutoAssign,
    ShowCompare,
    ShowTimeline,
    ShowMap,
    ToggleProgressDetails,
    ToggleScoreDetails,
    ToggleTools,
    ToggleJudgeDetails(RoundNo),
    /// Opens the judge board's scores by judge of that round.
    ShowJudgeDetails(RoundNo),
    ToggleEntryDetails(PartId),
    SelectRound(RoundNo),
    FilterPart(PartId),
    ClearPartFilter,
    OpenViewer,
    OpenArtifact {
        round: RoundNo,
        part: PartId,
        rel_path: String,
    },
    /// Chooses this entry as the winner: at once in an ended competition,
    /// after its confirmation in a running one (choosing ends it).
    SelectWinner(PartId),
    /// Confirms choosing this entry, which ends the running competition.
    ConfirmWinner(PartId),
    /// Ends the competition without a winner, once confirmed.
    ConfirmClose,
    /// Drops the confirmation on screen, nothing done.
    Disarm,
    CopyResult,
    ExportReport,
    Adopt {
        winner: PartId,
        agent: AgentKind,
    },
    Send,
    Retry,
    RetryTimeline,
    Close,
    AddPanelRow,
    RemovePanelRow(usize),
    /// Adds a judge row to the start form (up to three judges).
    AddJudgeRow,
    /// Removes the start form's co-judge row (0 is `judge-2`).
    RemoveJudgeRow(usize),
    /// Shows a stored competition read-only (no runner, no agents).
    OpenPast(PathBuf),
    /// Continues a stored, unfinished competition.
    ResumePast(PathBuf),
    /// Fills the start form with a stored competition's settings.
    RematchPast(PathBuf),
    /// Shows the folder of a stored competition that cannot be read.
    RevealPast(PathBuf),
    /// Leaves the competition on screen for a clean start view.
    NewCompetition,
    /// Leaves the competition on screen for the start view, filled with
    /// its settings.
    Rematch,
    /// Brings a participant's (or the judge's) pane to the front in Noa.
    FocusPane(PartId),
    /// Holds the competition after each judged round, or lets it go on.
    SetHold(bool),
    /// Starts the next round of the held competition.
    Continue,
    /// Gives the competition on screen this many more rounds (a stored one
    /// is resumed to go on).
    Extend(RoundNo),
    /// Gives the stored competition in the directory more rounds and goes
    /// on with it.
    ExtendPast(PathBuf, RoundNo),
    /// Asks, in a Critical alert, to close every judge's and contestant's
    /// pane of the ended competition in Noa.
    ClosePanes,
}

const SCREEN_NAME: &str = "Competition";

const STATUS_SENTENCE_WIDTH: (f32, f32) = (0.0, 320.0);

const CENTER_VIEWS: [(&str, CenterTab); 3] = [
    ("成果物を比較", CenterTab::Compare),
    ("タイムライン", CenterTab::Timeline),
    ("方向性マップ", CenterTab::Map),
];

/// The rounds the "+N" buttons add.
const EXTEND_BY: [RoundNo; 2] = [1, 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CenterTab {
    Compare,
    Timeline,
    Map,
}

enum Source {
    Demo,
    Snapshot,
    Live(Channel),
}

pub struct Competition {
    tree: UiTree,
    source: Source,
    link: Link,
    timeline_state: Option<crate::live::timeline::Status>,
    session: Option<Arc<Session>>,
    artifact_root: Option<PathBuf>,
    tab: CenterTab,
    selected_round: Option<RoundNo>,
    filter_part: Option<PartId>,
    progress_expanded: bool,
    scores_expanded: bool,
    tools_expanded: bool,
    judge_details: BTreeSet<RoundNo>,
    entry_details: BTreeSet<PartId>,
    /// The irreversible action waiting for its confirmation on screen.
    armed: Option<confirm::Asking>,
    /// The alert asking to close every pane, and the competition it asks
    /// about.
    close_panes_alert: Option<(WidgetId, SessionId)>,
    /// The system appearance changed: the colours fixed when the board
    /// was built are made again before the next frame.
    restyle: bool,
    pending_intervention: Option<String>,
    file_dialogs: Vec<FileDialogRequest>,
    /// The session on screen was read from its log: no runner drives it,
    /// so nothing is sent for it.
    read_only: bool,
    /// The past competitions the start view lists.
    past: Vec<Listed>,
    /// Where they are read from: the store root.
    past_root: Option<PathBuf>,
    /// The log of the read-only competition on screen, when it is one.
    stored_dir: Option<PathBuf>,
    /// That log is free to write: no runner holds it, and no widget from
    /// before the lock may (read when it was opened).
    stored_free: bool,
    stored_busy: bool,
    /// Rounds were asked for on the read-only competition on screen: it
    /// stays shown until the runner's first snapshot of it arrives.
    extending: bool,
    /// Which agents are installed: unknown until the background check
    /// reports (always "all" in the demo and in stored views, which stay
    /// deterministic and run no shell).
    detection: start::Detection,
    /// Where that check reports, until it has.
    installed: Option<Receiver<Installed>>,
    /// What the board was last built from: the session revision, the link,
    /// and the clock minute while some agent's elapsed time is running.
    built: Option<BuiltKey>,

    /// The start form's 「自動で割り当て」.
    auto: auto::Auto,
    start: start::Parts,
    board: WidgetId,
    /// The view bar of a narrow window: which pane it shows.
    navigation: WidgetId,
    navigation_switch: WidgetId,
    split: WidgetId,
    /// The leaderboard, the center column and the judge board.
    pane_roots: [WidgetId; 3],
    /// The window shows one pane at a time.
    compact: bool,
    /// The pane a narrow window shows, and the one last applied.
    compact_pane: usize,
    applied_pane: Option<usize>,
    /// A pane switch hid the control that had focus: the view bar takes it.
    refocus_bar: bool,
    /// The side panes' widths in the three-pane layout, kept while narrow.
    wide_sizes: (f32, f32),
    left_host: WidgetId,
    progress_host: WidgetId,
    center_host: WidgetId,
    right_host: WidgetId,
    tools_host: Option<WidgetId>,
    composer: composer::Parts,
    header: Header,
    center_tabs: Option<WidgetId>,
    alert: Alert,
    status: StatusBar,
    status_trailing: WidgetId,

    actions: Vec<(WidgetId, Action)>,
}

impl Competition {
    pub fn demo() -> Self {
        Self::build(
            Source::Demo,
            Link::Live,
            Some(Arc::new(crate::demo::session())),
            None,
        )
    }

    /// The live screen. `installed` delivers which agents the login shell
    /// has; until it does, the start button waits.
    pub fn live(channel: Channel, installed: Receiver<Installed>) -> Self {
        let mut screen = Self::build(Source::Live(channel), Link::Connecting, None, None);
        screen.installed = Some(installed);
        screen.detection = start::Detection::Pending;
        let mut text = TextStore::new(Default::default());
        screen.rebuild(&mut text);
        screen
    }

    pub fn of_snapshot(snapshot: Snapshot) -> Self {
        Self::build(
            Source::Snapshot,
            snapshot.link,
            snapshot.session,
            snapshot.artifact_root,
        )
    }

    /// The demo's start view: a panel with two claude entries above canned
    /// past competitions.
    pub fn demo_start() -> Self {
        let mut screen = Self::build(Source::Demo, Link::Live, None, None);
        let mut text = TextStore::new(Default::default());
        let form = start::Form {
            request: crate::demo::session().request,
            judge: AgentChoice {
                kind: AgentKind::Claude,
                setup: AgentSetup {
                    model: Some("opus".into()),
                    effort: None,
                },
            },
            panel: crate::demo::start_panel(),
            ..start::Form::default()
        };
        start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
        screen.rebuild(&mut text);
        screen
    }

    /// The demo held after its last judged round, waiting for the user.
    pub fn demo_held() -> Self {
        let mut session = crate::demo::session();
        session.hold = true;
        Self::build(Source::Demo, Link::Live, Some(Arc::new(session)), None)
    }

    /// The demo scored by a panel of three judges, waiting for the lead's
    /// final verdict.
    pub fn demo_panel() -> Self {
        Self::build(
            Source::Demo,
            Link::Live,
            Some(Arc::new(crate::demo::panel_session())),
            None,
        )
    }

    /// The competition logged in `dir`, read-only.
    pub fn stored(dir: &Path) -> Result<Self, String> {
        let mut screen = Self::build(Source::Snapshot, Link::Live, None, None);
        let mut text = TextStore::new(Default::default());
        screen.show_stored(dir, &mut text)?;
        Ok(screen)
    }

    /// The live screen, showing the competition logged in `dir` read-only
    /// (the start view, with why, when it cannot be read).
    pub fn live_stored(channel: Channel, installed: Receiver<Installed>, dir: &Path) -> Self {
        let mut screen = Self::live(channel, installed);
        let mut text = TextStore::new(Default::default());
        if let Err(why) = screen.show_stored(dir, &mut text) {
            screen.toast(why);
        }
        screen
    }

    fn build(
        source: Source,
        link: Link,
        session: Option<Arc<Session>>,
        artifact_root: Option<PathBuf>,
    ) -> Self {
        let mut tree = UiTree::new();
        crate::appearance::install(&mut tree, Theme::dark());
        let root = tree.insert(
            None,
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                size: full(),
                ..Default::default()
            })
            .background(Role::Background),
        );
        let header = header::header(&mut tree, root, SCREEN_NAME);
        let body = tree.insert(
            Some(root),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: length(0.0),
                min_size: LayoutSize {
                    width: length(0.0),
                    height: length(0.0),
                },
                ..Default::default()
            }),
        );

        let start = start::insert(&mut tree, body);
        let assign = auto::Auto::new(&mut tree, start.auto_host);

        let board = tree.insert(Some(body), Container::new(fill()));
        let navigation = tree.insert(
            Some(board),
            Container::wrapping_row(6.0, 4.0)
                .padding(crate::appearance::space(8.0))
                .background(Role::SurfaceAlt),
        );
        let navigation_switch = tree.insert(
            Some(navigation),
            SegmentedControl::new(layout::PANE_NAMES, SegmentMode::SelectOne)
                .control_size(control_size(ControlSize::Small))
                .with_selected(&[layout::CENTER_PANE]),
        );
        tree.set_accessible_label(navigation_switch, "表示するペイン");
        tree.set_hidden(navigation, true);
        let split = tree.insert(
            Some(board),
            SplitView::horizontal()
                .pane(SplitPane::fixed(LEFT_WIDTH).min(LEFT_MIN))
                .pane(SplitPane::flexible().min(CENTER_MIN))
                .pane(SplitPane::fixed(RIGHT_WIDTH).min(RIGHT_MIN)),
        );
        let left_host = tree.insert(Some(split), pane_column(Role::Surface));
        let center_col = tree.insert(Some(split), pane_column(Role::Background));
        let progress_host = tree.insert(
            Some(center_col),
            Container::new(Style {
                flex_shrink: 0.0,
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            }),
        );
        let center_host = tree.insert(Some(center_col), Container::new(fill()));
        let composer = composer::insert(&mut tree, center_col);
        let right_host = tree.insert(Some(split), pane_column(Role::Surface));

        let (alert, _) = alert::alert(&mut tree, root);
        let (status, status_trailing) = status::status_bar(&mut tree, root, STATUS_SENTENCE_WIDTH);

        let mut screen = Self {
            tree,
            source,
            link,
            session,
            artifact_root,
            tab: CenterTab::Compare,
            selected_round: None,
            filter_part: None,
            progress_expanded: false,
            scores_expanded: false,
            tools_expanded: false,
            judge_details: BTreeSet::new(),
            entry_details: BTreeSet::new(),
            armed: None,
            close_panes_alert: None,
            restyle: false,
            pending_intervention: None,
            file_dialogs: Vec::new(),
            read_only: false,
            past: Vec::new(),
            past_root: store::default_root(),
            stored_dir: None,
            stored_free: false,
            stored_busy: false,
            extending: false,
            detection: start::Detection::all_installed(),
            installed: None,
            built: None,
            timeline_state: None,
            auto: assign,
            start,
            board,
            navigation,
            navigation_switch,
            split,
            pane_roots: [left_host, center_col, right_host],
            compact: false,
            compact_pane: layout::CENTER_PANE,
            applied_pane: None,
            refocus_bar: false,
            wide_sizes: (LEFT_WIDTH, RIGHT_WIDTH),
            left_host,
            progress_host,
            center_host,
            right_host,
            tools_host: None,
            composer,
            header,
            center_tabs: None,
            alert,
            status,
            status_trailing,
            actions: Vec::new(),
        };
        screen.refresh_past();
        let mut text = TextStore::new(Default::default());
        screen.rebuild(&mut text);
        screen
    }

    fn built_key(&self) -> BuiltKey {
        let session = self.session.as_ref();
        let minute = session
            .filter(|s| progress::has_running(s))
            .map(|_| system_now() / 60_000);
        (
            session.map(|s| (s.id.to_string(), s.rev)),
            self.link.clone(),
            minute,
        )
    }

    fn rebuild(&mut self, text: &mut TextStore) {
        self.built = Some(self.built_key());
        let focused_action = self
            .actions
            .iter()
            .find(|(id, _)| self.tree.focused() == Some(*id))
            .map(|(_, action)| action.clone());
        let tabs_focused = self.center_tabs.is_some() && self.tree.focused() == self.center_tabs;
        self.actions.clear();

        if let Some(asking) = &self.armed {
            let stale = self.read_only
                || self
                    .session
                    .as_ref()
                    .is_none_or(|session| session.closed || session.id != asking.session);
            if stale {
                self.armed = None;
            }
        }
        let started = self.session.is_some();
        self.tree.set_hidden(self.start.root, started);
        self.tree.set_hidden(self.board, !started);

        if started {
            // The start view is gone: a planner for its form has no use.
            self.auto.cancel_running();
            self.rebuild_left(text);
            self.rebuild_progress(text);
            self.rebuild_center(text);
            self.rebuild_right(text);
            self.rebuild_composer(text);
        } else {
            start::rebuild_note(
                &mut self.tree,
                &self.start,
                &self.link,
                &self.detection,
                text,
            );
            self.render_auto(text);
            start::actions(&self.start, &mut self.actions);
            start::rebuild_past(
                &mut self.tree,
                &self.start,
                &self.past,
                system_now(),
                &mut self.actions,
                text,
            );
        }
        self.rebuild_status(text);
        let context = self.context_text();
        header::set_context(&mut self.tree, &self.header, &context);
        if tabs_focused && self.center_tabs.is_some() {
            self.tree.set_focus(self.center_tabs);
        } else if let Some(action) = focused_action
            && let Some((id, _)) = self.actions.iter().find(|(_, next)| *next == action)
        {
            self.tree.set_focus(Some(*id));
        }
    }

    fn context_text(&self) -> String {
        let Some(session) = &self.session else {
            return String::new();
        };
        let repo = session
            .workdir
            .as_ref()
            .and_then(|dir| dir.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        repo.into_iter()
            .chain(std::iter::once(session.request.clone()))
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// Lists the past competitions under the store root (the demo's
    /// canned ones in the demo).
    fn refresh_past(&mut self) {
        self.past = match &self.source {
            Source::Demo => crate::demo::past(),
            Source::Live(_) | Source::Snapshot => self
                .past_root
                .as_deref()
                .map(|root| store::list_sessions(root, start::PAST_LIMIT))
                .unwrap_or_default(),
        };
    }

    /// The session logged in `dir` (the demo's own, in the demo).
    fn load_stored(&self, dir: &Path) -> Result<(Session, Option<PathBuf>), String> {
        if let Source::Demo = self.source {
            let id = dir.file_name().map(|n| n.to_string_lossy().into_owned());
            return crate::demo::stored(id.as_deref().unwrap_or_default())
                .map(|session| (session, None))
                .ok_or_else(|| format!("{} を開けません", dir.display()));
        }
        let session =
            store::read_session(dir).map_err(|e| format!("{} を開けません: {e}", dir.display()))?;
        let root = store::reply_dir(dir, &session);
        Ok((session, Some(root)))
    }

    /// Leaves whatever competition is on screen: its runner stops (an
    /// unfinished one stays resumable from the list).
    fn leave(&mut self) {
        self.auto.cancel_running();
        if let Source::Live(channel) = &self.source {
            channel.leave();
            if !self.read_only && self.session.as_ref().is_some_and(|s| !s.closed) {
                self.toast("コンペを中断しました（過去のコンペから再開できます）");
            }
        }
        self.session = None;
        self.artifact_root = None;
        self.read_only = false;
        self.stored_dir = None;
        self.extending = false;
        self.tab = CenterTab::Compare;
        self.selected_round = None;
        self.filter_part = None;
        self.progress_expanded = false;
        self.scores_expanded = false;
        self.tools_expanded = false;
        self.judge_details.clear();
        self.entry_details.clear();
        self.armed = None;
        self.pending_intervention = None;
        // A draft written for this competition must not reach the next.
        composer::reset(&mut self.tree, &mut self.composer);
        self.refresh_past();
    }

    /// Resumes the stored competition in `dir` with `by` more rounds. A
    /// read-only view of it stays until the runner's first snapshot of it
    /// (a refused extension leaves it as it was, with the notice why).
    fn extend_stored(&mut self, dir: PathBuf, by: RoundNo, text: &mut TextStore) {
        if !matches!(self.source, Source::Live(_)) {
            self.toast("デモ表示では操作を送信できません");
            return;
        }
        self.auto.cancel_running();
        self.extending = self.read_only;
        self.send_cmd(Command::ExtendStored { dir, by });
        self.rebuild(text);
    }

    fn show_stored(&mut self, dir: &Path, text: &mut TextStore) -> Result<(), String> {
        let (session, root) = self.load_stored(dir)?;
        self.leave();
        let session = Arc::new(session);
        if let Source::Live(ch) = &self.source
            && let Some(timeline) = &ch.timeline
        {
            timeline.recover(&session, dir);
        }
        self.timeline_state = None;
        self.session = Some(session);
        self.artifact_root = root;
        self.read_only = true;
        self.stored_dir = Some(dir.to_owned());
        self.stored_busy = store::is_busy(dir);
        self.stored_free = !self.stored_busy && !store::may_run_unlocked(dir);
        self.rebuild(text);
        Ok(())
    }

    fn rebuild_left(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.left_host, text);
        let Some(session) = &self.session else {
            return;
        };
        leaderboard::insert(
            &mut self.tree,
            self.left_host,
            session,
            self.selected_round,
            self.filter_part.as_ref(),
            !self.read_only,
            self.scores_expanded,
            &mut self.actions,
        );
    }

    fn rebuild_progress(&mut self, text: &mut TextStore) {
        let was_focused = self.actions.iter().any(|(id, action)| {
            *action == Action::ToggleProgressDetails && self.tree.focused() == Some(*id)
        });
        clear_children(&mut self.tree, self.progress_host, text);
        let Some(session) = &self.session else {
            return;
        };
        let toggle = progress::insert(
            &mut self.tree,
            self.progress_host,
            session,
            system_now(),
            self.progress_expanded,
        );
        // Minute ticks rebuild only this strip. Replace the old control in
        // place so its removed widget cannot remain in the action registry.
        if let Some((id, _)) = self
            .actions
            .iter_mut()
            .find(|(_, action)| *action == Action::ToggleProgressDetails)
        {
            *id = toggle;
        } else {
            self.actions.push((toggle, Action::ToggleProgressDetails));
        }
        if was_focused {
            self.tree.set_focus(Some(toggle));
        }
    }

    fn rebuild_center(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.center_host, text);
        self.center_tabs = None;
        let Some(session) = &self.session else {
            return;
        };
        let tabs = self.tree.insert(
            Some(self.center_host),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                flex_wrap: noa_gpui_core::style::FlexWrap::Wrap,
                align_items: AlignItems::CENTER,
                flex_shrink: 0.0,
                gap: gap(6.0),
                padding: LayoutRect {
                    left: length(12.0),
                    right: length(12.0),
                    top: length(6.0),
                    bottom: length(6.0),
                },
                ..Default::default()
            }),
        );
        let selected = CENTER_VIEWS
            .iter()
            .position(|(_, tab)| *tab == self.tab)
            .unwrap_or_default();
        let views = self.tree.insert(
            Some(tabs),
            SegmentedControl::new(CENTER_VIEWS.map(|(label, _)| label), SegmentMode::SelectOne)
                .control_size(control_size(ControlSize::Small))
                .with_selected(&[selected]),
        );
        self.tree.set_accessible_label(views, "表示の切り替え");
        self.center_tabs = Some(views);
        if let Some(part) = &self.filter_part {
            tag(&mut self.tree, tabs, format!("絞込: {part}"), Tone::Accent);
            let clear = self.tree.insert(
                Some(tabs),
                Button::new("解除").control_size(ControlSize::Small),
            );
            self.tree
                .set_accessible_label(clear, format!("{part} の絞込を解除"));
            self.actions.push((clear, Action::ClearPartFilter));
        }
        match self.tab {
            CenterTab::Compare => compare::insert(
                &mut self.tree,
                self.center_host,
                session,
                self.selected_round,
                self.filter_part.as_ref(),
                !self.read_only,
                &self.entry_details,
                self.armed.as_ref().map(|asking| &asking.armed),
                &mut self.actions,
            ),
            CenterTab::Timeline => timeline::insert(
                &mut self.tree,
                self.center_host,
                session,
                self.filter_part.as_ref(),
            ),
            CenterTab::Map => map::insert(
                &mut self.tree,
                self.center_host,
                session,
                self.filter_part.as_ref(),
            ),
        }
    }

    fn rebuild_right(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.right_host, text);
        let Some(session) = &self.session else {
            return;
        };
        self.tools_host = judge::insert(
            &mut self.tree,
            self.right_host,
            session,
            !self.read_only,
            &self.detection.available(),
            self.tools_expanded,
            &self.judge_details,
            &mut self.actions,
        );
    }

    fn rebuild_composer(&mut self, text: &mut TextStore) {
        let hide = self.read_only || self.session.as_ref().is_none_or(|s| s.closed);
        self.tree.set_hidden(self.composer.root, hide);
        self.tree.set_enabled(self.composer.send, !hide);
        let Some(session) = &self.session else {
            return;
        };
        composer::sync(
            &mut self.tree,
            &mut self.composer,
            session,
            self.armed.is_none(),
            text,
        );
        if hide {
            return;
        }
        composer::sync_hint(&mut self.tree, &self.composer, session);
        if let Some(pending) = &self.pending_intervention
            && session
                .messages
                .iter()
                .rev()
                .any(|m| m.body.trim() == pending.trim())
        {
            self.pending_intervention = None;
            composer::clear(&mut self.tree, &self.composer);
        }
        self.actions.push((self.composer.send, Action::Send));
    }

    fn rebuild_status(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.header.tags, text);
        clear_children(&mut self.tree, self.status_trailing, text);

        let presence = match (&self.source, &self.link) {
            (Source::Demo, _) => Presence::demo("実エージェントは起動しません"),
            _ if self.read_only => crate::chrome::readonly::read_only(if self.stored_busy {
                "別のウィンドウで実行中です。この画面からは操作できません"
            } else if !self.stored_free {
                "直前まで書き込まれていた記録です。この画面からは操作できません"
            } else {
                "エージェントは動いていません"
            }),
            (_, Link::Live) => link::connected(""),
            (_, Link::Connecting) => link::connecting(""),
            (_, Link::Down(why)) => link::disconnected(why.clone()),
        };

        let Some(session) = self.session.clone() else {
            show_status(&mut self.tree, &self.status, Some(&presence), "");
            show_alert(&mut self.tree, &self.alert, None);
            return;
        };
        {
            let phase_text = if session.closed {
                "終了".to_owned()
            } else if let Some(r) = session.current_round() {
                // Held, the pause is what the person acts on; the strip
                // still says where the round got.
                let phase = if session.waits_to_continue() {
                    "一時停止中".to_owned()
                } else {
                    progress::phase_word(&session, r)
                };
                format!("R{} · {phase}", r.no)
            } else {
                "準備中".to_owned()
            };
            let mut notice = vec![phase_text];
            let mut blocked = None;
            if let Some(status) = &self.timeline_state {
                use crate::live::timeline::Status;
                use noa_ipc::timeline_outbox::PublishState;
                match status {
                    Status::Waiting { why } => {
                        blocked = Some(why.clone());
                    }
                    Status::Publish(state) => {
                        let label = crate::live::timeline::label(state);
                        match state {
                            PublishState::Failed { message, .. } => {
                                let button = self.tree.insert(
                                    Some(self.status_trailing),
                                    button(label, Emphasis::Normal)
                                        .tooltip(message.clone())
                                        .control_size(ControlSize::Small),
                                );
                                self.actions.push((button, Action::RetryTimeline));
                            }
                            PublishState::Published { post_id, .. } => {
                                notice.push(label);
                                notice.push(format!("postId {post_id}"));
                            }
                            PublishState::Pending => notice.push(label),
                        }
                    }
                }
            }
            show_status(
                &mut self.tree,
                &self.status,
                Some(&presence),
                &notice.join(" · "),
            );
            show_alert(
                &mut self.tree,
                &self.alert,
                blocked
                    .as_deref()
                    .map(|why| (Look::new(Tone::Warning, "タイムライン: 投稿待ち"), why)),
            );

            let small =
                |label: &str| button(label, Emphasis::Normal).control_size(ControlSize::Small);
            let waits = session.waits_to_continue();
            if session.closed {
                state_mark(
                    &mut self.tree,
                    self.header.tags,
                    Look::new(Tone::Neutral, "終了"),
                );
            } else if waits {
                state_mark(
                    &mut self.tree,
                    self.header.tags,
                    Look::new(Tone::Warning, "一時停止中"),
                );
            }
            if !self.read_only && !session.closed {
                let hold = self.tree.insert(
                    Some(self.status_trailing),
                    Container::row()
                        .align_items(AlignItems::CENTER)
                        .gap(crate::appearance::space(6.0)),
                );
                caption(&mut self.tree, hold, "ラウンドごとに停止");
                let switch = self.tree.insert(
                    Some(hold),
                    Switch::new(session.hold).control_size(control_size(ControlSize::Small)),
                );
                self.tree
                    .set_accessible_label(switch, hold_label(session.hold));
                self.actions.push((switch, Action::SetHold(!session.hold)));
                if waits {
                    let go = self.tree.insert(
                        Some(self.status_trailing),
                        // A confirmation on screen keeps Return to itself.
                        button("次のラウンドへ", Emphasis::Primary)
                            .default_button(self.armed.is_none())
                            .control_size(ControlSize::Small),
                    );
                    self.actions.push((go, Action::Continue));
                }
            }
            // A stored competition that ran all its rounds is resumed to go on.
            if let Some(tools) = self.tools_host
                && session.extendable().is_ok()
                && (!self.read_only
                    || (session.closed
                        && self.stored_dir.is_some()
                        && self.stored_free
                        && !self.extending))
            {
                if let Some(max) = session.max_rounds {
                    caption(&mut self.tree, tools, format!("上限 {max} ラウンド"));
                }
                for by in EXTEND_BY {
                    let more = self.tree.insert(
                        Some(tools),
                        small(&format!("+{by} ラウンド")).tooltip(if self.read_only {
                            "再開してラウンドを追加します（エージェントが起動します）"
                        } else {
                            "ラウンド上限を増やします。上限で終了していればコンペを続けます"
                        }),
                    );
                    self.tree
                        .set_accessible_label(more, format!("ラウンドを {by} 追加"));
                    self.actions.push((more, Action::Extend(by)));
                }
            }
            if !self.read_only
                && !session.closed
                && session
                    .current_round()
                    .is_some_and(|r| !r.retryable().is_empty())
            {
                let retry = self
                    .tree
                    .insert(Some(self.status_trailing), small("失敗を再試行"));
                self.actions.push((retry, Action::Retry));
            }
            if let Some(tools) = self.tools_host
                && !self.read_only
            {
                let (label, tooltip, action) = if session.closed {
                    (
                        "ペインをすべて閉じる…",
                        "審判と参加者のペインを Noa でまとめて閉じ、エージェントを終了します（確認が出ます）",
                        Action::ClosePanes,
                    )
                } else {
                    (
                        "優勝なしで終了…",
                        "優勝を決めずにコンペを終了します（確認があります）",
                        Action::Close,
                    )
                };
                let close = self.tree.insert(
                    Some(tools),
                    crate::chrome::destructive::button(label)
                        .tooltip(tooltip)
                        .control_size(ControlSize::Small),
                );
                crate::chrome::destructive::set_armed(&mut self.tree, close, false);
                self.actions.push((close, action));
                if let Some(asking) = &self.armed
                    && asking.armed == confirm::Armed::Close
                    && let Some(group) = self.tree.parent(tools)
                {
                    confirm::insert(
                        &mut self.tree,
                        group,
                        &asking.armed,
                        &session,
                        &mut self.actions,
                    );
                }
            }
        }
    }

    /// Takes the installed-agents report, once it has arrived: the menus
    /// then offer only those, and the form drops what is not installed.
    fn poll_installed(&mut self, text: &mut TextStore) {
        let Some(rx) = &self.installed else {
            return;
        };
        let Ok(installed) = rx.try_recv() else {
            return;
        };
        self.installed = None;
        let before = start::read(&self.tree, &self.start);
        let pristine = before.panel == start::Form::for_kinds(self.start.kinds()).panel
            && before.judge == AgentChoice::from(self.start.kinds()[0])
            && before.co_judges.is_empty();
        self.detection = start::Detection::Done(installed);
        let kinds = self.detection.menu_kinds();
        let form = if pristine {
            start::Form {
                judge: AgentChoice::from(kinds[0]),
                panel: start::Form::for_kinds(&kinds).panel,
                ..before
            }
        } else {
            before
        };
        let left_out = start::apply_kinds(&mut self.tree, &mut self.start, kinds, &form, text);
        self.built = None;
        if !left_out.is_empty() {
            self.toast(start::left_out_message(&left_out));
        }
    }

    fn poll_live(&mut self, text: &mut TextStore) {
        self.poll_installed(text);
        self.poll_auto(text);
        self.look_at_stored_lock();
        let mut latest = None;
        let mut notices = Vec::new();
        let mut released = false;
        if let Source::Live(channel) = &self.source {
            // Snapshots and notices sent before the screen last left a
            // competition belong to that one.
            let current = channel.generation();
            while let Ok(snapshot) = channel.snapshots.try_recv() {
                if snapshot.generation >= current {
                    latest = Some(snapshot);
                }
            }
            while let Ok((generation, notice)) = channel.notices.try_recv() {
                if generation >= current {
                    notices.push(notice);
                }
            }
            while channel.released.try_recv().is_ok() {
                released = true;
            }
        }
        let answered = latest.is_some() || !notices.is_empty();
        for notice in notices {
            self.toast(notice);
        }
        // A runner let go of its log: the list shows it resumable now.
        if released && self.session.is_none() {
            self.refresh_past();
            self.built = None;
        }
        if let Some(snapshot) = latest {
            self.link = snapshot.link;
            if self.read_only {
                let shown = self.session.as_ref().map(|s| s.id.clone());
                match &snapshot.session {
                    // The extended competition, now driven by its runner.
                    Some(next) if self.extending && Some(&next.id) == shown.as_ref() => {
                        self.read_only = false;
                        self.extending = false;
                        self.stored_dir = None;
                        self.built = None;
                    }
                    // The extension failed (the runner ended without it).
                    None if self.extending && matches!(self.link, Link::Down(_)) => {
                        self.extending = false;
                        self.built = None;
                        return self.rebuild_if_changed(text);
                    }
                    // No runner drives a read-only session.
                    _ => return self.rebuild_if_changed(text),
                }
            }
            self.session = snapshot.session;
            if snapshot.artifact_root.is_some() {
                self.artifact_root = snapshot.artifact_root;
            }
        }
        self.rebuild_if_changed(text);
        if answered {
            self.show_session_hold();
        }
    }

    fn look_at_stored_lock(&mut self) {
        let Some(dir) = self.stored_dir.as_deref().filter(|_| self.read_only) else {
            return;
        };
        let busy = store::is_busy(dir);
        let free = !busy && !store::may_run_unlocked(dir);
        if (busy, free) != (self.stored_busy, self.stored_free) {
            self.stored_busy = busy;
            self.stored_free = free;
            self.built = None;
        }
    }

    fn show_session_hold(&mut self) {
        let Some(hold) = self.session.as_ref().map(|s| s.hold) else {
            return;
        };
        if let Some(switch) = self
            .actions
            .iter()
            .find(|(_, action)| matches!(action, Action::SetHold(_)))
            .map(|(id, _)| *id)
        {
            self.tree
                .update::<Switch, _>(switch, |switch, cx| switch.set_on(cx, hold));
            self.tree.set_accessible_label(switch, hold_label(hold));
        }
    }

    fn rebuild_if_changed(&mut self, text: &mut TextStore) {
        let next_state = match (&self.source, &self.session) {
            (Source::Live(ch), Some(s)) => ch.timeline.as_ref().and_then(|t| t.status(s)),
            _ => None,
        };
        if self.timeline_state != next_state {
            self.timeline_state = next_state;
            self.built = None;
        }
        let next = self.built_key();
        if let Some(prev) = &self.built {
            if prev == &next {
                return;
            }
            if prev.0 == next.0 && prev.1 == next.1 {
                self.built = Some(next);
                self.rebuild_progress(text);
                return;
            }
        }
        self.rebuild(text);
    }

    fn toast(&mut self, message: impl Into<String>) {
        let msg = message.into();
        crate::chrome::toast::show(&mut self.tree, msg);
    }

    fn send_cmd(&mut self, cmd: Command) {
        match &self.source {
            Source::Live(channel) => channel.send(cmd),
            Source::Demo | Source::Snapshot => {
                self.toast("デモ表示では操作を送信できません");
            }
        }
    }

    fn open_in_os(&mut self, path: &std::path::Path) {
        #[cfg(target_os = "macos")]
        let result = OsCommand::new("open").arg(path).spawn();
        #[cfg(target_os = "linux")]
        let result = OsCommand::new("xdg-open").arg(path).spawn();
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let result: std::io::Result<std::process::Child> =
            Err(std::io::Error::other("unsupported OS"));

        match result {
            Ok(_) => self.toast(format!("開きました: {}", path.display())),
            Err(e) => self.toast(format!("開けませんでした: {e}")),
        }
    }

    fn open_viewer(&mut self) {
        let Some(session) = &self.session else {
            return;
        };
        match viewer_page(session, self.artifact_root.as_deref(), self.read_only) {
            Ok(path) => self.open_in_os(&path),
            Err(e) => self.toast(format!("比較ビューアーの生成に失敗しました: {e}")),
        }
    }

    /// Runs `action`. Anything but the confirmation's own buttons, the
    /// irreversible actions that ask again, and what changes nothing on
    /// screen drops the confirmation showing: it is not left to come back
    /// over another round, view, filter or pane.
    fn handle_action(&mut self, action: Action, text: &mut TextStore) {
        let dropped = self.armed.is_some() && !keeps_confirmation(&action);
        if dropped {
            self.armed = None;
            self.built = None;
        }
        self.run(action, text);
        if dropped {
            // Rebuilt by the action already, or now.
            self.rebuild_if_changed(text);
        }
    }

    fn run(&mut self, action: Action, text: &mut TextStore) {
        match action {
            Action::Start => {
                // TextField passes Return on to the default button: Return
                // in the directory field must not launch the agents.
                if self.tree.focused() == Some(self.start.workdir) {
                    return;
                }
                if !self.detection.startable() {
                    self.toast(self.detection.blocked_reason());
                    return;
                }
                let form = start::read(&self.tree, &self.start);
                // The note beside the button keeps showing what is missing.
                if let Some((_, problem)) = start::problems(&form).into_iter().next() {
                    self.toast(problem);
                    return;
                }
                let workdir = match start::workdir(&form.workdir) {
                    Ok(w) => w,
                    Err(why) => {
                        self.toast(why);
                        return;
                    }
                };
                let judges = form.judges();
                // Starting while planning starts the rows as they are.
                let auto = self.auto.record(&form, &self.start);
                self.auto.cancel_running();
                self.render_auto(text);
                self.send_cmd(Command::Start {
                    request: form.request,
                    workdir,
                    max_rounds: Some(form.max_rounds),
                    reveal_interval: form.reveal_interval,
                    judges,
                    panel: form.panel,
                    auto,
                });
            }
            Action::AutoAssign(index) => self.begin_auto(index, text),
            Action::CancelAutoAssign => self.cancel_auto(text),
            Action::ShowCompare => {
                self.tab = CenterTab::Compare;
                self.rebuild(text);
            }
            Action::ShowTimeline => {
                self.tab = CenterTab::Timeline;
                self.rebuild(text);
            }
            Action::ShowMap => {
                self.tab = CenterTab::Map;
                self.rebuild(text);
            }
            Action::ToggleProgressDetails => {
                self.progress_expanded = !self.progress_expanded;
                self.rebuild(text);
            }
            Action::ToggleScoreDetails => {
                self.scores_expanded = !self.scores_expanded;
                self.rebuild(text);
            }
            Action::ToggleTools => {
                self.tools_expanded = !self.tools_expanded;
                self.rebuild(text);
            }
            Action::ToggleJudgeDetails(round) => {
                if !self.judge_details.remove(&round) {
                    self.judge_details.insert(round);
                }
                self.rebuild(text);
            }
            Action::ShowJudgeDetails(round) => {
                self.judge_details.insert(round);
                self.show_pane(layout::RIGHT_PANE);
                self.rebuild(text);
            }
            Action::ToggleEntryDetails(part) => {
                if !self.entry_details.remove(&part) {
                    self.entry_details.insert(part);
                }
                self.rebuild(text);
            }
            Action::SelectRound(no) => {
                self.selected_round = Some(no);
                self.show_pane(layout::CENTER_PANE);
                self.rebuild(text);
            }
            Action::FilterPart(part) => {
                self.filter_part = Some(part);
                self.show_pane(layout::CENTER_PANE);
                self.rebuild(text);
            }
            Action::ClearPartFilter => {
                self.filter_part = None;
                self.rebuild(text);
            }
            Action::OpenViewer => self.open_viewer(),
            Action::OpenArtifact {
                round,
                part,
                rel_path,
            } => {
                let Some(root) = &self.artifact_root else {
                    self.toast("デモ表示には実体ファイルがありません（比較ビューアーは開けます）");
                    return;
                };
                let path = store::artifact_snapshot_dir(root, round, &part).join(&rel_path);
                if path.exists() {
                    self.open_in_os(&path);
                } else {
                    let live_path = store::entry_dir(root, &part).join(&rel_path);
                    self.open_in_os(&live_path);
                }
            }
            Action::SelectWinner(winner) => {
                if self.session.as_ref().is_some_and(|s| s.closed) {
                    self.send_cmd(Command::SelectWinner { winner });
                } else {
                    let from = Action::SelectWinner(winner.clone());
                    self.arm(confirm::Armed::Winner(winner), from, text);
                }
            }
            Action::ConfirmWinner(winner) => {
                self.disarm(text);
                self.send_cmd(Command::SelectWinner { winner });
            }
            Action::ConfirmClose => {
                self.disarm(text);
                self.send_cmd(Command::Close);
            }
            Action::Disarm => self.disarm(text),
            Action::CopyResult => {
                if let Some(session) = &self.session {
                    let md = export::result_markdown(session);
                    self.tree.clipboard().write_text(&md);
                    self.toast("結果をクリップボードにコピーしました");
                }
            }
            Action::ExportReport => {
                if let Some(session) = &self.session {
                    self.file_dialogs.push(FileDialogRequest {
                        save: true,
                        title: "コンペティションレポートを保存".into(),
                        file_name: format!("{}.md", session.id),
                        filters: vec![("Markdown".into(), vec!["md".into()])],
                    });
                }
            }
            Action::Adopt { winner, agent } => {
                self.send_cmd(Command::Adopt { winner, agent });
            }
            Action::Send => {
                let Some(session) = &self.session else {
                    return;
                };
                if self.read_only || session.closed {
                    return;
                }
                let body = composer::text(&self.tree, &self.composer);
                if body.is_empty() {
                    self.toast("追加指示の本文が空です");
                    return;
                }
                let (_, to) = composer::recipient(&self.tree, &self.composer, session);
                self.pending_intervention = Some(body.clone());
                self.send_cmd(Command::Intervene { to, body });
            }
            Action::RetryTimeline => {
                if let (Source::Live(ch), Some(s)) = (&self.source, &self.session)
                    && let Some(timeline) = &ch.timeline
                {
                    if let Some(dir) = self.stored_dir.as_deref() {
                        timeline.recover(s, dir);
                    } else {
                        timeline.retry(s);
                    }
                }
            }
            Action::Retry => self.send_cmd(Command::Retry),
            Action::Close => self.arm(confirm::Armed::Close, Action::Close, text),
            Action::AddPanelRow => {
                start::add_row(&mut self.tree, &mut self.start);
                self.rebuild(text);
            }
            Action::RemovePanelRow(index) => {
                start::remove_row(&mut self.tree, &mut self.start, index, text);
                self.rebuild(text);
            }
            Action::AddJudgeRow => {
                start::add_judge_row(&mut self.tree, &mut self.start);
                self.rebuild(text);
            }
            Action::RemoveJudgeRow(index) => {
                start::remove_judge_row(&mut self.tree, &mut self.start, index, text);
                self.rebuild(text);
            }
            Action::OpenPast(dir) => {
                if let Err(why) = self.show_stored(&dir, text) {
                    self.toast(why);
                }
            }
            Action::ResumePast(dir) => {
                // Leaving the start view: its planner stops.
                self.auto.cancel_running();
                match self.load_stored(&dir) {
                    // Finished since the list was read: there is nothing to
                    // resume, so it opens read-only.
                    Ok((session, _)) if session.closed => {
                        if let Err(why) = self.show_stored(&dir, text) {
                            self.toast(why);
                        }
                    }
                    _ => self.send_cmd(Command::Resume { dir }),
                }
                self.render_auto(text);
            }
            Action::RevealPast(dir) => match self.source {
                Source::Demo => self.toast("デモ表示ではフォルダを開けません"),
                Source::Live(_) | Source::Snapshot => self.open_in_os(&dir),
            },
            Action::RematchPast(dir) => match self.load_stored(&dir) {
                Ok((session, _)) => {
                    // A rematch is staffed by hand unless assigned again.
                    self.auto.forget();
                    let form = start::Form::of_session(&session);
                    let left_out = start::fill(&mut self.tree, &mut self.start, &form, text);
                    self.rebuild(text);
                    self.toast(if left_out.is_empty() {
                        "前回の設定をフォームに入れました".to_owned()
                    } else {
                        format!(
                            "前回の設定をフォームに入れました。{}",
                            start::left_out_message(&left_out)
                        )
                    });
                }
                Err(why) => self.toast(why),
            },
            Action::NewCompetition => {
                self.leave();
                self.auto.forget();
                let form = start::Form::for_kinds(self.start.kinds());
                start::fill(&mut self.tree, &mut self.start, &form, text);
                self.rebuild(text);
            }
            Action::Rematch => {
                let Some(session) = self.session.clone() else {
                    return;
                };
                self.leave();
                self.auto.forget();
                let form = start::Form::of_session(&session);
                let left_out = start::fill(&mut self.tree, &mut self.start, &form, text);
                self.rebuild(text);
                if !left_out.is_empty() {
                    self.toast(start::left_out_message(&left_out));
                }
            }
            Action::FocusPane(part) => self.send_cmd(Command::Focus { part }),
            Action::SetHold(hold) => self.send_cmd(Command::SetHold { hold }),
            Action::Continue => self.send_cmd(Command::Continue),
            Action::Extend(by) => match self.stored_dir.clone() {
                Some(dir) if self.read_only => self.extend_stored(dir, by, text),
                _ => self.send_cmd(Command::Extend { by }),
            },
            Action::ExtendPast(dir, by) => self.extend_stored(dir, by, text),
            Action::ClosePanes => self.ask_close_panes(),
        }
    }

    /// Shows the confirmation of `armed` where `from` was pressed, with
    /// focus on its cancel.
    fn arm(&mut self, armed: confirm::Armed, from: Action, text: &mut TextStore) {
        let Some(session) = self.session.as_ref().map(|s| s.id.clone()) else {
            return;
        };
        self.armed = Some(confirm::Asking {
            armed,
            from,
            session,
        });
        self.rebuild(text);
        if let Some(cancel) = self.widget_of(&Action::Disarm) {
            self.tree.set_focus(Some(cancel));
        }
    }

    /// Takes the confirmation off the screen, focus back on the button that
    /// asked for it (on the view switch when that button is gone).
    fn disarm(&mut self, text: &mut TextStore) {
        let from = self.armed.take().map(|asking| asking.from);
        self.rebuild(text);
        let back = from
            .and_then(|from| self.widget_of(&from))
            .or(self.center_tabs);
        if back.is_some() {
            self.tree.set_focus(back);
        }
    }

    /// Asks before closing every pane of the ended competition, as every
    /// window asks it: a Critical alert whose Return and Escape keep the
    /// panes, and whose confirm button says what it does.
    fn ask_close_panes(&mut self) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if self.read_only || !session.closed || self.close_panes_alert.is_some() {
            return;
        }
        let panes = session.judges().count() + session.contestants.len();
        let alert = Dialog::new("審判と参加者のペインを閉じますか？")
            .informative_text(format!(
                "審判と参加者のペイン {panes} 個とボードタブを Noa でまとめて閉じ、エージェントは終了します。閉じたエージェントには追加指示もペインへの移動もできません。採用のタブは残ります。ラウンドを追加すると、エージェントを新しく起動します。"
            ))
            .style(AlertStyle::Critical)
            .button("キャンセル")
            .button("ペインを閉じる")
            .cancel_button(0)
            .open(&mut self.tree);
        self.close_panes_alert = Some((alert, session.id.clone()));
    }

    /// The answer to the close-panes alert: the panes close only when it
    /// was confirmed for the competition still on screen. Focus goes back
    /// to the button that asked.
    fn close_panes_answered(&mut self, answer: AlertResponse) {
        let Some((_, asked_for)) = self.close_panes_alert.take() else {
            return;
        };
        let same = self
            .session
            .as_ref()
            .is_some_and(|s| s.closed && s.id == asked_for && !self.read_only);
        if answer.button == 1 && same {
            self.send_cmd(Command::ClosePanes);
        }
        if let Some(id) = self.widget_of(&Action::ClosePanes).or(self.center_tabs) {
            self.tree.set_focus(Some(id));
        }
    }

    fn widget_of(&self, action: &Action) -> Option<WidgetId> {
        self.actions
            .iter()
            .find(|(_, a)| a == action)
            .map(|(id, _)| *id)
    }
}

#[cfg(test)]
mod timeline_header_tests {
    use super::*;
    use crate::live::timeline::{NOT_REGISTERED, Status};
    use noa_ipc::timeline::Seq;
    use noa_ipc::timeline_outbox::PublishState;

    #[test]
    fn ac5_state_visible() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        for (state, expected) in [
            (
                Status::Publish(PublishState::Pending),
                "タイムライン: 投稿待ち",
            ),
            (
                Status::Waiting {
                    why: NOT_REGISTERED.into(),
                },
                NOT_REGISTERED,
            ),
            (
                Status::Publish(PublishState::Published {
                    post_id: "po-001".into(),
                    seq: Seq(7),
                }),
                "タイムライン: 投稿済み #7",
            ),
            (
                Status::Publish(PublishState::Failed {
                    kind: None,
                    message: "offline".into(),
                }),
                "タイムライン: 投稿失敗（再試行）",
            ),
        ] {
            screen.timeline_state = Some(state);
            screen.rebuild(&mut text);
            let notice = screen
                .tree
                .get::<Label>(screen.status.notice)
                .unwrap()
                .text()
                .to_owned();
            let alerted = !screen.tree.is_hidden(screen.alert.band)
                && screen
                    .tree
                    .get::<Label>(screen.alert.body)
                    .is_some_and(|l| l.text() == expected);
            let text_visible = alerted
                || notice.split(" · ").any(|part| part == expected)
                || screen
                    .tree
                    .children(screen.status_trailing)
                    .iter()
                    .any(|&w| {
                        screen
                            .tree
                            .get::<Label>(w)
                            .is_some_and(|l| l.text() == expected)
                            || screen.tree.get::<Button>(w).is_some_and(|b| {
                                b.label() == expected
                                    && screen.actions.contains(&(w, Action::RetryTimeline))
                            })
                    });
            assert!(text_visible, "{expected}");
        }
    }
}

impl Screen for Competition {
    fn set_system_appearance(&mut self, appearance: noa_gpui_core::Appearance) {
        let before = self.tree.theme().appearance;
        crate::appearance::system(&mut self.tree, appearance);
        // The destructive buttons' colours are fixed for the theme they were
        // built in: made again for the new one.
        if self.tree.theme().appearance != before {
            self.restyle = true;
        }
    }
    fn tree(&self) -> &UiTree {
        &self.tree
    }

    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }

    fn prepare(&mut self, viewport: noa_gpui_scene::Size, text: &mut TextStore) -> bool {
        if std::mem::take(&mut self.restyle) {
            self.rebuild(text);
        }
        self.adapt_layout(viewport.width);
        let mut changed = self.tree.prepare(viewport, text).is_some();
        if header::fit(&mut self.tree, &self.header) {
            changed |= self.tree.prepare(viewport, text).is_some();
        }
        changed
    }

    fn before_frame(&mut self, text: &mut TextStore) {
        self.poll_live(text);
    }

    fn woken(&mut self, text: &mut TextStore) {
        self.poll_live(text);
    }

    fn handle(&mut self, message: UiMessage, text: &mut TextStore) {
        if let Some(answer) = message.downcast_ref::<AlertResponse>()
            && self
                .close_panes_alert
                .as_ref()
                .is_some_and(|(id, _)| *id == message.source)
        {
            return self.close_panes_answered(*answer);
        }
        if let (Some(SelectionChanged(index)), Some(tabs)) =
            (message.downcast_ref::<SelectionChanged>(), self.center_tabs)
            && message.source == tabs
        {
            if let Some((_, tab)) = CENTER_VIEWS.get(*index) {
                let action = match tab {
                    CenterTab::Compare => Action::ShowCompare,
                    CenterTab::Timeline => Action::ShowTimeline,
                    CenterTab::Map => Action::ShowMap,
                };
                self.handle_action(action, text);
            }
            return;
        }
        if message.source == self.navigation_switch
            && let Some(SelectionChanged(index)) = message.downcast_ref()
        {
            // Another pane: a confirmation of the one left goes with it.
            if *index != self.compact_pane && self.armed.take().is_some() {
                self.rebuild(text);
            }
            self.show_pane(*index);
            return;
        }
        if message.source == self.composer.recipients
            && message.downcast_ref::<SelectionChanged>().is_some()
        {
            if let Some(session) = &self.session {
                composer::sync_hint(&mut self.tree, &self.composer, session);
            }
            return;
        }
        if message.source == self.auto.menu
            && let Some(MenuChosen(index)) = message.downcast_ref()
        {
            let index = *index;
            return self.handle_action(Action::AutoAssign(index), text);
        }
        if message.source == self.auto.cancel && message.downcast_ref::<ButtonClicked>().is_some() {
            return self.handle_action(Action::CancelAutoAssign, text);
        }
        if message.source == self.start.judge
            && message.downcast_ref::<SelectionChanged>().is_some()
        {
            start::judge_kind_changed(&mut self.tree, &mut self.start, text);
            return self.render_auto(text);
        }
        if message.downcast_ref::<SelectionChanged>().is_some()
            && start::row_kind_changed(&mut self.tree, &mut self.start, message.source, text)
        {
            return self.render_auto(text);
        }
        // An edit of the start form: the block marks rows changed by hand,
        // and the pull-down follows whether there is a request to read.
        if self.session.is_none()
            && (message.downcast_ref::<TextChanged>().is_some()
                || message.downcast_ref::<SelectionChanged>().is_some())
        {
            self.render_auto(text);
            start::rebuild_note(
                &mut self.tree,
                &self.start,
                &self.link,
                &self.detection,
                text,
            );
        }
        let Some((_, action)) = self
            .actions
            .iter()
            .find(|(id, _)| *id == message.source)
            .cloned()
        else {
            return;
        };
        if let (Action::SetHold(_), Some(Toggled(hold))) = (&action, message.downcast_ref()) {
            self.tree
                .set_accessible_label(message.source, hold_label(*hold));
            self.handle_action(Action::SetHold(*hold), text);
            if !matches!(self.source, Source::Live(_)) {
                self.show_session_hold();
            }
        } else if message.downcast_ref::<ButtonClicked>().is_some() {
            self.handle_action(action, text);
        }
    }

    fn take_file_dialogs(&mut self) -> Vec<FileDialogRequest> {
        std::mem::take(&mut self.file_dialogs)
    }

    fn file_dialog_finished(&mut self, result: FileDialogResult, _text: &mut TextStore) {
        if let FileDialogResult::Saved(path) = result
            && let Some(session) = &self.session
        {
            let md = export::result_markdown(session);
            match std::fs::write(&path, md) {
                Ok(()) => self.toast(format!("保存しました: {}", path.display())),
                Err(e) => self.toast(format!("保存できませんでした: {e}")),
            }
        }
    }
}

/// The comparison viewer page to open. A live competition's is written
/// afresh into its artifact root. A read-only one's is the page already
/// there (a runner elsewhere may have written a newer one, and an archive
/// may not be writable); without one, and in the demo, a page is written
/// into a temporary directory, framing the artifacts from where they are.
fn viewer_page(
    session: &Session,
    root: Option<&Path>,
    read_only: bool,
) -> std::io::Result<PathBuf> {
    match root {
        Some(root) if !read_only => store::write_viewer(root, session),
        Some(root) if store::viewer_path(root).is_file() => Ok(store::viewer_path(root)),
        _ => {
            let dir = std::env::temp_dir().join(format!("noa-comp-viewer-{}", session.id));
            std::fs::create_dir_all(&dir)?;
            let path = store::viewer_path(&dir);
            let html = match root {
                Some(root) => competition::model::viewer::render_html_elsewhere(session, root),
                None => competition::model::viewer::render_html(session, &dir),
            };
            std::fs::write(&path, html)?;
            Ok(path)
        }
    }
}

/// Whether `action` leaves a confirmation on screen: its own buttons, an
/// irreversible action asking again (it replaces it), and what neither
/// changes the competition nor what the window shows of it.
fn keeps_confirmation(action: &Action) -> bool {
    matches!(
        action,
        Action::Disarm
            | Action::ConfirmWinner(_)
            | Action::ConfirmClose
            | Action::SelectWinner(_)
            | Action::Close
            | Action::ToggleProgressDetails
            | Action::ToggleScoreDetails
            | Action::ToggleJudgeDetails(_)
            | Action::ToggleEntryDetails(_)
            | Action::OpenViewer
            | Action::OpenArtifact { .. }
            | Action::CopyResult
            | Action::ExportReport
            | Action::FocusPane(_)
    )
}

type BuiltKey = (Option<(String, u64)>, Link, Option<Millis>);

fn system_now() -> Millis {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Millis)
}

pub(super) fn full() -> LayoutSize<noa_gpui_core::style::Dimension> {
    LayoutSize {
        width: percent(1.0),
        height: percent(1.0),
    }
}

pub(super) fn fill() -> Style {
    Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        ..Default::default()
    }
}

pub(super) fn gap(px: f32) -> LayoutSize<LengthPercentage> {
    LayoutSize {
        width: length(crate::appearance::space(px)),
        height: length(crate::appearance::space(px)),
    }
}

fn pane_column(bg: Role) -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_grow: 1.0,
        flex_shrink: 1.0,
        flex_basis: length(0.0),
        min_size: LayoutSize {
            width: length(0.0),
            height: length(0.0),
        },
        overflow: LayoutPoint {
            x: Overflow::Hidden,
            y: Overflow::Hidden,
        },
        ..Default::default()
    })
    .background(bg)
}

pub(super) fn heading(tree: &mut UiTree, parent: WidgetId, text: &str) -> WidgetId {
    let bar = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            flex_wrap: noa_gpui_core::style::FlexWrap::Wrap,
            align_items: AlignItems::CENTER,
            gap: gap(6.0),
            flex_shrink: 0.0,
            padding: LayoutRect {
                left: length(12.0),
                right: length(12.0),
                top: length(10.0),
                bottom: length(6.0),
            },
            ..Default::default()
        }),
    );
    tree.insert(Some(bar), Text::Heading.label(text));
    bar
}

pub(super) fn caption(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) {
    tree.insert(
        Some(parent),
        Label::new(text.into())
            .font_size(crate::appearance::font(12.0))
            .color(Role::Muted),
    );
}

pub(super) fn note(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) {
    tree.insert(
        Some(parent),
        Label::new(text.into())
            .font_size(crate::appearance::font(13.0))
            .color(Role::Muted)
            .wrap(true),
    );
}

/// A score as every pane writes it: `93 pt`, a panel's mean `93.7 pt`.
pub(super) fn score_text(score: impl std::fmt::Display) -> String {
    format!("{score} pt")
}

pub(super) fn tag(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>, tone: Tone) {
    tree.insert(Some(parent), Tag::new(text.into()).tone(tone));
}

pub(super) fn disclosure(label: &str, expanded: bool) -> Button {
    let label = format!("{} {label}", if expanded { "▾" } else { "▸" });
    button(label, Emphasis::Quiet).control_size(ControlSize::Small)
}

pub(super) fn state(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>, tone: Tone) {
    state_mark(tree, parent, Look::new(tone, text.into()));
}

pub(super) fn spacer(tree: &mut UiTree, parent: WidgetId) {
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_grow: 1.0,
            ..Default::default()
        }),
    );
}

pub(super) fn scroll_column(tree: &mut UiTree, parent: WidgetId, spacing: f32) -> WidgetId {
    let sv = tree.insert(
        Some(parent),
        ScrollView::new(Style {
            overflow: LayoutPoint {
                x: Overflow::Hidden,
                y: Overflow::Scroll,
            },
            ..fill()
        }),
    );
    tree.insert(
        Some(sv),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(spacing),
            padding: LayoutRect::length(crate::appearance::space(12.0)),
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        }),
    )
}

pub(super) fn keep_scroll(tree: &mut UiTree, list: WidgetId, session: &Session, key: &str) {
    if let Some(sv) = tree.parent(list) {
        tree.set_autosave_name(sv, format!("{}/{key}", session.id));
    }
}

pub(super) fn clear_children(tree: &mut UiTree, parent: WidgetId, text: &mut TextStore) {
    let children: Vec<WidgetId> = tree.children(parent).to_vec();
    for child in children {
        tree.remove(child, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use competition::model::types::{MAX_PANEL, Phase};
    use noa_gpui_core::Widget;

    #[test]
    fn tools_open_in_view_after_scrolling_the_judging_history() {
        let mut screen = Competition::demo_panel();
        let mut text = TextStore::new(Default::default());
        let size = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
        // The smallest window shows the judge board on its own.
        screen.show_pane(layout::RIGHT_PANE);
        screen.prepare(size, &mut text);
        let judge_scroll = |screen: &Competition| {
            screen
                .tree
                .children(screen.right_host)
                .iter()
                .copied()
                .find(|&id| screen.tree.get::<ScrollView>(id).is_some())
                .unwrap()
        };
        let scroll = judge_scroll(&screen);
        screen
            .tree
            .update::<ScrollView, _>(scroll, |view, cx| view.set_offset(cx, 700.0));
        screen.prepare(size, &mut text);
        assert!(screen.tree.get::<ScrollView>(scroll).unwrap().offset() > 0.0);
        screen
            .tree
            .set_focus(widget_for(&screen, &Action::ToggleTools));
        screen.dispatch(
            noa_gpui_core::Event::KeyDown {
                key: noa_gpui_core::Key::Space,
                modifiers: Default::default(),
            },
            &mut text,
        );
        screen.prepare(size, &mut text);
        let scroll = judge_scroll(&screen);
        assert!(screen.tree.get::<ScrollView>(scroll).unwrap().offset() > 0.0);
        let history = screen.tree.window_rect(scroll).unwrap();
        for action in [
            Action::OpenViewer,
            Action::ExportReport,
            Action::NewCompetition,
            Action::Close,
        ] {
            let rect = screen
                .tree
                .window_rect(widget_for(&screen, &action).unwrap())
                .unwrap();
            assert!(
                rect.y >= 0.0 && rect.bottom() <= history.y && rect.right() <= size.width,
                "{action:?}: {rect:?}, history: {history:?}"
            );
        }
        assert!(history.height >= 200.0, "{history:?}");
    }

    fn live_running() -> (Competition, crate::live::FakeLink, TextStore) {
        live_with(crate::demo::session())
    }

    /// The live screen driven by a runner that sent `session`.
    fn live_with(session: Session) -> (Competition, crate::live::FakeLink, TextStore) {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        link.snapshots
            .send(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(session)),
                artifact_root: None,
                generation: 0,
            })
            .unwrap();
        screen.poll_live(&mut text);
        (screen, link, text)
    }

    /// The window's root: the header, the board, the bars.
    fn window_root(screen: &Competition) -> WidgetId {
        let mut id = screen.board;
        while let Some(parent) = screen.tree.parent(id) {
            id = parent;
        }
        id
    }

    fn set_draft(screen: &mut Competition, draft: &str) {
        screen
            .tree
            .update::<noa_gpui_core::widgets::TextArea, _>(screen.composer.area, |a, cx| {
                a.set_text(cx, draft)
            });
    }

    #[test]
    fn return_sends_nothing_while_a_confirmation_shows() {
        let claude = PartId::new("claude");
        for (held, draft) in [
            (true, ""),
            (false, "配色を見直してください"),
            (true, "配色を見直してください"),
        ] {
            let mut session = crate::demo::session();
            session.hold = held;
            let (mut screen, link, mut text) = live_with(session);
            set_draft(&mut screen, draft);
            let root = window_root(&screen);
            let defaults = return_defaults(&screen.tree, root);
            assert_eq!(defaults.len(), 1, "{defaults:?}");
            for (ask, confirm) in [
                (
                    Action::SelectWinner(claude.clone()),
                    Action::ConfirmWinner(claude.clone()),
                ),
                (Action::Close, Action::ConfirmClose),
            ] {
                let at = format!("held {held}, draft {draft:?}, {ask:?}");
                open_tools(&mut screen, &mut text);
                let asker = widget_for(&screen, &ask).unwrap();
                click(&mut screen, asker, &mut text);
                let cancel = widget_for(&screen, &Action::Disarm).expect("the confirmation");
                let confirm = widget_for(&screen, &confirm).unwrap();
                assert_eq!(screen.tree.focused(), Some(cancel), "{at}");
                assert!(
                    return_defaults(&screen.tree, root).is_empty(),
                    "{at}: {:?}",
                    return_defaults(&screen.tree, root)
                );
                for focus in [
                    Some(cancel),
                    Some(confirm),
                    Some(screen.composer.area),
                    None,
                ] {
                    screen.tree.set_focus(focus);
                    key(&mut screen, noa_gpui_core::Key::Enter, &mut text);
                }
                assert_eq!(commands(&link), [], "{at}: Return sends nothing");
                assert_eq!(
                    composer::text(&screen.tree, &screen.composer),
                    draft,
                    "{at}"
                );
                assert!(widget_for(&screen, &Action::Disarm).is_some(), "{at}");

                // Escape cancels; Return is the window's again.
                screen.tree.set_focus(Some(cancel));
                key(&mut screen, noa_gpui_core::Key::Escape, &mut text);
                assert!(widget_for(&screen, &Action::Disarm).is_none(), "{at}");
                assert_eq!(screen.tree.focused(), widget_for(&screen, &ask), "{at}");
                assert_eq!(return_defaults(&screen.tree, root), defaults, "{at}");
            }

            // Space on the focused confirm button is what confirms.
            let choose = widget_for(&screen, &Action::SelectWinner(claude.clone())).unwrap();
            click(&mut screen, choose, &mut text);
            let confirm = widget_for(&screen, &Action::ConfirmWinner(claude.clone())).unwrap();
            screen.tree.set_focus(Some(confirm));
            key(&mut screen, noa_gpui_core::Key::Space, &mut text);
            assert!(
                matches!(commands(&link).as_slice(),
                    [Command::SelectWinner { winner }] if *winner == claude),
                "held {held}"
            );
            assert_eq!(
                screen.tree.focused(),
                widget_for(&screen, &Action::SelectWinner(claude.clone())),
                "focus returns to the button that asked"
            );
        }
    }

    #[test]
    fn confirming_the_end_puts_focus_back_on_the_button_that_asked() {
        let (mut screen, link, mut text) = live_running();
        open_tools(&mut screen, &mut text);
        let close = widget_for(&screen, &Action::Close).unwrap();
        click(&mut screen, close, &mut text);
        let confirm = widget_for(&screen, &Action::ConfirmClose).unwrap();
        screen.tree.set_focus(Some(confirm));
        key(&mut screen, noa_gpui_core::Key::Space, &mut text);
        assert_eq!(commands(&link), [Command::Close]);
        assert!(widget_for(&screen, &Action::Disarm).is_none());
        assert_eq!(screen.tree.focused(), widget_for(&screen, &Action::Close));
    }

    #[test]
    fn a_confirmation_goes_when_the_round_view_filter_pane_or_competition_changes() {
        let claude = PartId::new("claude");
        let first = crate::demo::session().rounds[0].no;
        let changes: [(&str, Box<dyn Fn(&mut Competition, &mut TextStore)>); 7] = [
            (
                "round",
                Box::new(move |s, t| s.handle_action(Action::SelectRound(first), t)),
            ),
            (
                "view",
                Box::new(|s, t| s.handle_action(Action::ShowTimeline, t)),
            ),
            (
                "filter",
                Box::new(|s, t| s.handle_action(Action::FilterPart(PartId::new("codex")), t)),
            ),
            (
                "tools",
                Box::new(|s, t| s.handle_action(Action::ToggleTools, t)),
            ),
            (
                "judge pane",
                Box::new(move |s, t| s.handle_action(Action::ShowJudgeDetails(first), t)),
            ),
            (
                "pane",
                Box::new(|s, t| {
                    let narrow = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
                    s.prepare(narrow, t);
                    s.tree.set_focus(Some(s.navigation_switch));
                    for pressed in [noa_gpui_core::Key::ArrowRight, noa_gpui_core::Key::Space] {
                        key(s, pressed, t);
                    }
                    s.prepare(narrow, t);
                    assert_eq!(s.compact_pane, layout::RIGHT_PANE);
                }),
            ),
            (
                "competition",
                Box::new(|s, t| {
                    let mut other = crate::demo::session();
                    other.id = SessionId::new("comp-other");
                    s.session = Some(Arc::new(other));
                    s.rebuild(t);
                }),
            ),
        ];
        for (what, change) in changes {
            let (mut screen, link, mut text) = live_running();
            open_tools(&mut screen, &mut text);
            let choose = widget_for(&screen, &Action::SelectWinner(claude.clone())).unwrap();
            click(&mut screen, choose, &mut text);
            assert!(widget_for(&screen, &Action::Disarm).is_some(), "{what}");
            change(&mut screen, &mut text);
            assert!(screen.armed.is_none(), "{what}");
            assert!(widget_for(&screen, &Action::Disarm).is_none(), "{what}");
            // Coming back does not bring it back.
            screen.handle_action(Action::ShowCompare, &mut text);
            screen.handle_action(Action::ClearPartFilter, &mut text);
            screen.show_pane(layout::CENTER_PANE);
            screen.prepare(VIEW, &mut text);
            assert!(widget_for(&screen, &Action::Disarm).is_none(), "{what}");
            assert_eq!(commands(&link), [], "{what}");
        }
    }

    #[test]
    fn the_destructive_colours_follow_the_system_appearance_and_keep_the_screen() {
        let (mut screen, _link, mut text) = live_running();
        let ink =
            |screen: &Competition, id: WidgetId| screen.tree.computed_style(id).unwrap().clone();
        open_tools(&mut screen, &mut text);
        set_draft(&mut screen, "配色を見直してください");
        let round = crate::demo::session().rounds[0].no;
        screen.handle_action(Action::SelectRound(round), &mut text);
        let claude = PartId::new("claude");
        let choose = widget_for(&screen, &Action::SelectWinner(claude.clone())).unwrap();
        click(&mut screen, choose, &mut text);
        let cancel = widget_for(&screen, &Action::Disarm).unwrap();
        assert_eq!(screen.tree.focused(), Some(cancel));
        assert_eq!(
            screen.tree.theme().appearance,
            noa_gpui_core::Appearance::Dark
        );
        let close = widget_for(&screen, &Action::Close).unwrap();
        let dark_rest = ink(&screen, close).color;

        screen.set_system_appearance(noa_gpui_core::Appearance::Light);
        screen.prepare(VIEW, &mut text);
        let theme = screen.tree.theme().clone();
        assert_eq!(theme.appearance, noa_gpui_core::Appearance::Light);
        let rest = Some(noa_gpui_core::Paint::Fixed(crate::chrome::look::tone_ink(
            &theme,
            Tone::Critical,
        )));
        let close = widget_for(&screen, &Action::Close).unwrap();
        assert_eq!(ink(&screen, close).color, rest);
        assert_ne!(dark_rest, rest);
        let winner = widget_for(&screen, &Action::SelectWinner(PartId::new("codex"))).unwrap();
        assert_eq!(ink(&screen, winner).color, rest);
        let confirm = widget_for(&screen, &Action::ConfirmWinner(claude)).unwrap();
        assert_eq!(
            ink(&screen, confirm).background_color,
            Some(noa_gpui_core::Paint::Fixed(theme.critical))
        );
        // The rebuild keeps what the person had: the draft, the round, the
        // confirmation and where focus was.
        assert_eq!(
            composer::text(&screen.tree, &screen.composer),
            "配色を見直してください"
        );
        assert_eq!(screen.selected_round, Some(round));
        assert_eq!(screen.tree.focused(), widget_for(&screen, &Action::Disarm));

        // A scrolled pane stays where it was.
        let narrow = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
        let mut panel = Competition::demo_panel();
        panel.show_pane(layout::RIGHT_PANE);
        panel.prepare(narrow, &mut text);
        let judge_scroll = |screen: &Competition| {
            screen
                .tree
                .children(screen.right_host)
                .iter()
                .copied()
                .find(|&id| screen.tree.get::<ScrollView>(id).is_some())
                .unwrap()
        };
        let scroll = judge_scroll(&panel);
        panel
            .tree
            .update::<ScrollView, _>(scroll, |view, cx| view.set_offset(cx, 300.0));
        panel.prepare(narrow, &mut text);
        panel.set_system_appearance(noa_gpui_core::Appearance::Light);
        panel.prepare(narrow, &mut text);
        panel.prepare(narrow, &mut text);
        let scroll = judge_scroll(&panel);
        assert!(panel.tree.get::<ScrollView>(scroll).unwrap().offset() > 0.0);
    }

    fn key(screen: &mut Competition, key: noa_gpui_core::Key, text: &mut TextStore) {
        screen.dispatch(
            noa_gpui_core::Event::KeyDown {
                key,
                modifiers: Default::default(),
            },
            text,
        );
    }

    #[test]
    fn choosing_a_winner_of_a_running_competition_asks_first_and_never_on_return() {
        let (mut screen, link, mut text) = live_running();
        let claude = PartId::new("claude");
        let choose = widget_for(&screen, &Action::SelectWinner(claude.clone())).unwrap();
        assert!(
            screen
                .tree
                .get::<Button>(choose)
                .unwrap()
                .key_equivalent()
                .is_none()
        );
        click(&mut screen, choose, &mut text);
        assert!(
            commands(&link).is_empty(),
            "nothing is chosen before the confirmation"
        );
        let confirm = widget_for(&screen, &Action::ConfirmWinner(claude.clone())).unwrap();
        let cancel = widget_for(&screen, &Action::Disarm).unwrap();
        assert_eq!(screen.tree.focused(), Some(cancel));
        assert!(
            screen
                .tree
                .get::<Button>(confirm)
                .unwrap()
                .key_equivalent()
                .is_none()
        );
        let shown = texts_under(&screen.tree, screen.center_host);
        assert!(
            shown
                .iter()
                .any(|t| t.contains("残り 4 ラウンドは実行しません")),
            "{shown:?}"
        );

        screen.tree.set_focus(Some(confirm));
        key(&mut screen, noa_gpui_core::Key::Enter, &mut text);
        assert!(
            !commands(&link)
                .iter()
                .any(|c| matches!(c, Command::SelectWinner { .. })),
            "Return never confirms"
        );

        key(&mut screen, noa_gpui_core::Key::Escape, &mut text);
        assert!(widget_for(&screen, &Action::ConfirmWinner(claude.clone())).is_none());
        assert_eq!(
            screen.tree.focused(),
            widget_for(&screen, &Action::SelectWinner(claude.clone())),
            "focus returns to the button that asked"
        );

        let choose = widget_for(&screen, &Action::SelectWinner(claude.clone())).unwrap();
        click(&mut screen, choose, &mut text);
        let confirm = widget_for(&screen, &Action::ConfirmWinner(claude.clone())).unwrap();
        click(&mut screen, confirm, &mut text);
        assert!(matches!(commands(&link).as_slice(),
            [Command::SelectWinner { winner }] if *winner == claude));
        assert!(widget_for(&screen, &Action::Disarm).is_none());
    }

    #[test]
    fn ending_without_a_winner_asks_first() {
        let (mut screen, link, mut text) = live_running();
        open_tools(&mut screen, &mut text);
        let close = widget_for(&screen, &Action::Close).unwrap();
        click(&mut screen, close, &mut text);
        assert!(commands(&link).is_empty());
        let confirm = widget_for(&screen, &Action::ConfirmClose).unwrap();
        click(&mut screen, confirm, &mut text);
        assert!(matches!(commands(&link).as_slice(), [Command::Close]));
    }

    /// Every shown widget under `root` that reaches past `size`.
    fn outside(tree: &UiTree, root: WidgetId, size: Size) -> Vec<String> {
        let mut found = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if tree.is_hidden(id) {
                continue;
            }
            if let Some(rect) = tree.window_rect(id)
                && rect.width > 0.0
                && (rect.x < -0.5 || rect.right() > size.width + 0.5)
            {
                found.push(format!("{id:?} {rect:?}"));
            }
            stack.extend(tree.children(id).iter().copied());
        }
        found
    }

    #[test]
    fn the_smallest_window_shows_one_pane_at_a_time_and_keeps_the_draft() {
        let (mut screen, _link, mut text) = live_running();
        let wide = Size::new(1280.0, 800.0);
        let narrow = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
        screen.prepare(wide, &mut text);
        assert!(screen.tree.is_hidden(screen.navigation));
        assert!(screen.pane_roots.iter().all(|&r| !screen.tree.is_hidden(r)));

        screen
            .tree
            .update::<noa_gpui_core::widgets::TextArea, _>(screen.composer.area, |a, cx| {
                a.set_text(cx, "配色を見直してください")
            });
        screen.tree.set_focus(Some(screen.composer.area));
        screen.prepare(narrow, &mut text);
        assert!(!screen.tree.is_hidden(screen.navigation));
        let shown: Vec<bool> = screen
            .pane_roots
            .iter()
            .map(|&r| !screen.tree.is_hidden(r))
            .collect();
        assert_eq!(shown, [false, true, false], "the comparison first");
        assert_eq!(screen.tree.focused(), Some(screen.composer.area));
        assert!(outside(&screen.tree, screen.board, narrow).is_empty());

        // The leaderboard's filter shows the comparison it narrows.
        screen.show_pane(layout::LEFT_PANE);
        screen.prepare(narrow, &mut text);
        assert!(!screen.tree.is_hidden(screen.left_host));
        assert!(outside(&screen.tree, screen.board, narrow).is_empty());
        let filter = widget_for(&screen, &Action::FilterPart(PartId::new("codex"))).unwrap();
        click_at(&mut screen, filter, narrow, &mut text);
        screen.prepare(narrow, &mut text);
        assert!(screen.tree.is_hidden(screen.left_host));
        assert!(!screen.tree.is_hidden(screen.center_host));
        assert_eq!(screen.filter_part, Some(PartId::new("codex")));
        assert_eq!(
            screen.tree.focused(),
            Some(screen.navigation_switch),
            "focus leaves the hidden pane for the view bar"
        );

        screen.show_pane(layout::RIGHT_PANE);
        screen.prepare(narrow, &mut text);
        assert!(outside(&screen.tree, screen.board, narrow).is_empty());

        screen.prepare(wide, &mut text);
        assert!(screen.tree.is_hidden(screen.navigation));
        assert!(screen.pane_roots.iter().all(|&r| !screen.tree.is_hidden(r)));
        assert_eq!(
            composer::text(&screen.tree, &screen.composer),
            "配色を見直してください"
        );
        assert_eq!(screen.filter_part, Some(PartId::new("codex")));
    }

    #[test]
    fn the_start_view_stacks_its_cards_and_keeps_the_start_button_in_view() {
        let mut screen = Competition::demo_start();
        let mut text = TextStore::new(Default::default());
        for size in [Size::new(1280.0, 800.0), Size::new(720.0, 640.0)] {
            screen.prepare(size, &mut text);
            assert!(
                outside(&screen.tree, screen.start.root, size).is_empty(),
                "{size:?}"
            );
            let button = screen.tree.window_rect(screen.start.start_button).unwrap();
            assert!(
                button.bottom() <= size.height && button.right() <= size.width,
                "{size:?}"
            );
        }
    }

    #[test]
    fn closing_a_competition_disables_the_composer_and_return() {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        let mut session = crate::demo::session();
        session.hold = false;
        session.closed = false;
        let send = |session: &Session| {
            link.snapshots
                .send(Snapshot {
                    link: Link::Live,
                    session: Some(Arc::new(session.clone())),
                    artifact_root: None,
                    generation: 0,
                })
                .unwrap();
        };
        send(&session);
        screen.poll_live(&mut text);
        screen.tree.update::<noa_gpui_core::widgets::TextArea, _>(
            screen.composer.area,
            |area, cx| {
                area.set_text(cx, "公開前に比較してください");
            },
        );
        session.closed = true;
        session.rev += 1;
        send(&session);
        screen.poll_live(&mut text);
        screen.prepare(
            Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32),
            &mut text,
        );
        assert!(screen.tree.is_hidden(screen.composer.root));
        assert!(!screen.tree.is_enabled(screen.composer.send));
        assert!(widget_for(&screen, &Action::Send).is_none());
        screen.tree.set_focus(None);
        screen.dispatch(
            noa_gpui_core::Event::KeyDown {
                key: noa_gpui_core::Key::Enter,
                modifiers: Default::default(),
            },
            &mut text,
        );
        screen.handle_action(Action::Send, &mut text);
        assert!(
            commands(&link).is_empty(),
            "no intervention is sent after closing"
        );

        session.closed = false;
        session.rev += 1;
        send(&session);
        screen.poll_live(&mut text);
        assert!(!screen.tree.is_hidden(screen.composer.root));
        assert!(screen.tree.is_enabled(screen.composer.send));
        screen.dispatch(
            noa_gpui_core::Event::KeyDown {
                key: noa_gpui_core::Key::Enter,
                modifiers: Default::default(),
            },
            &mut text,
        );
        assert!(matches!(commands(&link).as_slice(),
            [Command::Intervene { body, .. }] if body == "公開前に比較してください"));
    }

    #[test]
    fn compact_views_keep_decisions_and_alerts_visible() {
        let screen = Competition::demo_panel();
        let progress = texts_under(&screen.tree, screen.progress_host);
        assert!(progress.iter().any(|t| t == "最終講評待ち"));
        assert!(
            progress
                .iter()
                .any(|t| t == "採点は完了。リード審判 · claude の最終講評を待っています")
        );
        assert!(!progress.iter().any(|t| t == "審判 2 · codex"));
        let scores = texts_under(&screen.tree, screen.left_host);
        assert!(scores.iter().any(|t| t == "93.7 pt"));
        assert!(scores.iter().any(|t| t == "審判間の差 20"));
        assert!(!scores.iter().any(|t| t.starts_with("R1:")));
        let judge = texts_under(&screen.tree, screen.right_host);
        assert!(judge.iter().any(|t| t == "codex · 審判間の差 20"));
        assert!(
            judge
                .iter()
                .any(|t| t == "採点は完了。リード審判 · claude の最終講評を待っています")
        );
        assert!(!judge.iter().any(|t| t == "審判別スコア"));

        let mut session = crate::demo::panel_session();
        let round = session.rounds.last_mut().unwrap();
        round.outcome = None;
        round.verdict_brief = None;
        round
            .scorecards
            .retain(|judge, _| judge.as_str() == JUDGE_ID);
        round.co_judge_briefs[0].receipt.replied = None;
        round.co_judge_briefs[0].receipt.failed = Some("返答がありません".into());
        round.co_judge_briefs[1].receipt.replied = None;
        round.co_judge_briefs[1].receipt.rejected = Some("根拠が必要です".into());
        let screen = Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        let progress = texts_under(&screen.tree, screen.progress_host);
        assert!(progress.iter().any(|t| t == "採点中 1/3"));
        assert!(
            progress
                .iter()
                .any(|t| t == "✗ 審判 2 · codex: 返答がありません")
        );
        assert!(
            progress
                .iter()
                .any(|t| t == "↻ 審判 3 · agy: 修正依頼中 — 根拠が必要です")
        );
        assert!(actions(&screen).contains(&Action::Retry));
        assert!(!actions(&screen).contains(&Action::Close));
    }

    #[test]
    fn the_center_views_switch_from_the_keyboard_and_keep_focus_across_updates() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        screen.prepare(VIEW, &mut text);
        screen.tree.set_focus(screen.center_tabs);
        for key in [noa_gpui_core::Key::ArrowRight, noa_gpui_core::Key::Space] {
            screen.dispatch(
                noa_gpui_core::Event::KeyDown {
                    key,
                    modifiers: Default::default(),
                },
                &mut text,
            );
        }
        assert_eq!(screen.tab, CenterTab::Timeline);
        assert!(screen.center_tabs.is_some());
        assert_eq!(screen.tree.focused(), screen.center_tabs);
        screen.rebuild(&mut text);
        assert_eq!(screen.tree.focused(), screen.center_tabs);
        let tabs = screen.center_tabs.unwrap();
        let selected = screen
            .tree
            .get::<SegmentedControl>(tabs)
            .unwrap()
            .selected()
            .to_vec();
        assert_eq!(selected, [false, true, false]);
    }

    #[test]
    fn a_round_picked_in_the_history_list_shows_that_round() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        let row = widget_for(&screen, &Action::SelectRound(3)).expect("R3 in the history");
        click(&mut screen, row, &mut text);
        assert_eq!(screen.selected_round, Some(3));
        let center = texts_under(&screen.tree, screen.center_host);
        assert!(center.iter().any(|t| t == "ラウンド 3"), "{center:?}");
        let row = widget_for(&screen, &Action::SelectRound(3)).unwrap();
        assert!(
            screen
                .tree
                .get::<noa_gpui_core::widgets::Pressable>(row)
                .unwrap()
                .is_selected()
        );
    }

    #[test]
    fn disclosures_preserve_draft_selection_and_keyboard_focus() {
        let mut screen = Competition::demo_panel();
        let mut text = TextStore::new(Default::default());
        screen.tree.update::<noa_gpui_core::widgets::TextArea, _>(
            screen.composer.area,
            |area, cx| {
                area.set_text(cx, "採用前に可読性を確認してください");
            },
        );
        screen.handle_action(Action::FilterPart(PartId::new("claude")), &mut text);
        screen.handle_action(Action::SelectRound(6), &mut text);
        for action in [
            Action::ToggleProgressDetails,
            Action::ToggleScoreDetails,
            Action::ToggleTools,
            Action::ToggleJudgeDetails(6),
            Action::ToggleEntryDetails(PartId::new("claude")),
        ] {
            let button = widget_for(&screen, &action).expect("disclosure button");
            screen.tree.set_focus(Some(button));
            screen.handle_action(action.clone(), &mut text);
            assert_eq!(screen.tree.focused(), widget_for(&screen, &action));
        }
        assert!(screen.progress_expanded && screen.scores_expanded && screen.tools_expanded);
        assert!(
            texts_under(&screen.tree, screen.progress_host)
                .iter()
                .any(|t| t == "リード審判 · claude の講評")
        );
        assert!(
            texts_under(&screen.tree, screen.right_host)
                .iter()
                .any(|t| t == "審判別スコア")
        );
        assert!(
            texts_under(&screen.tree, screen.center_host)
                .iter()
                .any(|t| t == "提出レポート")
        );
        assert!(actions(&screen).contains(&Action::ExportReport));
        assert!(actions(&screen).contains(&Action::Close));
        assert_eq!(
            screen.filter_part.as_ref().map(PartId::as_str),
            Some("claude")
        );
        assert_eq!(screen.selected_round, Some(6));
        assert_eq!(
            composer::text(&screen.tree, &screen.composer),
            "採用前に可読性を確認してください"
        );

        let mut next = screen.session.as_deref().unwrap().clone();
        next.rev += 1;
        screen.session = Some(Arc::new(next));
        screen.rebuild_if_changed(&mut text);
        assert!(screen.progress_expanded && screen.scores_expanded && screen.tools_expanded);
        assert!(screen.judge_details.contains(&6));
        assert!(screen.entry_details.contains(&PartId::new("claude")));

        screen.handle_action(Action::ToggleTools, &mut text);
        assert!(!actions(&screen).contains(&Action::ExportReport));
        assert!(!actions(&screen).contains(&Action::Close));
        screen.handle_action(Action::NewCompetition, &mut text);
        assert!(!screen.progress_expanded && !screen.scores_expanded && !screen.tools_expanded);
        assert!(screen.judge_details.is_empty() && screen.entry_details.is_empty());
    }

    #[test]
    fn compact_progress_leaves_room_for_content_at_the_minimum_size() {
        let mut screen = Competition::demo_panel();
        let mut text = TextStore::new(Default::default());
        let size = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
        screen.prepare(size, &mut text);
        let progress = screen.tree.window_rect(screen.progress_host).unwrap();
        let center = screen.tree.window_rect(screen.center_host).unwrap();
        assert!(progress.height < 120.0, "{progress:?}");
        assert!(center.height > 300.0, "{center:?}");
        for action in [Action::ToggleProgressDetails, Action::ToggleTools] {
            let button = widget_for(&screen, &action).unwrap();
            let rect = screen.tree.window_rect(button).unwrap();
            assert!(
                rect.x >= 0.0 && rect.right() <= size.width && rect.bottom() <= size.height,
                "{action:?}: {rect:?}"
            );
        }
    }

    #[test]
    fn demo_screen_prepares_without_panic() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        screen.prepare(Size::new(1440.0, 900.0), &mut text);
    }

    #[test]
    fn winner_buttons_stay_on_screen_above_long_reports() {
        let mut session = crate::demo::session();
        for round in &mut session.rounds {
            for sub in round.submissions.values_mut() {
                sub.body = "- a long line of a submission report\n".repeat(80);
            }
        }
        let mut screen =
            Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        let mut text = TextStore::new(Default::default());
        screen.prepare(Size::new(1440.0, 900.0), &mut text);

        let buttons: Vec<_> = screen
            .actions
            .iter()
            .filter(|(_, action)| matches!(action, Action::SelectWinner(_)))
            .map(|(id, _)| screen.tree.window_rect(*id).unwrap())
            .collect();
        assert_eq!(buttons.len(), 3);
        for rect in buttons {
            assert!(rect.bottom() < 900.0, "{rect:?}");
        }
    }

    #[test]
    fn minute_tick_updates_progress_and_preserves_actions() {
        let mut session = crate::demo::session();
        session.closed = false;
        let last = session.rounds.len() - 1;
        session.rounds[last].phase = Phase::Competing;
        session.rounds[last].briefs[0].receipt.sent = Some(system_now().saturating_sub(120_000));
        session.rounds[last].briefs[0].receipt.replied = None;
        session.rounds[last].briefs[0].receipt.failed = None;

        let mut screen =
            Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        let mut text = TextStore::new(Default::default());
        screen.prepare(Size::new(1440.0, 900.0), &mut text);
        let actions_before: Vec<Action> = screen.actions.iter().map(|(_, a)| a.clone()).collect();
        let progress_before = screen.tree.children(screen.progress_host).to_vec();
        let left_before = screen.tree.children(screen.left_host).to_vec();
        let center_before = screen.tree.children(screen.center_host).to_vec();
        let right_before = screen.tree.children(screen.right_host).to_vec();

        if let Some((_, _, minute)) = &mut screen.built {
            *minute = minute.map(|m| m.saturating_sub(1));
        }
        screen.poll_live(&mut text);
        screen.prepare(Size::new(1440.0, 900.0), &mut text);

        let actions_after: Vec<Action> = screen.actions.iter().map(|(_, a)| a.clone()).collect();
        assert_eq!(actions_after, actions_before);
        assert_ne!(
            screen.tree.children(screen.progress_host),
            progress_before.as_slice(),
            "progress strip must refresh on minute tick"
        );
        assert_eq!(
            screen.tree.children(screen.left_host),
            left_before.as_slice()
        );
        assert_eq!(
            screen.tree.children(screen.center_host),
            center_before.as_slice()
        );
        assert_eq!(
            screen.tree.children(screen.right_host),
            right_before.as_slice()
        );
        let toggle = widget_for(&screen, &Action::ToggleProgressDetails).unwrap();
        click(&mut screen, toggle, &mut text);
        assert!(
            screen.progress_expanded,
            "the minute tick keeps a working detail control"
        );
    }

    use competition::engine::{Config, Engine, Input, Setup};
    use competition::model::types::{AgentChoice, AgentSetup, JUDGE_ID, SessionId};
    use competition::store::Store;

    fn temp_root(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "noa-competition-ui-{}-{name}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A finished one-round competition of claude on opus against claude
    /// on sonnet (`claude-2`), judged by codex, logged under `root`.
    fn stored_competition(root: &Path) -> PathBuf {
        stored_competition_of(root, 3)
    }

    /// [`stored_competition`] with a round limit of `max_rounds`: with 1,
    /// it ended at its limit (and can be extended); with more, the judge
    /// closed it early.
    fn stored_competition_of(root: &Path, max_rounds: RoundNo) -> PathBuf {
        let on = |model: &str| AgentChoice {
            kind: AgentKind::Claude,
            setup: AgentSetup {
                model: Some(model.into()),
                effort: None,
            },
        };
        let panel = [on("opus"), on("sonnet")];
        let id = SessionId::new("comp-1700000000000");
        let dir = store::session_dir(root, &id);
        let setup = Setup {
            request: "音楽プレイヤーのミニマルな UI を作る",
            max_rounds: Some(max_rounds),
            reveal_interval: 5,
            workdir: None,
            judges: &[AgentKind::Codex.into()],
            panel: &panel,
        };
        let (mut engine, out) =
            Engine::create_in(id, setup, &dir, Config::default(), 1_700_000_000_000).unwrap();
        let mut store = Store::create(&dir, &out.batches[0]).unwrap();
        let mut feed = |engine: &mut Engine, input| {
            let out = engine.handle(input).unwrap();
            store.append_all(&out.batches).unwrap();
        };
        let at = 1_700_000_000_000;
        feed(&mut engine, Input::Start { now: at });
        for part in ["claude", "claude-2"] {
            let part = PartId::new(part);
            feed(
                &mut engine,
                Input::Sent {
                    round: 1,
                    part: part.clone(),
                    at,
                },
            );
            feed(
                &mut engine,
                Input::ReplyFileWritten {
                    round: 1,
                    content: format!("# Summary: {part} の案\n\n{part} が作りました。"),
                    part,
                    artifacts: vec![],
                    at: at + 60_000,
                },
            );
        }
        let judge = PartId::new(JUDGE_ID);
        feed(
            &mut engine,
            Input::Sent {
                round: 1,
                part: judge.clone(),
                at: at + 61_000,
            },
        );
        let json = r#"{
  "overview": "sonnet の案が操作性で上回りました。",
  "evaluations": {
    "claude": { "score": 78, "strengths": "余白", "feedback": "CTA を強めてください" },
    "claude-2": { "score": 84, "strengths": "操作性", "feedback": "配色を詰めてください" }
  },
  "ranking": ["claude-2", "claude"],
  "winner": "claude-2",
  "final_verdict": "claude-2 が操作性と完成度で勝ちました。",
  "close": true
}"#;
        feed(
            &mut engine,
            Input::ReplyFileWritten {
                round: 1,
                part: judge,
                content: json.into(),
                artifacts: vec![],
                at: at + 120_000,
            },
        );
        assert!(engine.session().closed, "{:?}", engine.session().rounds);
        dir
    }

    fn actions(screen: &Competition) -> Vec<Action> {
        screen.actions.iter().map(|(_, a)| a.clone()).collect()
    }

    /// Where a fixture goes: a fresh temporary directory, or, when `keep`
    /// names a directory, a new directory of its own inside it. Nothing
    /// already in `keep` is touched.
    fn fixture_root(keep: Option<&Path>) -> PathBuf {
        let Some(keep) = keep else {
            return temp_root("stored");
        };
        std::fs::create_dir_all(keep).unwrap();
        for n in 0.. {
            let root = keep.join(format!("competition-fixture-{n}"));
            if std::fs::create_dir(&root).is_ok() {
                return root;
            }
        }
        unreachable!()
    }

    #[test]
    fn a_kept_fixture_leaves_what_was_there_alone() {
        let keep = temp_root("keep");
        std::fs::create_dir_all(keep.join("comp-1")).unwrap();
        std::fs::write(keep.join("comp-1/events.jsonl"), "mine").unwrap();
        let root = fixture_root(Some(&keep));
        stored_competition(&root);
        assert_eq!(
            std::fs::read_to_string(keep.join("comp-1/events.jsonl")).unwrap(),
            "mine"
        );
        assert!(root.starts_with(&keep) && root != keep);
        std::fs::remove_dir_all(&keep).unwrap();
    }

    /// The fixture stays on disk (in a directory of its own) when
    /// `COMPETITION_FIXTURE_OUT` names a directory, for
    /// `--session=DIR --snapshot=…`.
    #[test]
    fn a_stored_competition_opens_read_only() {
        let keep = std::env::var_os("COMPETITION_FIXTURE_OUT").map(PathBuf::from);
        let root = fixture_root(keep.as_deref());
        let dir = stored_competition(&root);
        let mut screen = Competition::stored(&dir).unwrap();
        let mut text = TextStore::new(Default::default());
        screen.prepare(Size::new(1440.0, 900.0), &mut text);

        let session = screen.session.clone().unwrap();
        assert_eq!(session.winner, Some(PartId::new("claude-2")));
        assert!(screen.read_only);
        assert_eq!(screen.artifact_root.as_deref(), Some(dir.as_path()));
        assert!(screen.tree.is_hidden(screen.start.root));
        assert!(screen.tree.is_hidden(screen.composer.root));
        open_tools(&mut screen, &mut text);
        let acts = actions(&screen);
        assert!(acts.contains(&Action::NewCompetition));
        assert!(acts.contains(&Action::Rematch));
        for a in &acts {
            assert!(
                !matches!(
                    a,
                    Action::SelectWinner(_)
                        | Action::Adopt { .. }
                        | Action::FocusPane(_)
                        | Action::Send
                        | Action::Retry
                        | Action::Close
                        | Action::ClosePanes
                ),
                "{a:?} on a read-only competition"
            );
        }
        if keep.is_none() {
            std::fs::remove_dir_all(&root).unwrap();
        } else {
            println!("fixture: {}", dir.display());
        }
    }

    #[test]
    fn a_rematch_fills_the_form_with_every_panel_row() {
        let root = temp_root("rematch");
        let dir = stored_competition(&root);
        let mut screen = Competition::stored(&dir).unwrap();
        let mut text = TextStore::new(Default::default());
        screen.handle_action(Action::Rematch, &mut text);

        assert!(screen.session.is_none() && !screen.read_only);
        assert!(!screen.tree.is_hidden(screen.start.root));
        let form = start::read(&screen.tree, &screen.start);
        let stored = store::read_session(&dir).unwrap();
        assert_eq!(form, start::Form::of_session(&stored));
        let models: Vec<_> = form
            .panel
            .iter()
            .map(|c| (c.kind, c.setup.model.as_deref()))
            .collect();
        assert_eq!(
            models,
            [
                (AgentKind::Claude, Some("opus")),
                (AgentKind::Claude, Some("sonnet"))
            ]
        );
        assert_eq!(form.judge.kind, AgentKind::Codex);
        assert_eq!(form.max_rounds, 3);
        let contestants =
            competition::engine::participants(std::slice::from_ref(&form.judge), &form.panel)
                .contestants;
        let ids: Vec<&str> = contestants.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["claude", "claude-2"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn new_competition_returns_to_a_clean_start_view() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        assert!(screen.tree.is_hidden(screen.start.root));
        screen.handle_action(Action::NewCompetition, &mut text);
        assert!(screen.session.is_none());
        assert!(!screen.tree.is_hidden(screen.start.root));
        assert!(screen.tree.is_hidden(screen.board));
        assert_eq!(
            start::read(&screen.tree, &screen.start),
            start::Form::default()
        );
        let acts = actions(&screen);
        assert!(acts.contains(&Action::Start));
        // The demo's past competitions are listed with what each allows.
        assert!(acts.iter().any(|a| matches!(a, Action::ResumePast(_))));
        assert!(acts.iter().any(|a| matches!(a, Action::OpenPast(_))));
        assert!(acts.iter().any(|a| matches!(a, Action::RematchPast(_))));
    }

    #[test]
    fn opening_a_past_competition_shows_it_read_only() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        screen.handle_action(Action::NewCompetition, &mut text);
        screen.handle_action(Action::OpenPast(PathBuf::from("/demo/comp-2")), &mut text);
        assert!(screen.read_only);
        assert!(!screen.tree.is_hidden(screen.board));
        // The row's own competition: finished, won by claude.
        let session = screen.session.clone().unwrap();
        let listed = crate::demo::past();
        let row = listed[2].summary.as_ref().unwrap();
        assert_eq!(session.id, row.id);
        assert!(session.closed && row.closed);
        assert_eq!(session.winner, row.winner);
        assert_eq!(session.winner, Some(PartId::new("claude")));

        // A rematch of the interrupted one takes its own panel.
        screen.handle_action(Action::NewCompetition, &mut text);
        screen.handle_action(
            Action::RematchPast(PathBuf::from("/demo/comp-4")),
            &mut text,
        );
        let form = start::read(&screen.tree, &screen.start);
        assert!(
            form.request.starts_with("音楽プレイヤー"),
            "{}",
            form.request
        );
        assert_eq!(form.panel[0].setup.model.as_deref(), Some("opus"));
    }

    #[test]
    fn panel_rows_are_added_and_removed_within_the_limits() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        screen.handle_action(Action::NewCompetition, &mut text);
        let rows = |s: &Competition| start::read(&s.tree, &s.start).panel.len();
        assert_eq!(rows(&screen), 3);
        for _ in 0..5 {
            screen.handle_action(Action::AddPanelRow, &mut text);
        }
        assert_eq!(rows(&screen), MAX_PANEL);
        assert!(!screen.tree.is_enabled(screen.start.add_row));
        let panel = start::read(&screen.tree, &screen.start).panel;
        // A new row takes the last row's kind.
        assert!(panel[3..].iter().all(|c| c.kind == AgentKind::Agy));
        let contestants = competition::engine::participants(&panel[..1], &panel).contestants;
        assert_eq!(contestants[5].id.as_str(), "agy-4");
        // The remove buttons are wired to their rows.
        assert_eq!(
            actions(&screen)
                .iter()
                .filter(|a| matches!(a, Action::RemovePanelRow(_)))
                .count(),
            MAX_PANEL
        );

        screen.handle_action(Action::RemovePanelRow(0), &mut text);
        let panel = start::read(&screen.tree, &screen.start).panel;
        assert_eq!(panel.len(), MAX_PANEL - 1);
        assert_eq!(panel[0].kind, AgentKind::Codex);
        assert!(screen.tree.is_enabled(screen.start.add_row));
        for _ in 0..10 {
            screen.handle_action(Action::RemovePanelRow(0), &mut text);
        }
        assert_eq!(rows(&screen), 2);
        assert!(
            screen
                .start
                .panel
                .iter()
                .all(|row| !screen.tree.is_enabled(row.remove))
        );
    }

    const VIEW: Size = Size::new(1440.0, 1700.0);

    /// Clicks `button` as a pointer would, and hands the messages that
    /// raises to the screen.
    fn click(screen: &mut Competition, button: WidgetId, text: &mut TextStore) {
        click_at(screen, button, VIEW, text);
    }

    fn click_at(screen: &mut Competition, button: WidgetId, size: Size, text: &mut TextStore) {
        screen.prepare(size, text);
        let rect = screen.tree.window_rect(button).unwrap();
        let pos = noa_gpui_scene::Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        for event in [
            noa_gpui_core::Event::PointerMove { pos },
            noa_gpui_core::Event::PointerDown {
                pos,
                button: noa_gpui_core::PointerButton::Primary,
            },
            noa_gpui_core::Event::PointerUp {
                pos,
                button: noa_gpui_core::PointerButton::Primary,
            },
        ] {
            screen.dispatch(event, text);
        }
    }

    #[test]
    fn a_row_kind_change_offers_that_kinds_models() {
        use noa_gpui_core::widgets::ComboBox;
        let mut screen = Competition::demo_start();
        let mut text = TextStore::new(Default::default());
        screen.prepare(VIEW, &mut text);
        // The second row (claude) goes to codex by keyboard.
        let row = screen.start.panel[1].kind;
        screen.tree.set_focus(Some(row));
        screen.dispatch(
            noa_gpui_core::Event::KeyDown {
                key: noa_gpui_core::Key::ArrowDown,
                modifiers: Default::default(),
            },
            &mut text,
        );
        let models = |screen: &Competition, index: usize| {
            let model = screen.start.panel[index].setup.model;
            screen.tree.get::<ComboBox>(model).unwrap().items().to_vec()
        };
        let codex: Vec<String> = AgentKind::Codex
            .models()
            .iter()
            .map(|m| m.to_string())
            .collect();
        let claude: Vec<String> = AgentKind::Claude
            .models()
            .iter()
            .map(|m| m.to_string())
            .collect();
        assert_eq!(models(&screen, 1), codex);
        assert_eq!(models(&screen, 0), claude);
        let panel = start::read(&screen.tree, &screen.start).panel;
        assert_eq!(panel[1], AgentChoice::from(AgentKind::Codex));
        assert_eq!(panel[0].setup.model.as_deref(), Some("opus"));
    }

    #[test]
    fn the_remove_button_of_a_middle_row_removes_that_row() {
        let mut screen = Competition::demo_start();
        let mut text = TextStore::new(Default::default());
        // opus, sonnet, gpt-6.2-sol: the middle row goes.
        let remove = screen.start.panel[1].remove;
        click(&mut screen, remove, &mut text);
        let models: Vec<_> = start::read(&screen.tree, &screen.start)
            .panel
            .into_iter()
            .map(|c| c.setup.model)
            .collect();
        assert_eq!(
            models,
            [Some("opus".to_owned()), Some("gpt-6.2-sol".to_owned())]
        );
    }

    #[test]
    fn a_draft_does_not_follow_into_the_next_competition() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        let area = screen.composer.area;
        screen
            .tree
            .update::<noa_gpui_core::widgets::TextArea, _>(area, |a, cx| {
                a.set_text(cx, "codex だけに: 配色を変えて")
            });
        screen.handle_action(Action::Rematch, &mut text);
        screen.session = Some(Arc::new(crate::demo::session()));
        screen.rebuild(&mut text);
        assert_eq!(composer::text(&screen.tree, &screen.composer), "");
    }

    #[test]
    fn six_entries_compare_within_the_center_pane() {
        let mut session = crate::demo::session();
        let last = session.rounds.len() - 1;
        let round = &mut session.rounds[last];
        round.outcome = None;
        round.phase = Phase::Judging;
        let template = round.submissions[&PartId::new("claude")].clone();
        let base = session.contestants[0].clone();
        for n in 2..=4 {
            let id = PartId::new(format!("claude-{n}"));
            session
                .contestants
                .push(competition::model::types::Participant {
                    id: id.clone(),
                    ..base.clone()
                });
            let mut sub = template.clone();
            sub.part = id.clone();
            session.rounds[last].submissions.insert(id, sub);
        }
        assert_eq!(session.contestants.len(), MAX_PANEL);
        let mut screen =
            Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        let mut text = TextStore::new(Default::default());
        screen.prepare(Size::new(1440.0, 900.0), &mut text);
        let center = screen.tree.window_rect(screen.center_host).unwrap();
        let winners: Vec<_> = screen
            .actions
            .iter()
            .filter(|(_, a)| matches!(a, Action::SelectWinner(_)))
            .map(|(id, _)| screen.tree.window_rect(*id).unwrap())
            .collect();
        assert_eq!(winners.len(), MAX_PANEL);
        for rect in winners {
            assert!(rect.right() <= center.right(), "{rect:?} past {center:?}");
        }

        // The confirmation fits its entry in the smallest window too.
        let narrow = Size::new(MIN_WINDOW.0 as f32, MIN_WINDOW.1 as f32);
        let claude = PartId::new("claude-3");
        screen.handle_action(Action::SelectWinner(claude.clone()), &mut text);
        screen.prepare(narrow, &mut text);
        let center = screen.tree.window_rect(screen.center_host).unwrap();
        for action in [Action::ConfirmWinner(claude), Action::Disarm] {
            let rect = screen
                .tree
                .window_rect(widget_for(&screen, &action).unwrap())
                .unwrap();
            assert!(
                rect.right() <= center.right(),
                "{action:?} {rect:?} past {center:?}"
            );
        }
    }

    /// A report that every kind is installed, already delivered.
    fn installed_all() -> Receiver<Installed> {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Installed::Found(AgentKind::ALL.to_vec())).unwrap();
        rx
    }

    /// A screen on the live channel whose list reads `root`.
    fn live_on(root: &Path) -> (Competition, crate::live::FakeLink, TextStore) {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        screen.past_root = Some(root.to_owned());
        screen.refresh_past();
        let mut text = TextStore::new(Default::default());
        screen.rebuild(&mut text);
        (screen, link, text)
    }

    /// A live screen still waiting for the installed-agents report, and
    /// the end that delivers it.
    fn live_pending() -> (
        Competition,
        crate::live::FakeLink,
        std::sync::mpsc::Sender<Installed>,
        TextStore,
    ) {
        let (channel, link) = Channel::fake();
        let (tx, rx) = std::sync::mpsc::channel();
        let screen = Competition::live(channel, rx);
        (screen, link, tx, TextStore::new(Default::default()))
    }

    /// `screen` once the check reported `installed`.
    fn report(
        screen: &mut Competition,
        tx: &std::sync::mpsc::Sender<Installed>,
        installed: Installed,
        text: &mut TextStore,
    ) {
        tx.send(installed).unwrap();
        screen.poll_live(text);
    }

    fn found(kinds: &[AgentKind]) -> Installed {
        Installed::Found(kinds.to_vec())
    }

    /// How many entries `popup` has, by walking down its menu with the
    /// keyboard to the end.
    fn menu_len(screen: &mut Competition, popup: WidgetId, text: &mut TextStore) -> usize {
        screen.tree.set_focus(Some(popup));
        for _ in 0..AgentKind::ALL.len() + 2 {
            screen.dispatch(
                noa_gpui_core::Event::KeyDown {
                    key: noa_gpui_core::Key::ArrowDown,
                    modifiers: Default::default(),
                },
                text,
            );
        }
        screen
            .tree
            .get::<noa_gpui_core::widgets::PopUpButton>(popup)
            .unwrap()
            .selected()
            + 1
    }

    fn press_down(screen: &mut Competition, popup: WidgetId, text: &mut TextStore) {
        screen.tree.set_focus(Some(popup));
        screen.dispatch(
            noa_gpui_core::Event::KeyDown {
                key: noa_gpui_core::Key::ArrowDown,
                modifiers: Default::default(),
            },
            text,
        );
    }

    fn kinds_of(choices: &[AgentChoice]) -> Vec<AgentKind> {
        choices.iter().map(|c| c.kind).collect()
    }

    /// The shown buttons under `root` that Return presses.
    fn return_defaults(tree: &UiTree, root: WidgetId) -> Vec<String> {
        let mut found = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if tree.is_hidden(id) {
                continue;
            }
            if let Some(button) = tree.get::<Button>(id)
                && button
                    .key_equivalent()
                    .is_some_and(|shortcut| shortcut.key == noa_gpui_core::Key::Enter)
            {
                found.push(button.label().to_owned());
            }
            stack.extend(tree.children(id).iter().copied());
        }
        found
    }

    #[test]
    fn the_start_view_has_one_return_default_and_the_directory_field_does_not_start() {
        let screen = Competition::demo_start();
        assert!(
            screen.past.iter().any(|listed| listed
                .summary
                .as_ref()
                .is_ok_and(|s| !s.closed && !s.busy && !s.maybe_running)),
            "the demo lists a competition to resume"
        );
        assert_eq!(
            return_defaults(&screen.tree, screen.start.root),
            ["コンペティションを開始"]
        );

        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        screen.poll_live(&mut text);
        set_request(&mut screen, "LP を作る", &mut text);
        screen.tree.set_focus(Some(screen.start.workdir));
        key(&mut screen, noa_gpui_core::Key::Enter, &mut text);
        assert!(commands(&link).is_empty(), "Return in the directory field");
        screen.tree.set_focus(None);
        key(&mut screen, noa_gpui_core::Key::Enter, &mut text);
        assert!(matches!(
            commands(&link).as_slice(),
            [Command::Start { .. }]
        ));
    }

    #[test]
    fn the_start_button_waits_for_the_installed_check() {
        let (mut screen, link, tx, mut text) = live_pending();
        let start = screen.start.start_button;
        assert!(!screen.tree.is_enabled(start));
        // A start that gets through anyway sends nothing.
        screen.handle_action(Action::Start, &mut text);
        assert!(link.commands.try_recv().is_err());

        report(&mut screen, &tx, found(&[AgentKind::Codex]), &mut text);
        assert!(screen.tree.is_enabled(start));
    }

    #[test]
    fn the_start_button_stays_off_when_no_agent_is_installed() {
        let (mut screen, link, tx, mut text) = live_pending();
        report(&mut screen, &tx, found(&[]), &mut text);
        assert!(!screen.tree.is_enabled(screen.start.start_button));
        assert_eq!(
            screen.detection.blocked_reason(),
            "claude / codex / agy のいずれもログインシェルの PATH に見つかりません"
        );
        screen.handle_action(Action::Start, &mut text);
        assert!(link.commands.try_recv().is_err());
    }

    #[test]
    fn an_unknown_check_offers_every_kind_and_allows_starting() {
        let (mut screen, _link, tx, mut text) = live_pending();
        report(
            &mut screen,
            &tx,
            Installed::Unknown("zsh".into()),
            &mut text,
        );
        assert!(screen.tree.is_enabled(screen.start.start_button));
        assert_eq!(screen.start.kinds(), AgentKind::ALL);
        let judge = screen.start.judge;
        assert_eq!(
            menu_len(&mut screen, judge, &mut text),
            AgentKind::ALL.len()
        );
        assert!(
            screen
                .detection
                .blocked_reason()
                .contains("すべて表示しています")
        );
    }

    #[test]
    fn menus_offer_only_the_installed_kinds_and_map_by_position() {
        let (mut screen, _link, tx, mut text) = live_pending();
        report(
            &mut screen,
            &tx,
            found(&[AgentKind::Codex, AgentKind::Agy]),
            &mut text,
        );
        let form = start::read(&screen.tree, &screen.start);
        // One row per installed kind, led by the first.
        assert_eq!(form.judge.kind, AgentKind::Codex);
        assert_eq!(kinds_of(&form.panel), [AgentKind::Codex, AgentKind::Agy]);

        let judge = screen.start.judge;
        assert_eq!(menu_len(&mut screen, judge, &mut text), 2);
        for row in 0..2 {
            let popup = screen.start.panel[row].kind;
            assert_eq!(menu_len(&mut screen, popup, &mut text), 2);
        }
        // The judge's second entry is agy (`ALL[1]` would be codex).
        let form = start::read(&screen.tree, &screen.start);
        assert_eq!(form.judge.kind, AgentKind::Agy);
        assert_eq!(kinds_of(&form.panel), [AgentKind::Agy, AgentKind::Agy]);

        // The model box of a changed row follows its real kind.
        let models = |screen: &Competition, index: usize| {
            let model = screen.start.panel[index].setup.model;
            screen
                .tree
                .get::<noa_gpui_core::widgets::ComboBox>(model)
                .unwrap()
                .items()
                .to_vec()
        };
        let agy: Vec<String> = AgentKind::Agy
            .models()
            .iter()
            .map(|m| m.to_string())
            .collect();
        assert_eq!(models(&screen, 0), agy);

        // A new row takes the last row's kind.
        screen.handle_action(Action::AddPanelRow, &mut text);
        let panel = start::read(&screen.tree, &screen.start).panel;
        assert_eq!(panel.last().unwrap().kind, AgentKind::Agy);
    }

    #[test]
    fn a_menu_step_lands_on_the_next_installed_kind() {
        let (mut screen, _link, tx, mut text) = live_pending();
        report(
            &mut screen,
            &tx,
            found(&[AgentKind::Codex, AgentKind::Agy]),
            &mut text,
        );
        let popup = screen.start.panel[0].kind;
        press_down(&mut screen, popup, &mut text);
        let panel = start::read(&screen.tree, &screen.start).panel;
        assert_eq!(kinds_of(&panel), [AgentKind::Agy, AgentKind::Agy]);
    }

    #[test]
    fn a_form_filled_with_uninstalled_kinds_drops_them() {
        let (mut screen, _link, tx, mut text) = live_pending();
        report(
            &mut screen,
            &tx,
            found(&[AgentKind::Codex, AgentKind::Agy]),
            &mut text,
        );
        let form = start::Form {
            judge: AgentKind::Claude.into(),
            panel: vec![
                AgentKind::Claude.into(),
                AgentKind::Codex.into(),
                AgentKind::Agy.into(),
                AgentKind::Claude.into(),
            ],
            ..start::Form::default()
        };
        let left_out = start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
        assert_eq!(left_out, [AgentKind::Claude]);
        let read = start::read(&screen.tree, &screen.start);
        assert_eq!(read.judge.kind, AgentKind::Codex);
        assert_eq!(kinds_of(&read.panel), [AgentKind::Codex, AgentKind::Agy]);
        assert_eq!(
            start::left_out_message(&left_out),
            "インストールされていないため除外: claude"
        );

        // Too few left: the panel is padded to two with the first kind.
        let form = start::Form {
            panel: vec![
                AgentKind::Claude.into(),
                AgentKind::Claude.into(),
                AgentKind::Agy.into(),
            ],
            ..start::Form::default()
        };
        start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
        let read = start::read(&screen.tree, &screen.start);
        assert_eq!(kinds_of(&read.panel), [AgentKind::Agy, AgentKind::Codex]);
    }

    #[test]
    fn a_rematch_leaves_out_what_is_not_installed() {
        let mut screen = Competition::demo();
        let mut text = TextStore::new(Default::default());
        let kinds = vec![AgentKind::Codex, AgentKind::Agy];
        screen.detection = start::Detection::Done(Installed::Found(kinds.clone()));
        let form = start::Form::for_kinds(&kinds);
        start::apply_kinds(&mut screen.tree, &mut screen.start, kinds, &form, &mut text);
        screen.handle_action(
            Action::RematchPast(PathBuf::from("/demo/comp-4")),
            &mut text,
        );
        let read = start::read(&screen.tree, &screen.start);
        let offered = [AgentKind::Codex, AgentKind::Agy];
        assert!(offered.contains(&read.judge.kind));
        assert!(read.panel.len() >= 2);
        assert!(read.panel.iter().all(|c| offered.contains(&c.kind)));
    }

    #[test]
    fn a_form_the_user_changed_is_kept_when_the_check_reports() {
        let (mut screen, _link, tx, mut text) = live_pending();
        // Pending offers every kind; a fourth row is the user's own.
        screen.handle_action(Action::AddPanelRow, &mut text);
        report(&mut screen, &tx, found(&[AgentKind::Codex]), &mut text);
        let panel = start::read(&screen.tree, &screen.start).panel;
        assert_eq!(kinds_of(&panel), [AgentKind::Codex, AgentKind::Codex]);
    }

    #[test]
    fn the_winner_banner_offers_adoption_or_says_why_it_cannot() {
        let mut session = crate::demo::session();
        session.winner = Some(PartId::new("claude"));
        session.closed = true;
        let screen = Competition::build(
            Source::Demo,
            Link::Live,
            Some(Arc::new(session.clone())),
            None,
        );
        let right = texts_under(&screen.tree, screen.right_host);
        assert!(
            right
                .iter()
                .any(|t| t.starts_with("参照ディレクトリなしで開始したため")),
            "{right:?}"
        );
        assert!(
            !actions(&screen)
                .iter()
                .any(|a| matches!(a, Action::Adopt { .. }))
        );

        session.workdir = Some(PathBuf::from("/repos/roastery"));
        let screen = Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        let adopt = widget_for(
            &screen,
            &Action::Adopt {
                winner: PartId::new("claude"),
                agent: AgentKind::Codex,
            },
        )
        .unwrap();
        assert_eq!(
            screen.tree.get::<Button>(adopt).unwrap().label(),
            "codex で採用"
        );
        assert_eq!(
            screen.tree.accessible_label(adopt),
            Some("codex に claude の案を roastery へ取り込ませる")
        );
    }

    #[test]
    fn an_empty_intervention_says_so() {
        let (mut screen, link, mut text) = live_running();
        screen.handle_action(Action::Send, &mut text);
        assert!(commands(&link).is_empty());
        assert!(
            toasts(&screen)
                .iter()
                .any(|t| t == "追加指示の本文が空です")
        );
    }

    #[test]
    fn the_adopt_buttons_offer_only_installed_kinds() {
        let (mut screen, _link, tx, mut text) = live_pending();
        report(&mut screen, &tx, found(&[AgentKind::Agy]), &mut text);
        assert_eq!(screen.detection.available(), [AgentKind::Agy]);
        assert!(!screen.detection.available().contains(&AgentKind::Claude));
    }

    #[test]
    fn the_list_is_read_again_once_a_runner_lets_go_of_its_log() {
        let root = temp_root("released");
        let dir = stored_competition(&root);
        // Unfinished, and still held by a runner on its way out.
        let log = dir.join(store::EVENTS_FILE);
        let text_log = std::fs::read_to_string(&log).unwrap();
        let kept: Vec<&str> = text_log.lines().take(2).collect();
        std::fs::write(&log, kept.join("\n") + "\n").unwrap();
        let (held, _) = Store::open(&dir).unwrap();
        let (mut screen, link, mut text) = live_on(&root);
        let resumable = |screen: &Competition| {
            actions(screen)
                .iter()
                .any(|a| matches!(a, Action::ResumePast(d) if *d == dir))
        };
        assert!(!resumable(&screen));
        drop(held);
        link.released.send(()).unwrap();
        screen.poll_live(&mut text);
        assert!(resumable(&screen));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn resuming_a_competition_finished_meanwhile_opens_it_read_only() {
        let root = temp_root("finished");
        let dir = stored_competition(&root);
        let (mut screen, link, mut text) = live_on(&root);
        screen.handle_action(Action::ResumePast(dir.clone()), &mut text);
        assert!(screen.read_only && screen.session.is_some());
        // Nothing was asked of a runner.
        assert!(
            link.commands
                .try_iter()
                .all(|(_, cmd)| !matches!(cmd, Command::Resume { .. }))
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_read_only_competition_opens_the_viewer_page_already_there() {
        let root = temp_root("viewer");
        let dir = stored_competition(&root);
        let session = store::read_session(&dir).unwrap();
        let page = store::viewer_path(&dir);
        std::fs::write(&page, "R2 written by the runner").unwrap();
        assert_eq!(viewer_page(&session, Some(&dir), true).unwrap(), page);
        assert_eq!(
            std::fs::read_to_string(&page).unwrap(),
            "R2 written by the runner"
        );
        // Without one, a page is written elsewhere.
        std::fs::remove_file(&page).unwrap();
        let other = viewer_page(&session, Some(&dir), true).unwrap();
        assert!(!other.starts_with(&dir) && other.is_file());
        assert!(!page.exists());
        // A live competition's page is written afresh where it belongs.
        assert_eq!(viewer_page(&session, Some(&dir), false).unwrap(), page);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_competition_opened_through_a_link_to_its_folder_can_go_on() {
        // `--session=DIR` names the folder another way than the log's reply
        // paths do (a symlink here; a relative path is made absolute first).
        let root = temp_root("resume-alias");
        let dir = stored_competition(&root);
        let session = store::read_session(&dir).unwrap();
        let alias = root.join("alias");
        std::fs::create_dir_all(&alias).unwrap();
        let linked = alias.join(dir.file_name().unwrap());
        std::os::unix::fs::symlink(&dir, &linked).unwrap();
        assert_eq!(
            competition::engine::check_resumable(&session, &linked),
            Ok(())
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Where the page's relative `href`s point: under its `<base href>`,
    /// else next to the page.
    fn link_targets(page: &Path) -> Vec<PathBuf> {
        let html = std::fs::read_to_string(page).unwrap();
        let base = html
            .split_once("<base href=\"file://")
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(dir, _)| PathBuf::from(dir))
            .unwrap_or_else(|| page.parent().unwrap().to_owned());
        html.split("\"href\":\"")
            .skip(1)
            .filter_map(|rest| rest.split_once('"'))
            .map(|(href, _)| base.join(href))
            .collect()
    }

    #[test]
    fn a_viewer_page_written_elsewhere_links_the_artifacts_where_they_are() {
        let root = temp_root("viewer-links");
        let dir = stored_competition(&root);
        let mut session = store::read_session(&dir).unwrap();
        let entry = store::artifact_snapshot_dir(&dir, 1, &PartId::new("claude"));
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("index.html"), "<p>claude</p>").unwrap();
        let sub = session.rounds[0]
            .submissions
            .get_mut(&PartId::new("claude"))
            .unwrap();
        sub.artifacts.push(competition::model::types::ArtifactFile {
            rel_path: "index.html".into(),
            kind: competition::model::types::ArtifactKind::Html,
            bytes: 13,
        });
        let page = viewer_page(&session, Some(&dir), true).unwrap();
        assert!(!page.starts_with(&dir));
        let targets = link_targets(&page);
        assert!(!targets.is_empty(), "the fixture has artifacts");
        for target in targets {
            assert!(target.is_file(), "{}", target.display());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn notices_about_a_left_competition_are_dropped() {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        screen.handle_action(Action::NewCompetition, &mut text);
        link.notices
            .send((0, "コンペティションを続けられません: old".into()))
            .unwrap();
        link.notices.send((1, "new".into())).unwrap();
        screen.poll_live(&mut text);
        let tree = &screen.tree;
        let toasts: Vec<&str> = tree
            .overlays()
            .flat_map(|stack| tree.children(stack).iter())
            .filter_map(|&id| tree.get::<noa_gpui_core::widgets::Toast>(id))
            .map(|toast| toast.message())
            .collect();
        assert_eq!(toasts, ["new"]);
    }

    #[test]
    fn every_agent_and_the_judge_has_a_pane_button() {
        let screen = Competition::demo();
        let focus: Vec<String> = actions(&screen)
            .into_iter()
            .filter_map(|a| match a {
                Action::FocusPane(part) => Some(part.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(focus, ["claude", "codex", "agy", "judge"]);
    }

    #[test]
    fn snapshots_of_a_left_competition_are_dropped() {
        let (channel, link) = Channel::fake();
        let snapshots = link.snapshots;
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        let snapshot = |generation| Snapshot {
            link: Link::Live,
            session: Some(Arc::new(crate::demo::session())),
            artifact_root: None,
            generation,
        };
        snapshots.send(snapshot(0)).unwrap();
        screen.poll_live(&mut text);
        assert!(screen.session.is_some());

        screen.handle_action(Action::NewCompetition, &mut text);
        assert!(screen.session.is_none());
        // Still in flight from the runner that was stopped.
        snapshots.send(snapshot(0)).unwrap();
        screen.poll_live(&mut text);
        assert!(screen.session.is_none());
        assert!(!screen.tree.is_hidden(screen.start.root));
        // The next competition's are taken.
        snapshots.send(snapshot(1)).unwrap();
        screen.poll_live(&mut text);
        assert!(screen.session.is_some());
    }

    /// The ids of the screen's actions (the widgets that raise them).
    fn widget_for(screen: &Competition, action: &Action) -> Option<WidgetId> {
        screen
            .actions
            .iter()
            .find(|(_, a)| a == action)
            .map(|(id, _)| *id)
    }

    fn open_tools(screen: &mut Competition, text: &mut TextStore) {
        if !screen.tools_expanded {
            let toggle = widget_for(screen, &Action::ToggleTools).expect("操作");
            click(screen, toggle, text);
            assert!(screen.tools_expanded);
        }
    }

    /// The generation the screen's commands go out in (what the runner
    /// they start stamps its snapshots and notices with).
    fn generation(screen: &Competition) -> u64 {
        match &screen.source {
            Source::Live(channel) => channel.generation(),
            _ => 0,
        }
    }

    fn commands(link: &crate::live::FakeLink) -> Vec<Command> {
        link.commands.try_iter().map(|(_, cmd)| cmd).collect()
    }

    #[test]
    fn the_panes_close_together_once_the_competition_has_ended() {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        let mut session = crate::demo::session();
        session.closed = false;
        let send = |session: &Session| {
            link.snapshots
                .send(Snapshot {
                    link: Link::Live,
                    session: Some(Arc::new(session.clone())),
                    artifact_root: None,
                    generation: 0,
                })
                .unwrap();
        };
        send(&session);
        screen.poll_live(&mut text);
        open_tools(&mut screen, &mut text);
        assert!(widget_for(&screen, &Action::ClosePanes).is_none());

        // Ended at its round limit, so "+N" is offered beside it: the whole
        // status bar still fits the smallest window.
        session.closed = true;
        session.max_rounds = Some(session.rounds.len() as RoundNo);
        session.rev += 1;
        send(&session);
        screen.poll_live(&mut text);
        let (w, h) = MIN_WINDOW;
        let size = Size::new(w as f32, h as f32);
        screen.prepare(size, &mut text);
        assert!(widget_for(&screen, &Action::Extend(3)).is_some());
        for &child in screen.tree.children(screen.status_trailing) {
            let origin = screen.tree.window_origin(child).unwrap();
            let width = screen.tree.layout(child).unwrap().rect.width;
            assert!(
                origin.x >= 0.0 && origin.x + width <= size.width + 0.5,
                "{}+{width}",
                origin.x
            );
        }
        let close = widget_for(&screen, &Action::ClosePanes).expect("ペインをすべて閉じる…");
        assert_eq!(
            screen.tree.get::<Button>(close).unwrap().label(),
            "ペインをすべて閉じる…"
        );
        assert!(
            screen
                .tree
                .get::<Button>(close)
                .unwrap()
                .key_equivalent()
                .is_none()
        );
        click(&mut screen, close, &mut text);
        assert!(commands(&link).is_empty(), "closing the panes asks first");
        // A Critical alert like every window's: it says the agents end and
        // what cannot be done afterwards; Return and Escape keep the panes.
        let (alert, _) = screen.close_panes_alert.clone().expect("the alert");
        assert_eq!(screen.tree.focused(), Some(alert));
        let dialog = screen.tree.get::<Dialog>(alert).unwrap();
        assert_eq!(dialog.buttons(), ["キャンセル", "ペインを閉じる"]);
        let said = format!("{:?}", dialog);
        assert!(said.contains("Critical"), "{said}");
        assert!(said.contains("エージェントは終了します"), "{said}");
        assert!(
            said.contains("追加指示もペインへの移動もできません"),
            "{said}"
        );
        key(&mut screen, noa_gpui_core::Key::Enter, &mut text);
        assert!(commands(&link).is_empty(), "Return keeps the panes");
        assert!(screen.close_panes_alert.is_none());
        assert_eq!(
            screen.tree.focused(),
            widget_for(&screen, &Action::ClosePanes),
            "focus returns to the button that asked"
        );

        // The answered alert fades out over the board for a few frames, so
        // it is asked again through the action, not a click through it.
        screen.handle_action(Action::ClosePanes, &mut text);
        assert!(screen.close_panes_alert.is_some());
        key(&mut screen, noa_gpui_core::Key::Escape, &mut text);
        assert!(commands(&link).is_empty(), "Escape keeps the panes");
        assert!(screen.close_panes_alert.is_none());

        screen.handle_action(Action::ClosePanes, &mut text);
        let (alert, _) = screen.close_panes_alert.clone().expect("asked again");
        assert_eq!(screen.tree.focused(), Some(alert));
        key(&mut screen, noa_gpui_core::Key::Tab, &mut text);
        assert_eq!(screen.tree.focused(), Some(alert));
        assert_eq!(
            screen.tree.get::<Dialog>(alert).unwrap().focused_control(),
            1
        );
        key(&mut screen, noa_gpui_core::Key::Space, &mut text);
        assert_eq!(commands(&link), [Command::ClosePanes]);
        assert_eq!(
            screen.tree.focused(),
            widget_for(&screen, &Action::ClosePanes)
        );
    }

    fn hold_switch(screen: &Competition) -> (WidgetId, bool) {
        let (id, _) = screen
            .actions
            .iter()
            .find(|(_, a)| matches!(a, Action::SetHold(_)))
            .expect("the hold switch");
        let on = screen.tree.get::<Switch>(*id).unwrap().is_on();
        (*id, on)
    }

    #[test]
    fn the_hold_switch_shows_what_was_asked_until_the_session_answers() {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        let mut session = crate::demo::session();
        let deliver = |screen: &mut Competition, text: &mut TextStore, session: &Session| {
            link.snapshots
                .send(Snapshot {
                    link: Link::Live,
                    session: Some(Arc::new(session.clone())),
                    artifact_root: None,
                    generation: 0,
                })
                .unwrap();
            screen.poll_live(text);
        };
        deliver(&mut screen, &mut text, &session);
        let (switch, on) = hold_switch(&screen);
        assert!(!on);
        click(&mut screen, switch, &mut text);
        assert_eq!(commands(&link), [Command::SetHold { hold: true }]);
        assert!(hold_switch(&screen).1);
        session.hold = true;
        session.rev += 1;
        deliver(&mut screen, &mut text, &session);
        assert!(hold_switch(&screen).1);
        let switch = hold_switch(&screen).0;
        click(&mut screen, switch, &mut text);
        assert_eq!(commands(&link), [Command::SetHold { hold: false }]);
        assert!(!hold_switch(&screen).1);
        deliver(&mut screen, &mut text, &session);
        assert!(hold_switch(&screen).1);
    }

    #[test]
    fn a_refused_hold_toggle_leaves_the_switch_on_the_sessions_state() {
        let mut screen = Competition::demo_held();
        let mut text = TextStore::new(Default::default());
        let (switch, on) = hold_switch(&screen);
        assert!(on);
        click(&mut screen, switch, &mut text);
        assert_eq!(toasts(&screen), ["デモ表示では操作を送信できません"]);
        assert!(hold_switch(&screen).1);
        screen.prepare(Size::new(1440.0, 900.0), &mut text);
        let switch = screen.tree.window_rect(hold_switch(&screen).0).unwrap();
        let tree = &screen.tree;
        let toast_rects: Vec<_> = tree
            .overlays()
            .flat_map(|stack| tree.children(stack).iter())
            .filter(|&&id| tree.get::<noa_gpui_core::widgets::Toast>(id).is_some())
            .filter_map(|&id| tree.window_rect(id))
            .collect();
        assert_eq!(toast_rects.len(), 1);
        assert!(
            !toast_rects[0].intersects(&switch),
            "the toast {:?} covers the switch at {switch:?}",
            toast_rects[0]
        );
    }

    #[test]
    fn a_stored_competition_another_window_runs_does_not_say_nothing_runs_it() {
        let root = temp_root("view-busy");
        let dir = stored_competition_of(&root, 1);
        let sentence = |screen: &Competition| {
            screen
                .tree
                .get::<Label>(screen.status.sentence)
                .unwrap()
                .text()
                .to_owned()
        };
        let (held, _) = Store::open(&dir).unwrap();
        let (mut screen, _link, mut text) = live_on(&root);
        screen.handle_action(Action::OpenPast(dir.clone()), &mut text);
        assert!(screen.read_only);
        assert_eq!(
            sentence(&screen),
            "別のウィンドウで実行中です。この画面からは操作できません"
        );
        drop(held);
        screen.handle_action(Action::OpenPast(dir), &mut text);
        assert_eq!(sentence(&screen), "エージェントは動いていません");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_stored_competition_follows_the_other_windows_lock_while_it_is_shown() {
        let root = temp_root("view-released");
        let dir = stored_competition_of(&root, 1);
        let sentence = |screen: &Competition| {
            screen
                .tree
                .get::<Label>(screen.status.sentence)
                .unwrap()
                .text()
                .to_owned()
        };
        let running = "別のウィンドウで実行中です。この画面からは操作できません";
        let (held, _) = Store::open(&dir).unwrap();
        let (mut screen, _link, mut text) = live_on(&root);
        screen.handle_action(Action::OpenPast(dir.clone()), &mut text);
        assert_eq!(sentence(&screen), running);
        assert!(widget_for(&screen, &Action::Extend(3)).is_none());
        drop(held);
        screen.woken(&mut text);
        assert_eq!(sentence(&screen), "エージェントは動いていません");
        open_tools(&mut screen, &mut text);
        assert!(widget_for(&screen, &Action::Extend(3)).is_some());
        let (held, _) = Store::open(&dir).unwrap();
        screen.woken(&mut text);
        assert_eq!(sentence(&screen), running);
        drop(held);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn prepare_settles_when_nothing_changes() {
        let states: [(&str, fn() -> Competition); 4] = [
            ("demo", Competition::demo),
            ("held", Competition::demo_held),
            ("judges", Competition::demo_panel),
            ("start", Competition::demo_start),
        ];
        let views = [
            None,
            Some(Action::ShowCompare),
            Some(Action::ShowTimeline),
            Some(Action::ShowMap),
            Some(Action::ToggleTools),
            Some(Action::ToggleProgressDetails),
        ];
        for (name, make) in states {
            for view in &views {
                if name == "start" && view.is_some() {
                    continue;
                }
                for size in [Size::new(1440.0, 900.0), Size::new(720.0, 640.0)] {
                    let mut screen = make();
                    let mut text = TextStore::new(Default::default());
                    screen.before_frame(&mut text);
                    screen.prepare(size, &mut text);
                    if let Some(action) = view {
                        screen.handle_action(action.clone(), &mut text);
                    }
                    let mut changed = 0;
                    loop {
                        screen.before_frame(&mut text);
                        if !screen.prepare(size, &mut text) {
                            break;
                        }
                        changed += 1;
                        assert!(changed < 5, "{name} {view:?} {size:?} never settles");
                    }
                    assert!(
                        !screen.tree.wants_animation_frame(),
                        "{name} {view:?} {size:?} keeps asking for frames"
                    );
                    screen.woken(&mut text);
                    assert!(!screen.prepare(size, &mut text));
                }
            }
        }
    }

    #[test]
    fn the_hold_switch_reads_out_the_state_it_shows_before_and_after_the_answer() {
        let on = "ラウンドごとに停止: オン。審判の採点のあと次のラウンドを始める前に止まります";
        let off = "ラウンドごとに停止: オフ。オンにすると、審判の採点のあと次のラウンドを始める前に止まります";
        let reading = |screen: &Competition| {
            let (id, shown) = hold_switch(screen);
            (shown, screen.tree.accessible_label(id).unwrap().to_owned())
        };
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        link.snapshots
            .send(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(crate::demo::session())),
                artifact_root: None,
                generation: 0,
            })
            .unwrap();
        screen.poll_live(&mut text);
        assert_eq!(reading(&screen), (false, off.to_owned()));
        for expected in [(true, on), (false, off), (true, on)] {
            let switch = hold_switch(&screen).0;
            click(&mut screen, switch, &mut text);
            assert_eq!(reading(&screen), (expected.0, expected.1.to_owned()));
        }
        link.notices
            .send((0, "コンペが始まっていません".to_owned()))
            .unwrap();
        screen.poll_live(&mut text);
        assert_eq!(reading(&screen), (false, off.to_owned()));
    }

    #[test]
    fn two_hold_toggles_before_an_answer_send_on_then_off() {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        link.snapshots
            .send(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(crate::demo::session())),
                artifact_root: None,
                generation: 0,
            })
            .unwrap();
        screen.poll_live(&mut text);
        let (switch, on) = hold_switch(&screen);
        assert!(!on);
        click(&mut screen, switch, &mut text);
        assert!(hold_switch(&screen).1);
        let switch = hold_switch(&screen).0;
        click(&mut screen, switch, &mut text);
        assert_eq!(
            commands(&link),
            [
                Command::SetHold { hold: true },
                Command::SetHold { hold: false }
            ]
        );
        assert!(!hold_switch(&screen).1);
    }

    #[test]
    fn a_refused_hold_toggle_from_the_runner_puts_the_switch_back_on_the_sessions_state() {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        link.snapshots
            .send(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(crate::demo::session())),
                artifact_root: None,
                generation: 0,
            })
            .unwrap();
        screen.poll_live(&mut text);
        let switch = hold_switch(&screen).0;
        click(&mut screen, switch, &mut text);
        assert_eq!(commands(&link), [Command::SetHold { hold: true }]);
        assert!(hold_switch(&screen).1);
        link.notices
            .send((0, "コンペが始まっていません".to_owned()))
            .unwrap();
        screen.poll_live(&mut text);
        assert!(toasts(&screen).contains(&"コンペが始まっていません".to_owned()));
        assert!(!hold_switch(&screen).1);
    }

    #[test]
    fn a_held_competition_offers_the_next_round_and_the_toggle() {
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        let mut session = crate::demo::session();
        session.hold = true;
        link.snapshots
            .send(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(session)),
                artifact_root: None,
                generation: 0,
            })
            .unwrap();
        screen.poll_live(&mut text);
        let go = widget_for(&screen, &Action::Continue).expect("次のラウンドへ");
        click(&mut screen, go, &mut text);
        assert_eq!(commands(&link), [Command::Continue]);
        let toggle = widget_for(&screen, &Action::SetHold(false)).expect("the toggle");
        click(&mut screen, toggle, &mut text);
        assert_eq!(commands(&link), [Command::SetHold { hold: false }]);
        open_tools(&mut screen, &mut text);
        let more = widget_for(&screen, &Action::Extend(3)).expect("+3");
        click(&mut screen, more, &mut text);
        assert_eq!(commands(&link), [Command::Extend { by: 3 }]);

        // Not held: no next-round button, and the toggle turns it on.
        // As the runner sends it after `HoldSet { hold: false }`: a new rev.
        let mut running = crate::demo::session();
        running.hold = false;
        running.rev += 1;
        link.snapshots
            .send(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(running)),
                artifact_root: None,
                generation: 0,
            })
            .unwrap();
        screen.poll_live(&mut text);
        assert!(widget_for(&screen, &Action::Continue).is_none());
        assert!(widget_for(&screen, &Action::SetHold(true)).is_some());
    }

    #[test]
    fn rounds_are_offered_only_where_they_can_be_added() {
        // The rounds each "+N" shown adds: all of them, or none.
        let offered = |session: Session| {
            let mut screen =
                Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
            let mut text = TextStore::new(Default::default());
            open_tools(&mut screen, &mut text);
            let shown: Vec<RoundNo> = actions(&screen)
                .into_iter()
                .filter_map(|a| match a {
                    Action::Extend(by) => Some(by),
                    _ => None,
                })
                .collect();
            match shown.as_slice() {
                [] => false,
                [1, 3] => true,
                other => panic!("only some of the rounds offered: {other:?}"),
            }
        };
        let base = crate::demo::session();
        // Running, with a limit.
        assert!(offered(base.clone()));
        // Ended at its limit.
        let mut ran_out = base.clone();
        ran_out.max_rounds = Some(ran_out.rounds.len() as RoundNo);
        ran_out.closed = true;
        assert!(offered(ran_out));
        // Ended before it (by the judge or the user).
        let mut early = base.clone();
        early.closed = true;
        assert!(!offered(early));
        // No limit.
        let mut unlimited = base.clone();
        unlimited.max_rounds = None;
        assert!(!offered(unlimited));
        // The final round under way: judged, or still with its contestants.
        for phase in [Phase::Judging, Phase::Competing, Phase::Briefing] {
            let mut last_round = base.clone();
            last_round.max_rounds = Some(last_round.rounds.len() as RoundNo);
            let last = last_round.rounds.len() - 1;
            last_round.rounds[last].phase = phase;
            assert!(!offered(last_round), "{phase:?}");
        }
    }

    #[test]
    fn a_stored_competition_that_ran_out_of_rounds_is_extended_from_its_view() {
        let root = temp_root("extend-view");
        let dir = stored_competition_of(&root, 1);
        let (mut screen, link, mut text) = live_on(&root);
        screen.handle_action(Action::OpenPast(dir.clone()), &mut text);
        assert!(screen.read_only);
        let _ = commands(&link);
        open_tools(&mut screen, &mut text);
        let more = widget_for(&screen, &Action::Extend(3)).expect("+3 on the stored view");
        click(&mut screen, more, &mut text);
        assert_eq!(
            commands(&link),
            [Command::ExtendStored {
                dir: dir.clone(),
                by: 3
            }]
        );
        // Still shown, read-only, until the runner has it; no second "+3".
        assert!(screen.read_only && screen.session.is_some());
        assert!(widget_for(&screen, &Action::Extend(3)).is_none());

        // The runner's first snapshot of it: the board is live.
        let mut extended = store::read_session(&dir).unwrap();
        extended.closed = false;
        extended.rev += 1;
        link.snapshots
            .send(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(extended)),
                artifact_root: None,
                generation: generation(&screen),
            })
            .unwrap();
        screen.poll_live(&mut text);
        assert!(!screen.read_only);
        assert!(widget_for(&screen, &Action::SetHold(true)).is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_refused_extension_keeps_the_stored_view() {
        let root = temp_root("extend-refused");
        let dir = stored_competition_of(&root, 1);
        let (mut screen, link, mut text) = live_on(&root);
        screen.handle_action(Action::OpenPast(dir.clone()), &mut text);
        open_tools(&mut screen, &mut text);
        screen.handle_action(Action::Extend(1), &mut text);
        // The runner could not open it: its notice, then its last snapshot.
        link.notices
            .send((
                generation(&screen),
                "コンペティションを続けられません: busy".into(),
            ))
            .unwrap();
        link.snapshots
            .send(Snapshot {
                link: Link::Down("busy".into()),
                session: None,
                artifact_root: None,
                generation: generation(&screen),
            })
            .unwrap();
        screen.poll_live(&mut text);
        assert!(screen.read_only);
        assert_eq!(
            screen.session.as_ref().map(|s| s.id.clone()),
            Some(store::read_session(&dir).unwrap().id)
        );
        // It can be asked for again.
        assert!(widget_for(&screen, &Action::Extend(1)).is_some());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_stored_view_of_a_log_in_use_offers_no_rounds() {
        let root = temp_root("extend-busy");
        let dir = stored_competition_of(&root, 1);
        // The window that ran it still holds its log.
        let (held, _) = Store::open(&dir).unwrap();
        let (mut screen, _link, mut text) = live_on(&root);
        assert!(
            !actions(&screen)
                .iter()
                .any(|a| matches!(a, Action::ExtendPast(..)))
        );
        screen.handle_action(Action::OpenPast(dir), &mut text);
        open_tools(&mut screen, &mut text);
        assert!(screen.read_only);
        assert!(widget_for(&screen, &Action::Extend(1)).is_none());
        drop(held);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_stored_competition_closed_early_offers_no_rounds() {
        let root = temp_root("extend-early");
        let dir = stored_competition_of(&root, 3);
        let (mut screen, _link, mut text) = live_on(&root);
        assert!(
            !actions(&screen)
                .iter()
                .any(|a| matches!(a, Action::ExtendPast(..)))
        );
        screen.handle_action(Action::OpenPast(dir), &mut text);
        open_tools(&mut screen, &mut text);
        assert!(widget_for(&screen, &Action::Extend(1)).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_listed_competition_that_ran_out_of_rounds_is_extended_from_the_list() {
        let root = temp_root("extend-list");
        let dir = stored_competition_of(&root, 1);
        let (mut screen, link, mut text) = live_on(&root);
        let more = widget_for(&screen, &Action::ExtendPast(dir.clone(), 1)).expect("+1 row");
        click(&mut screen, more, &mut text);
        assert_eq!(commands(&link), [Command::ExtendStored { dir, by: 1 }]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A rematch takes the limit the competition last had (an extended
    /// one included), within what the form takes (1 to 50).
    #[test]
    fn a_rematch_takes_the_last_limit_within_the_form() {
        let with_limit = |max| {
            let mut session = crate::demo::session();
            session.max_rounds = Some(max);
            start::Form::of_session(&session).max_rounds
        };
        assert_eq!(with_limit(12), 12);
        assert_eq!(with_limit(53), 50);
        let mut unlimited = crate::demo::session();
        unlimited.max_rounds = None;
        assert_eq!(
            start::Form::of_session(&unlimited).max_rounds,
            competition::model::types::DEFAULT_MAX_ROUNDS
        );
    }

    #[test]
    #[ignore = "perf probe: times competition UI minute-tick poll_live on 10-round session"]
    fn probe_ui_minute_tick() {
        let mut session = crate::demo::session();
        let base_round = session.rounds.last().unwrap().clone();
        while session.rounds.len() < 10 {
            let mut r = base_round.clone();
            r.no = session.rounds.len() as RoundNo + 1;
            for sub in r.submissions.values_mut() {
                sub.body = "Detailed evaluation and design report paragraph for performance measurement.\n"
                    .repeat(280);
            }
            session.rounds.push(r);
        }
        session.closed = false;
        let last = session.rounds.len() - 1;
        session.rounds[last].phase = Phase::Competing;
        session.rounds[last].briefs[0].receipt.sent = Some(system_now().saturating_sub(180_000));
        session.rounds[last].briefs[0].receipt.replied = None;
        session.rounds[last].briefs[0].receipt.failed = None;

        let mut screen =
            Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        let mut text = TextStore::new(Default::default());
        let viewport = Size::new(1440.0, 900.0);
        screen.prepare(viewport, &mut text);

        let iters = 20usize;
        let mut times_us = Vec::with_capacity(iters);
        for _ in 0..iters {
            if let Some((_, _, minute)) = &mut screen.built {
                *minute = minute.map(|m| m.saturating_sub(1));
            }
            let t0 = std::time::Instant::now();
            screen.poll_live(&mut text);
            screen.prepare(viewport, &mut text);
            times_us.push(t0.elapsed().as_secs_f64() * 1_000_000.0);
        }
        times_us.sort_by(|a, b| a.total_cmp(b));
        println!(
            "competition ui_minute_tick (10r x 3 x 20KB, n={iters}): median={:.1} us  min={:.1} us  max={:.1} us",
            times_us[iters / 2],
            times_us[0],
            times_us[iters - 1]
        );
    }

    /// Every label and tag text under `root`, depth first.
    fn texts_under(tree: &UiTree, root: WidgetId) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if let Some(label) = tree.get::<Label>(id) {
                out.push(label.text().to_owned());
            }
            if let Some(tag) = tree.get::<Tag>(id) {
                out.push(tag.text().to_owned());
            }
            stack.extend(tree.children(id).iter().rev());
        }
        out
    }

    fn toasts(screen: &Competition) -> Vec<String> {
        let tree = &screen.tree;
        tree.overlays()
            .flat_map(|stack| tree.children(stack).iter())
            .filter_map(|&id| tree.get::<noa_gpui_core::widgets::Toast>(id))
            .map(|toast| toast.message().to_owned())
            .collect()
    }

    fn setups(choices: &[AgentChoice]) -> Vec<(AgentKind, Option<&str>)> {
        choices
            .iter()
            .map(|c| (c.kind, c.setup.model.as_deref()))
            .collect()
    }

    #[test]
    fn a_rematch_fills_every_judge_row() {
        let mut screen = Competition::demo_panel();
        let mut text = TextStore::new(Default::default());
        let session = screen.session.clone().unwrap();
        screen.handle_action(Action::Rematch, &mut text);
        let form = start::read(&screen.tree, &screen.start);
        assert_eq!(form, start::Form::of_session(&session));
        assert_eq!(
            setups(&form.judges()),
            [
                (AgentKind::Claude, Some("opus")),
                (AgentKind::Codex, Some("gpt-6.2-sol")),
                (AgentKind::Agy, None),
            ]
        );
        assert_eq!(screen.start.co_judges.len(), 2);
        // Three judges: the add button is off, both co-judge rows can go.
        assert!(!screen.tree.is_enabled(screen.start.add_judge));
        let acts = actions(&screen);
        assert!(acts.contains(&Action::RemoveJudgeRow(0)));
        assert!(acts.contains(&Action::RemoveJudgeRow(1)));
        let seats = competition::engine::participants(&form.judges(), &form.panel);
        let ids: Vec<&str> = std::iter::once(&seats.judge)
            .chain(&seats.co_judges)
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(ids, ["judge", "judge-2", "judge-3"]);
    }

    #[test]
    fn a_rematch_leaves_out_judges_not_installed() {
        let mut screen = Competition::demo_panel();
        let mut text = TextStore::new(Default::default());
        let kinds = vec![AgentKind::Codex, AgentKind::Agy];
        screen.detection = start::Detection::Done(Installed::Found(kinds.clone()));
        let form = start::Form::for_kinds(&kinds);
        start::apply_kinds(&mut screen.tree, &mut screen.start, kinds, &form, &mut text);
        screen.handle_action(Action::Rematch, &mut text);
        // The lead (claude) is not installed: the first co-judge leads.
        let read = start::read(&screen.tree, &screen.start);
        assert_eq!(
            setups(&read.judges()),
            [
                (AgentKind::Codex, Some("gpt-6.2-sol")),
                (AgentKind::Agy, None)
            ]
        );
        assert!(
            toasts(&screen)
                .iter()
                .any(|t| t == "インストールされていないため除外: claude"),
            "{:?}",
            toasts(&screen)
        );

        // With none of the judges installed, one judge stays: the first kind.
        let mut session = crate::demo::panel_session();
        for judge in session.co_judges.iter_mut() {
            judge.kind = AgentKind::Claude;
        }
        let form = start::Form::of_session(&session);
        let left_out = start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
        assert_eq!(left_out, [AgentKind::Claude]);
        let read = start::read(&screen.tree, &screen.start);
        assert_eq!(read.judges(), [AgentChoice::from(AgentKind::Codex)]);
    }

    #[test]
    fn a_pristine_form_keeps_one_judge_after_the_agent_check() {
        let (mut screen, _link, tx, mut text) = live_pending();
        assert!(
            start::read(&screen.tree, &screen.start)
                .co_judges
                .is_empty()
        );
        report(
            &mut screen,
            &tx,
            found(&[AgentKind::Codex, AgentKind::Agy]),
            &mut text,
        );
        let form = start::read(&screen.tree, &screen.start);
        assert_eq!(form.judges(), [AgentChoice::from(AgentKind::Codex)]);
        assert!(screen.tree.is_enabled(screen.start.add_judge));

        // A judge the user added is the user's form: it is kept.
        let (mut screen, _link, tx, mut text) = live_pending();
        screen.handle_action(Action::AddJudgeRow, &mut text);
        report(&mut screen, &tx, found(&[AgentKind::Claude]), &mut text);
        let form = start::read(&screen.tree, &screen.start);
        assert_eq!(
            kinds_of(&form.judges()),
            [AgentKind::Claude, AgentKind::Claude]
        );
    }

    #[test]
    fn every_agent_and_every_judge_has_a_pane_button() {
        let screen = Competition::demo_panel();
        let focus: Vec<String> = actions(&screen)
            .into_iter()
            .filter_map(|a| match a {
                Action::FocusPane(part) => Some(part.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(
            focus,
            ["claude", "agy", "codex", "judge", "judge-2", "judge-3"]
        );
    }

    #[test]
    fn the_leaderboard_shows_each_judges_score_and_the_spread() {
        let mut screen = Competition::demo_panel();
        let mut text = TextStore::new(Default::default());
        screen.handle_action(Action::ToggleScoreDetails, &mut text);
        let texts = texts_under(&screen.tree, screen.left_host);
        for want in [
            "93.7 pt",
            "R1:72.3 → R2:78.3 → R3:82.3 → R4:85.3 → R5:88.3 → R6:93.7",
            "リード 93 · 審判2 96 · 審判3 92 · 差 4",
            // codex's spread of 20 is flagged.
            "リード 91 · 審判2 95 · 審判3 75",
            "審判間の差 20",
            "リード審判 · claude (opus)",
            "審判 2 · codex (gpt-6.2-sol)",
            "審判 3 · agy",
            // The lead's card follows its verdict brief, not yet sent.
            "R6 待機中",
        ] {
            assert!(texts.iter().any(|t| t == want), "{want:?} in {texts:?}");
        }
        // A single judge's leaderboard is as it was.
        let single = Competition::demo();
        let texts = texts_under(&single.tree, single.left_host);
        assert!(texts.iter().any(|t| t == "93 pt"));
        assert!(texts.iter().any(|t| t == "審判 · claude"));
        assert!(
            !texts
                .iter()
                .any(|t| t.contains('差') || t.contains("リード"))
        );
    }

    #[test]
    fn the_judge_board_lists_scores_by_judge() {
        let mut screen = Competition::demo_panel();
        let mut text = TextStore::new(Default::default());
        screen.handle_action(Action::ToggleJudgeDetails(6), &mut text);
        let texts = texts_under(&screen.tree, screen.right_host);
        for want in [
            "#1 claude 93.7 pt · #2 agy 88.7 pt · #3 codex 87.0 pt",
            "審判別スコア",
            "審判2",
            "差",
            "審判間の差 20",
            "審判 2 · codex の総評",
            "R6: codex の見立て: 操作性と情報設計を重く見ました。",
            "審判 3 · agy の総評",
            "採点は完了。リード審判 · claude の最終講評を待っています",
        ] {
            assert!(texts.iter().any(|t| t == want), "{want:?} in {texts:?}");
        }
        // Only the round still waiting says so.
        let waiting = texts
            .iter()
            .filter(|t| t.ends_with("の最終講評を待っています"))
            .count();
        assert_eq!(waiting, 1);
        let single = Competition::demo();
        let texts = texts_under(&single.tree, single.right_host);
        assert!(
            texts
                .iter()
                .any(|t| t == "#1 claude 93 pt · #2 codex 91 pt · #3 agy 89 pt")
        );
        assert!(!texts.iter().any(|t| t == "審判別スコア"));
    }

    #[test]
    fn the_progress_strip_has_a_chip_per_judge_and_the_verdict() {
        let mut screen = Competition::demo_panel();
        let mut text = TextStore::new(Default::default());
        screen.handle_action(Action::ToggleProgressDetails, &mut text);
        let texts = texts_under(&screen.tree, screen.progress_host);
        for want in [
            "● 採点 3/3",
            "リード審判 · claude",
            "審判 2 · codex",
            "審判 3 · agy",
            "リード審判 · claude の講評",
        ] {
            assert!(texts.iter().any(|t| t == want), "{want:?} in {texts:?}");
        }

        // Mid-scoring: judge-2 failed, judge-3 is still out.
        let mut session = crate::demo::panel_session();
        let last = session.rounds.len() - 1;
        let round = &mut session.rounds[last];
        round.verdict_brief = None;
        round.outcome = None;
        round
            .scorecards
            .retain(|judge, _| judge.as_str() == JUDGE_ID);
        round.co_judge_briefs[0].receipt.replied = None;
        round.co_judge_briefs[0].receipt.failed = Some("返答がありません".into());
        round.co_judge_briefs[1].receipt.replied = None;
        let mut screen =
            Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        screen.handle_action(Action::ToggleProgressDetails, &mut text);
        let texts = texts_under(&screen.tree, screen.progress_host);
        for want in ["● 採点 1/3", "✗ 審判 2 · codex: 返答がありません"] {
            assert!(texts.iter().any(|t| t == want), "{want:?} in {texts:?}");
        }
        assert!(!texts.iter().any(|t| t == "リード審判 · claude の講評"));
        // The retry button is offered for the failed judge.
        assert!(actions(&screen).contains(&Action::Retry));

        let mut single = Competition::demo();
        single.handle_action(Action::ToggleProgressDetails, &mut text);
        let texts = texts_under(&single.tree, single.progress_host);
        let judges: Vec<&String> = texts.iter().filter(|t| t.starts_with("審判")).collect();
        assert_eq!(judges, ["審判 · claude"]);
    }

    #[test]
    fn a_tie_the_verdict_breaks_shows_its_winner_first() {
        use competition::model::aggregate;
        use competition::model::reduce::{Event, apply};
        // Every judge scores claude and agy 90 in the last round, ranking
        // claude first; the lead's verdict names agy.
        let mut session = crate::demo::panel_session();
        let last = session.rounds.len();
        for card in session.rounds[last - 1].scorecards.values_mut() {
            for (part, ev) in &mut card.evaluations {
                ev.score = if part.as_str() == "codex" { 80 } else { 90 };
            }
            card.ranking = ["claude", "agy", "codex"].map(PartId::new).to_vec();
        }
        let cards = &session.rounds[last - 1].scorecards;
        let combined = aggregate::combine(&session, last as RoundNo, cards);
        assert_eq!(combined.ranking[0].as_str(), "claude");
        session.rounds[last - 1].outcome = Some(combined);
        apply(
            &mut session,
            &[Event::VerdictAccepted {
                round: last as RoundNo,
                winner: PartId::new("agy"),
                final_verdict: "agy breaks the tie.".into(),
            }],
        )
        .unwrap();
        let outcome = session.rounds[last - 1].outcome.as_ref().unwrap();
        assert_eq!(outcome.ranking, ["agy", "claude", "codex"].map(PartId::new));

        let report = export::result_markdown(&session);
        assert!(report.contains("1. **agy** 🏆"), "{report}");
        assert!(report.contains("2. **claude** — "), "{report}");
        let screen = Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        let texts = texts_under(&screen.tree, screen.left_host);
        for want in ["#1 agy", "#2 claude", "#3 codex"] {
            assert!(texts.iter().any(|t| t == want), "{want:?} in {texts:?}");
        }
        let winner = texts.iter().position(|t| t == "#1 agy").unwrap();
        assert_eq!(texts[winner + 1], "優勝", "{texts:?}");
        assert_eq!(
            texts.iter().filter(|t| *t == "優勝").count(),
            1,
            "{texts:?}"
        );
    }

    #[test]
    fn a_verdict_the_competition_ended_without_is_not_awaited() {
        use competition::model::reduce::{Event, apply};
        let winner = PartId::new("claude");
        for (how, batch) in [
            ("終了", vec![Event::SessionClosed]),
            (
                "a winner chosen by hand",
                vec![Event::WinnerSelected { winner }, Event::SessionClosed],
            ),
        ] {
            // Every judge scored, the verdict asked of the lead, then ended.
            let mut session = crate::demo::panel_session();
            apply(&mut session, &batch).unwrap();
            let screen =
                Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
            let right = texts_under(&screen.tree, screen.right_host);
            assert!(
                !right
                    .iter()
                    .any(|t| t.ends_with("の最終講評を待っています")),
                "{how}: {right:?}"
            );
            // The lead's card shows its scorecard, not the verdict it
            // will not write.
            let left = texts_under(&screen.tree, screen.left_host);
            assert!(left.iter().any(|t| t == "R6 提出済"), "{how}: {left:?}");
            assert!(!left.iter().any(|t| t == "R6 待機中"), "{how}: {left:?}");
            let progress = texts_under(&screen.tree, screen.progress_host);
            assert!(
                !progress.iter().any(|t| t == "リード審判 · claude の講評"),
                "{how}: {progress:?}"
            );
        }
    }

    #[test]
    fn an_intervention_in_a_deciding_round_reaches_the_leads_verdict_brief() {
        let ids = |v: &[&str]| v.iter().map(|x| PartId::new(*x)).collect::<Vec<_>>();
        let next = "追加指示は次のラウンドのブリーフで宛先パネルに届きます（他パネルへの個別指示はブラインド維持）";
        let verdict = "追加指示はこのラウンドでこのあと出る最終講評のブリーフでリード審判に届きます。延長した場合は次のラウンドのブリーフで宛先パネルに届きます";
        let verdict_too = "追加指示は宛先にリード審判がいなくても、このラウンドでこのあと出る最終講評のブリーフでリード審判に届きます。延長した場合は次のラウンドのブリーフで宛先パネルに届きます";
        let early_close =
            "追加指示はこのラウンドでこのあと出る最終講評のブリーフでリード審判に届きます";
        // The last round, being scored, its verdict brief not issued yet.
        let mut session = crate::demo::panel_session();
        let last = session.rounds.len() - 1;
        session.rounds[last].verdict_brief = None;
        for to in [
            ids(&[]),
            ids(&["judge"]),
            ids(&["judge", "judge-2", "judge-3"]),
        ] {
            assert_eq!(composer::hint(&session, &to), verdict, "{to:?}");
        }
        // The verdict brief carries every intervention, whatever its
        // addressees: one to co-judges or contestants reaches them next
        // round, and the lead now. Nothing claims blindness.
        for to in [
            ids(&["judge-2"]),
            ids(&["judge-2", "judge-3"]),
            ids(&["claude"]),
            ids(&["claude", "judge-3"]),
        ] {
            assert_eq!(composer::hint(&session, &to), verdict_too, "{to:?}");
        }
        assert!(!verdict.contains("ブラインド") && !verdict_too.contains("ブラインド"));
        // The last round has no next round unless extended: delivery to the
        // lead is stated as certain, to the recipients as conditional.
        for hint in [verdict, verdict_too] {
            assert!(
                hint.contains("最終講評のブリーフでリード審判に届きます"),
                "{hint}"
            );
            assert!(
                hint.contains("延長した場合は次のラウンドのブリーフで宛先パネルに届きます"),
                "{hint}"
            );
        }

        // A round before the last: the next round's briefs, until the
        // lead's scorecard closes the competition. Closed early, it cannot
        // be extended: there is no next round, so whoever it is addressed
        // to, it reaches only the lead's verdict brief.
        let mut early = session.clone();
        early.max_rounds = Some(last as RoundNo + 3);
        assert_eq!(composer::hint(&early, &ids(&["judge"])), next);
        assert_eq!(composer::hint(&early, &ids(&["judge-2"])), next);
        early.rounds[last]
            .scorecards
            .get_mut(&PartId::new(JUDGE_ID))
            .unwrap()
            .close = true;
        let every = [
            ids(&[]),
            ids(&["judge"]),
            ids(&["judge", "judge-2", "judge-3"]),
            ids(&["judge-2"]),
            ids(&["claude"]),
            ids(&["claude", "judge-3"]),
        ];
        for to in &every {
            assert_eq!(composer::hint(&early, to), early_close, "{to:?}");
        }
        // Without a round limit, the lead's close is the only end either.
        let mut unlimited = early.clone();
        unlimited.max_rounds = None;
        for to in &every {
            assert_eq!(composer::hint(&unlimited, to), early_close, "{to:?}");
        }
        assert!(!early_close.contains("次のラウンド"));

        // Before judging, and once the verdict brief is out, it is not.
        let mut competing = session.clone();
        competing.rounds[last].phase = Phase::Competing;
        assert_eq!(composer::hint(&competing, &[]), next);
        assert_eq!(composer::hint(&crate::demo::panel_session(), &[]), next);

        // A single judge's hint is as it was, in its deciding round too.
        let mut single = crate::demo::session();
        let last_single = single.rounds.len() - 1;
        single.max_rounds = Some(single.rounds.len() as RoundNo);
        single.rounds[last_single].phase = Phase::Judging;
        assert_eq!(composer::hint(&single, &[]), next);
        assert_eq!(composer::hint(&single, &ids(&["judge"])), next);
        assert_eq!(composer::hint(&single, &ids(&["claude"])), next);

        // On screen, the hint follows the chosen recipients.
        let mut text = TextStore::new(Default::default());
        let mut screen =
            Competition::build(Source::Demo, Link::Live, Some(Arc::new(session)), None);
        screen.prepare(VIEW, &mut text);
        let hint = |screen: &Competition| {
            screen
                .tree
                .get::<Label>(screen.composer.hint)
                .unwrap()
                .text()
                .to_owned()
        };
        assert_eq!(hint(&screen), verdict, "全員");
        let popup = screen.composer.recipients;
        for want in [verdict, verdict, verdict_too] {
            // 審判全員, 審判 (Judge), then judge-2.
            press_down(&mut screen, popup, &mut text);
            assert_eq!(hint(&screen), want);
        }
    }

    #[test]
    fn interventions_go_to_one_judge_or_every_judge() {
        let ids = |to: &[PartId]| to.iter().map(PartId::to_string).collect::<Vec<_>>();
        let panel = crate::demo::panel_session();
        let choices: Vec<(String, Vec<String>)> = composer::choices(&panel)
            .into_iter()
            .map(|(label, to)| (label, ids(&to)))
            .collect();
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            choices,
            [
                ("全員".to_owned(), s(&[])),
                ("審判全員".to_owned(), s(&["judge", "judge-2", "judge-3"])),
                ("審判 (Judge)".to_owned(), s(&["judge"])),
                ("審判 2 (judge-2)".to_owned(), s(&["judge-2"])),
                ("審判 3 (judge-3)".to_owned(), s(&["judge-3"])),
                ("claude".to_owned(), s(&["claude"])),
                ("codex".to_owned(), s(&["codex"])),
                ("agy".to_owned(), s(&["agy"])),
            ]
        );
        // A single judge's choices are as they were.
        let single: Vec<String> = composer::choices(&crate::demo::session())
            .into_iter()
            .map(|(label, _)| label)
            .collect();
        assert_eq!(single, ["全員", "審判 (Judge)", "claude", "codex", "agy"]);

        // Sent from the composer, to every judge and then to judge-2.
        let (channel, link) = Channel::fake();
        let mut screen = Competition::live(channel, installed_all());
        let mut text = TextStore::new(Default::default());
        link.snapshots
            .send(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(panel)),
                artifact_root: None,
                generation: 0,
            })
            .unwrap();
        screen.poll_live(&mut text);
        for (index, want) in [
            (1, vec!["judge", "judge-2", "judge-3"]),
            (3, vec!["judge-2"]),
        ] {
            let popup = screen.composer.recipients;
            screen
                .tree
                .update::<noa_gpui_core::widgets::PopUpButton, _>(popup, |p, cx| {
                    p.set_selected(cx, index)
                });
            let area = screen.composer.area;
            screen
                .tree
                .update::<noa_gpui_core::widgets::TextArea, _>(area, |a, cx| {
                    a.set_text(cx, "採点基準を揃えてください")
                });
            screen.handle_action(Action::Send, &mut text);
            let sent: Vec<Vec<String>> = commands(&link)
                .into_iter()
                .filter_map(|cmd| match cmd {
                    Command::Intervene { to, .. } => Some(ids(&to)),
                    _ => None,
                })
                .collect();
            assert_eq!(sent, [s(&want)]);
        }
    }

    // ---- 「自動で割り当て」 (docs/specs/auto-assign.md, unit U5) ----

    use competition::auto_assign::{
        self as assign, Assignment, AutoRecord, Cancel, Job, Pick, PlanError, Planning, RawPick,
        Request,
    };
    use std::cell::RefCell;
    use std::rc::Rc;

    /// A planner run the screen asked for: its job, where its result goes,
    /// and the flag it is told to stop by.
    struct Planned {
        job: Job,
        reply: std::sync::mpsc::Sender<Result<Assignment, PlanError>>,
        cancel: Cancel,
    }

    type Queue = Rc<RefCell<Vec<Planned>>>;

    /// Swaps the screen's planner for one that runs nothing: each run is
    /// queued for the test to answer.
    fn fake_planner(screen: &mut Competition) -> Queue {
        let queue: Queue = Rc::default();
        let runs = Rc::clone(&queue);
        screen.auto.spawn = Box::new(move |job, _wake| {
            let (reply, rx) = std::sync::mpsc::channel();
            let cancel = Cancel::default();
            runs.borrow_mut().push(Planned {
                job,
                reply,
                cancel: Arc::clone(&cancel),
            });
            Planning { rx, cancel }
        });
        queue
    }

    const REQUEST: &str = "コーヒー焙煎所の LP を作る";

    fn set_request(screen: &mut Competition, request: &str, text: &mut TextStore) {
        let request = request.to_owned();
        let area = screen.start.request;
        screen
            .tree
            .update::<noa_gpui_core::widgets::TextArea, _>(area, |a, cx| a.set_text(cx, request));
        screen.rebuild(text);
    }

    /// A live screen with `kinds` installed, a request typed and a fake
    /// planner.
    fn auto_screen(kinds: &[AgentKind]) -> (Competition, crate::live::FakeLink, Queue, TextStore) {
        let (mut screen, link, tx, mut text) = live_pending();
        let queue = fake_planner(&mut screen);
        report(&mut screen, &tx, found(kinds), &mut text);
        set_request(&mut screen, REQUEST, &mut text);
        (screen, link, queue, text)
    }

    /// [`auto_screen`] with claude and codex, two judges (claude, claude)
    /// and three contestants (claude, codex, codex).
    fn five_rows() -> (Competition, crate::live::FakeLink, Queue, TextStore) {
        let (mut screen, link, queue, mut text) =
            auto_screen(&[AgentKind::Claude, AgentKind::Codex]);
        screen.handle_action(Action::AddJudgeRow, &mut text);
        screen.handle_action(Action::AddPanelRow, &mut text);
        let form = start::read(&screen.tree, &screen.start);
        assert_eq!(
            kinds_of(&form.judges()),
            [AgentKind::Claude, AgentKind::Claude]
        );
        assert_eq!(
            kinds_of(&form.panel),
            [AgentKind::Claude, AgentKind::Codex, AgentKind::Codex]
        );
        (screen, link, queue, text)
    }

    type Answer<'a> = (&'a str, &'a str, Option<&'a str>, Option<&'a str>);

    /// What the planner answers for [`five_rows`].
    const FIVE: [Answer<'static>; 5] = [
        ("judge-1", "claude", Some("opus"), Some("high")),
        ("judge-2", "codex", Some("gpt-6.2-sol"), Some("xhigh")),
        ("contestant-1", "codex", Some("gpt-6.2-astra"), None),
        ("contestant-2", "claude", Some("sonnet"), Some("medium")),
        ("contestant-3", "claude", None, None),
    ];

    fn on(kind: AgentKind, model: Option<&str>, effort: Option<&str>) -> AgentChoice {
        AgentChoice {
            kind,
            setup: AgentSetup {
                model: model.map(Into::into),
                effort: effort.map(Into::into),
            },
        }
    }

    fn reason(slot: &str) -> String {
        format!("{slot} にはこの組み合わせが向いています")
    }

    /// Answers the oldest queued run with `picks`, through the shared
    /// validation and the widget's own check, and lets the screen take it.
    /// The run's request comes back.
    fn answer(
        screen: &mut Competition,
        queue: &Queue,
        picks: &[Answer<'_>],
        text: &mut TextStore,
    ) -> Request {
        let Planned { job, reply, .. } = queue.borrow_mut().remove(0);
        let request = (job.request)();
        let raw = picks
            .iter()
            .map(|(slot, agent, model, effort)| RawPick {
                slot: (*slot).into(),
                agent: (*agent).into(),
                model: model.map(Into::into),
                effort: effort.map(Into::into),
                reason: reason(slot),
            })
            .collect();
        let assignment = assign::validate(raw, &request, &job.planner, &*job.check)
            .unwrap_or_else(|e| panic!("{e:?}"));
        reply.send(Ok(assignment)).unwrap();
        screen.poll_live(text);
        request
    }

    /// Fails the oldest queued run with `error`.
    fn fail(screen: &mut Competition, queue: &Queue, error: PlanError, text: &mut TextStore) {
        let Planned { reply, .. } = queue.borrow_mut().remove(0);
        reply.send(Err(error)).unwrap();
        screen.poll_live(text);
    }

    fn auto_notes(screen: &Competition) -> Vec<String> {
        texts_under(&screen.tree, screen.start.auto_note)
    }

    const HEADING: &str = "自動割り当て（claude (sonnet · medium) が決定）— 内容を確認して「コンペティションを開始」を押してください";

    #[test]
    fn the_auto_assign_pull_down_offers_only_installed_planners() {
        // Waiting for the installed check: nothing to pick.
        let (mut screen, _link, tx, mut text) = live_pending();
        let _queue = fake_planner(&mut screen);
        assert!(!screen.tree.is_enabled(screen.auto.menu));
        assert!(screen.auto.planner_agents().is_empty());
        report(
            &mut screen,
            &tx,
            found(&[AgentKind::Codex, AgentKind::Agy]),
            &mut text,
        );
        assert_eq!(screen.auto.planner_agents(), ["codex"]);
        // No request yet: nothing to assign by, and the note says so.
        assert!(!screen.tree.is_enabled(screen.auto.menu));
        assert_eq!(auto_notes(&screen), ["依頼内容を入力してください"]);
        // Typing one turns it on.
        let area = screen.start.request;
        screen.tree.set_focus(Some(area));
        screen.dispatch(noa_gpui_core::Event::Text("LP".into()), &mut text);
        assert!(screen.tree.is_enabled(screen.auto.menu));
        assert!(auto_notes(&screen).is_empty());

        let (screen, _link, _queue, _text) = auto_screen(&AgentKind::ALL);
        assert_eq!(screen.auto.planner_agents(), ["claude", "codex"]);
        assert!(screen.tree.is_enabled(screen.auto.menu));

        // agy is never a planner.
        let (screen, _link, _queue, _text) = auto_screen(&[AgentKind::Agy]);
        assert!(screen.auto.planner_agents().is_empty());
        assert!(!screen.tree.is_enabled(screen.auto.menu));
        assert_eq!(
            auto_notes(&screen),
            ["自動割り当てに使えるエージェントがインストールされていません"]
        );
    }

    #[test]
    fn an_assignment_fills_every_judge_and_contestant_and_shows_each_reason() {
        let (mut screen, _link, queue, mut text) = five_rows();
        let menu = screen.auto.menu;
        screen.handle_action(Action::AutoAssign(0), &mut text);
        assert!(screen.auto.running());
        assert!(screen.tree.is_hidden(menu));
        assert!(!screen.tree.is_hidden(screen.auto.cancel));
        assert!(
            texts_under(&screen.tree, screen.start.auto_host)
                .contains(&"claude が割り当てを決めています…".to_owned())
        );
        assert_eq!(queue.borrow()[0].job.planner.agent, "claude");
        // The form stays editable while planning.
        assert!(screen.tree.is_enabled(screen.start.start_button));
        // The widget's own check is the one the start makes.
        let bad = Pick {
            slot: "judge-1".into(),
            agent: "claude".into(),
            model: Some("-rm".into()),
            effort: None,
            reason: "x".into(),
        };
        let why = (queue.borrow()[0].job.check)(&bad).unwrap_err();
        assert!(why.contains("のモデル名"), "{why}");

        let request = answer(&mut screen, &queue, &FIVE, &mut text);
        assert_eq!(request.widget, "competition");
        assert_eq!(
            request.run,
            "agents compete blind on the same task and judges score them"
        );
        let slots: Vec<(&str, &str)> = request
            .slots
            .iter()
            .map(|s| (s.id.as_str(), s.role.as_str()))
            .collect();
        assert_eq!(
            slots,
            [
                (
                    "judge-1",
                    "lead judge: scores every round, decides early finish and writes the final review"
                ),
                ("judge-2", "co-judge: scores every round"),
                (
                    "contestant-1",
                    "contestant: does the task blind, competing with the others"
                ),
                (
                    "contestant-2",
                    "contestant: does the task blind, competing with the others"
                ),
                (
                    "contestant-3",
                    "contestant: does the task blind, competing with the others"
                ),
            ]
        );
        let agents: Vec<&str> = request
            .candidates
            .iter()
            .map(|c| c.agent.as_str())
            .collect();
        assert_eq!(agents, ["claude", "codex"]);
        assert_eq!(request.candidates[1].models, AgentKind::Codex.models());
        assert!(request.content.contains(REQUEST), "{}", request.content);

        let form = start::read(&screen.tree, &screen.start);
        assert_eq!(
            form.judges(),
            [
                on(AgentKind::Claude, Some("opus"), Some("high")),
                on(AgentKind::Codex, Some("gpt-6.2-sol"), Some("xhigh")),
            ]
        );
        assert_eq!(
            form.panel,
            [
                on(AgentKind::Codex, Some("gpt-6.2-astra"), None),
                on(AgentKind::Claude, Some("sonnet"), Some("medium")),
                on(AgentKind::Claude, None, None),
            ]
        );
        assert_eq!(
            auto_notes(&screen),
            [
                HEADING.to_owned(),
                format!("審判 1: claude (opus · high) — {}", reason("judge-1")),
                format!(
                    "審判 2: codex (gpt-6.2-sol · xhigh) — {}",
                    reason("judge-2")
                ),
                format!(
                    "参加者 1: codex (gpt-6.2-astra) — {}",
                    reason("contestant-1")
                ),
                format!(
                    "参加者 2: claude (sonnet · medium) — {}",
                    reason("contestant-2")
                ),
                format!("参加者 3: claude — {}", reason("contestant-3")),
            ]
        );
        assert!(!screen.auto.running());
        assert!(!screen.tree.is_hidden(screen.auto.menu));
        // Each row's controls are the filled kind's: codex's efforts here.
        let effort = screen.co_judge_effort_items();
        assert_eq!(effort, AgentKind::Codex.efforts().len() + 1);
    }

    impl Competition {
        /// How many entries the second judge's effort menu has.
        fn co_judge_effort_items(&mut self) -> usize {
            let effort = self.start.co_judges[0].setup.effort;
            let mut text = TextStore::new(Default::default());
            menu_len(self, effort, &mut text)
        }
    }

    #[test]
    fn a_failed_assignment_leaves_the_form_and_names_its_cause() {
        let (mut screen, link, queue, mut text) = five_rows();
        let before = start::read(&screen.tree, &screen.start);
        screen.handle_action(Action::AutoAssign(1), &mut text);
        assert_eq!(queue.borrow()[0].job.planner.agent, "codex");
        fail(
            &mut screen,
            &queue,
            PlanError::Exit {
                code: Some(2),
                stderr_tail: "warming up\nnot logged in\n".into(),
            },
            &mut text,
        );
        assert_eq!(start::read(&screen.tree, &screen.start), before);
        assert_eq!(
            auto_notes(&screen),
            [
                "自動割り当てに失敗しました: codex (gpt-6.2-sol · medium) が終了コード 2 で終了しました（not logged in）。手動で選ぶか、別のエージェントで決めてください"
            ]
        );
        // An invalid answer is a failure too: nothing of it reaches the form.
        screen.handle_action(Action::AutoAssign(0), &mut text);
        let Planned { job, reply, .. } = queue.borrow_mut().remove(0);
        let request = (job.request)();
        let raw = vec![RawPick {
            slot: "judge-1".into(),
            agent: "claude".into(),
            model: Some("opus-9".into()),
            effort: None,
            reason: "x".into(),
        }];
        let error = assign::validate(raw, &request, &job.planner, &*job.check).unwrap_err();
        reply.send(Err(error)).unwrap();
        screen.poll_live(&mut text);
        assert_eq!(start::read(&screen.tree, &screen.start), before);
        let notes = auto_notes(&screen);
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].starts_with(
                "自動割り当てに失敗しました: claude (sonnet · medium) の割り当てが不正です: "
            ),
            "{notes:?}"
        );
        // A cancelled run says nothing, and nothing was started.
        screen.handle_action(Action::AutoAssign(0), &mut text);
        screen.handle_action(Action::CancelAutoAssign, &mut text);
        assert!(
            queue.borrow()[0]
                .cancel
                .load(std::sync::atomic::Ordering::Acquire)
        );
        assert!(auto_notes(&screen).is_empty());
        assert!(commands(&link).is_empty());
    }

    #[test]
    fn an_assignment_for_rows_changed_meanwhile_is_not_applied() {
        const CHANGED: &str = "割り当て中にエージェントの選択が変わったため反映しませんでした。もう一度「自動で割り当て」を押してください";
        // A row's kind changed by hand.
        let (mut screen, _link, queue, mut text) = five_rows();
        screen.handle_action(Action::AutoAssign(0), &mut text);
        let row = screen.start.panel[0].kind;
        press_down(&mut screen, row, &mut text);
        let edited = start::read(&screen.tree, &screen.start);
        assert_eq!(edited.panel[0].kind, AgentKind::Codex);
        answer(&mut screen, &queue, &FIVE, &mut text);
        assert_eq!(start::read(&screen.tree, &screen.start), edited);
        assert_eq!(auto_notes(&screen), [CHANGED]);

        // A row removed and another added: the same choices, other rows.
        let (mut screen, _link, queue, mut text) = five_rows();
        screen.handle_action(Action::AutoAssign(0), &mut text);
        screen.handle_action(Action::RemovePanelRow(2), &mut text);
        screen.handle_action(Action::AddPanelRow, &mut text);
        let edited = start::read(&screen.tree, &screen.start);
        answer(&mut screen, &queue, &FIVE, &mut text);
        assert_eq!(start::read(&screen.tree, &screen.start), edited);
        assert_eq!(auto_notes(&screen), [CHANGED]);
    }

    /// The whole `Command::Start` after a fill: rows still as filled are
    /// recorded with their reasons, by row (a removed row's slot is
    /// overridden; the rows after it keep theirs), and rows changed by hand
    /// are overridden.
    #[test]
    fn the_start_records_the_rows_still_as_filled_and_the_overridden_slots() {
        let (mut screen, link, queue, mut text) = five_rows();
        screen.handle_action(Action::AutoAssign(0), &mut text);
        answer(&mut screen, &queue, &FIVE, &mut text);
        // contestant-1's row goes; judge-2's kind is changed by hand.
        screen.handle_action(Action::RemovePanelRow(0), &mut text);
        // codex → claude, one up its menu.
        let judge_2 = screen.start.co_judges[0].kind;
        screen.tree.set_focus(Some(judge_2));
        screen.dispatch(
            noa_gpui_core::Event::KeyDown {
                key: noa_gpui_core::Key::ArrowUp,
                modifiers: Default::default(),
            },
            &mut text,
        );
        let notes = auto_notes(&screen);
        assert!(notes[2].ends_with("（手動で変更）"), "{notes:?}");
        assert!(notes[3].ends_with("（手動で変更）"), "{notes:?}");
        assert!(!notes[1].ends_with("（手動で変更）"), "{notes:?}");
        assert!(!notes[4].ends_with("（手動で変更）"), "{notes:?}");

        screen.handle_action(Action::Start, &mut text);
        let sent = commands(&link);
        assert_eq!(sent.len(), 1);
        let Command::Start {
            auto: Some(record), ..
        } = &sent[0]
        else {
            panic!("{sent:?}");
        };
        let pick = |i: usize| {
            let (slot, agent, model, effort) = FIVE[i];
            Pick {
                slot: slot.into(),
                agent: agent.into(),
                model: model.map(Into::into),
                effort: effort.map(Into::into),
                reason: reason(slot),
            }
        };
        let judge_2 = start::read(&screen.tree, &screen.start).co_judges[0].clone();
        assert_eq!(judge_2.kind, AgentKind::Claude);
        assert_eq!(
            sent[0],
            Command::Start {
                request: REQUEST.into(),
                workdir: None,
                max_rounds: Some(competition::model::types::DEFAULT_MAX_ROUNDS),
                reveal_interval: competition::model::types::DEFAULT_REVEAL_INTERVAL,
                judges: vec![on(AgentKind::Claude, Some("opus"), Some("high")), judge_2],
                panel: vec![
                    on(AgentKind::Claude, Some("sonnet"), Some("medium")),
                    on(AgentKind::Claude, None, None),
                ],
                auto: Some(AutoRecord {
                    planner: "claude (sonnet · medium)".into(),
                    at: record.at,
                    picks: vec![pick(0), pick(3), pick(4)],
                    overridden: vec!["judge-2".into(), "contestant-1".into()],
                }),
            }
        );
        assert!(record.at > 0);
    }

    #[test]
    fn a_start_without_an_assignment_or_after_a_new_form_records_none() {
        let (mut screen, link, queue, mut text) =
            auto_screen(&[AgentKind::Claude, AgentKind::Codex]);
        let starts = |link: &crate::live::FakeLink| -> Vec<Command> {
            commands(link)
                .into_iter()
                .filter(|c| matches!(c, Command::Start { .. }))
                .collect()
        };
        screen.handle_action(Action::Start, &mut text);
        let sent = starts(&link);
        assert!(
            matches!(&sent[..], [Command::Start { auto: None, .. }]),
            "{sent:?}"
        );
        // A fill, then a clean form: the lead's row is the same row, but the
        // form is new and staffed by hand.
        screen.handle_action(Action::AutoAssign(0), &mut text);
        answer(
            &mut screen,
            &queue,
            &[
                ("judge-1", "claude", None, None),
                ("contestant-1", "claude", None, None),
                ("contestant-2", "codex", None, None),
            ],
            &mut text,
        );
        screen.handle_action(Action::NewCompetition, &mut text);
        assert!(
            auto_notes(&screen)
                .iter()
                .all(|n| !n.starts_with("自動割り当て（"))
        );
        set_request(&mut screen, REQUEST, &mut text);
        screen.handle_action(Action::Start, &mut text);
        let sent = starts(&link);
        assert!(
            matches!(&sent[..], [Command::Start { auto: None, .. }]),
            "{sent:?}"
        );
    }

    /// Empties `field` and types `typed` into it, key by key, so each edit
    /// reaches the screen as the person's would.
    fn retype(screen: &mut Competition, field: WidgetId, typed: &str, text: &mut TextStore) {
        screen.tree.set_focus(Some(field));
        let erase = screen
            .tree
            .get::<noa_gpui_core::widgets::TextField>(field)
            .map_or(0, |f| f.text().chars().count());
        for _ in 0..erase {
            screen.dispatch(
                noa_gpui_core::Event::KeyDown {
                    key: noa_gpui_core::Key::Backspace,
                    modifiers: Default::default(),
                },
                text,
            );
        }
        if !typed.is_empty() {
            screen.dispatch(noa_gpui_core::Event::Text(typed.into()), text);
        }
        let form = start::read(&screen.tree, &screen.start);
        assert_eq!(form.workdir, typed);
    }

    #[test]
    fn the_start_note_tells_an_empty_field_from_a_wrong_one() {
        let mut screen = Competition::demo_start();
        let mut text = TextStore::new(Default::default());
        screen.prepare(VIEW, &mut text);
        let workdir = screen.start.workdir;
        retype(&mut screen, workdir, "relative/dir", &mut text);
        set_request(&mut screen, "", &mut text);
        let note = texts_under(&screen.tree, screen.start.note);
        let at = |line: &str| {
            note.iter()
                .position(|t| t == line)
                .unwrap_or_else(|| panic!("{line:?} in {note:?}"))
        };
        let request = at("依頼内容を入力してください");
        let workdir = at("relative/dir は絶対パスではありません");
        assert_eq!(note[request - 1], start::MISSING, "{note:?}");
        assert_eq!(note[workdir - 1], start::INVALID, "{note:?}");
        assert_eq!(
            note.iter().filter(|t| *t == start::MISSING).count(),
            1,
            "{note:?}"
        );
    }

    /// Whether the pull-down is on, and the auto note.
    fn auto_control(screen: &Competition) -> (bool, Vec<String>) {
        (screen.tree.is_enabled(screen.auto.menu), auto_notes(screen))
    }

    #[test]
    fn an_unreadable_workdir_turns_the_pull_down_off_until_it_is_fixed() {
        const RELATIVE: &str = "foo は絶対パスではありません";
        let (mut screen, _link, queue, mut text) = auto_screen(&[AgentKind::Claude]);
        let field = screen.start.workdir;
        assert_eq!(auto_control(&screen), (true, vec![]));
        // A relative path: off, with the start's own message.
        retype(&mut screen, field, "foo", &mut text);
        assert_eq!(auto_control(&screen), (false, vec![RELATIVE.to_owned()]));
        // Asked anyway: no planner, and the message once.
        screen.handle_action(Action::AutoAssign(0), &mut text);
        assert!(queue.borrow().is_empty());
        assert_eq!(auto_control(&screen), (false, vec![RELATIVE.to_owned()]));
        // Cleared: on again, nothing left over.
        retype(&mut screen, field, "", &mut text);
        assert_eq!(auto_control(&screen), (true, vec![]));

        // A folder that is not there, then made: on again once it is.
        let root = temp_root("auto-workdir");
        let path = root.to_str().unwrap().to_owned();
        retype(&mut screen, field, &path, &mut text);
        assert_eq!(
            auto_control(&screen),
            (false, vec![format!("{path} はディレクトリではありません")])
        );
        std::fs::create_dir_all(&root).unwrap();
        retype(&mut screen, field, "", &mut text);
        retype(&mut screen, field, &path, &mut text);
        assert_eq!(auto_control(&screen), (true, vec![]));
        // The planner runs there.
        screen.handle_action(Action::AutoAssign(0), &mut text);
        assert_eq!(queue.borrow()[0].job.cwd, root);

        // A planner's failure gives way to the form's message, and fixing
        // the form leaves neither.
        fail(&mut screen, &queue, PlanError::Timeout(180), &mut text);
        let (on, notes) = auto_control(&screen);
        assert!(on);
        assert!(
            matches!(&notes[..], [n] if n.starts_with("自動割り当てに失敗しました: ")),
            "{notes:?}"
        );
        retype(&mut screen, field, "foo", &mut text);
        assert_eq!(auto_control(&screen), (false, vec![RELATIVE.to_owned()]));
        retype(&mut screen, field, &path, &mut text);
        assert_eq!(auto_control(&screen), (true, vec![]));

        // An empty request asked anyway: its message once, gone once one
        // is typed.
        set_request(&mut screen, "", &mut text);
        screen.handle_action(Action::AutoAssign(0), &mut text);
        assert_eq!(
            auto_control(&screen),
            (false, vec!["依頼内容を入力してください".to_owned()])
        );
        set_request(&mut screen, REQUEST, &mut text);
        assert_eq!(auto_control(&screen), (true, vec![]));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_later_planning_run_keeps_the_applied_assignment_until_the_start() {
        let (mut screen, link, queue, mut text) = five_rows();
        screen.handle_action(Action::AutoAssign(0), &mut text);
        answer(&mut screen, &queue, &FIVE, &mut text);
        let filled = start::read(&screen.tree, &screen.start);
        // A second run fails: the block of the first stays, with the cause.
        screen.handle_action(Action::AutoAssign(1), &mut text);
        assert!(auto_notes(&screen).contains(&HEADING.to_owned()));
        fail(&mut screen, &queue, PlanError::Timeout(180), &mut text);
        let notes = auto_notes(&screen);
        assert!(notes[0].contains("180 秒以内に"), "{notes:?}");
        assert_eq!(notes[1], HEADING);
        // A third is cancelled; a fourth is still running at the start,
        // which stops it and records the first fill.
        screen.handle_action(Action::AutoAssign(0), &mut text);
        screen.handle_action(Action::CancelAutoAssign, &mut text);
        assert_eq!(auto_notes(&screen)[0], HEADING);
        screen.handle_action(Action::AutoAssign(0), &mut text);
        screen.handle_action(Action::Start, &mut text);
        let running = queue.borrow_mut().pop().unwrap();
        assert!(running.cancel.load(std::sync::atomic::Ordering::Acquire));
        assert!(!screen.auto.running());
        assert_eq!(start::read(&screen.tree, &screen.start), filled);
        let sent = commands(&link);
        let [
            Command::Start {
                auto: Some(record), ..
            },
        ] = &sent[..]
        else {
            panic!("{sent:?}");
        };
        assert_eq!(record.picks.len(), FIVE.len());
        assert!(record.overridden.is_empty());
        // Its late answer is not taken.
        let _ = running.reply.send(Err(PlanError::Timeout(1)));
        screen.poll_live(&mut text);
        assert_eq!(auto_notes(&screen)[0], HEADING);
    }

    #[test]
    fn planning_takes_focus_to_cancel_and_back_on_controls_made_once() {
        let (mut screen, _link, queue, mut text) = five_rows();
        let (menu, cancel) = (screen.auto.menu, screen.auto.cancel);
        screen.rebuild(&mut text);
        assert_eq!((screen.auto.menu, screen.auto.cancel), (menu, cancel));
        // Chosen from the keyboard: the menu opens, a rebuild comes in
        // meanwhile, and the choice still reaches the screen.
        screen.prepare(VIEW, &mut text);
        screen.tree.set_focus(Some(menu));
        let key = |screen: &mut Competition, key, text: &mut TextStore| {
            screen.dispatch(
                noa_gpui_core::Event::KeyDown {
                    key,
                    modifiers: Default::default(),
                },
                text,
            );
        };
        key(&mut screen, noa_gpui_core::Key::ArrowDown, &mut text);
        screen.rebuild(&mut text);
        screen.prepare(VIEW, &mut text);
        key(&mut screen, noa_gpui_core::Key::ArrowDown, &mut text);
        key(&mut screen, noa_gpui_core::Key::Enter, &mut text);
        assert_eq!(queue.borrow().len(), 1, "the choice was dropped");
        assert_eq!(queue.borrow()[0].job.planner.agent, "claude");
        assert_eq!(screen.tree.focused(), Some(cancel));
        screen.rebuild(&mut text);
        assert_eq!(screen.tree.focused(), Some(cancel));
        answer(&mut screen, &queue, &FIVE, &mut text);
        assert_eq!(screen.tree.focused(), Some(menu));
        // 中止 too gives the focus back.
        screen.handle_action(Action::AutoAssign(0), &mut text);
        assert_eq!(screen.tree.focused(), Some(cancel));
        screen.handle_action(Action::CancelAutoAssign, &mut text);
        assert_eq!(screen.tree.focused(), Some(menu));
        assert_eq!(screen.auto.menu, menu);
    }

    #[test]
    fn leaving_the_start_view_stops_the_planner() {
        let root = temp_root("auto-leave");
        let dir = stored_competition(&root);
        let (mut screen, _link, mut text) = live_on(&root);
        let queue = fake_planner(&mut screen);
        screen.poll_live(&mut text);
        set_request(&mut screen, REQUEST, &mut text);
        screen.handle_action(Action::AutoAssign(0), &mut text);
        assert!(screen.auto.running());
        screen.handle_action(Action::OpenPast(dir.clone()), &mut text);
        assert!(screen.session.is_some());
        assert!(!screen.auto.running());
        assert!(
            queue.borrow()[0]
                .cancel
                .load(std::sync::atomic::Ordering::Acquire)
        );
        // Resuming one leaves too.
        screen.handle_action(Action::NewCompetition, &mut text);
        set_request(&mut screen, REQUEST, &mut text);
        screen.handle_action(Action::AutoAssign(0), &mut text);
        screen.handle_action(Action::ResumePast(dir), &mut text);
        assert!(!screen.auto.running());
        assert!(
            queue.borrow()[1]
                .cancel
                .load(std::sync::atomic::Ordering::Acquire)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_demo_starts_no_planner() {
        let mut screen = Competition::demo_start();
        let queue = fake_planner(&mut screen);
        let mut text = TextStore::new(Default::default());
        screen.rebuild(&mut text);
        assert!(!screen.tree.is_enabled(screen.auto.menu));
        screen.handle_action(Action::AutoAssign(0), &mut text);
        assert!(queue.borrow().is_empty());
        assert!(!screen.auto.running());
    }
}
