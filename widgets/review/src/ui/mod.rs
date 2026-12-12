//! The review window: reviewer cards | findings board, matrix or report |
//! finding thread, with a progress strip and a header above the center pane,
//! an intervention composer under it, and a start view before any session
//! exists.
//!
//! The screen holds no review state of its own: it draws the [`Session`] of
//! the latest [`Snapshot`] and sends [`Command`]s. What it keeps is view
//! state: the tab, the filters, the selected finding, the composer text.

mod auto;
mod board;
mod cards;
mod comparison;
mod composer;
mod fix;
mod layout;
mod matrix;
mod progress;
mod report;
mod start;
mod thread;

#[cfg(test)]
mod tests {
    use crate::live::TestSnapshot as Snapshot;
    include!("tests.rs");
}

#[cfg(test)]
mod timeline {
    use super::*;

    /// The header's tags and labels, in order.
    fn header_texts(screen: &Review) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![screen.header_host];
        while let Some(id) = stack.pop() {
            if let Some(tag) = screen.tree.get::<crate::chrome::tag::Tag>(id) {
                out.push(tag.text().to_owned());
            } else if let Some(label) = screen.tree.get::<Label>(id) {
                out.push(label.text().to_owned());
            }
            stack.extend(screen.tree.children(id).iter().rev());
        }
        out
    }

    fn offers_retry(screen: &Review) -> bool {
        screen
            .actions
            .iter()
            .any(|(_, a)| *a == Action::RetryTimeline)
    }

    /// The header's texts from the timeline label on: the label and what
    /// goes with it.
    fn timeline_texts(screen: &Review) -> Vec<String> {
        let texts = header_texts(screen);
        let at = texts.iter().position(|t| t.starts_with("タイムライン"));
        at.map_or_else(Vec::new, |at| texts[at..].iter().take(2).cloned().collect())
    }

    #[test]
    fn ac5_state_visible_in_the_header() {
        let cases: [(Status, &[&str], bool); 5] = [
            (Status::Pending, &["タイムライン: 投稿待ち"], false),
            (
                Status::Waiting {
                    why: "ボードに登録されていないため送れません".into(),
                },
                &[
                    "タイムライン: 投稿待ち",
                    "ボードに登録されていないため送れません",
                ],
                false,
            ),
            (
                Status::Published {
                    seq: 12,
                    post_id: "po-000000000000000c".into(),
                },
                &["タイムライン: 投稿済み #12"],
                false,
            ),
            (
                Status::Failed {
                    message: "busy".into(),
                },
                &["タイムライン: 投稿失敗（再試行）", "busy"],
                true,
            ),
            (Status::Idle, &[], false),
        ];
        for (status, texts, retry) in cases {
            let screen = Review::of_snapshot(Snapshot {
                link: Link::Live,
                session: Some(Arc::new(crate::demo::session())),
                reply_root: None,
                session_dir: None,
                origin: None,
                timeline: status.clone(),
                generation: 0,
            });
            let shown = timeline_texts(&screen);
            let shown: Vec<&str> = shown.iter().map(String::as_str).take(texts.len()).collect();
            assert_eq!(shown, texts, "{status:?}: {:?}", header_texts(&screen));
            if texts.is_empty() {
                assert!(timeline_texts(&screen).is_empty());
            }
            assert_eq!(offers_retry(&screen), retry, "{status:?}");
        }
    }

    /// A finished review opened from the list has no runner: it asks
    /// where its posts stand, shows the answer with 再試行 while they are
    /// not published, and 再試行 asks for that review's posts to be sent.
    /// What the review shown before had is not carried over.
    #[test]
    fn ac5_a_stored_review_shows_its_post_state_and_retries_it() {
        let mut text = TextStore::new(Default::default());
        let dir =
            std::env::temp_dir().join(format!("noa-review-stored-timeline-{}", std::process::id()));
        let review_dir = dir.join("reviews").join("rev-1");
        let batches = crate::demo::log();
        let mut store = store::Store::create(&review_dir, &batches[0]).unwrap();
        store.append_all(&batches[1..]).unwrap();
        drop(store);
        let (channel, link) = Channel::fake();
        let mut screen = Review::live(channel, std::sync::mpsc::channel().1);
        // What the review on screen before showed.
        screen.timeline = Status::Published {
            seq: 3,
            post_id: "po-0000000000000003".into(),
        };
        screen.show_stored_at(&review_dir, &mut text, None).unwrap();
        assert!(screen.read_only);
        assert!(timeline_texts(&screen).is_empty(), "nothing carried over");
        let asked: Vec<_> = link.commands.try_iter().collect();
        let (generation, _) = asked
            .iter()
            .find(|(_, c)| matches!(c, Command::StoredTimeline { .. }))
            .cloned()
            .expect("asked where its posts stand");
        assert!(asked.iter().any(|(_, c)| *c
            == Command::StoredTimeline {
                dir: review_dir.clone(),
                resend: false,
            }));

        // An answer about the review shown before is not this one's.
        link.timelines
            .send((generation - 1, Status::Pending))
            .unwrap();
        link.timelines
            .send((
                generation,
                Status::Failed {
                    message: "タイムラインが応答しません".into(),
                },
            ))
            .unwrap();
        screen.woken(&mut text);
        assert_eq!(
            timeline_texts(&screen),
            [
                "タイムライン: 投稿失敗（再試行）",
                "タイムラインが応答しません"
            ]
        );
        assert!(offers_retry(&screen));
        screen.handle_action(Action::RetryTimeline, &mut text);
        assert_eq!(
            link.commands.try_iter().map(|(_, c)| c).collect::<Vec<_>>(),
            [Command::StoredTimeline {
                dir: review_dir.clone(),
                resend: true,
            }]
        );

        // Staged and never answered: no runner sends it, so 再試行 does.
        link.timelines.send((generation, Status::Pending)).unwrap();
        screen.woken(&mut text);
        assert_eq!(timeline_texts(&screen)[0], "タイムライン: 投稿待ち");
        assert!(offers_retry(&screen));
        link.timelines
            .send((
                generation,
                Status::Published {
                    seq: 9,
                    post_id: "po-0000000000000009".into(),
                },
            ))
            .unwrap();
        screen.woken(&mut text);
        assert_eq!(timeline_texts(&screen), ["タイムライン: 投稿済み #9"]);
        assert!(!offers_retry(&screen));
        screen.handle_action(Action::ToggleSessionTools, &mut text);
        assert!(
            tests::labels_under(&screen.tree, screen.tools_host)
                .contains(&"postId po-0000000000000009".to_owned())
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod links_tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;

    use review::sibling::{self, Helper, Launcher};
    use review::task_links::LinkEvent;

    #[derive(Default)]
    struct RecordingLauncher(Vec<(Helper, Vec<OsString>)>);

    impl Launcher for RecordingLauncher {
        fn launch(&mut self, helper: Helper, args: Vec<OsString>) -> Result<(), String> {
            self.0.push((helper, args));
            Ok(())
        }
    }

    fn origin_button(screen: &Review) -> Option<WidgetId> {
        screen
            .actions
            .iter()
            .find_map(|(id, action)| (*action == Action::OpenOriginalTask).then_some(*id))
    }

    fn has_status_caption(screen: &Review, text: &str) -> bool {
        screen
            .tree
            .children(screen.status_trailing)
            .iter()
            .any(|&id| {
                screen
                    .tree
                    .get::<Label>(id)
                    .is_some_and(|label| label.text() == text)
            })
    }

    #[test]
    fn links_ac5_live_and_stored_return_button_opens_the_origin_issue() {
        let mut text = TextStore::new(Default::default());
        let dir = std::env::temp_dir().join(format!("noa-review-links-ui-{}", std::process::id()));
        let repo = dir.join("task repo");
        fs::create_dir_all(&repo).unwrap();
        let tasks_root = dir.join("tasks");
        let key_dir = tasks_root.join("key");
        fs::create_dir_all(&key_dir).unwrap();
        let review_dir = dir.join("reviews").join("rev-1");
        let batches = crate::demo::log();
        let mut store = store::Store::create(&review_dir, &batches[0]).unwrap();
        store.append_all(&batches[1..]).unwrap();
        drop(store);
        let session = crate::demo::session();
        let log = task_links::links_log(&key_dir);
        let mut origin = Origin {
            key_dir,
            tasks_repo: None,
            task: task_links::TaskKey(serde_json::json!({"github":{"repo":"o/n","number":12}})),
            run: "run-1".into(),
        };

        let snapshot = |origin| Snapshot {
            link: Link::Live,
            session: Some(Arc::new(session.clone())),
            reply_root: None,
            session_dir: Some(review_dir.clone()),
            origin,
            timeline: Status::Idle,
            generation: 0,
        };
        assert!(origin_button(&Review::of_snapshot(snapshot(None))).is_none());
        let screen = Review::of_snapshot(snapshot(Some(origin.clone())));
        assert!(!screen.tree.is_enabled(origin_button(&screen).unwrap()));
        assert!(has_status_caption(
            &screen,
            "タスクのリポジトリがわかりません"
        ));
        origin.tasks_repo = Some(repo.clone());
        let screen = Review::of_snapshot(snapshot(Some(origin.clone())));
        assert!(screen.tree.is_enabled(origin_button(&screen).unwrap()));

        task_links::append(
            &log,
            &LinkEvent::Repo {
                path: repo.clone(),
                at: 1,
            },
        )
        .unwrap();
        task_links::append(
            &log,
            &LinkEvent::SessionLinked {
                kind: SessionKind::Review,
                session: session.id.to_string(),
                task: origin.task.clone(),
                run: origin.run.clone(),
                commit: Some("a".repeat(40)),
                uncommitted: false,
                by: task_links::MatchedBy::Branch,
                at: 2,
            },
        )
        .unwrap();
        let (channel, link) = Channel::fake();
        let mut screen = Review::live(channel, std::sync::mpsc::channel().1);
        screen
            .show_stored_at(&review_dir, &mut text, Some(&tasks_root))
            .unwrap();
        assert!(screen.read_only);
        let id = origin_button(&screen).unwrap();
        assert_eq!(
            screen.tree.get::<Button>(id).unwrap().label(),
            "元のタスクを開く"
        );
        assert!(screen.tree.is_enabled(id));
        screen.handle_action(Action::OpenOriginalTask, &mut text);
        let command = link.commands.try_iter().last().unwrap().1;
        assert_eq!(command, Command::OpenOriginalTask(origin.clone()));
        let Command::OpenOriginalTask(origin) = command else {
            unreachable!()
        };
        let mut launcher = RecordingLauncher::default();
        crate::live::open_original_task(&mut launcher, &origin).unwrap();
        assert_eq!(
            launcher.0,
            [(
                sibling::TASKS,
                vec![
                    format!("--repo={}", repo.display()).into(),
                    "--select=#12".into()
                ]
            )]
        );

        fs::remove_dir(&repo).unwrap();
        screen.rebuild(&mut text);
        assert!(!screen.tree.is_enabled(origin_button(&screen).unwrap()));
        assert!(has_status_caption(
            &screen,
            &format!("{} はもうありません", repo.display())
        ));
        assert!(
            crate::live::open_original_task(&mut launcher, &origin)
                .unwrap_err()
                .contains("はもうありません")
        );
        assert_eq!(launcher.0.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
}

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command as OsCommand;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use noa_gpui_core::style::{
    AlignItems, FlexDirection, FlexWrap, LengthPercentage, Overflow, Point as LayoutPoint,
    Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Alert, AlertResponse, AlertStyle, Button, ButtonClicked, Container, ControlSize, Label,
    MenuChosen, ScrollView, SegmentMode, SegmentedControl, SelectionChanged, SplitPane, SplitView,
    Switch, TextChanged, TextField, Toggled, Tone,
};
use noa_gpui_core::{Message as UiMessage, Role, Shortcut, Style, Theme, UiTree, WidgetId};
use noa_gpui_platform::{FileDialogRequest, FileDialogResult, Screen};
use noa_gpui_text::TextStore;

use review::model::export;
use review::model::types::{
    AgentKind, Agreement, Decision, FindingStatus, Millis, PartId, RoundNo, Session, Severity,
};
use review::store::{self, Listed};
use review::task_links::{self, Origin, SessionKind};
use review::timeline::Status;

use crate::chrome::controls::control_size;
use crate::chrome::destructive;
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::header::{self, Header};
use crate::chrome::link;
use crate::chrome::look::{Look, state_mark};
use crate::chrome::status::{self, Presence};
use crate::chrome::tag::Tag;
use crate::chrome::text::Text;
use crate::installed::Installed;
use crate::live::{Channel, Command, Link, Snapshot};
use crate::session::fix::FixRequest;

pub(crate) use fix::FixScope;
pub(crate) use start::Form as StartForm;

const SCREEN_NAME: &str = "Review";
const STATUS_SENTENCE: (f32, f32) = (0.0, 360.0);

/// The review's states in the words the header and the past list share.
pub(super) const STATE_CLOSED: &str = "終了";
pub(super) const STATE_INTERRUPTED: &str = "中断";
pub(super) const STATE_ELSEWHERE: &str = "他のウィンドウで実行中";

/// The panes a narrow window switches between; the third is named by
/// what it shows ([`Review::pane_names`]).
const PANE_NAMES: [&str; 3] = ["対象・パネル", "指摘・結果", "取りまとめ"];

const LEFT_WIDTH: f32 = 280.0;
const RIGHT_WIDTH: f32 = 340.0;
const CENTER_MIN: f32 = 520.0;
pub(crate) const MIN_WINDOW: (f64, f64) = (720.0, 640.0);

/// The shortest time between two looks at a stored review on screen (its
/// log and its lock). The look is taken when the window wakes: on input,
/// on a redraw, and at least every `live::CLOCK_TICK` (10 s) when idle.
const BUSY_RECHECK: std::time::Duration = std::time::Duration::from_secs(1);

/// Below this window height (at 100 % text, scaled with it) the composer
/// folds to one line, so the findings keep their room.
const COMPOSER_ROOM: f32 = 720.0;

/// The rounds the "+N" buttons add.
const EXTEND_BY: [RoundNo; 2] = [1, 3];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Start,
    AutoAssign(usize),
    CancelAuto,
    AddPanelRow,
    RemovePanelRow(usize),
    /// Shows a stored review read-only (no runner, no agents).
    OpenPast(PathBuf),
    /// Continues a stored, unfinished review.
    ResumePast(PathBuf),
    RevealPast(PathBuf),
    ShowTab(CenterTab),
    CompactPane(usize),
    ToggleSeverity(Severity),
    ToggleLens(String),
    ToggleStatus(FindingStatus),
    ToggleAgreement(Agreement),
    FilterReviewer(Option<PartId>),
    /// The board narrowed to the findings pointing into one target file
    /// (from the file coverage), or no longer.
    FilterFile(Option<String>),
    /// Opens the findings search (on the findings tab, focused), or
    /// closes it and drops its words.
    ToggleSearch,
    ToggleProgressDetails,
    ToggleFilterDetails,
    ToggleSessionTools,
    /// Opens the folded composer, or folds it again.
    OpenComposer(bool),
    ClearFilters,
    /// A matrix cell: the board filtered to one lens (and severity).
    ShowCell(String, Option<Severity>),
    SelectFinding(Option<String>),
    /// Follows a finding link, revealing it when the current filters hide it.
    RevealFinding(String),
    /// Opens a snapshot file (or the snapshot folder) in the OS.
    OpenSnapshot(Option<String>),
    /// Deleted files have no post-image; their evidence is in the patch.
    OpenSnapshotDiff,
    /// Opens a panel to choose the document file of a document review.
    PickDocument,
    CopyReport,
    SaveReport,
    Send,
    Retry,
    /// Sends the review's unpublished timeline posts again.
    RetryTimeline,
    Close,
    NewReview,
    FocusPane(PartId),
    SetHold(bool),
    Continue,
    Extend(RoundNo),
    /// Closes the agents' panes of the ended review in Noa.
    ClosePanes,
    OpenOriginalTask,
    /// Takes up the unfinished stored review on screen (its agents start).
    ResumeShown,
    /// Writes the stored review's report again from its log.
    RegenerateReport,
    /// Fills the start view to review again what the review shown
    /// (`None`) or the one stored in the folder reviewed, as it was set up.
    ReviewAgain(Option<PathBuf>),
    /// Starts a new capture restricted to files no reviewer covered.
    ReviewUnreviewed,
    /// Keeps the reused settings but removes the previous-findings baseline.
    ClearRecheck,
    FilterComparison(Option<review::model::recheck::Outcome>),
    /// Lists more of the past reviews.
    MorePast,
    /// Brings the past reviews under a narrow form into view, focusing the
    /// first one that can be resumed.
    ShowPast,
    /// Asks to start `agent` on fixing the findings of `scope`: shows what
    /// will start and waits for [`Action::RequestFix`] or [`Action::CancelFix`].
    AskFix {
        agent: AgentKind,
        scope: FixScope,
    },
    CancelFix,
    /// Starts `agent` on fixing the findings of `scope` in a new tab.
    RequestFix {
        agent: AgentKind,
        scope: FixScope,
    },
}

impl Action {
    /// Whether taking this action lets a fix waiting for its confirming
    /// press go: it changes what the screen shows (tab, pane, filters,
    /// selection) or where the review stands (a round, another review), so
    /// the confirmation would no longer stand by what it asked about. Only
    /// the fix's own buttons and actions that leave both alone keep it.
    fn ends_fix_ask(&self) -> bool {
        !matches!(
            self,
            Action::AskFix { .. }
                | Action::CancelFix
                | Action::RequestFix { .. }
                | Action::OpenComposer(_)
                | Action::ToggleSessionTools
                | Action::ToggleProgressDetails
                | Action::ToggleFilterDetails
                | Action::OpenSnapshot(_)
                | Action::OpenSnapshotDiff
                | Action::CopyReport
                | Action::SaveReport
                | Action::Send
                | Action::FocusPane(_)
                | Action::SetHold(_)
                | Action::OpenOriginalTask
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CenterTab {
    Findings,
    Matrix,
    Comparison,
    Report,
}

impl CenterTab {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "findings" => CenterTab::Findings,
            "matrix" => CenterTab::Matrix,
            "comparison" => CenterTab::Comparison,
            "report" => CenterTab::Report,
            _ => return None,
        })
    }
}

/// What the findings board shows. An empty set means every value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filters {
    pub severities: BTreeSet<Severity>,
    pub lenses: BTreeSet<String>,
    pub statuses: BTreeSet<FindingStatusKey>,
    pub agreements: BTreeSet<AgreementKey>,
    pub reviewer: Option<PartId>,
    /// Words a finding must hold (its id, claim, rationale, fix, location,
    /// or a source's claim, evidence or fix), case aside; empty: any.
    pub query: String,
    /// A target file a finding must point into (its own location or a
    /// source's).
    pub path: Option<String>,
}

/// [`FindingStatus`] in a set (by its order in `FindingStatus::ALL`).
pub type FindingStatusKey = usize;
/// [`Agreement`] in a set (by its order in `Agreement::ALL`).
pub type AgreementKey = usize;

pub fn status_key(status: FindingStatus) -> FindingStatusKey {
    FindingStatus::ALL
        .iter()
        .position(|s| *s == status)
        .unwrap_or(0)
}

pub fn agreement_key(agreement: Agreement) -> AgreementKey {
    Agreement::ALL
        .iter()
        .position(|a| *a == agreement)
        .unwrap_or(0)
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            severities: BTreeSet::new(),
            lenses: BTreeSet::new(),
            statuses: [
                FindingStatus::Open,
                FindingStatus::Agreed,
                FindingStatus::Disputed,
            ]
            .into_iter()
            .map(status_key)
            .collect(),
            agreements: BTreeSet::new(),
            reviewer: None,
            query: String::new(),
            path: None,
        }
    }
}

fn toggle<T: Ord>(set: &mut BTreeSet<T>, value: T) {
    if !set.remove(&value) {
        set.insert(value);
    }
}

enum Source {
    Demo,
    Snapshot,
    Live(Channel),
}

pub struct Review {
    tree: UiTree,
    source: Source,
    link: Link,
    session: Option<Arc<Session>>,
    /// Root of the snapshot and the reply files.
    reply_root: Option<PathBuf>,
    /// The session's store directory.
    session_dir: Option<PathBuf>,
    origin: Option<Origin>,
    start_origin: Option<task_links::OriginHint>,
    start_recheck: Option<review::model::recheck::Recheck>,
    start_follow_up: Option<(String, usize)>,
    /// Where the review's Board Timeline posts stand.
    timeline: Status,
    tab: CenterTab,
    filters: Filters,
    comparison_filter: Option<review::model::recheck::Outcome>,
    progress_details: bool,
    filter_details: bool,
    session_tools: bool,
    selected: Option<String>,
    /// The fix asked for and waiting for its confirming press.
    fix_asking: Option<(AgentKind, FixScope)>,
    /// An intervention sent and not yet seen in the log.
    pending_intervention: Option<PendingIntervention>,
    file_dialogs: Vec<FileDialogRequest>,
    /// The session on screen was read from its log: no runner drives it.
    read_only: bool,
    past: Vec<Listed>,
    past_root: Option<PathBuf>,
    /// How many past reviews the list shows; さらに表示 raises it.
    past_limit: usize,
    /// How many there are in all.
    past_total: usize,
    /// The log of the read-only review on screen, when it is one.
    stored_dir: Option<PathBuf>,
    /// That log is free to write: no runner holds it.
    stored_free: bool,
    /// When whether a runner holds it was last asked (the view asks again
    /// every [`BUSY_RECHECK`] while the review is unfinished).
    busy_checked: Option<std::time::Instant>,
    /// The stored log's stamp when it was last read.
    stored_stamp: Option<store::LogStamp>,
    /// Rounds or a resume were asked for on the read-only review on
    /// screen: it stays shown until the runner's first snapshot of it
    /// arrives, then goes live.
    extending: bool,
    /// The stored report differs from what the log gives (missing, or the
    /// review stopped between writing its log and its report).
    report_stale: bool,
    /// A start was asked for: a refusal shows under the form.
    starting: bool,
    /// The open alert that asks before the review is ended.
    close_alert: Option<WidgetId>,
    /// The open alert that asks before the agents' panes are closed.
    close_panes_alert: Option<WidgetId>,
    built: Option<BuiltKey>,
    /// The system appearance changed: what fixed its colours for the old
    /// theme is built again at the next layout.
    restyle: bool,
    /// Which agents are installed: unknown until the background check
    /// reports (always "all" in the demo and in stored views, which stay
    /// deterministic and run no shell).
    detection: start::Detection,
    /// Where that check reports, until it has.
    installed: Option<Receiver<Installed>>,
    /// The version of the newest Noa connection that reported (its number
    /// in hello order, and the version): a report from an older connection
    /// that arrives later is not applied.
    noa_version: Option<(u64, String)>,

    auto: auto::Auto,
    start: start::Parts,
    board: WidgetId,
    split: WidgetId,
    navigation: WidgetId,
    navigation_switch: WidgetId,
    /// The names the pane switch shows.
    pane_names: [String; 3],
    pane_roots: [WidgetId; 3],
    compact: bool,
    compact_pane: usize,
    applied_pane: Option<usize>,
    wide_sizes: (f32, f32),
    viewport_width: f32,
    layout_focus: Option<WidgetId>,
    header: Header,
    left_host: WidgetId,
    header_host: WidgetId,
    progress_host: WidgetId,
    /// The center tabs and the findings summary.
    tabs_host: WidgetId,
    /// The findings search: kept across rebuilds, so typing in it goes on.
    search_row: WidgetId,
    search: WidgetId,
    /// The search row is open (it takes no line of the board otherwise).
    search_open: bool,
    center_host: WidgetId,
    right_host: WidgetId,
    composer: composer::Parts,
    tools_host: WidgetId,
    status: status::StatusBar,
    status_trailing: WidgetId,

    actions: Vec<(WidgetId, Action)>,
}

impl Review {
    pub fn demo() -> Self {
        Self::build(
            Source::Demo,
            Link::Live,
            Some(Arc::new(crate::demo::session())),
        )
    }

    pub fn demo_comparison() -> Self {
        Self::build(
            Source::Demo,
            Link::Live,
            Some(Arc::new(crate::demo::recheck_session())),
        )
    }

    /// The live screen. `installed` delivers which agents the login shell
    /// has; until it does, the start button waits.
    pub fn live(channel: Channel, installed: Receiver<Installed>) -> Self {
        let mut screen = Self::build(Source::Live(channel), Link::Connecting, None);
        screen.installed = Some(installed);
        screen.detection = start::Detection::Pending;
        let mut text = TextStore::new(Default::default());
        screen.rebuild(&mut text);
        screen
    }

    pub fn of_snapshot(snapshot: Snapshot) -> Self {
        let mut screen = Self::build(Source::Snapshot, snapshot.link, snapshot.session);
        screen.reply_root = snapshot.reply_root;
        screen.session_dir = snapshot.session_dir;
        screen.origin = snapshot.origin;
        screen.timeline = snapshot.timeline;
        screen.rebuild(&mut TextStore::new(Default::default()));
        screen
    }

    /// The demo's start view: a filled form above canned past reviews.
    pub fn demo_start() -> Self {
        let mut screen = Self::build(Source::Demo, Link::Live, None);
        let mut text = TextStore::new(Default::default());
        let form = crate::demo::start_form();
        start::fill(&mut screen.tree, &mut screen.start, &form, &mut text);
        screen.rebuild(&mut text);
        screen
    }

    /// The demo held after a consolidated round, waiting for the user.
    pub fn demo_held() -> Self {
        Self::build(
            Source::Demo,
            Link::Live,
            Some(Arc::new(crate::demo::held())),
        )
    }

    /// The review logged in `dir`, read-only.
    pub fn stored(dir: &Path) -> Result<Self, String> {
        let mut screen = Self::build(Source::Snapshot, Link::Live, None);
        let mut text = TextStore::new(Default::default());
        screen.show_stored(dir, &mut text)?;
        Ok(screen)
    }

    /// The live screen showing the review logged in `dir` read-only.
    pub fn live_stored(channel: Channel, installed: Receiver<Installed>, dir: &Path) -> Self {
        let mut screen = Self::live(channel, installed);
        let mut text = TextStore::new(Default::default());
        if let Err(why) = screen.show_stored(dir, &mut text) {
            screen.toast(why);
        }
        screen
    }

    /// Puts `dir` in the start view's repository, root and working
    /// directory fields (`--repo`: the focused pane's directory, so a
    /// review of where the person works needs no path typed).
    /// Prefill a task's immutable diff; opening the form starts no agents.
    pub fn with_handoff(
        mut self,
        base: Option<&str>,
        revision: Option<&str>,
        origin: Option<task_links::OriginHint>,
    ) -> Self {
        if let (Some(base), Some(revision)) = (base, revision) {
            let mut form = start::read(&self.tree, &self.start);
            form.base = base.into();
            form.head = revision.into();
            let mut text = TextStore::new(Default::default());
            start::fill(&mut self.tree, &mut self.start, &form, &mut text);
            self.start_origin = origin;
            self.rebuild(&mut text);
        }
        self
    }

    pub fn with_place(mut self, dir: &Path) -> Self {
        let mut text = TextStore::new(Default::default());
        let place = dir.display().to_string();
        let form = start::Form {
            repo: place.clone(),
            root: place.clone(),
            document_workdir: place,
            ..start::read(&self.tree, &self.start)
        };
        start::fill(&mut self.tree, &mut self.start, &form, &mut text);
        self.rebuild(&mut text);
        self
    }

    /// Picks the center tab and the selected finding (for `--tab` and
    /// `--finding`).
    pub fn with_view(mut self, tab: Option<CenterTab>, finding: Option<String>) -> Self {
        if let Some(tab) = tab {
            self.tab = tab;
        }
        if let Some(id) = finding {
            self.reveal_finding(id);
        }
        let mut text = TextStore::new(Default::default());
        self.rebuild(&mut text);
        self
    }

    fn build(source: Source, link: Link, session: Option<Arc<Session>>) -> Self {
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
        let body = tree.insert(Some(root), Container::new(fill()));
        let start = start::insert(&mut tree, body);
        let auto = auto::Auto::new(&mut tree, start.auto_host);
        let board = tree.insert(
            Some(body),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                ..fill()
            }),
        );
        let navigation = tree.insert(
            Some(board),
            Container::wrapping_row(6.0, 4.0).padding(crate::appearance::space(8.0)),
        );
        let navigation_switch = view_switch(&mut tree, navigation, PANE_NAMES, 1);
        tree.set_accessible_label(navigation_switch, "表示するペイン");
        tree.set_hidden(navigation, true);
        let split = tree.insert(
            Some(board),
            SplitView::horizontal()
                .pane(SplitPane::fixed(LEFT_WIDTH).min(220.0))
                .pane(SplitPane::flexible().min(CENTER_MIN))
                .pane(SplitPane::fixed(RIGHT_WIDTH).min(260.0)),
        );
        let left_host = tree.insert(Some(split), pane_column(Role::Surface));
        let center_col = tree.insert(Some(split), pane_column(Role::Background));
        let header_host = tree.insert(Some(center_col), strip_host());
        let progress_host = tree.insert(Some(center_col), strip_host());
        let tabs_host = tree.insert(Some(center_col), strip_host());
        let search_row = tree.insert(
            Some(center_col),
            Container::new(Style {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::CENTER,
                flex_shrink: 0.0,
                padding: LayoutRect {
                    left: length(12.0),
                    right: length(12.0),
                    top: length(0.0),
                    bottom: length(6.0),
                },
                ..Default::default()
            }),
        );
        let search = tree.insert(
            Some(search_row),
            TextField::new("指摘を検索（ID・主張・根拠・修正案・パス）", 360.0),
        );
        tree.set_accessible_label(search, "指摘を検索");
        let center_host = tree.insert(Some(center_col), Container::new(fill()));
        let composer = composer::insert(&mut tree, center_col);
        let right_host = tree.insert(Some(split), pane_column(Role::Surface));
        let tools_host = tree.insert(Some(root), strip_host());
        let (status, status_trailing) = status::status_bar(&mut tree, root, STATUS_SENTENCE);

        let mut screen = Self {
            tree,
            source,
            link,
            session,
            reply_root: None,
            session_dir: None,
            origin: None,
            start_origin: None,
            start_recheck: None,
            start_follow_up: None,
            timeline: Status::Idle,
            tab: CenterTab::Findings,
            filters: Filters::default(),
            comparison_filter: None,
            progress_details: false,
            filter_details: false,
            session_tools: false,
            selected: None,
            fix_asking: None,
            pending_intervention: None,
            file_dialogs: Vec::new(),
            read_only: false,
            past: Vec::new(),
            past_root: store::default_root(),
            past_limit: start::PAST_LIMIT,
            past_total: 0,
            stored_dir: None,
            stored_free: false,
            busy_checked: None,
            stored_stamp: None,
            extending: false,
            report_stale: false,
            starting: false,
            close_alert: None,
            close_panes_alert: None,
            built: None,
            restyle: false,
            detection: start::Detection::all_installed(),
            installed: None,
            noa_version: None,
            auto,
            start,
            board,
            split,
            navigation,
            navigation_switch,
            pane_names: PANE_NAMES.map(str::to_owned),
            pane_roots: [left_host, center_col, right_host],
            compact: false,
            compact_pane: 1,
            applied_pane: None,
            wide_sizes: (LEFT_WIDTH, RIGHT_WIDTH),
            viewport_width: LEFT_WIDTH + CENTER_MIN + RIGHT_WIDTH + 12.0,
            layout_focus: None,
            header,
            left_host,
            header_host,
            progress_host,
            tabs_host,
            search_row,
            search,
            search_open: false,
            center_host,
            right_host,
            composer,
            tools_host,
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
        // Rebuilding replaces the widgets, and focus would go with them: it
        // goes back to the widget that takes the focused one's place.
        let focused = self.focused_action();
        self.rebuild_widgets(text);
        if self.tree.focused().is_none()
            && let Some((action, nth)) = focused
        {
            self.focus_action(&action, nth);
        }
    }

    /// The action of the widget with keyboard focus, and which of the
    /// widgets carrying it (in tree order) that is.
    fn focused_action(&self) -> Option<(Action, usize)> {
        let focused = self.tree.focused()?;
        let at = self.actions.iter().position(|(id, _)| *id == focused)?;
        let action = self.actions[at].1.clone();
        let nth = self.actions[..at]
            .iter()
            .filter(|(_, a)| *a == action)
            .count();
        Some((action, nth))
    }

    /// Focuses the `nth` widget that carries `action` (the first, when there
    /// are fewer now).
    fn focus_action(&mut self, action: &Action, nth: usize) {
        let mut carrying =
            self.actions.iter().filter(|(id, a)| {
                a == action
                    && (!self.compact
                        || !self.pane_roots.iter().enumerate().any(|(pane, root)| {
                            pane != self.compact_pane && self.within(*id, *root)
                        }))
            });
        let first = carrying.clone().next().map(|(id, _)| *id);
        if let Some(id) = carrying.nth(nth).map(|(id, _)| *id).or(first) {
            self.tree.set_focus(Some(id));
        }
    }

    fn rebuild_widgets(&mut self, text: &mut TextStore) {
        self.tree
            .set_hidden(self.start.handoff, self.start_origin.is_none());
        if let Some(origin) = &self.start_origin {
            let short = |value: &str| value.chars().take(12).collect::<String>();
            let label = format!(
                "元タスク {} · {}\n比較元 {} → この版 {}",
                origin.task,
                origin.run,
                short(&origin.base),
                short(&origin.commit)
            );
            self.tree
                .update::<Label, _>(self.start.handoff, |view, cx| view.set_text(cx, label));
        }

        self.built = Some(self.built_key());
        self.actions.clear();
        clear_children(&mut self.tree, self.start.follow_up, text);
        self.tree.set_hidden(
            self.start.follow_up,
            self.start_recheck.is_none() && self.start_follow_up.is_none(),
        );
        if let Some(previous) = &self.start_recheck {
            caption(
                &mut self.tree,
                self.start.follow_up,
                format!(
                    "前回の指摘を再確認 · {} · {} 件",
                    previous.parent,
                    previous.findings.len()
                ),
            );
            note(
                &mut self.tree,
                self.start.follow_up,
                "今回の対象を取得し直し、前回の指摘ごとに解消・残存・未確認・対象外を記録します。前回の指摘は独立レビューの後に確認します。",
            );
            let clear = self.tree.insert(
                Some(self.start.follow_up),
                Button::new("比較なしでレビュー").control_size(ControlSize::Small),
            );
            self.tree.set_enabled(clear, !self.starting);
            self.actions.push((clear, Action::ClearRecheck));
        }
        if let Some((parent, count)) = &self.start_follow_up {
            caption(
                &mut self.tree,
                self.start.follow_up,
                format!("未レビュー範囲の追加レビュー · {parent} · {count} ファイル"),
            );
            note(
                &mut self.tree,
                self.start.follow_up,
                "現在の対象を新しく取得します。前回の結果・カバレッジは書き換えません。対象を確認して開始してください。",
            );
        }
        self.sync_pane_names(text);
        for index in 0..PANE_NAMES.len() {
            self.actions
                .push((self.navigation_switch, Action::CompactPane(index)));
        }
        self.adapt_layout(self.viewport_width);
        let started = self.session.is_some();
        self.tree.set_hidden(self.start.root, started);
        self.tree.set_hidden(self.board, !started);
        self.rebuild_header(text);
        if started {
            self.rebuild_left(text);
            self.rebuild_progress(text);
            self.rebuild_center(text);
            self.rebuild_right(text);
            self.rebuild_composer(text);
        } else {
            if !self.starting {
                start::rebuild_note(
                    &mut self.tree,
                    &self.start,
                    &self.link,
                    &self.detection,
                    text,
                );
            }
            self.render_auto(text);
            start::actions(&self.start, &mut self.actions);
            start::rebuild_past(
                &mut self.tree,
                &mut self.start,
                &self.past,
                self.past_total,
                system_now(),
                &mut self.actions,
                text,
            );
        }
        self.rebuild_status(text);
    }

    /// The pane names for what the panes show now: the third names the
    /// selected finding, or the lead's summary and, when one can be asked
    /// for, the fix request it holds, so neither hides behind a generic name.
    fn pane_names(&self) -> [String; 3] {
        let [targets, findings, _] = PANE_NAMES.map(str::to_owned);
        let third = match (self.shown_selection(), &self.session) {
            (Some(id), _) => format!("指摘 {id} の詳細"),
            (None, Some(session))
                if matches!(
                    self.fix_offer(session),
                    Some(fix::FixOffer::Offered { ref scopes, .. }) if !scopes.is_empty()
                ) =>
            {
                "取りまとめ・修正依頼".to_owned()
            }
            _ => PANE_NAMES[2].to_owned(),
        };
        [targets, findings, third]
    }

    /// Puts the pane names in the pane switch, made again (keeping its
    /// selection and focus) when they changed.
    fn sync_pane_names(&mut self, text: &mut TextStore) {
        let names = self.pane_names();
        if names == self.pane_names {
            return;
        }
        let focused = self.tree.focused() == Some(self.navigation_switch);
        let selected = self.applied_pane.unwrap_or(self.compact_pane).min(2);
        self.tree.remove(self.navigation_switch, text);
        self.navigation_switch =
            view_switch(&mut self.tree, self.navigation, names.clone(), selected);
        self.tree
            .set_accessible_label(self.navigation_switch, "表示するペイン");
        self.pane_names = names;
        if focused {
            self.tree.set_focus(Some(self.navigation_switch));
        }
    }

    fn refresh_past(&mut self) {
        (self.past, self.past_total) = match &self.source {
            Source::Demo => {
                let past = crate::demo::past();
                let total = past.len();
                (past, total)
            }
            Source::Live(_) | Source::Snapshot => match self.past_root.as_deref() {
                Some(root) => store::page_sessions(root, &self.past, self.past_limit),
                None => (Vec::new(), 0),
            },
        };
    }

    fn load_stored(&self, dir: &Path) -> Result<Session, String> {
        if let Source::Demo = self.source {
            let id = dir.file_name().map(|n| n.to_string_lossy().into_owned());
            return crate::demo::stored(id.as_deref().unwrap_or_default())
                .ok_or_else(|| format!("{} を開けません", dir.display()));
        }
        store::read_session(dir).map_err(|e| format!("{} を開けません: {e}", dir.display()))
    }

    /// Leaves whatever review is on screen: its runner stops (an unfinished
    /// one stays resumable from the list).
    fn leave(&mut self) {
        self.start_recheck = None;
        self.start_follow_up = None;
        self.auto.reset();
        if let Source::Live(channel) = &self.source {
            channel.leave();
            if !self.read_only && self.session.as_ref().is_some_and(|s| !s.closed) {
                self.toast("レビューを中断しました（過去のレビューから再開できます）");
            }
        }
        self.session = None;
        self.reply_root = None;
        self.session_dir = None;
        self.origin = None;
        self.timeline = Status::Idle;
        self.read_only = false;
        self.stored_dir = None;
        self.extending = false;
        self.starting = false;
        self.tab = CenterTab::Findings;
        self.filters = Filters::default();
        self.comparison_filter = None;
        self.progress_details = false;
        self.filter_details = false;
        self.session_tools = false;
        self.search_open = false;
        self.selected = None;
        self.fix_asking = None;
        self.pending_intervention = None;
        composer::reset(&mut self.tree, &mut self.composer);
        self.refresh_past();
    }

    fn show_stored(&mut self, dir: &Path, text: &mut TextStore) -> Result<(), String> {
        self.show_stored_at(dir, text, task_links::default_root().as_deref())
    }

    fn show_stored_at(
        &mut self,
        dir: &Path,
        text: &mut TextStore,
        tasks_root: Option<&Path>,
    ) -> Result<(), String> {
        // Taken just before the read, so it goes with the session read: a
        // write that lands after it shows as a change at the next look.
        let stamp = store::log_stamp(dir);
        let session = self.load_stored(dir)?;
        #[cfg(test)]
        tests::after_stored_read();
        self.leave();
        if !matches!(self.source, Source::Demo) {
            self.reply_root = Some(store::reply_dir(dir, &session));
            self.session_dir = Some(dir.to_owned());
            self.origin = tasks_root.and_then(|root| {
                task_links::find_origin(root, SessionKind::Review, session.id.as_str())
            });
        }
        self.session = Some(Arc::new(session));
        self.read_only = true;
        self.stored_dir = Some(dir.to_owned());
        self.stored_free = !store::is_busy(dir);
        self.stored_stamp = stamp;
        self.busy_checked = Some(std::time::Instant::now());
        self.report_stale = !matches!(self.source, Source::Demo)
            && store::report_is_stale(dir, self.session.as_deref().expect("just set"));
        // A stored review has no runner to say where its posts stand.
        if let Source::Live(channel) = &self.source {
            channel.send(Command::StoredTimeline {
                dir: dir.to_owned(),
                resend: false,
            });
        }
        self.rebuild(text);
        Ok(())
    }

    fn rebuild_left(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.left_host, text);
        let Some(session) = &self.session else {
            return;
        };
        let target = cards::insert(
            &mut self.tree,
            self.left_host,
            session,
            self.filters.reviewer.as_ref(),
            !self.read_only,
            system_now(),
            &mut self.actions,
        );
        // L1-5: the target card opens the snapshot, when there is one.
        if self.reply_root.is_some() {
            let row = self.tree.insert(Some(target), Container::row());
            let open = self.tree.insert(
                Some(row),
                Button::new("スナップショットを開く").control_size(ControlSize::Small),
            );
            self.actions.push((open, Action::OpenSnapshot(None)));
        }
    }

    fn rebuild_header(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.header.tags, text);
        clear_children(&mut self.tree, self.header.actions, text);
        clear_children(&mut self.tree, self.header_host, text);
        let Some(session) = self.session.clone() else {
            header::set_context(&mut self.tree, &self.header, "");
            return;
        };
        header::set_context(&mut self.tree, &self.header, &session.manifest.label);
        let tags = self.header.tags;
        if let Some(verdict) = session.verdict() {
            state_mark(
                &mut self.tree,
                tags,
                Look::new(
                    decision_tone(verdict.decision),
                    format!("総合判定: {}", verdict.decision.label()),
                ),
            );
        } else if session.ended_by_user() {
            state_mark(&mut self.tree, tags, Look::new(Tone::Neutral, "判定なし"));
        }
        let state = self.session_state(&session);
        state_mark(&mut self.tree, tags, state);
        tag(
            &mut self.tree,
            tags,
            session.target.kind.label(),
            Tone::Neutral,
        );
        let small = |label: &str| Button::new(label).control_size(ControlSize::Small);
        if let Some(label) = self.timeline.label() {
            let row = self.tree.insert(
                Some(self.header_host),
                Container::new(Style {
                    flex_wrap: FlexWrap::Wrap,
                    align_items: AlignItems::CENTER,
                    gap: gap(6.0),
                    padding: LayoutRect {
                        left: length(12.0),
                        right: length(12.0),
                        top: length(8.0),
                        bottom: length(8.0),
                    },
                    ..Default::default()
                }),
            );
            let tone = if self.timeline.failed() {
                Tone::Warning
            } else {
                Tone::Neutral
            };
            state_mark(&mut self.tree, row, Look::new(tone, label));
            if !matches!(self.timeline, Status::Published { .. })
                && let Some(detail) = self.timeline.detail()
            {
                self.tree
                    .insert(Some(row), Text::Note.label(detail).wrap(true));
            }
            // A running review's runner sends what is pending; a stored one
            // has none, so 再試行 is what sends it.
            let retry = if self.read_only {
                self.stored_dir.is_some() && self.timeline.unsent()
            } else {
                self.timeline.failed()
            };
            if retry {
                let retry = self.tree.insert(
                    Some(row),
                    small("再試行").tooltip("タイムラインへの投稿をもう一度送ります"),
                );
                self.tree
                    .set_accessible_label(retry, "タイムラインへの投稿を再試行");
                self.actions.push((retry, Action::RetryTimeline));
            }
        }
        // In the header (the title gives way), not the tab row, which the
        // smallest window fills: ⌘F works from every tab.
        let search = self.tree.insert(
            Some(self.header.actions),
            small("検索")
                .selected(self.search_open)
                .shortcut(Shortcut::command('f'))
                .tooltip("指摘を言葉やパスで絞り込みます（⌘F）"),
        );
        self.tree.set_accessible_label(search, "指摘を検索");
        self.actions.push((search, Action::ToggleSearch));
    }

    fn rebuild_progress(&mut self, text: &mut TextStore) {
        let in_strip =
            |action: &Action| matches!(action, Action::ToggleProgressDetails | Action::SetHold(_));
        let restore_focus = self
            .focused_action()
            .filter(|(action, _)| in_strip(action))
            .map(|(action, _)| action);
        self.actions.retain(|(_, action)| !in_strip(action));
        clear_children(&mut self.tree, self.progress_host, text);
        let Some(session) = &self.session else {
            return;
        };
        let hold = (!self.read_only && !session.closed).then_some(session.hold);
        let (toggle, switch) = progress::insert(
            &mut self.tree,
            self.progress_host,
            session,
            system_now(),
            self.progress_details,
            hold,
        );
        self.actions.push((toggle, Action::ToggleProgressDetails));
        if let Some(switch) = switch {
            self.tree
                .set_accessible_label(switch, hold_label(session.hold));
            self.actions.push((switch, Action::SetHold(!session.hold)));
        }
        match restore_focus {
            Some(Action::ToggleProgressDetails) => self.tree.set_focus(Some(toggle)),
            Some(_) => self.tree.set_focus(switch),
            None => {}
        }
    }

    fn rebuild_center(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.tabs_host, text);
        clear_children(&mut self.tree, self.center_host, text);
        self.tree.set_hidden(
            self.search_row,
            !(self.search_open && self.tab == CenterTab::Findings),
        );
        // The field shows the query the filters hold (cleared with them).
        if self.tree.get::<TextField>(self.search).map(|f| f.text()) != Some(&self.filters.query) {
            let query = self.filters.query.clone();
            self.tree
                .update::<TextField, _>(self.search, |f, cx| f.set_text(cx, query));
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        let tabs = self.tree.insert(
            Some(self.tabs_host),
            Container::new(Style {
                // As wide as the pane, so what does not fit wraps.
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                min_size: LayoutSize {
                    width: length(0.0),
                    height: auto(),
                },
                flex_direction: FlexDirection::Row,
                // Wraps when the tabs, the findings summary and the
                // snapshot button do not fit on one line.
                flex_wrap: FlexWrap::Wrap,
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
        let live = session
            .findings
            .iter()
            .filter(|f| f.status.is_live())
            .count();
        let mut center_tabs = vec![
            (format!("指摘 {live}"), CenterTab::Findings),
            ("観点×重大度".to_owned(), CenterTab::Matrix),
        ];
        if session.recheck.is_some() {
            center_tabs.push(("前回との比較".to_owned(), CenterTab::Comparison));
        }
        center_tabs.push((
            if session.verdict().is_some() || session.closed {
                "レポート".to_owned()
            } else {
                "レポート（暫定）".to_owned()
            },
            CenterTab::Report,
        ));
        let shown = center_tabs
            .iter()
            .position(|(_, tab)| *tab == self.tab)
            .unwrap_or(0);
        let switch = view_switch(
            &mut self.tree,
            tabs,
            center_tabs.iter().map(|(label, _)| label.clone()),
            shown,
        );
        self.tree.set_accessible_label(switch, "指摘の見方");
        for (_, tab) in center_tabs {
            self.actions.push((switch, Action::ShowTab(tab)));
        }
        spacer(&mut self.tree, tabs);
        if self.tab == CenterTab::Findings {
            board::summary(
                &mut self.tree,
                tabs,
                &session,
                &self.filters,
                &mut self.actions,
            );
        }
        match self.tab {
            CenterTab::Findings => board::insert(
                &mut self.tree,
                self.center_host,
                &session,
                &self.filters,
                self.selected.as_deref(),
                self.filter_details,
                &mut self.actions,
            ),
            CenterTab::Matrix => matrix::insert(
                &mut self.tree,
                self.center_host,
                &session,
                &mut self.actions,
            ),
            CenterTab::Comparison => comparison::insert(
                &mut self.tree,
                self.center_host,
                &session,
                self.comparison_filter,
                self.reply_root.is_some(),
                &mut self.actions,
            ),
            CenterTab::Report => report::insert(&mut self.tree, self.center_host, &session),
        }
    }

    fn rebuild_right(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.right_host, text);
        let Some(session) = &self.session else {
            return;
        };
        let offer = self.fix_offer(session);
        thread::insert(
            &mut self.tree,
            self.right_host,
            session,
            self.selected.as_deref(),
            self.reply_root.is_some(),
            offer.as_ref(),
            &mut self.actions,
        );
    }

    /// What 修正を依頼 offers for `session`: nothing in a headless stored
    /// view (no Noa to start an agent in), else the installed agents and
    /// the scopes that hold findings, or why it cannot.
    fn fix_offer(&self, session: &Session) -> Option<fix::FixOffer> {
        if let Source::Snapshot = self.source {
            return None;
        }
        if let Err(why) = store::fix_workdir(session) {
            return Some(fix::FixOffer::Unavailable(why.to_owned()));
        }
        // A Noa known to be older than 0.9.13 would let the fix tab take
        // the global auto-approve setting (the request checks it again).
        if let Some(version) = self
            .noa_version
            .as_ref()
            .map(|(_, v)| v.as_str())
            .filter(|v| !crate::session::ipc::sets_tab_auto_approve(v))
        {
            return Some(fix::FixOffer::Unavailable(
                crate::session::ipc::no_tab_auto_approve(version),
            ));
        }
        let kinds = match self.detection.fix_kinds() {
            Ok(kinds) => kinds,
            Err(why) => return Some(fix::FixOffer::Unavailable(why)),
        };
        let scopes = match self.shown_selection() {
            Some(id) => vec![(FixScope::Finding(id.to_owned()), 1)],
            None => [FixScope::MustFix, FixScope::Shown]
                .into_iter()
                .map(|scope| {
                    // Counted unranked: a rebuild ranks once, for the board.
                    let n = match scope {
                        FixScope::Shown => board::count(session, &self.filters),
                        _ => self.fix_ids(session, &scope).len(),
                    };
                    (scope, n)
                })
                .filter(|(_, n)| *n > 0)
                .collect(),
        };
        // Running here, or (a stored view) in another window whose runner
        // holds the log.
        let running = !session.closed
            && (!self.read_only || (self.stored_dir.is_some() && !self.stored_free));
        let primary = self.read_only || session.closed;
        let asking = self
            .fix_asking
            .as_ref()
            .filter(|(agent, scope)| {
                kinds.contains(agent) && scopes.iter().any(|(offered, _)| offered == scope)
            })
            .map(|(agent, scope)| fix::Asking {
                agent: *agent,
                scope: scope.clone(),
                ids: self.fix_ids(session, scope),
            });
        Some(fix::FixOffer::Offered {
            kinds,
            scopes,
            running,
            primary,
            asking,
        })
    }

    /// The findings a fix request of `scope` takes.
    fn fix_ids(&self, session: &Session, scope: &FixScope) -> Vec<String> {
        match scope {
            FixScope::MustFix => session
                .verdict()
                .map(|v| {
                    v.must_fix
                        .iter()
                        .filter(|id| session.finding(id).is_some_and(|f| f.status.is_live()))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default(),
            FixScope::Shown => board::shown(session, &self.filters)
                .into_iter()
                .map(|f| f.id.clone())
                .collect(),
            // The selected one, while the board shows it.
            FixScope::Finding(id) => (self.shown_selection() == Some(id.as_str()))
                .then(|| id.clone())
                .into_iter()
                .collect(),
        }
    }

    fn rebuild_composer(&mut self, text: &mut TextStore) {
        let hide = self.read_only || self.session.as_ref().is_some_and(|s| s.closed);
        self.tree.set_hidden(self.composer.root, hide);
        let Some(session) = &self.session else {
            return;
        };
        if hide {
            return;
        }
        composer::sync(&mut self.tree, &mut self.composer, session, text);
        composer::set_send_default(
            &mut self.tree,
            &mut self.composer,
            !session.waits_to_continue() && self.fix_asking.is_none(),
            text,
        );
        if let Some(pending) = &self.pending_intervention
            && session
                .messages
                .iter()
                .skip(pending.sent_at)
                .any(|m| pending.arrived_as(m))
        {
            // It arrived: the composer is emptied unless a new draft was
            // started meanwhile.
            if composer::text(&self.tree, &self.composer) == pending.body.trim() {
                composer::clear(&mut self.tree, &self.composer);
            }
            self.pending_intervention = None;
        }
        self.actions.push((self.composer.send, Action::Send));
        self.actions
            .push((self.composer.open, Action::OpenComposer(true)));
        self.actions
            .push((self.composer.fold, Action::OpenComposer(false)));
    }

    fn rebuild_status(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.status_trailing, text);
        clear_children(&mut self.tree, self.tools_host, text);
        self.tree.set_hidden(
            self.tools_host,
            !self.session_tools || self.session.is_none(),
        );
        let presence = self.presence();
        let Some(session) = self.session.clone() else {
            status::show_status(&mut self.tree, &self.status, Some(&presence), "");
            return;
        };
        let phase_text = if session.closed {
            STATE_CLOSED.to_owned()
        } else if let Some(r) = session.current_round() {
            format!(
                "R{} {} · {}",
                r.no,
                r.kind.label(),
                progress::phase_word(r.phase)
            )
        } else {
            "開始準備中".to_owned()
        };
        status::show_status(&mut self.tree, &self.status, Some(&presence), &phase_text);
        let small = |label: &str| Button::new(label).control_size(ControlSize::Small);
        let waits = session.waits_to_continue();
        if !self.read_only && !session.closed {
            if waits {
                // The Return default, except while a fix waits for its
                // confirming press: Return then acts nowhere (it stays the
                // bar's filled button, without the key).
                let go = emphasis::button("次のラウンドへ", Emphasis::Primary)
                    .control_size(ControlSize::Small);
                let go = self.tree.insert(
                    Some(self.status_trailing),
                    if self.fix_asking.is_none() {
                        go.default_button(true)
                    } else {
                        go
                    },
                );
                self.actions.push((go, Action::Continue));
            }
        }
        let stored_free = self.read_only
            && self.stored_dir.is_some()
            && self.stored_free
            && !self.extending
            && matches!(self.source, Source::Live(_));
        if stored_free && !session.closed {
            let resume = self.tree.insert(
                Some(self.status_trailing),
                small("再開").tooltip("このレビューを続けます（エージェントが起動します）"),
            );
            self.actions.push((resume, Action::ResumeShown));
        }
        if self.read_only && self.report_stale && self.stored_free && !self.extending {
            let regenerate = self.tree.insert(
                Some(self.status_trailing),
                small("レポートを再生成").tooltip(
                    "保存されたレポートがログと一致しません（書き出し前に止まった可能性があります）。ログから書き直します",
                ),
            );
            self.actions.push((regenerate, Action::RegenerateReport));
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
        if let Some(origin) = &self.origin {
            let availability = task_links::tasks_args(origin);
            let open_task = self
                .tree
                .insert(Some(self.status_trailing), small("元のタスクを開く"));
            self.tree.set_enabled(open_task, availability.is_ok());
            self.actions.push((open_task, Action::OpenOriginalTask));
            if let Err(why) = availability {
                caption(&mut self.tree, self.status_trailing, why);
            }
        }
        let tools = self.tree.insert(
            Some(self.status_trailing),
            small("操作")
                .selected(self.session_tools)
                .tooltip("レポート出力、ラウンド追加、レビューの終了など"),
        );
        self.tree.set_accessible_label(
            tools,
            if self.session_tools {
                "レビューの操作を閉じる"
            } else {
                "レビューの操作を表示"
            },
        );
        self.actions.push((tools, Action::ToggleSessionTools));
        if !self.session_tools {
            return;
        }
        let tools = self.tree.insert(
            Some(self.tools_host),
            Container::new(Style {
                flex_wrap: FlexWrap::Wrap,
                align_items: AlignItems::CENTER,
                gap: gap(8.0),
                padding: LayoutRect::length(10.0),
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            })
            .background(Role::Surface),
        );
        let copy = self.tree.insert(Some(tools), small("レポートをコピー"));
        self.actions.push((copy, Action::CopyReport));
        let save = self.tree.insert(Some(tools), small("レポートを保存…"));
        self.actions.push((save, Action::SaveReport));
        if session.extendable().is_ok()
            && (!self.read_only
                || (session.closed
                    && self.stored_dir.is_some()
                    && self.stored_free
                    && !self.extending))
        {
            caption(
                &mut self.tree,
                tools,
                format!("上限 {} ラウンド", session.max_rounds),
            );
            for by in EXTEND_BY {
                let more = self.tree.insert(
                    Some(tools),
                    small(&format!("+{by}")).tooltip(if self.read_only {
                        "再開してラウンドを追加します（エージェントが起動します）"
                    } else {
                        "ラウンド上限を増やします。上限で終了していればレビューを続けます"
                    }),
                );
                self.tree
                    .set_accessible_label(more, format!("ラウンドを {by} 追加"));
                self.actions.push((more, Action::Extend(by)));
            }
        }
        let again = self.tree.insert(
            Some(tools),
            small("同じ設定で再レビュー").tooltip(
                "同じ対象・パネル・依頼で開始ビューを埋め、前回の指摘を根拠付きで再確認します",
            ),
        );
        self.actions.push((again, Action::ReviewAgain(None)));
        let new = self.tree.insert(Some(tools), small("新しいレビュー"));
        self.actions.push((new, Action::NewReview));
        if !self.read_only && !session.closed {
            let close = self.tree.insert(
                Some(tools),
                destructive::button("レビューを終了")
                    .control_size(ControlSize::Small)
                    .tooltip("総合判定なしで終わります。確認が出ます"),
            );
            destructive::set_armed(&mut self.tree, close, false);
            self.actions.push((close, Action::Close));
        }
        if !self.read_only && session.closed {
            let close = self.tree.insert(
                Some(tools),
                destructive::button("ペインをすべて閉じる…")
                    .control_size(ControlSize::Small)
                    .tooltip("リードとレビュアーのペインとボードタブを Noa でまとめて閉じます（修正依頼のタブは残します）。確認が出ます"),
            );
            destructive::set_armed(&mut self.tree, close, false);
            self.actions.push((close, Action::ClosePanes));
        }
        if let Status::Published { .. } = self.timeline
            && let Some(detail) = self.timeline.detail()
        {
            note(&mut self.tree, tools, detail);
        }
    }

    /// The review's state, in the one word every view of it uses (the
    /// past list too): 終了, 停止中 and 中断 wait on the person.
    fn session_state(&self, session: &Session) -> Look {
        if session.closed {
            Look::new(Tone::Neutral, STATE_CLOSED)
        } else if self.read_only && self.stored_dir.is_some() && !self.extending {
            if self.stored_free {
                Look::new(Tone::Warning, STATE_INTERRUPTED)
            } else {
                Look::new(Tone::Neutral, STATE_ELSEWHERE)
            }
        } else if session.waits_to_continue() {
            Look::new(Tone::Warning, "停止中")
        } else {
            Look::new(Tone::Neutral, "進行中")
        }
    }

    fn presence(&self) -> Presence {
        if let Source::Demo = self.source {
            return Presence::demo("組み込みのデータです。実エージェントは起動しません");
        }
        if self.read_only {
            return crate::chrome::readonly::read_only("保存された記録を表示しています");
        }
        match &self.link {
            Link::Live => link::connected(""),
            Link::Connecting => link::connecting(""),
            Link::Down(why) => link::disconnected(why.clone()),
        }
    }

    /// Takes the installed-agents report, once it has arrived: the menus
    /// then offer only those, and a form still untouched takes them as its
    /// defaults.
    fn poll_installed(&mut self, text: &mut TextStore) {
        let Some(rx) = &self.installed else {
            return;
        };
        let Ok(installed) = rx.try_recv() else {
            return;
        };
        self.installed = None;
        let before = start::read(&self.tree, &self.start);
        let clean = start::Form::for_kinds(self.start.kinds());
        let pristine =
            !self.start.refilled && before.lead == clean.lead && before.panel == clean.panel;
        self.detection = start::Detection::Done(installed);
        let kinds = self.detection.menu_kinds();
        let form = if pristine {
            let clean = start::Form::for_kinds(&kinds);
            start::Form {
                lead: clean.lead,
                panel: clean.panel,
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

    /// A stored review on screen, when the window wakes (at most every
    /// [`BUSY_RECHECK`]): its log read again if it changed (another window
    /// finished it, or extended a finished one), and whether a runner holds
    /// it asked again, so its state, 再開, +N and 修正を依頼 with its
    /// running note follow together.
    fn recheck_stored(&mut self) {
        let Some(dir) = self.stored_dir.clone() else {
            return;
        };
        if !self.read_only
            || self.extending
            || self
                .busy_checked
                .is_some_and(|at| at.elapsed() < BUSY_RECHECK)
        {
            return;
        }
        self.busy_checked = Some(std::time::Instant::now());
        let stamp = store::log_stamp(&dir);
        // The stamp is kept only with a read that worked: a log that could
        // not be read is tried again at the next look.
        if stamp != self.stored_stamp
            && let Ok(session) = store::read_session(&dir)
        {
            self.stored_stamp = stamp;
            self.report_stale = store::report_is_stale(&dir, &session);
            self.session = Some(Arc::new(session));
            self.drop_hidden_selection();
            self.built = None;
        }
        let free = !store::is_busy(&dir);
        if free != self.stored_free {
            self.stored_free = free;
            // A writer that let go has written its report by then (it
            // writes the report after the log, before it releases it).
            if free && let Some(session) = &self.session {
                self.report_stale = store::report_is_stale(&dir, session);
            }
            self.built = None;
        }
    }

    fn poll_live(&mut self, text: &mut TextStore) {
        self.poll_installed(text);
        self.poll_auto(text);
        if matches!(self.source, Source::Live(_)) {
            self.recheck_stored();
        }
        let mut latest = None;
        let mut notices = Vec::new();
        let mut released = false;
        if let Source::Live(channel) = &self.source {
            let current = channel.generation();
            while let Ok((generation, notice)) = channel.notices.try_recv() {
                if generation >= current {
                    notices.push(notice);
                }
            }
            while let Ok(snapshot) = channel.snapshots.try_recv() {
                if snapshot.generation >= current {
                    latest = Some(snapshot);
                }
            }
            while channel.released.try_recv().is_ok() {
                released = true;
            }
            while let Ok(version) = channel.versions.try_recv() {
                if self
                    .noa_version
                    .as_ref()
                    .is_none_or(|(newest, _)| version.0 > *newest)
                {
                    self.noa_version = Some(version);
                }
                self.built = None;
            }
            // A stored review's (the snapshots of a running one say theirs).
            while let Ok((generation, status)) = channel.timelines.try_recv() {
                if generation >= current && self.read_only && self.timeline != status {
                    self.timeline = status;
                    self.built = None;
                }
            }
        }
        let refused_start = self.starting
            && self.session.is_none()
            && latest
                .as_ref()
                .is_none_or(|snapshot| snapshot.session.is_none())
            && !notices.is_empty();
        for notice in &notices {
            self.toast(notice.clone());
        }
        if refused_start {
            self.starting = false;
            self.render_auto(text);
            if let Some((button, _)) = self
                .actions
                .iter()
                .find(|(_, action)| *action == Action::ClearRecheck)
            {
                self.tree.set_enabled(*button, true);
            }
            start::show_refusal(&mut self.tree, &self.start, notices.last().unwrap(), text);
        }
        if released && self.session.is_none() {
            self.refresh_past();
            self.built = None;
        }
        let answered = latest.is_some() || !notices.is_empty();
        if let Some(snapshot) = latest {
            self.link = snapshot.link;
            if self.read_only {
                let shown = self.session.as_ref().map(|s| s.id.clone());
                match &snapshot.session {
                    Some(next) if self.extending && Some(&next.id) == shown.as_ref() => {
                        self.read_only = false;
                        self.extending = false;
                        self.stored_dir = None;
                        self.built = None;
                    }
                    None if self.extending && matches!(self.link, Link::Down(_)) => {
                        self.extending = false;
                        self.built = None;
                        return self.rebuild_if_changed(text);
                    }
                    _ => return self.rebuild_if_changed(text),
                }
            }
            if snapshot.session.is_some() {
                self.auto.reset();
                self.starting = false;
            }
            // Another review, or the next round of this one: a fix asked
            // about before is asked again on what shows now.
            let stands = |s: Option<&Arc<Session>>| {
                s.map(|s| (s.id.clone(), s.current_round().map(|r| r.no)))
            };
            if stands(self.session.as_ref()) != stands(snapshot.session.as_ref()) {
                self.fix_asking = None;
            }
            self.session = snapshot.session;
            if self.origin != snapshot.origin {
                self.origin = snapshot.origin;
                self.built = None;
            }
            if self.timeline != snapshot.timeline {
                self.timeline = snapshot.timeline;
                self.built = None;
            }
            self.drop_hidden_selection();
            if snapshot.reply_root.is_some() {
                self.reply_root = snapshot.reply_root;
                self.session_dir = snapshot.session_dir;
            }
        }
        self.rebuild_if_changed(text);
        if answered {
            self.show_session_hold();
        }
    }

    fn show_session_hold(&mut self) {
        if let Some(hold) = self.session.as_ref().map(|s| s.hold) {
            self.show_hold(hold);
        }
    }

    fn show_hold(&mut self, on: bool) {
        if let Some(switch) = self
            .actions
            .iter()
            .find(|(_, action)| matches!(action, Action::SetHold(_)))
            .map(|(id, _)| *id)
        {
            self.tree
                .update::<Switch, _>(switch, |switch, cx| switch.set_on(cx, on));
            self.tree.set_accessible_label(switch, hold_label(on));
        }
    }

    fn rebuild_if_changed(&mut self, text: &mut TextStore) {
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

    /// Rebuilds after the filters changed: a selected finding they now
    /// hide is let go, so the thread and 修正を依頼 follow what is shown.
    fn refilter(&mut self, text: &mut TextStore) {
        self.drop_hidden_selection();
        // The filters decide what a fix takes: a confirmation asked for
        // under the old ones no longer says what would start.
        self.fix_asking = None;
        self.rebuild(text);
    }

    /// The selected finding, while the board shows it (it exists and the
    /// filters let it through): what the thread and 修正を依頼 go by.
    fn shown_selection(&self) -> Option<&str> {
        let (session, id) = (self.session.as_ref()?, self.selected.as_deref()?);
        session
            .finding(id)
            .is_some_and(|f| board::passes(session, &self.filters, f))
            .then_some(id)
    }

    /// Lets the selection go once the board no longer shows it: after the
    /// filters change, or a new state of the review (a finding rejected,
    /// withdrawn or merged under filters that hide those).
    fn drop_hidden_selection(&mut self) {
        if self.selected.is_some() && self.shown_selection().is_none() {
            self.selected = None;
        }
    }

    fn reveal_finding(&mut self, id: String) {
        let Some(session) = &self.session else {
            return;
        };
        let Some(finding) = session.finding(&id) else {
            return;
        };
        if !board::passes(session, &self.filters, finding) {
            self.filters = Filters {
                statuses: BTreeSet::new(),
                ..Filters::default()
            };
        }
        self.selected = Some(id);
        self.compact_pane = 2;
    }

    fn toast(&mut self, message: impl Into<String>) {
        crate::chrome::toast::show(&mut self.tree, message);
    }

    /// Why the stored review on screen cannot start its agents again
    /// (the check is pending, or one of them is not installed).
    fn agents_blocker(&self) -> Option<String> {
        self.session
            .as_ref()
            .and_then(|session| self.detection.resume_blocker(session))
    }

    fn send_cmd(&mut self, cmd: Command) {
        match &self.source {
            Source::Live(channel) => channel.send(cmd),
            Source::Demo | Source::Snapshot => {
                self.toast("デモ表示では操作を送信できません");
            }
        }
    }

    fn open_in_os(&mut self, path: &Path) {
        #[cfg(target_os = "macos")]
        let result = OsCommand::new("open").arg(path).spawn();
        #[cfg(target_os = "linux")]
        let result = OsCommand::new("xdg-open").arg(path).spawn();
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let result: std::io::Result<std::process::Child> =
            Err(std::io::Error::other("unsupported OS"));
        if let Err(e) = result {
            self.toast(format!("開けませんでした: {e}"));
        }
    }

    fn open_snapshot(&mut self, path: Option<String>) {
        let (Some(root), Some(session)) = (&self.reply_root, &self.session) else {
            self.toast("デモ表示には実体ファイルがありません");
            return;
        };
        let dir = store::target_dir(root);
        let target = match &path {
            Some(path) => review::capture::snapshot_path(&dir, &session.manifest, path),
            None => Some(dir.clone()),
        };
        match target.filter(|p| p.exists()) {
            Some(target) => self.open_in_os(&target),
            None => self.toast(format!(
                "スナップショットに {} はありません",
                path.unwrap_or_else(|| dir.display().to_string())
            )),
        }
    }

    fn handle_action(&mut self, action: Action, text: &mut TextStore) {
        if action.ends_fix_ask() {
            self.fix_asking = None;
        }
        match action {
            Action::AutoAssign(i) => self.begin_auto(i, text),
            Action::CancelAuto => {
                self.auto.cancel_running();
                self.render_auto(text);
            }
            Action::Start => {
                if self.starting || self.session.is_some() {
                    return;
                }
                if !matches!(self.source, Source::Live(_)) {
                    self.toast("デモ表示では操作を送信できません");
                    return;
                }
                if !self.detection.startable() {
                    let why = self.detection.blocked_reason();
                    start::show_refusal(&mut self.tree, &self.start, &why, text);
                    return;
                }
                let form = start::read(&self.tree, &self.start);
                let target = match form.target() {
                    Ok(target) => target,
                    Err(why) => {
                        start::show_refusal(&mut self.tree, &self.start, &why, text);
                        return;
                    }
                };
                if let Err(why) = review::engine::check_panel(&form.lead, &form.panel) {
                    start::show_refusal(&mut self.tree, &self.start, &why, text);
                    return;
                }
                let auto = self.auto.record(&self.start, &form);
                self.auto.cancel_running();
                self.starting = true;
                self.render_auto(text);
                start::rebuild_note(
                    &mut self.tree,
                    &self.start,
                    &Link::Connecting,
                    &self.detection,
                    text,
                );
                self.send_cmd(Command::Start {
                    origin: self.start_origin.clone(),
                    auto,
                    recheck: self.start_recheck.clone().map(Box::new),
                    request: if self.start_recheck.is_some() {
                        start::without_again_note(&form.request)
                    } else {
                        form.request
                    },
                    target: Box::new(target),
                    max_rounds: form.max_rounds,
                    round_cap: form.round_cap,
                    lead: form.lead,
                    panel: form.panel,
                });
                self.rebuild(text);
            }
            Action::AddPanelRow => {
                start::add_row(&mut self.tree, &mut self.start);
                self.rebuild(text);
            }
            Action::RemovePanelRow(index) => {
                start::remove_row(&mut self.tree, &mut self.start, index, text);
                self.rebuild(text);
            }
            Action::OpenPast(dir) => {
                if let Err(why) = self.show_stored(&dir, text) {
                    self.toast(why);
                }
            }
            Action::RevealPast(dir) => match self.source {
                Source::Demo => self.toast("デモ表示には実体ファイルがありません"),
                _ => self.open_in_os(&dir),
            },
            Action::ResumePast(dir) => {
                if self.starting {
                    return;
                }
                if let Ok(session) = self.load_stored(&dir) {
                    if session.closed {
                        if let Err(why) = self.show_stored(&dir, text) {
                            self.toast(why);
                        }
                        return;
                    }
                    if let Some(why) = self.detection.resume_blocker(&session) {
                        self.toast(why);
                        return;
                    }
                }
                self.starting = matches!(self.source, Source::Live(_));
                self.render_auto(text);
                self.send_cmd(Command::Resume { dir });
            }
            Action::CompactPane(index) => {
                self.compact_pane = index.min(2);
                self.adapt_layout(self.viewport_width);
            }
            Action::ShowTab(tab) => {
                self.compact_pane = 1;
                self.tab = tab;
                self.rebuild(text);
            }
            Action::ToggleProgressDetails => {
                self.progress_details = !self.progress_details;
                self.rebuild(text);
            }
            Action::ToggleFilterDetails => {
                self.filter_details = !self.filter_details;
                self.rebuild(text);
            }
            Action::OpenComposer(open) => {
                composer::set_open(&mut self.tree, &mut self.composer, open);
            }
            Action::ToggleSessionTools => {
                self.session_tools = !self.session_tools;
                self.rebuild(text);
            }
            Action::ToggleSeverity(s) => {
                toggle(&mut self.filters.severities, s);
                self.refilter(text);
            }
            Action::ToggleLens(id) => {
                toggle(&mut self.filters.lenses, id);
                self.refilter(text);
            }
            Action::ToggleStatus(s) => {
                toggle(&mut self.filters.statuses, status_key(s));
                self.refilter(text);
            }
            Action::ToggleAgreement(a) => {
                toggle(&mut self.filters.agreements, agreement_key(a));
                self.refilter(text);
            }
            Action::FilterReviewer(part) => {
                self.compact_pane = 1;
                self.filters.reviewer = part;
                self.tab = CenterTab::Findings;
                self.refilter(text);
            }
            // Closes the search only where it shows; from another tab, or
            // closed, it opens on the findings tab with its words kept.
            Action::ToggleSearch => {
                let shown = !self.compact || self.compact_pane == 1;
                self.compact_pane = 1;
                if self.search_open && self.tab == CenterTab::Findings && shown {
                    self.search_open = false;
                    self.filters.query.clear();
                    self.refilter(text);
                } else {
                    self.search_open = true;
                    self.tab = CenterTab::Findings;
                    self.refilter(text);
                    self.tree.set_focus(Some(self.search));
                    self.layout_focus = Some(self.search);
                }
            }
            Action::FilterFile(path) => {
                self.compact_pane = 1;
                self.filters.path = path;
                self.tab = CenterTab::Findings;
                self.refilter(text);
            }
            Action::ClearFilters => {
                self.filters = Filters {
                    statuses: BTreeSet::new(),
                    ..Filters::default()
                };
                self.rebuild(text);
            }
            Action::ShowCell(lens, severity) => {
                self.compact_pane = 1;
                self.filters = Filters {
                    lenses: [lens].into_iter().collect(),
                    severities: severity.into_iter().collect(),
                    ..Filters::default()
                };
                self.tab = CenterTab::Findings;
                self.refilter(text);
            }
            Action::SelectFinding(id) => {
                self.selected = id;
                self.drop_hidden_selection();
                self.compact_pane = if self.selected.is_some() { 2 } else { 1 };
                self.rebuild(text);
            }
            Action::RevealFinding(id) => {
                self.reveal_finding(id);
                self.tab = CenterTab::Findings;
                self.rebuild(text);
            }
            Action::OpenSnapshot(path) => self.open_snapshot(path),
            Action::CopyReport => {
                if let Some(session) = &self.session {
                    let md = export::report_markdown(session);
                    // The clipboard reports no failure: what it holds
                    // afterwards tells whether the copy took, and one that
                    // cannot be read back leaves it unknown.
                    let clipboard = self.tree.clipboard();
                    clipboard.write_text(&md);
                    let message = match clipboard.read_text() {
                        Some(held) if held == md => "レポートをクリップボードにコピーしました",
                        Some(_) => "レポートをクリップボードにコピーできませんでした",
                        None => {
                            "レポートをコピーしましたが、クリップボードを読み返して確かめられませんでした"
                        }
                    };
                    self.toast(message);
                }
            }
            Action::PickDocument => self.file_dialogs.push(FileDialogRequest {
                save: false,
                title: "レビューする文書を選択".into(),
                file_name: String::new(),
                filters: Vec::new(),
            }),
            Action::SaveReport => {
                if let Some(session) = &self.session {
                    self.file_dialogs.push(FileDialogRequest {
                        save: true,
                        title: "レビューレポートを保存".into(),
                        file_name: format!("{}.md", session.id),
                        filters: vec![("Markdown".into(), vec!["md".into()])],
                    });
                }
            }
            Action::Send => {
                let Some(session) = &self.session else {
                    return;
                };
                let body = composer::text(&self.tree, &self.composer);
                if body.is_empty() {
                    return;
                }
                let (_, to) = composer::recipient(&self.tree, &self.composer, session);
                self.pending_intervention = Some(PendingIntervention {
                    body: body.clone(),
                    to: to.clone(),
                    sent_at: session.messages.len(),
                });
                self.send_cmd(Command::Intervene { to, body });
            }
            Action::Retry => self.send_cmd(Command::Retry),
            Action::RetryTimeline => match self.stored_dir.clone().filter(|_| self.read_only) {
                Some(dir) => self.send_cmd(Command::StoredTimeline { dir, resend: true }),
                None => self.send_cmd(Command::RetryTimeline),
            },
            // Ending a review before its last round cannot be undone (it
            // can be neither resumed nor extended), so it is asked first;
            // Return and Escape keep it running.
            Action::Close => {
                self.close_alert = Some(
                    Alert::new("このレビューを終了しますか？")
                        .informative_text(
                            "総合判定なしで終わります。終了したレビューは再開もラウンドの追加もできません。",
                        )
                        .style(AlertStyle::Critical)
                        .button("キャンセル")
                        .button("レビューを終了")
                        .cancel_button(0)
                        .open(&mut self.tree),
                );
            }
            Action::NewReview => {
                self.start_origin = None;
                self.leave();
                let form = start::Form::for_kinds(self.start.kinds());
                start::fill(&mut self.tree, &mut self.start, &form, text);
                self.start.refilled = false;
                self.rebuild(text);
            }
            Action::FocusPane(part) => self.send_cmd(Command::Focus { part }),
            Action::SetHold(hold) => {
                self.show_hold(hold);
                self.send_cmd(Command::SetHold { hold });
                if !matches!(self.source, Source::Live(_)) {
                    self.show_session_hold();
                }
            }
            Action::Continue => self.send_cmd(Command::Continue),
            // Closing the panes ends the agents' sessions in them, so it is
            // asked first; Return and Escape keep them.
            Action::ClosePanes => {
                self.close_panes_alert = Some(
                    Alert::new("リードとレビュアーのペインを閉じますか？")
                        .informative_text(
                            "ボードタブとエージェントのペインを Noa でまとめて閉じ、エージェントは終了します。修正依頼のタブは残ります。ラウンドを追加すると、エージェントを新しく起動します。",
                        )
                        .style(AlertStyle::Critical)
                        .button("キャンセル")
                        .button("ペインを閉じる")
                        .cancel_button(0)
                        .open(&mut self.tree),
                );
            }
            Action::OpenOriginalTask => {
                if let Some(origin) = self.origin.clone() {
                    self.send_cmd(Command::OpenOriginalTask(origin));
                }
            }
            Action::Extend(by) => match self.stored_dir.clone() {
                Some(dir) if self.read_only => {
                    if !matches!(self.source, Source::Live(_)) {
                        self.toast("デモ表示では操作を送信できません");
                        return;
                    }
                    if let Some(why) = self.agents_blocker() {
                        self.toast(why);
                        return;
                    }
                    self.extending = true;
                    self.send_cmd(Command::ExtendStored { dir, by });
                    self.rebuild(text);
                }
                _ => self.send_cmd(Command::Extend { by }),
            },
            Action::ResumeShown => {
                if let Some(dir) = self.stored_dir.clone() {
                    if let Some(why) = self.agents_blocker() {
                        self.toast(why);
                        return;
                    }
                    self.extending = true;
                    self.send_cmd(Command::Resume { dir });
                    self.rebuild(text);
                }
            }
            // One more page, reconciled with the folder as it is now:
            // unchanged rows are kept (their lock asked again), changed and
            // new ones read, vanished ones dropped.
            Action::ShowPast => {
                let first = self
                    .actions
                    .iter()
                    .find(|(_, a)| matches!(a, Action::ResumePast(_)))
                    .map(|(id, _)| *id);
                start::reveal_past(&mut self.tree, &self.start);
                self.tree.set_focus(first);
            }
            Action::MorePast => {
                if let (Source::Live(_) | Source::Snapshot, Some(root)) =
                    (&self.source, self.past_root.clone())
                {
                    let want = self.past.len() + start::PAST_LIMIT;
                    (self.past, self.past_total) = store::page_sessions(&root, &self.past, want);
                    self.past_limit = self.past.len().max(start::PAST_LIMIT);
                }
                self.rebuild(text);
            }
            Action::ReviewAgain(dir) => {
                let session = match &dir {
                    None => match &self.session {
                        Some(session) => Session::clone(session),
                        None => return,
                    },
                    Some(dir) => match self.load_stored(dir) {
                        Ok(session) => session,
                        Err(why) => return self.toast(why),
                    },
                };
                self.start_origin = None;
                self.auto.reset();
                let mut form = start::Form::from_session(&session);
                form.request = start::without_again_note(&form.request);
                if self.starting || self.session.is_some() {
                    self.leave();
                }
                self.start_recheck = Some(review::model::recheck::Recheck::from_session(&session));
                self.start_follow_up = None;
                let left_out = start::fill(&mut self.tree, &mut self.start, &form, text);
                // Set by the person: the agent check that reports later
                // only drops kinds that are not installed.
                self.start.refilled = true;
                if !left_out.is_empty() {
                    self.toast(start::left_out_message(&left_out));
                }
                self.toast(format!(
                    "{} と同じ設定を入れました。確かめてから「レビューを開始」を押してください",
                    session.id
                ));
                self.rebuild(text);
                start::show_top(&mut self.tree, &self.start, form.kind);
            }
            Action::ReviewUnreviewed => {
                let Some(session) = self.session.clone() else {
                    return;
                };
                let target = match review::follow_up::unreviewed_target(&session) {
                    Ok(target) => target,
                    Err(why) => return self.toast(why),
                };
                let count = review::model::export::unreviewed_files(&session).len();
                let mut form = start::Form::from_session(&session);
                form.set_target(&target);
                form.request = start::without_again_note(&form.request);
                self.start_origin = None;
                self.auto.reset();
                self.leave();
                self.start_follow_up = Some((session.id.to_string(), count));
                let left_out = start::fill(&mut self.tree, &mut self.start, &form, text);
                self.start.refilled = true;
                if !left_out.is_empty() {
                    self.toast(start::left_out_message(&left_out));
                }
                self.rebuild(text);
                start::show_top(&mut self.tree, &self.start, form.kind);
            }
            Action::ClearRecheck => {
                if self.starting || self.session.is_some() {
                    return;
                }
                self.start_recheck = None;
                let mut form = start::read(&self.tree, &self.start);
                form.request = start::without_again_note(&form.request);
                start::fill(&mut self.tree, &mut self.start, &form, text);
                self.rebuild(text);
            }
            Action::FilterComparison(outcome) => {
                self.comparison_filter = outcome;
                self.rebuild(text);
            }
            Action::OpenSnapshotDiff => {
                let Some(root) = &self.reply_root else {
                    return self.toast("デモ表示には実体ファイルがありません");
                };
                let path = store::target_dir(root).join(review::capture::DIFF_FILE);
                if self
                    .session
                    .as_ref()
                    .is_some_and(|session| session.manifest.diff_digest.is_some())
                    && path.is_file()
                {
                    self.open_in_os(&path);
                } else {
                    self.toast("このレビューには保存済みの差分がありません");
                }
            }
            // The confirmation opens on やめる: a second Space (or a held
            // key) cancels it, and only a deliberate move and press starts
            // the agent. No button takes Return while it shows.
            Action::AskFix { agent, scope } => {
                self.fix_asking = Some((agent, scope));
                self.rebuild(text);
                self.focus_action(&Action::CancelFix, 0);
            }
            Action::CancelFix => {
                if let Some((agent, scope)) = self.fix_asking.take() {
                    self.rebuild(text);
                    self.focus_action(&Action::AskFix { agent, scope }, 0);
                }
            }
            Action::RequestFix { agent, scope } => {
                let Some(session) = self.session.clone() else {
                    return;
                };
                if self.fix_asking.take().is_some() {
                    self.rebuild(text);
                    self.focus_action(
                        &Action::AskFix {
                            agent,
                            scope: scope.clone(),
                        },
                        0,
                    );
                }
                let ids = self.fix_ids(&session, &scope);
                if ids.is_empty() {
                    self.toast("修正を依頼する指摘が表示されていません");
                    return;
                }
                match (&self.source, self.session_dir.clone()) {
                    (Source::Live(_), Some(dir)) => {
                        self.send_cmd(Command::RequestFix(Box::new(FixRequest {
                            session,
                            dir,
                            agent,
                            ids,
                        })));
                        self.toast(format!("{} に修正を依頼しています…", agent.command()));
                    }
                    (Source::Live(_), None) => {
                        self.toast("このレビューの保存先が分からないため、修正を依頼できません");
                    }
                    (Source::Demo | Source::Snapshot, _) => {
                        self.toast("デモ表示では操作を送信できません");
                    }
                }
            }
            Action::RegenerateReport => {
                let Some(dir) = self.stored_dir.clone() else {
                    return;
                };
                match store::rewrite_report(&dir) {
                    Ok(()) => {
                        self.report_stale = false;
                        self.toast("レポートをログから書き直しました");
                    }
                    Err(why) => self.toast(format!("レポートを書き直せません: {why}")),
                }
                self.stored_free = !store::is_busy(&dir);
                self.rebuild(text);
            }
        }
    }
}

fn hold_label(on: bool) -> &'static str {
    if on {
        "ラウンドごとに停止: オン。リードの取りまとめのあと、次のラウンドを始める前に止まります"
    } else {
        "ラウンドごとに停止: オフ。オンにすると、リードの取りまとめのあと次のラウンドを始める前に止まります"
    }
}

impl Screen for Review {
    fn set_system_appearance(&mut self, appearance: noa_gpui_core::Appearance) {
        let before = self.tree.theme().appearance;
        crate::appearance::system(&mut self.tree, appearance);
        // Some colours are fixed for the theme they were built in (the
        // destructive buttons, the start form's path errors): they are
        // built again for the new one before the next frame.
        if self.tree.theme().appearance != before {
            self.restyle = true;
        }
    }
    fn prepare(&mut self, viewport: noa_gpui_scene::Size, text: &mut TextStore) -> bool {
        if std::mem::take(&mut self.restyle) {
            // Drafts, the search, selection and scroll live outside what
            // is rebuilt (or are restored by it), and focus follows.
            self.rebuild(text);
        }
        self.adapt_layout(viewport.width);
        composer::fit(
            &mut self.tree,
            &mut self.composer,
            viewport.height < crate::appearance::font(COMPOSER_ROOM),
        );
        let mut changed = self.tree.prepare(viewport, text).is_some();
        if header::fit(&mut self.tree, &self.header) {
            changed |= self.tree.prepare(viewport, text).is_some();
        }
        if let Some(id) = self.layout_focus.take() {
            self.tree.set_focus(Some(id));
            return self.tree.prepare(viewport, text).is_some() || changed;
        }
        changed
    }

    fn tree(&self) -> &UiTree {
        &self.tree
    }

    fn tree_mut(&mut self) -> &mut UiTree {
        &mut self.tree
    }

    fn before_frame(&mut self, text: &mut TextStore) {
        self.poll_live(text);
    }

    fn woken(&mut self, text: &mut TextStore) {
        self.poll_live(text);
    }

    fn handle(&mut self, message: UiMessage, text: &mut TextStore) {
        if let Some(answer) = message.downcast_ref::<AlertResponse>()
            && self.close_alert == Some(message.source)
        {
            self.close_alert = None;
            if answer.button == 1 {
                self.send_cmd(Command::Close);
            }
            return;
        }
        if let Some(answer) = message.downcast_ref::<AlertResponse>()
            && self.close_panes_alert == Some(message.source)
        {
            self.close_panes_alert = None;
            if answer.button == 1 {
                self.send_cmd(Command::ClosePanes);
            }
            return;
        }
        if let Some(TextChanged(query)) = message.downcast_ref::<TextChanged>()
            && message.source == self.search
        {
            if self.filters.query != *query {
                self.filters.query = query.clone();
                self.refilter(text);
            }
            return;
        }
        if self.session.is_none() {
            if self.auto.control() == message.source {
                if let Some(MenuChosen(i)) = message.downcast_ref() {
                    self.handle_action(Action::AutoAssign(*i), text);
                } else if message.downcast_ref::<ButtonClicked>().is_some() {
                    self.handle_action(Action::CancelAuto, text);
                }
                return;
            }
            if message.downcast_ref::<SelectionChanged>().is_some() {
                if message.source == self.start.lead {
                    start::lead_kind_changed(&mut self.tree, &mut self.start, text);
                } else if !start::target_kind_changed(&mut self.tree, &self.start, message.source) {
                    start::row_changed(&mut self.tree, &mut self.start, message.source, text);
                }
                self.render_auto(text);
                return;
            }
            if message.downcast_ref::<TextChanged>().is_some() {
                self.render_auto(text);
                return;
            }
        }
        if let Some(SelectionChanged(index)) = message.downcast_ref::<SelectionChanged>() {
            if let Some(action) = self
                .actions
                .iter()
                .filter(|(id, _)| *id == message.source)
                .nth(*index)
                .map(|(_, action)| action.clone())
            {
                self.handle_action(action, text);
            }
            return;
        }
        if (message.downcast_ref::<ButtonClicked>().is_some()
            || message.downcast_ref::<Toggled>().is_some())
            && let Some((_, action)) = self
                .actions
                .iter()
                .find(|(id, _)| *id == message.source)
                .cloned()
        {
            let action = match (message.downcast_ref::<Toggled>(), action) {
                (Some(Toggled(on)), Action::SetHold(_)) => Action::SetHold(*on),
                (_, action) => action,
            };
            let had_focus = self.tree.focused() == Some(message.source);
            let again = pressed_again(
                &action,
                self.selected.as_deref(),
                self.filters.reviewer.as_ref(),
            );
            self.handle_action(action, text);
            // A toggle pressed from the keyboard now carries another action
            // (the rebuild could not find it): focus the widget that does.
            if had_focus
                && self.tree.focused().is_none()
                && let Some(again) = again
            {
                self.focus_action(&again, 0);
            }
        }
    }

    fn take_file_dialogs(&mut self) -> Vec<FileDialogRequest> {
        std::mem::take(&mut self.file_dialogs)
    }

    fn file_dialog_finished(&mut self, result: FileDialogResult, text: &mut TextStore) {
        // Only 選択… opens a panel; レポート保存… saves.
        if let FileDialogResult::Opened(paths) = &result
            && let Some(path) = paths.first()
        {
            start::set_document_file(&mut self.tree, &self.start, path);
            self.render_auto(text);
            return;
        }
        if let FileDialogResult::Saved(path) = result
            && let Some(session) = &self.session
        {
            let md = export::report_markdown(session);
            match std::fs::write(&path, md) {
                Ok(()) => self.toast(format!("保存しました: {}", path.display())),
                Err(e) => self.toast(format!("保存できませんでした: {e}")),
            }
        }
    }
}

/// The action the widget pressed with `action` carries once the screen is
/// rebuilt. A finding's row and a card's 指摘を絞り込む toggle: pressed on,
/// they carry the clearing action; pressed off, the one for what was on
/// before (`selected`, `reviewer`).
fn pressed_again(
    action: &Action,
    selected: Option<&str>,
    reviewer: Option<&PartId>,
) -> Option<Action> {
    match action {
        Action::SelectFinding(Some(_)) | Action::RevealFinding(_) => {
            Some(Action::SelectFinding(None))
        }
        Action::SelectFinding(None) => {
            selected.map(|id| Action::SelectFinding(Some(id.to_owned())))
        }
        Action::FilterReviewer(Some(_)) => Some(Action::FilterReviewer(None)),
        Action::FilterReviewer(None) => reviewer.map(|p| Action::FilterReviewer(Some(p.clone()))),
        other => Some(other.clone()),
    }
}

/// An intervention sent and not yet seen in the log: what was sent, to
/// whom, and how many messages the log had then (only a later message can
/// be it arriving).
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingIntervention {
    body: String,
    to: Vec<PartId>,
    sent_at: usize,
}

impl PendingIntervention {
    /// Whether `message` is this intervention, logged.
    fn arrived_as(&self, message: &review::model::types::Message) -> bool {
        message.author == review::model::types::Author::User
            && message.kind == review::model::types::MsgKind::Intervention
            && message.to == self.to
            && message.body.trim() == self.body.trim()
    }
}

type BuiltKey = (Option<(String, u64)>, Link, Option<Millis>);

fn system_now() -> Millis {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as Millis)
}

pub(super) fn severity_tone(severity: Severity) -> Tone {
    match severity {
        Severity::Critical | Severity::High => Tone::Critical,
        Severity::Medium => Tone::Warning,
        Severity::Low | Severity::Info => Tone::Neutral,
    }
}

pub(super) fn status_tone(status: FindingStatus) -> Tone {
    match status {
        FindingStatus::Agreed => Tone::Success,
        FindingStatus::Disputed => Tone::Warning,
        FindingStatus::Open
        | FindingStatus::Rejected
        | FindingStatus::Withdrawn
        | FindingStatus::Merged => Tone::Neutral,
    }
}

pub(super) fn decision_tone(decision: Decision) -> Tone {
    match decision {
        Decision::Approve => Tone::Success,
        Decision::ApproveWithFixes | Decision::RequestChanges => Tone::Warning,
        Decision::Reject => Tone::Critical,
    }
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
        width: length(px),
        height: length(px),
    }
}

fn strip_host() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_shrink: 0.0,
        size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        ..Default::default()
    })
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

fn view_switch<S: Into<String>>(
    tree: &mut UiTree,
    parent: WidgetId,
    labels: impl IntoIterator<Item = S>,
    selected: usize,
) -> WidgetId {
    tree.insert(
        Some(parent),
        SegmentedControl::new(labels, SegmentMode::SelectOne)
            .control_size(control_size(ControlSize::Small))
            .with_selected(&[selected]),
    )
}

pub(super) fn heading(tree: &mut UiTree, parent: WidgetId, text: &str) {
    let bar = tree.insert(
        Some(parent),
        Container::new(Style {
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
}

pub(super) fn caption(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) {
    tree.insert(Some(parent), Text::Note.label(text.into()));
}

pub(super) fn note(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) {
    tree.insert(Some(parent), Text::Note.label(text.into()).wrap(true));
}

/// A finding's severity as a tag: 致命的 takes the strong outline, so it
/// differs from 高 by shape as well as by word.
pub(super) fn severity_tag(tree: &mut UiTree, parent: WidgetId, severity: Severity) -> WidgetId {
    let style = if severity == Severity::Critical {
        noa_gpui_core::widgets::TagStyle::StrongOutlined
    } else {
        noa_gpui_core::widgets::TagStyle::Pill
    };
    tree.insert(
        Some(parent),
        Tag::styled(severity.label(), style).tone(severity_tone(severity)),
    )
}

pub(super) fn body(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>) {
    tree.insert(
        Some(parent),
        Text::Body.label(text).wrap(true).selectable(true),
    );
}

pub(super) fn tag(tree: &mut UiTree, parent: WidgetId, text: impl Into<String>, tone: Tone) {
    tree.insert(Some(parent), Tag::new(text.into()).tone(tone));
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
            padding: LayoutRect::length(12.0),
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

/// How a card stands out: the accent edge is the selection's alone (and the
/// focus ring's); a card that only carries weight, such as the lead's
/// decision, takes the raised surface instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CardLook {
    Plain,
    Raised,
    Selected,
}

/// A card: a bordered surface column.
pub(super) fn card(tree: &mut UiTree, parent: WidgetId, look: CardLook) -> WidgetId {
    let (background, edge) = match look {
        CardLook::Plain => (Role::Background, Role::Separator),
        CardLook::Raised => (Role::SurfaceAlt, Role::Separator),
        CardLook::Selected => (Role::SurfaceAlt, Role::Accent),
    };
    tree.insert(
        Some(parent),
        Container::column()
            .gap(crate::appearance::space(6.0))
            .padding(crate::appearance::space(10.0))
            .background(background)
            .border(1.0, edge)
            .radius(8.0),
    )
}
