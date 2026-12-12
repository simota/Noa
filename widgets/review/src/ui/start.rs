//! The start view: the target (git diff, files or a document), what the
//! reviewers should know, the lead, the reviewer panel (rows of agent,
//! model, effort and lens), the round limit, and the list of past reviews to
//! open or resume.

use crate::chrome::text::Text;
use std::path::{Path, PathBuf};

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Overflow, Point as LayoutPoint, Rect as LayoutRect,
    Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{
    Button, ComboBox, Container, ControlSize, NumberInput, PopUpButton, ScrollView, SegmentMode,
    SegmentedControl, TextArea, TextField, Tone,
};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use review::model::types::{
    AgentChoice, AgentKind, AgentSetup, BuiltinLens, DEFAULT_MAX_ROUNDS, Head, Lens, LensChoice,
    MAX_MAX_ROUNDS, MAX_PANEL, MIN_PANEL, Millis, ReviewerChoice, RoundNo, Session, Severity,
    Target, TargetKind,
};
use review::store::Listed;

use super::{Action, caption, clear_children, gap, note, spacer, tag};
use crate::chrome::emphasis::{self, Emphasis};
use crate::chrome::look::{Look, state_mark};
use crate::installed::Installed;
use crate::live::Link;

/// How many past reviews the start view lists.
pub(super) const PAST_LIMIT: usize = 12;

const CARD_WIDTH: f32 = 660.0;
const FIELD_WIDTH: f32 = 612.0;

pub(super) struct Parts {
    pub(super) root: WidgetId,
    pub(super) scroll: WidgetId,
    pub(super) handoff: WidgetId,
    pub(super) follow_up: WidgetId,
    cards: WidgetId,
    stacked: bool,
    pub(super) kind: WidgetId,
    git: WidgetId,
    files: WidgetId,
    document: WidgetId,
    pub(super) repo: WidgetId,
    pub(super) base: WidgetId,
    pub(super) head: WidgetId,
    pub(super) filter: WidgetId,
    pub(super) root_dir: WidgetId,
    pub(super) paths: WidgetId,
    /// A generated selection is kept as paths, not split again at newlines
    /// that may themselves be part of a file name.
    structured_paths: Option<PathSelection>,
    pub(super) text: WidgetId,
    pub(super) document_file: WidgetId,
    /// 選択…: picks the document file in an open panel.
    pub(super) pick_document: WidgetId,
    pub(super) document_workdir: WidgetId,
    pub(super) request: WidgetId,
    pub(super) max_rounds: WidgetId,
    /// Holds the round limit input, made again when its cap changes.
    rounds_row: WidgetId,
    /// The cap the round limit input has.
    round_cap: RoundNo,
    /// The form was filled from a stored review (同じ設定で再レビュー):
    /// the agent check keeps its panel and only drops kinds not installed.
    pub(super) refilled: bool,
    /// Holds the lead's kind menu, so it can be rebuilt for other kinds.
    lead_host: WidgetId,
    pub(super) lead: WidgetId,
    /// The kinds the agent menus offer, in menu order: a menu index maps
    /// to a kind through this list, never through `AgentKind::ALL`.
    kinds: Vec<AgentKind>,
    pub(super) lead_setup: SetupParts,
    panel_list: WidgetId,
    pub(super) panel: Vec<PanelRow>,
    pub(super) add_row: WidgetId,
    pub(super) start_button: WidgetId,
    pub(super) auto_host: WidgetId,
    pub(super) auto_note: WidgetId,
    note: WidgetId,
    /// Why the form cannot start yet, by the start button.
    pub(super) blocker: WidgetId,
    /// Under each typed path, what is wrong with it.
    checks: [FieldCheck; 4],
    /// The line atop a narrow form that points at resumable past reviews
    /// (the list is under the form there), and how many it counts.
    pub(super) resume_line: WidgetId,
    resume_text: WidgetId,
    pub(super) resume_button: WidgetId,
    resumable: usize,
    past_card: WidgetId,
    pub(super) past: WidgetId,
}

/// A typed path and the line under it that says what is wrong with it.
#[derive(Clone, Copy)]
struct FieldCheck {
    field: WidgetId,
    error: WidgetId,
    name: &'static str,
    slot: Slot,
}

/// Which typed path a problem is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Slot {
    Repo,
    Root,
    DocumentFile,
    Workdir,
}

impl Parts {
    pub(super) fn kinds(&self) -> &[AgentKind] {
        &self.kinds
    }
}

/// Which agents are installed, as far as the screen knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Detection {
    /// The check is still running.
    Pending,
    Done(Installed),
}

impl Detection {
    /// Every kind installed: what the demo and stored views assume, so
    /// they stay deterministic.
    pub(super) fn all_installed() -> Self {
        Self::Done(Installed::Found(AgentKind::ALL.to_vec()))
    }

    /// The kinds the agent menus offer: the installed ones, or all of
    /// them while nothing is known (pending, unknown, none installed; a
    /// menu cannot be empty, and the start button is off where it matters).
    pub(super) fn menu_kinds(&self) -> Vec<AgentKind> {
        match self {
            Self::Done(Installed::Found(kinds)) if !kinds.is_empty() => kinds.clone(),
            _ => AgentKind::ALL.to_vec(),
        }
    }

    /// A review can be started: the check is done and found an agent (or
    /// could not tell, and all are offered).
    pub(super) fn startable(&self) -> bool {
        match self {
            Self::Pending => false,
            Self::Done(Installed::Found(kinds)) => !kinds.is_empty(),
            Self::Done(Installed::Unknown(_)) => true,
        }
    }

    /// Why the start button is off (also what shows in the note), or the
    /// caveat when it is on.
    fn note(&self) -> Option<String> {
        match self {
            Self::Pending => Some("インストール済みのエージェントを確認しています…".to_owned()),
            Self::Done(Installed::Unknown(reason)) => Some(format!(
                "インストール済みエージェントを確認できませんでした（{reason}）。すべて表示しています"
            )),
            Self::Done(Installed::Found(kinds)) if kinds.is_empty() => Some(
                "claude / codex / agy のいずれもログインシェルの PATH に見つかりません".to_owned(),
            ),
            Self::Done(Installed::Found(_)) => None,
        }
    }

    /// The agents a fix can be asked of: the installed ones (all of them
    /// when the check could not tell), or why none can be yet.
    pub(super) fn fix_kinds(&self) -> Result<Vec<AgentKind>, String> {
        match self {
            Self::Done(Installed::Found(kinds)) if !kinds.is_empty() => Ok(kinds.clone()),
            Self::Done(Installed::Unknown(_)) => Ok(AgentKind::ALL.to_vec()),
            _ => Err(self.note().unwrap_or_default()),
        }
    }

    pub(super) fn blocked_reason(&self) -> String {
        self.note().unwrap_or_default()
    }

    /// Why `session` cannot be started again (resumed or given rounds),
    /// when the check has not finished or an agent it uses is not
    /// installed; `None` when it can, or when the check could not tell.
    pub(super) fn resume_blocker(&self, session: &Session) -> Option<String> {
        match self {
            Self::Pending => self.note(),
            Self::Done(Installed::Unknown(_)) => None,
            Self::Done(Installed::Found(installed)) => {
                let mut missing = Vec::new();
                for part in std::iter::once(&session.lead).chain(&session.reviewers) {
                    if !installed.contains(&part.kind) && !missing.contains(&part.kind) {
                        missing.push(part.kind);
                    }
                }
                (!missing.is_empty()).then(|| {
                    format!(
                        "このレビューは {} を使いますが、インストールされていないため再開できません",
                        missing.iter().map(|k| k.command()).collect::<Vec<_>>().join(", ")
                    )
                })
            }
        }
    }
}

/// "インストールされていないため除外: codex, agy".
pub(super) fn left_out_message(kinds: &[AgentKind]) -> String {
    let names: Vec<&str> = kinds.iter().map(|k| k.command()).collect();
    format!("インストールされていないため除外: {}", names.join(", "))
}

/// One reviewer row: agent kind, model, effort, lens, custom lens text, and
/// its remove button.
pub(super) struct PanelRow {
    pub(super) host: WidgetId,
    pub(super) kind: WidgetId,
    pub(super) setup: SetupParts,
    pub(super) lens: WidgetId,
    pub(super) custom: WidgetId,
    pub(super) remove: WidgetId,
}

/// What the start form holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Form {
    pub kind: TargetKind,
    pub repo: String,
    pub base: String,
    /// Empty: the work tree.
    pub head: String,
    pub filter: String,
    pub root: String,
    pub paths: String,
    pub structured_paths: Option<PathSelection>,
    pub text: String,
    pub document_file: String,
    pub document_workdir: String,
    pub request: String,
    pub max_rounds: RoundNo,
    /// The highest limit the form takes: `MAX_MAX_ROUNDS`, or a stored
    /// review's limit after +N when it is set up again.
    pub round_cap: RoundNo,
    pub lead: AgentChoice,
    pub panel: Vec<ReviewerChoice>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathSelection {
    kind: TargetKind,
    displayed: String,
    paths: Vec<String>,
}

impl Default for Form {
    /// The clean form while every kind is on offer.
    fn default() -> Self {
        Self::for_kinds(&AgentKind::ALL)
    }
}

/// The lenses a clean panel gives its rows, in order.
const DEFAULT_LENSES: [BuiltinLens; 3] = [
    BuiltinLens::Correctness,
    BuiltinLens::Security,
    BuiltinLens::Design,
];

/// The first built-in lens none of `panel` holds.
fn unheld_lens(panel: &[ReviewerChoice]) -> BuiltinLens {
    BuiltinLens::ALL
        .into_iter()
        .find(|lens| {
            !panel
                .iter()
                .any(|row| row.lens == LensChoice::Builtin(*lens))
        })
        .unwrap_or(BuiltinLens::Correctness)
}

/// A row of `kind` on the first lens `panel` lacks.
fn next_row(kind: AgentKind, panel: &[ReviewerChoice]) -> ReviewerChoice {
    ReviewerChoice {
        agent: kind.into(),
        lens: LensChoice::Builtin(unheld_lens(panel)),
    }
}

impl Form {
    /// The clean form for the available `kinds` (not empty): the lead is
    /// the first, and the panel one row per kind, padded to the minimum
    /// by repeating the first.
    pub(crate) fn for_kinds(kinds: &[AgentKind]) -> Self {
        let first = kinds.first().copied().unwrap_or(AgentKind::ALL[0]);
        let mut panel: Vec<ReviewerChoice> = kinds
            .iter()
            .zip(DEFAULT_LENSES)
            .map(|(&kind, lens)| ReviewerChoice {
                agent: kind.into(),
                lens: LensChoice::Builtin(lens),
            })
            .collect();
        while panel.len() < MIN_PANEL {
            let row = next_row(first, &panel);
            panel.push(row);
        }
        Self {
            kind: TargetKind::Git,
            repo: String::new(),
            base: String::new(),
            head: String::new(),
            filter: String::new(),
            root: String::new(),
            paths: String::new(),
            structured_paths: None,
            text: String::new(),
            document_file: String::new(),
            document_workdir: String::new(),
            request: String::new(),
            max_rounds: DEFAULT_MAX_ROUNDS,
            round_cap: MAX_MAX_ROUNDS,
            lead: first.into(),
            panel,
        }
    }

    /// This form with only the available `kinds` (not empty): reviewers of
    /// another kind are dropped (the panel is padded back to the minimum
    /// with the first kind), a lead of another kind becomes the first kind
    /// on its defaults. Also the kinds left out, in order, once each.
    fn restricted(mut self, kinds: &[AgentKind]) -> (Self, Vec<AgentKind>) {
        let mut left_out = Vec::new();
        let mut note = |kind: AgentKind| {
            if !left_out.contains(&kind) {
                left_out.push(kind);
            }
        };
        if !kinds.contains(&self.lead.kind) {
            note(self.lead.kind);
            self.lead = kinds[0].into();
        }
        self.panel.retain(|row| {
            let keep = kinds.contains(&row.agent.kind);
            if !keep {
                note(row.agent.kind);
            }
            keep
        });
        while self.panel.len() < MIN_PANEL {
            let row = next_row(kinds[0], &self.panel);
            self.panel.push(row);
        }
        (self, left_out)
    }
}

/// Where the note a review again adds to its request starts: an earlier
/// one is cut there, so notes do not pile up review after review.
pub(super) const AGAIN_MARK: &str = "（前回のレビュー ";
/// The line under the note's heading.
const AGAIN_ASK: &str = "前回は次の指摘を必ず直すものとしました。直っているか、直し方に新しい問題がないかを確かめてください:";

/// The line a note [`again_note`] writes ends with: what the widget wrote
/// stops there, so a line the person adds after it, `- ` lines too, stays
/// theirs.
const AGAIN_END: &str = "（前回のレビューの要修正はここまで）";

/// Where in `request` a note [`again_note`] wrote lies: from its heading
/// alone on a line (「（前回のレビュー <id> の総合判定: <decision>）」), with
/// the line [`AGAIN_ASK`] right under it, through the line [`AGAIN_END`],
/// with the blank line before it. Without that closing line it is not one
/// (nothing of the person's is taken for it).
fn again_block(request: &str) -> Option<std::ops::Range<usize>> {
    let mut at = 0;
    let lines: Vec<(usize, &str)> = request
        .split_inclusive('\n')
        .map(|line| {
            let start = at;
            at += line.len();
            (start, line)
        })
        .collect();
    let bare = |i: usize| lines.get(i).map(|(_, l)| l.trim_end_matches('\n'));
    // A heading the widget writes: alone on its line, the fixed line under.
    let heading = |i: usize| {
        bare(i).is_some_and(|head| {
            head.starts_with(AGAIN_MARK) && head.ends_with('）') && head.contains(" の総合判定: ")
        }) && bare(i + 1) == Some(AGAIN_ASK)
    };
    for (i, (start, _)) in lines.iter().enumerate() {
        if !heading(i) {
            continue;
        }
        // Its closing line, before any next heading: a note left without
        // one (an older form) is the person's text now, kept as it is, and
        // a later note is matched from its own heading.
        let Some(close) = (i + 2..lines.len())
            .take_while(|&j| !heading(j))
            .find(|&j| bare(j) == Some(AGAIN_END))
        else {
            continue;
        };
        let end = close + 1;
        let from = match i.checked_sub(1) {
            Some(prev) if lines[prev].1.trim().is_empty() => lines[prev].0,
            _ => *start,
        };
        let to = lines.get(end).map_or(request.len(), |(at, _)| *at);
        return Some(from..to);
    }
    None
}

/// The previous findings now travel in a structured baseline, shown to the
/// lead after the blind round. Remove only the widget's closed note, keeping
/// every line the person wrote before or after it.
pub(super) fn without_again_note(request: &str) -> String {
    let mut out = request.to_owned();
    while let Some(block) = again_block(&out) {
        out.replace_range(block, "");
    }
    out.trim().to_owned()
}

/// What a review again asks on top of `session`'s request: that its
/// verdict's live must-fix findings be checked. `None` without any.
pub(super) fn again_note(session: &Session) -> Option<String> {
    let verdict = session.verdict()?;
    let must_fix: Vec<_> = verdict
        .must_fix
        .iter()
        .filter_map(|id| session.finding(id))
        .filter(|f| f.status.is_live())
        .collect();
    if must_fix.is_empty() {
        return None;
    }
    let mut out = format!(
        "{AGAIN_MARK}{} の総合判定: {}）\n{AGAIN_ASK}",
        session.id,
        verdict.decision.label()
    );
    for f in must_fix {
        let at = f
            .location
            .as_ref()
            .map(|loc| format!("（{loc}）"))
            .unwrap_or_default();
        out.push_str(&format!(
            "\n- {} [{}] {}{at}",
            f.id,
            f.severity.label(),
            f.claim
        ));
    }
    out.push('\n');
    out.push_str(AGAIN_END);
    Some(out)
}

impl Form {
    /// The form that starts `session` again: the same target, panel,
    /// round limit and request, the request followed by [`again_note`]
    /// (an earlier such note is dropped first).
    pub(super) fn from_session(session: &Session) -> Self {
        let target = &session.target;
        let path = |p: &Option<PathBuf>| {
            p.as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        };
        let mut form = Self {
            kind: target.kind,
            request: String::new(),
            max_rounds: session.max_rounds,
            round_cap: session.max_rounds.max(MAX_MAX_ROUNDS),
            lead: AgentChoice {
                kind: session.lead.kind,
                setup: session.lead.setup.clone(),
            },
            panel: session
                .reviewers
                .iter()
                .map(|part| ReviewerChoice {
                    agent: AgentChoice {
                        kind: part.kind,
                        setup: part.setup.clone(),
                    },
                    lens: match &part.lens {
                        Some(Lens::Custom { text, .. }) => LensChoice::Custom(text.clone()),
                        Some(Lens::Builtin { id }) => LensChoice::Builtin(*id),
                        None => LensChoice::Builtin(BuiltinLens::Correctness),
                    },
                })
                .collect(),
            ..Self::for_kinds(&AgentKind::ALL)
        };
        match target.kind {
            TargetKind::Git => {
                form.repo = path(&target.path);
                form.base = target.base.clone().unwrap_or_default();
                form.head = match &target.head {
                    Head::Worktree => String::new(),
                    Head::Ref(head) => head.clone(),
                };
                form.filter = target.paths.join("\n");
            }
            TargetKind::Files => {
                form.root = path(&target.path);
                form.paths = target.paths.join("\n");
            }
            TargetKind::Document => {
                form.text = target.text.clone().unwrap_or_default();
                form.document_file = path(&target.path);
                form.document_workdir = path(&target.workdir);
            }
        }
        form.remember_paths(target);
        let request = session.request.as_str();
        form.request = match (again_block(request), again_note(session)) {
            // Nothing to add: the request as it was, note and all.
            (_, None) => request.to_owned(),
            // The earlier note gives way to this one where it stood; what
            // the person wrote around it stays.
            (Some(block), Some(note)) => {
                let before = request[..block.start].trim_end();
                let after = &request[block.end..];
                let mut out = before.to_owned();
                if !out.is_empty() {
                    out.push_str("\n\n");
                }
                out.push_str(&note);
                if !after.is_empty() {
                    out.push('\n');
                    out.push_str(after);
                }
                out
            }
            (None, Some(note)) => match request.trim_end() {
                "" => note,
                asked => format!("{asked}\n\n{note}"),
            },
        };
        form
    }

    /// Refill just the target, retaining the panel and the person's request.
    pub(super) fn set_target(&mut self, target: &Target) {
        self.kind = target.kind;
        let path = target
            .path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        match target.kind {
            TargetKind::Git => {
                self.repo = path;
                self.base = target.base.clone().unwrap_or_default();
                self.head = match &target.head {
                    Head::Worktree => String::new(),
                    Head::Ref(head) => head.clone(),
                };
                self.filter = target.paths.join("\n");
            }
            TargetKind::Files => {
                self.root = path;
                self.paths = target.paths.join("\n");
            }
            TargetKind::Document => {
                self.document_file = path;
                self.text = target.text.clone().unwrap_or_default();
                self.document_workdir = target
                    .workdir
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
            }
        }
        self.remember_paths(target);
    }

    fn remember_paths(&mut self, target: &Target) {
        self.structured_paths = match target.kind {
            TargetKind::Git | TargetKind::Files => Some(PathSelection {
                kind: target.kind,
                displayed: target.paths.join("\n"),
                paths: target.paths.clone(),
            }),
            TargetKind::Document => None,
        };
    }

    fn selected_paths(&self, displayed: &str) -> Vec<String> {
        self.structured_paths
            .as_ref()
            .filter(|selection| selection.kind == self.kind && selection.displayed == displayed)
            .map_or_else(|| lines(displayed), |selection| selection.paths.clone())
    }
}

/// One path per line, blank lines left out: a path may hold spaces.
fn lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

impl Form {
    /// The target the form describes, with typed paths checked.
    pub(crate) fn target(&self) -> Result<Target, String> {
        self.target_with(is_dir)
    }

    /// [`Form::target`], with `is_dir` telling which typed paths are
    /// folders.
    pub(crate) fn target_with(&self, is_dir: IsDir) -> Result<Target, String> {
        let blank = Target {
            kind: self.kind,
            path: None,
            base: None,
            head: Head::Worktree,
            paths: Vec::new(),
            text: None,
            workdir: None,
        };
        Ok(match self.kind {
            TargetKind::Git => Target {
                path: Some(dir_path(&self.repo, "リポジトリ", is_dir)?),
                base: Some(self.base.trim().to_owned()).filter(|b| !b.is_empty()),
                head: match self.head.trim() {
                    "" => Head::Worktree,
                    other => Head::Ref(other.to_owned()),
                },
                paths: self.selected_paths(&self.filter),
                ..blank
            },
            TargetKind::Files => Target {
                path: Some(dir_path(&self.root, "ルートのフォルダ", is_dir)?),
                paths: self.selected_paths(&self.paths),
                ..blank
            },
            TargetKind::Document => {
                // Kept byte for byte (leading blank lines and indentation
                // move every line number); only emptiness looks past blanks.
                let text = Some(self.text.clone()).filter(|t| !t.trim().is_empty());
                let path = match &text {
                    None if !self.document_file.trim().is_empty() => {
                        Some(expand(&self.document_file)?)
                    }
                    _ => None,
                };
                if text.is_none() && path.is_none() {
                    return Err("レビューする文書を入力するか、ファイルを指定してください".into());
                }
                let workdir = match self.document_workdir.trim() {
                    "" => None,
                    _ => Some(dir_path(
                        &self.document_workdir,
                        "作業ディレクトリ",
                        is_dir,
                    )?),
                };
                Target {
                    path,
                    text,
                    workdir,
                    ..blank
                }
            }
        })
    }
}

fn card_container() -> Container {
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        flex_shrink: 0.0,
        gap: gap(12.0),
        padding: LayoutRect::length(24.0),
        size: LayoutSize {
            width: length(CARD_WIDTH),
            height: auto(),
        },
        max_size: LayoutSize {
            width: percent(1.0),
            height: auto(),
        },
        ..Default::default()
    })
    .background(Role::Surface)
    .border(1.0, Role::Separator)
    .radius(10.0)
}

const PAST_WIDTH: f32 = 380.0;
const PAST_HEIGHT: f32 = 600.0;

/// The card beside the form that lists the past runs; returns the card and
/// the list's column.
fn insert_past_card(tree: &mut UiTree, parent: WidgetId) -> (WidgetId, WidgetId) {
    let card = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            flex_shrink: 1.0,
            size: LayoutSize {
                width: length(PAST_WIDTH),
                height: length(PAST_HEIGHT),
            },
            min_size: LayoutSize {
                width: length(0.0),
                height: length(0.0),
            },
            max_size: LayoutSize {
                width: percent(1.0),
                height: percent(1.0),
            },
            ..Default::default()
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator)
        .radius(10.0),
    );
    super::heading(tree, card, "過去のレビュー");
    (card, super::scroll_column(tree, card, 12.0))
}

fn section(tree: &mut UiTree, parent: WidgetId, title: &str) -> WidgetId {
    let col = tree.insert(
        Some(parent),
        Container::column().gap(crate::appearance::space(6.0)),
    );
    tree.insert(Some(col), Text::Heading.label(title));
    col
}

fn field(tree: &mut UiTree, parent: WidgetId, label: &str, placeholder: &str) -> WidgetId {
    caption(tree, parent, label);
    let id = tree.insert(Some(parent), TextField::new(placeholder, FIELD_WIDTH));
    tree.set_accessible_label(id, label);
    id
}

/// A path field with the line under it for what is wrong with the path.
fn checked_field(
    tree: &mut UiTree,
    parent: WidgetId,
    (name, label, placeholder): (&'static str, &str, &str),
    slot: Slot,
) -> FieldCheck {
    let field = field(tree, parent, label, placeholder);
    let error = tree.insert(Some(parent), Text::Note.label("").wrap(true));
    tree.set_hidden(error, true);
    FieldCheck {
        field,
        error,
        name,
        slot,
    }
}

pub(super) fn insert(tree: &mut UiTree, parent: WidgetId) -> Parts {
    let root = tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            ..super::fill()
        }),
    );
    let scroll = tree.insert(
        Some(root),
        ScrollView::new(Style {
            overflow: LayoutPoint {
                x: Overflow::Hidden,
                y: Overflow::Scroll,
            },
            ..super::fill()
        }),
    );
    let centered = tree.insert(
        Some(scroll),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::CENTER,
            padding: LayoutRect::length(24.0),
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            min_size: LayoutSize {
                width: auto(),
                height: percent(1.0),
            },
            ..Default::default()
        }),
    );
    let cards = tree.insert(
        Some(centered),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::START,
            gap: gap(16.0),
            margin: LayoutRect {
                left: length(0.0),
                right: length(0.0),
                top: auto(),
                bottom: auto(),
            },
            max_size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        }),
    );
    let card = tree.insert(Some(cards), card_container());
    let handoff = tree.insert(Some(card), Text::Note.label("").wrap(true));
    tree.set_hidden(handoff, true);
    let follow_up = tree.insert(Some(card), Container::column().gap(6.0));
    tree.set_hidden(follow_up, true);
    let resume_line = tree.insert(
        Some(card),
        Container::wrapping_row(8.0, 4.0)
            .align_items(AlignItems::CENTER)
            .padding(crate::appearance::space(8.0))
            .background(Role::SurfaceAlt)
            .radius(6.0),
    );
    let resume_text = tree.insert(Some(resume_line), Text::Body.label("").wrap(true));
    let resume_button = tree.insert(
        Some(resume_line),
        Button::new("過去のレビューへ").control_size(ControlSize::Small),
    );
    tree.set_hidden(resume_line, true);
    tree.insert(Some(card), Text::Screen.label("新しいレビュー"));
    tree.insert(
        Some(card),
        Text::Note.label(
            "観点の違うレビュアーが同じ対象を独立にレビューし、次のラウンドで互いの指摘を\
             検証します。リードが毎ラウンド指摘を統合し、最終ラウンドで総合判定とレポートを出します。",
        )
        .wrap(true),
    );

    let target = section(tree, card, "レビュー対象");
    let kind = tree.insert(
        Some(target),
        SegmentedControl::new(
            TargetKind::ALL.iter().map(|k| k.label()),
            SegmentMode::SelectOne,
        )
        .control_size(crate::chrome::controls::control_size(ControlSize::Regular))
        .with_selected(&[0]),
    );
    let git = tree.insert(
        Some(target),
        Container::column().gap(crate::appearance::space(6.0)),
    );
    let repo_check = checked_field(
        tree,
        git,
        (
            "リポジトリ",
            "リポジトリ（作業ツリー内のパス）",
            "例: ~/repos/my-app",
        ),
        Slot::Repo,
    );
    let repo = repo_check.field;
    let refs = tree.insert(
        Some(git),
        Container::row().gap(crate::appearance::space(12.0)),
    );
    let base_col = tree.insert(
        Some(refs),
        Container::column().gap(crate::appearance::space(6.0)),
    );
    caption(tree, base_col, "比較元");
    let base = tree.insert(
        Some(base_col),
        TextField::new("自動（origin の既定ブランチ）", 300.0),
    );
    tree.set_accessible_label(base, "比較元");
    let head_col = tree.insert(
        Some(refs),
        Container::column().gap(crate::appearance::space(6.0)),
    );
    caption(tree, head_col, "比較先");
    let head = tree.insert(
        Some(head_col),
        TextField::new("作業ツリー（未コミットを含む）", 300.0),
    );
    tree.set_accessible_label(head, "比較先");
    caption(tree, git, "パスの絞り込み（任意・1行に1つ）");
    let filter = tree.insert(
        Some(git),
        TextArea::new("例: crates/noa-app\ndocs/release notes.md").min_lines(2),
    );
    tree.set_accessible_label(filter, "パスの絞り込み（任意・1行に1つ）");

    let files = tree.insert(
        Some(target),
        Container::column().gap(crate::appearance::space(6.0)),
    );
    let root_check = checked_field(
        tree,
        files,
        (
            "ルートのフォルダ",
            "ルートのフォルダ",
            "例: ~/repos/my-app/crates/store",
        ),
        Slot::Root,
    );
    let root_dir = root_check.field;
    caption(tree, files, "パス（任意・1行に1つ。空欄でフォルダ全体）");
    let paths = tree.insert(Some(files), TextArea::new("src/\nCargo.toml").min_lines(2));
    tree.set_accessible_label(paths, "パス（任意・1行に1つ。空欄でフォルダ全体）");

    let document = tree.insert(
        Some(target),
        Container::column().gap(crate::appearance::space(6.0)),
    );
    caption(tree, document, "文書（貼り付け）");
    let text = tree.insert(
        Some(document),
        TextArea::new("レビューしたい設計書・計画・仕様をここに貼り付けます").min_lines(4),
    );
    tree.set_accessible_label(text, "文書（貼り付け）");
    let file_check = checked_field(
        tree,
        document,
        (
            "文書のファイル",
            "またはファイル（本文が空のとき）",
            "例: ~/repos/my-app/docs/plan.md",
        ),
        Slot::DocumentFile,
    );
    let document_file = file_check.field;
    // In a row of its own, so it keeps its own width under the field.
    let pick_row = tree.insert(Some(document), Container::row());
    let pick_document = tree.insert(
        Some(pick_row),
        Button::new("選択…").control_size(ControlSize::Small),
    );
    let workdir_check = checked_field(
        tree,
        document,
        (
            "作業ディレクトリ",
            "作業ディレクトリ（任意・参照用）",
            "例: ~/repos/my-app",
        ),
        Slot::Workdir,
    );
    let document_workdir = workdir_check.field;
    tree.insert(
        Some(target),
        Text::Note.label(
            "開始時に対象をスナップショットとして保存し、全員が同じ内容をレビューします（作業ディレクトリ内の .noa/reviews/ に置かれ、git には載りません）。",
        )
        .wrap(true),
    );

    let ask = section(tree, card, "依頼・重点（任意）");
    let request = tree.insert(
        Some(ask),
        TextArea::new("例: ストアの書き換えです。ロックと再開まわりを重点的に見てください")
            .min_lines(2),
    );
    tree.set_accessible_label(request, "依頼・重点（任意）");

    let lead_col = section(tree, card, "リード（取りまとめ役）");
    let auto_host = tree.insert(
        Some(lead_col),
        Container::row().gap(crate::appearance::space(8.0)),
    );
    // What the auto assignment did, or why it cannot be used: under it.
    let auto_note = tree.insert(Some(lead_col), Container::column());
    let lead_row = tree.insert(
        Some(lead_col),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(6.0)),
    );
    // Nothing is known of what is installed yet: every kind is offered
    // until the check reports ([`apply_kinds`]).
    let kinds = AgentKind::ALL.to_vec();
    let lead_host = tree.insert(Some(lead_row), Container::row());
    let lead = insert_kind_menu(tree, lead_host, &kinds, kinds[0]);
    let lead_setup = insert_setup(tree, lead_row, kinds[0]);

    let panel_col = section(
        tree,
        card,
        &format!("レビュアー（{MIN_PANEL}〜{MAX_PANEL}体）・観点"),
    );
    let panel_list = tree.insert(
        Some(panel_col),
        Container::column().gap(crate::appearance::space(8.0)),
    );
    let panel = Form::for_kinds(&kinds)
        .panel
        .iter()
        .map(|choice| insert_row(tree, panel_list, &kinds, choice))
        .collect();
    let panel_foot = tree.insert(
        Some(panel_col),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(8.0)),
    );
    let add_row = tree.insert(
        Some(panel_foot),
        Button::new("＋ レビュアーを追加").control_size(ControlSize::Small),
    );
    // The note takes the width the button leaves and wraps in it (at a
    // large text size it would run past the card on one line).
    let numbering = tree.insert(Some(panel_foot), Container::new(super::fill()));
    note(
        tree,
        numbering,
        "同じエージェントの2体目以降は claude-2 … として参加します",
    );

    let rounds_col = section(tree, card, "ラウンド上限");
    let rounds_row = tree.insert(
        Some(rounds_col),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(10.0)),
    );
    let max_rounds = tree.insert(
        Some(rounds_row),
        rounds_input(MAX_MAX_ROUNDS, DEFAULT_MAX_ROUNDS),
    );
    let rounds_note = tree.insert(Some(rounds_row), Container::new(super::fill()));
    note(
        tree,
        rounds_note,
        "R1 は独立レビュー、R2 以降は相互検証。最終ラウンドでリードが総合判定を出します",
    );

    let foot = tree.insert(
        Some(root),
        Container::new(Style {
            flex_direction: FlexDirection::Row,
            align_items: AlignItems::CENTER,
            flex_shrink: 0.0,
            gap: gap(crate::appearance::space(12.0)),
            padding: LayoutRect {
                left: length(crate::appearance::space(24.0)),
                right: length(crate::appearance::space(24.0)),
                top: length(crate::appearance::space(10.0)),
                bottom: length(crate::appearance::space(10.0)),
            },
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(Role::Surface),
    );
    let notes = tree.insert(Some(foot), Container::column().grow(1.0));
    let note = tree.insert(Some(notes), Container::column());
    let blocker = tree.insert(Some(notes), Container::column());
    let start_button = tree.insert(
        Some(foot),
        emphasis::button("レビューを開始", Emphasis::Primary).default_button(true),
    );
    let (past_card, past) = insert_past_card(tree, cards);
    let mut parts = Parts {
        root,
        scroll,
        handoff,
        follow_up,
        cards,
        stacked: false,
        kind,
        git,
        files,
        document,
        repo,
        base,
        head,
        filter,
        root_dir,
        paths,
        structured_paths: None,
        text,
        document_file,
        pick_document,
        document_workdir,
        request,
        max_rounds,
        rounds_row,
        round_cap: MAX_MAX_ROUNDS,
        refilled: false,
        lead_host,
        lead,
        kinds,
        lead_setup,
        panel_list,
        panel,
        add_row,
        start_button,
        auto_host,
        auto_note,
        note,
        blocker,
        checks: [repo_check, root_check, file_check, workdir_check],
        resume_line,
        resume_text,
        resume_button,
        resumable: 0,
        past_card,
        past,
    };
    show_kind(tree, &parts, TargetKind::Git);
    sync_row_buttons(tree, &mut parts);
    parts
}

/// The round limit input, 1 to `cap`.
fn rounds_input(cap: RoundNo, value: RoundNo) -> NumberInput {
    NumberInput::new(1.0, f64::from(cap), f64::from(value))
        .step(1.0)
        .decimals(0)
        .stepper(true)
        .width(80.0)
}

/// Brings the top of the filled form into view and focuses its first
/// field (the repository, the root, or the document).
pub(super) fn show_top(tree: &mut UiTree, parts: &Parts, kind: TargetKind) {
    tree.update::<ScrollView, _>(parts.scroll, |s, cx| s.set_offset(cx, 0.0));
    let first = match kind {
        TargetKind::Git => parts.repo,
        TargetKind::Files => parts.root_dir,
        TargetKind::Document => parts.text,
    };
    tree.set_focus(Some(first));
}

/// Shows the fields of target `kind` only.
fn show_kind(tree: &mut UiTree, parts: &Parts, kind: TargetKind) {
    tree.set_hidden(parts.git, kind != TargetKind::Git);
    tree.set_hidden(parts.files, kind != TargetKind::Files);
    tree.set_hidden(parts.document, kind != TargetKind::Document);
}

fn selected_target(tree: &UiTree, parts: &Parts) -> TargetKind {
    tree.get::<SegmentedControl>(parts.kind)
        .and_then(|s| s.selected().iter().position(|on| *on))
        .and_then(|i| TargetKind::ALL.get(i).copied())
        .unwrap_or(TargetKind::Git)
}

/// The target kind changed: its fields show; `false` when `source` is not
/// the kind control.
pub(super) fn target_kind_changed(tree: &mut UiTree, parts: &Parts, source: WidgetId) -> bool {
    if source != parts.kind {
        return false;
    }
    let kind = selected_target(tree, parts);
    show_kind(tree, parts, kind);
    true
}

/// The model box and effort menu of one agent.
pub(super) struct SetupParts {
    host: WidgetId,
    pub(super) model: WidgetId,
    pub(super) effort: WidgetId,
}

const DEFAULT_MODEL: &str = "既定のモデル";
const DEFAULT_EFFORT: &str = "既定のエフォート";

fn insert_setup(tree: &mut UiTree, parent: WidgetId, kind: AgentKind) -> SetupParts {
    let host = tree.insert(
        Some(parent),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(6.0)),
    );
    let (model, effort) = insert_setup_controls(tree, host, kind);
    SetupParts {
        host,
        model,
        effort,
    }
}

fn insert_setup_controls(
    tree: &mut UiTree,
    host: WidgetId,
    kind: AgentKind,
) -> (WidgetId, WidgetId) {
    let model = tree.insert(
        Some(host),
        ComboBox::new(kind.models().iter().copied(), 190.0).placeholder(DEFAULT_MODEL),
    );
    let effort = tree.insert(
        Some(host),
        PopUpButton::new(std::iter::once(DEFAULT_EFFORT).chain(kind.efforts().iter().copied()))
            .control_size(crate::chrome::controls::control_size(
                noa_gpui_core::widgets::ControlSize::Regular,
            )),
    );
    (model, effort)
}

fn set_setup(tree: &mut UiTree, parts: &SetupParts, kind: AgentKind, setup: &AgentSetup) {
    let model = setup.model.clone().unwrap_or_default();
    tree.update::<ComboBox, _>(parts.model, |c, cx| c.set_text(cx, model));
    let effort = setup
        .effort
        .as_deref()
        .and_then(|e| kind.efforts().iter().position(|k| *k == e))
        .map_or(0, |i| i + 1);
    tree.update::<PopUpButton, _>(parts.effort, |p, cx| p.set_selected(cx, effort));
}

/// The lens menu's entries: the built-in lenses, then カスタム.
fn lens_labels() -> Vec<&'static str> {
    BuiltinLens::ALL
        .iter()
        .map(|l| l.label())
        .chain(std::iter::once("カスタム"))
        .collect()
}

/// A menu of `kinds`, `selected` picked (the first when it is not one).
fn insert_kind_menu(
    tree: &mut UiTree,
    host: WidgetId,
    kinds: &[AgentKind],
    selected: AgentKind,
) -> WidgetId {
    tree.insert(
        Some(host),
        PopUpButton::new(kinds.iter().map(|k| k.command()))
            .control_size(crate::chrome::controls::control_size(
                noa_gpui_core::widgets::ControlSize::Regular,
            ))
            .selected_index(kind_index(kinds, selected)),
    )
}

/// Where `kind` is in the menu of `kinds`; the first when it is not.
fn kind_index(kinds: &[AgentKind], kind: AgentKind) -> usize {
    kinds.iter().position(|&k| k == kind).unwrap_or(0)
}

fn insert_row(
    tree: &mut UiTree,
    list: WidgetId,
    kinds: &[AgentKind],
    choice: &ReviewerChoice,
) -> PanelRow {
    let host = tree.insert(
        Some(list),
        Container::column()
            .gap(crate::appearance::space(6.0))
            .padding(crate::appearance::space(8.0))
            .background(Role::SurfaceAlt)
            .radius(6.0),
    );
    let top = tree.insert(
        Some(host),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(6.0)),
    );
    let kind = insert_kind_menu(tree, top, kinds, choice.agent.kind);
    let setup = insert_setup(tree, top, choice.agent.kind);
    set_setup(tree, &setup, choice.agent.kind, &choice.agent.setup);
    spacer(tree, top);
    let remove = tree.insert(
        Some(top),
        Button::new("削除").control_size(ControlSize::Small),
    );
    // Wraps: at a large text size the free text goes under the menu
    // rather than past the card.
    let bottom = tree.insert(
        Some(host),
        Container::wrapping_row(crate::appearance::space(6.0), crate::appearance::space(6.0))
            .align_items(AlignItems::CENTER),
    );
    caption(tree, bottom, "観点");
    let (lens_index, custom_text) = match &choice.lens {
        LensChoice::Builtin(lens) => (
            BuiltinLens::ALL.iter().position(|l| l == lens).unwrap_or(0),
            String::new(),
        ),
        LensChoice::Custom(text) => (BuiltinLens::ALL.len(), text.clone()),
    };
    let lens = tree.insert(
        Some(bottom),
        PopUpButton::new(lens_labels())
            .control_size(crate::chrome::controls::control_size(
                noa_gpui_core::widgets::ControlSize::Regular,
            ))
            .selected_index(lens_index),
    );
    let custom = tree.insert(
        Some(bottom),
        TextField::new("観点を自由に記述（例: 国際化と翻訳漏れ）", 380.0),
    );
    tree.update::<TextField, _>(custom, |f, cx| f.set_text(cx, custom_text));
    tree.set_hidden(custom, lens_index < BuiltinLens::ALL.len());
    PanelRow {
        host,
        kind,
        setup,
        lens,
        custom,
        remove,
    }
}

fn sync_row_buttons(tree: &mut UiTree, parts: &mut Parts) {
    let removable = parts.panel.len() > MIN_PANEL;
    for row in &parts.panel {
        tree.set_enabled(row.remove, removable);
    }
    tree.set_enabled(parts.add_row, parts.panel.len() < MAX_PANEL);
}

/// Names every agent control by the row it belongs to (the rows' controls
/// are made again when a kind changes, so this follows each change).
pub(super) fn name_controls(tree: &mut UiTree, parts: &Parts) {
    for (id, what) in [
        (parts.lead, "リードのエージェント"),
        (parts.lead_setup.model, "リードのモデル"),
        (parts.lead_setup.effort, "リードのエフォート"),
    ] {
        tree.set_accessible_label(id, what);
    }
    let removable = parts.panel.len() > MIN_PANEL;
    for (index, row) in parts.panel.iter().enumerate() {
        let who = format!("レビュアー {}", index + 1);
        for (id, what) in [
            (row.kind, "のエージェント"),
            (row.setup.model, "のモデル"),
            (row.setup.effort, "のエフォート"),
            (row.lens, "の観点"),
            (row.custom, "の観点（自由記述）"),
        ] {
            tree.set_accessible_label(id, format!("{who}{what}"));
        }
        tree.set_accessible_label(
            row.remove,
            if removable {
                format!("{who}を削除")
            } else {
                format!("{who}を削除（レビュアーは {MIN_PANEL} 体以上必要です）")
            },
        );
    }
}

/// Adds a row of the last row's kind on the first lens nobody holds yet.
pub(super) fn add_row(tree: &mut UiTree, parts: &mut Parts) {
    if parts.panel.len() >= MAX_PANEL {
        return;
    }
    let kind = parts.panel.last().map_or(parts.kinds[0], |row| {
        selected_kind(tree, row.kind, &parts.kinds)
    });
    let held: Vec<usize> = parts
        .panel
        .iter()
        .filter_map(|row| tree.get::<PopUpButton>(row.lens).map(PopUpButton::selected))
        .collect();
    let lens = BuiltinLens::ALL
        .iter()
        .enumerate()
        .find(|(i, _)| !held.contains(i))
        .map_or(BuiltinLens::Correctness, |(_, l)| *l);
    let row = insert_row(
        tree,
        parts.panel_list,
        &parts.kinds,
        &ReviewerChoice {
            agent: kind.into(),
            lens: LensChoice::Builtin(lens),
        },
    );
    parts.panel.push(row);
    sync_row_buttons(tree, parts);
}

pub(super) fn remove_row(tree: &mut UiTree, parts: &mut Parts, index: usize, text: &mut TextStore) {
    if parts.panel.len() <= MIN_PANEL || index >= parts.panel.len() {
        return;
    }
    let row = parts.panel.remove(index);
    tree.remove(row.host, text);
    sync_row_buttons(tree, parts);
}

/// Handles a pop-up change in a reviewer row (its kind, or its lens);
/// `false` when `source` is in no row.
pub(super) fn row_changed(
    tree: &mut UiTree,
    parts: &mut Parts,
    source: WidgetId,
    text: &mut TextStore,
) -> bool {
    if let Some(row) = parts.panel.iter().find(|row| row.lens == source) {
        let custom = tree
            .get::<PopUpButton>(row.lens)
            .is_some_and(|p| p.selected() >= BuiltinLens::ALL.len());
        tree.set_hidden(row.custom, !custom);
        return true;
    }
    let Some(row) = parts.panel.iter_mut().find(|row| row.kind == source) else {
        return false;
    };
    let kind = selected_kind(tree, row.kind, &parts.kinds);
    clear_children(tree, row.setup.host, text);
    let (model, effort) = insert_setup_controls(tree, row.setup.host, kind);
    row.setup.model = model;
    row.setup.effort = effort;
    true
}

pub(super) fn lead_kind_changed(tree: &mut UiTree, parts: &mut Parts, text: &mut TextStore) {
    let kind = selected_kind(tree, parts.lead, &parts.kinds);
    clear_children(tree, parts.lead_setup.host, text);
    let (model, effort) = insert_setup_controls(tree, parts.lead_setup.host, kind);
    parts.lead_setup.model = model;
    parts.lead_setup.effort = effort;
}

/// Puts `form` into the start view. Entries of a kind the menus do not
/// offer are left out; those kinds come back.
pub(super) fn fill(
    tree: &mut UiTree,
    parts: &mut Parts,
    form: &Form,
    text: &mut TextStore,
) -> Vec<AgentKind> {
    parts.structured_paths = form.structured_paths.clone();
    let kind = TargetKind::ALL
        .iter()
        .position(|k| *k == form.kind)
        .unwrap_or(0);
    tree.update::<SegmentedControl, _>(parts.kind, |s, cx| s.set_selected(cx, &[kind]));
    show_kind(tree, parts, form.kind);
    for (id, value) in [
        (parts.repo, &form.repo),
        (parts.base, &form.base),
        (parts.head, &form.head),
        (parts.root_dir, &form.root),
        (parts.document_file, &form.document_file),
        (parts.document_workdir, &form.document_workdir),
    ] {
        let value = value.clone();
        tree.update::<TextField, _>(id, |f, cx| f.set_text(cx, value));
    }
    for (id, value) in [
        (parts.filter, &form.filter),
        (parts.paths, &form.paths),
        (parts.text, &form.text),
        (parts.request, &form.request),
    ] {
        let value = value.clone();
        tree.update::<TextArea, _>(id, |a, cx| a.set_text(cx, value));
    }
    if parts.round_cap != form.round_cap {
        // An input's range is fixed once made: a new one takes the cap.
        tree.remove(parts.max_rounds, text);
        parts.max_rounds = tree.insert(
            Some(parts.rounds_row),
            rounds_input(form.round_cap, form.max_rounds),
        );
        tree.move_child(parts.max_rounds, 0);
        parts.round_cap = form.round_cap;
    }
    let rounds = f64::from(form.max_rounds);
    tree.update::<NumberInput, _>(parts.max_rounds, |n, cx| n.set_value(cx, rounds));
    let (form, left_out) = form.clone().restricted(&parts.kinds);
    fill_agents(tree, parts, &form, text);
    left_out
}

pub(super) fn fill_agents(tree: &mut UiTree, parts: &mut Parts, form: &Form, text: &mut TextStore) {
    let lead = kind_index(&parts.kinds, form.lead.kind);
    tree.update::<PopUpButton, _>(parts.lead, |p, cx| p.set_selected(cx, lead));
    lead_kind_changed(tree, parts, text);
    set_setup(tree, &parts.lead_setup, form.lead.kind, &form.lead.setup);
    for row in std::mem::take(&mut parts.panel) {
        tree.remove(row.host, text);
    }
    parts.panel = form
        .panel
        .iter()
        .take(MAX_PANEL)
        .map(|choice| insert_row(tree, parts.panel_list, &parts.kinds, choice))
        .collect();
    sync_row_buttons(tree, parts);
}

/// Makes the agent menus offer `kinds` (rebuilt: a menu's entries are
/// fixed once made) and shows `form` in them; the kinds it had to leave
/// out come back.
pub(super) fn apply_kinds(
    tree: &mut UiTree,
    parts: &mut Parts,
    kinds: Vec<AgentKind>,
    form: &Form,
    text: &mut TextStore,
) -> Vec<AgentKind> {
    parts.kinds = kinds;
    clear_children(tree, parts.lead_host, text);
    parts.lead = insert_kind_menu(tree, parts.lead_host, &parts.kinds, parts.kinds[0]);
    fill(tree, parts, form, text)
}

/// Puts the file chosen in the open panel in the document file field.
pub(super) fn set_document_file(tree: &mut UiTree, parts: &Parts, path: &Path) {
    let path = path.display().to_string();
    tree.update::<TextField, _>(parts.document_file, |f, cx| f.set_text(cx, path));
}

pub(super) fn actions(parts: &Parts, actions: &mut Vec<(WidgetId, Action)>) {
    actions.push((parts.resume_button, Action::ShowPast));
    actions.push((parts.start_button, Action::Start));
    actions.push((parts.add_row, Action::AddPanelRow));
    actions.push((parts.pick_document, Action::PickDocument));
    for (index, row) in parts.panel.iter().enumerate() {
        actions.push((row.remove, Action::RemovePanelRow(index)));
    }
}

/// The kind `popup` shows: its index into the menu's `kinds`.
fn selected_kind(tree: &UiTree, popup: WidgetId, kinds: &[AgentKind]) -> AgentKind {
    tree.get::<PopUpButton>(popup)
        .and_then(|p| kinds.get(p.selected()).copied())
        .unwrap_or(kinds[0])
}

fn read_setup(tree: &UiTree, parts: &SetupParts, kind: AgentKind) -> AgentSetup {
    let model = tree
        .get::<ComboBox>(parts.model)
        .map(|c| c.text().trim().to_owned())
        .filter(|m| !m.is_empty());
    let effort = tree
        .get::<PopUpButton>(parts.effort)
        .and_then(|p| p.selected().checked_sub(1))
        .and_then(|i| kind.efforts().get(i))
        .map(|e| (*e).to_owned());
    AgentSetup { model, effort }
}

pub(super) fn rebuild_note(
    tree: &mut UiTree,
    parts: &Parts,
    link: &Link,
    detection: &Detection,
    text: &mut TextStore,
) {
    clear_children(tree, parts.note, text);
    let notes = [
        match link {
            Link::Live => None,
            Link::Connecting => Some("Noa に接続しています…".to_owned()),
            Link::Down(why) => Some(format!("Noa に接続できません: {why}")),
        },
        detection.note(),
    ];
    for note in notes.into_iter().flatten() {
        super::note(tree, parts.note, note);
    }
}

/// What is wrong with each typed path of the form's target, by field. An
/// empty required field is not wrong yet: the start button says it is
/// needed ([`show_blocker`]).
pub(super) fn problems(form: &Form, is_dir: IsDir) -> Vec<(Slot, String)> {
    let typed = |value: &str| !value.trim().is_empty();
    let mut out = Vec::new();
    let mut check = |slot, result: Result<PathBuf, String>| {
        if let Err(why) = result {
            out.push((slot, why));
        }
    };
    match form.kind {
        TargetKind::Git if typed(&form.repo) => {
            check(Slot::Repo, dir_path(&form.repo, "リポジトリ", is_dir))
        }
        TargetKind::Files if typed(&form.root) => {
            check(Slot::Root, dir_path(&form.root, "ルートのフォルダ", is_dir))
        }
        TargetKind::Document => {
            if !typed(&form.text) && typed(&form.document_file) {
                check(Slot::DocumentFile, expand(&form.document_file));
            }
            if typed(&form.document_workdir) {
                check(
                    Slot::Workdir,
                    dir_path(&form.document_workdir, "作業ディレクトリ", is_dir),
                );
            }
        }
        _ => {}
    }
    out
}

/// Shows under each path field what is wrong with it, and names it in the
/// field's accessible name too.
pub(super) fn show_checks(tree: &mut UiTree, parts: &Parts, form: &Form, is_dir: IsDir) {
    let found = problems(form, is_dir);
    for check in parts.checks {
        let why = found
            .iter()
            .find(|(slot, _)| *slot == check.slot)
            .map(|(_, why)| why.clone());
        tree.set_hidden(check.error, why.is_none());
        match why {
            Some(why) => {
                tree.set_accessible_label(check.field, format!("{}: {why}", check.name));
                let ink = crate::chrome::look::tone_ink(tree.theme(), Tone::Critical);
                tree.update::<noa_gpui_core::widgets::Label, _>(check.error, |label, cx| {
                    label.set_text(cx, format!("⚠ {why}"));
                    label.set_color(cx, ink);
                });
            }
            None => tree.set_accessible_label(check.field, check.name),
        }
    }
}

/// Shows by the start button why the form cannot start yet, or nothing.
pub(super) fn show_blocker(
    tree: &mut UiTree,
    parts: &Parts,
    why: Option<&str>,
    text: &mut TextStore,
) {
    clear_children(tree, parts.blocker, text);
    let Some(why) = why else {
        return;
    };
    let row = tree.insert(
        Some(parts.blocker),
        Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
    );
    tag(tree, row, "開始できません", Tone::Critical);
    tree.insert(Some(row), Text::Body.label(why).wrap(true));
}

/// Shows why the last start was refused under the form.
pub(super) fn show_refusal(tree: &mut UiTree, parts: &Parts, why: &str, text: &mut TextStore) {
    clear_children(tree, parts.note, text);
    let row = tree.insert(
        Some(parts.note),
        Container::row()
            .align_items(AlignItems::START)
            .gap(crate::appearance::space(6.0)),
    );
    tag(tree, row, "開始できません", Tone::Critical);
    tree.insert(Some(row), Text::Body.label(why).wrap(true));
}

pub(super) fn read(tree: &UiTree, parts: &Parts) -> Form {
    let field = |id: WidgetId| {
        tree.get::<TextField>(id)
            .map(|f| f.text().trim().to_owned())
            .unwrap_or_default()
    };
    // A path is kept as typed (a folder's name may end in a space); only
    // whether it is blank looks past spaces ([`dir_path`], [`expand`]).
    let path = |id: WidgetId| {
        tree.get::<TextField>(id)
            .map(|f| f.text().to_owned())
            .unwrap_or_default()
    };
    let area = |id: WidgetId| {
        tree.get::<TextArea>(id)
            .map(|a| a.text().to_owned())
            .unwrap_or_default()
    };
    let max_rounds = tree
        .get::<NumberInput>(parts.max_rounds)
        .map_or(DEFAULT_MAX_ROUNDS, |n| {
            n.value().round().clamp(1.0, f64::from(parts.round_cap)) as RoundNo
        });
    let kind = selected_kind(tree, parts.lead, &parts.kinds);
    let lead = AgentChoice {
        kind,
        setup: read_setup(tree, &parts.lead_setup, kind),
    };
    let panel = parts
        .panel
        .iter()
        .map(|row| {
            let kind = selected_kind(tree, row.kind, &parts.kinds);
            let lens_index = tree
                .get::<PopUpButton>(row.lens)
                .map_or(0, PopUpButton::selected);
            let lens = match BuiltinLens::ALL.get(lens_index) {
                Some(lens) => LensChoice::Builtin(*lens),
                None => LensChoice::Custom(field(row.custom)),
            };
            ReviewerChoice {
                agent: AgentChoice {
                    kind,
                    setup: read_setup(tree, &row.setup, kind),
                },
                lens,
            }
        })
        .collect();
    Form {
        kind: selected_target(tree, parts),
        repo: path(parts.repo),
        base: field(parts.base),
        head: field(parts.head),
        filter: area(parts.filter),
        root: path(parts.root_dir),
        paths: area(parts.paths),
        structured_paths: parts.structured_paths.clone().filter(|selection| {
            let displayed = match selection.kind {
                TargetKind::Git => area(parts.filter),
                TargetKind::Files => area(parts.paths),
                TargetKind::Document => return false,
            };
            selection.kind == selected_target(tree, parts) && selection.displayed == displayed
        }),
        text: area(parts.text),
        document_file: path(parts.document_file),
        document_workdir: path(parts.document_workdir),
        request: area(parts.request).trim().to_owned(),
        round_cap: parts.round_cap,
        max_rounds,
        lead,
        panel,
    }
}

/// Rebuilds the list of past reviews, newest first: open read-only
/// (finished, or running in another window), or resume (unfinished).
pub(super) fn rebuild_past(
    tree: &mut UiTree,
    parts: &mut Parts,
    past: &[Listed],
    total: usize,
    now: Millis,
    actions: &mut Vec<(WidgetId, Action)>,
    text: &mut TextStore,
) {
    clear_children(tree, parts.past, text);
    let resumable = past
        .iter()
        .filter(|l| l.summary.as_ref().is_ok_and(|s| !s.closed && !s.busy))
        .count();
    parts.resumable = resumable;
    show_resume_line(tree, parts, resumable);
    if past.is_empty() {
        super::note(tree, parts.past, "まだレビューはありません");
        return;
    }
    let small = |label: &str| Button::new(label).control_size(ControlSize::Small);
    for listed in past {
        let row = tree.insert(
            Some(parts.past),
            Container::column().gap(crate::appearance::space(6.0)),
        );
        let info = tree.insert(
            Some(row),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                min_size: LayoutSize {
                    width: length(0.0),
                    height: auto(),
                },
                gap: gap(3.0),
                ..Default::default()
            }),
        );
        let summary = match &listed.summary {
            Ok(summary) => summary,
            Err(why) => {
                tree.insert(Some(info), Text::Heading.label(dir_name(&listed.dir)));
                let tags = tree.insert(
                    Some(info),
                    Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
                );
                tag(tree, tags, "記録を読めません", Tone::Critical);
                super::note(tree, info, why.clone());
                let buttons = tree.insert(Some(row), Container::wrapping_row(6.0, 4.0));
                let reveal = tree.insert(
                    Some(buttons),
                    small("フォルダを開く").tooltip(
                        "記録のフォルダを Finder で開きます（中身を確かめる・移す・消すため）",
                    ),
                );
                actions.push((reveal, Action::RevealPast(listed.dir.clone())));
                continue;
            }
        };
        tree.insert(
            Some(info),
            Text::Heading.label(summary.label.clone()).wrap(true),
        );
        let tags = tree.insert(
            Some(info),
            Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
        );
        let (status, tone) = match (summary.closed, summary.busy) {
            (true, _) => (super::STATE_CLOSED, Tone::Neutral),
            (false, true) => (super::STATE_ELSEWHERE, Tone::Neutral),
            (false, false) => (super::STATE_INTERRUPTED, Tone::Warning),
        };
        state_mark(tree, tags, Look::new(tone, status));
        tag(tree, tags, summary.kind.label(), Tone::Neutral);
        if let Some(decision) = summary.decision {
            state_mark(
                tree,
                tags,
                Look::new(super::decision_tone(decision), decision.label()),
            );
        }
        let counts: Vec<String> = Severity::ALL
            .iter()
            .zip(summary.severities)
            .filter(|(_, n)| *n > 0)
            .map(|(s, n)| format!("{} {n}", s.label()))
            .collect();
        if !counts.is_empty() {
            caption(tree, tags, counts.join(" · "));
        }
        caption(
            tree,
            tags,
            format!("{}/{} ラウンド", summary.rounds, summary.max_rounds),
        );
        caption(tree, tags, age(now, summary.created_at));

        let buttons = tree.insert(Some(row), Container::wrapping_row(6.0, 4.0));
        let dir: PathBuf = listed.dir.clone();
        let open = if !summary.closed && !summary.busy {
            let resume = tree.insert(Some(buttons), small("再開"));
            (resume, Action::ResumePast(dir.clone()))
        } else {
            (
                tree.insert(Some(buttons), small("表示")),
                Action::OpenPast(dir.clone()),
            )
        };
        actions.push(open);
        if !summary.closed && !summary.busy {
            let view = tree.insert(Some(buttons), small("表示"));
            actions.push((view, Action::OpenPast(dir.clone())));
        }
        let again = tree.insert(
            Some(buttons),
            small("再レビュー").tooltip(
                "同じ対象・パネル・依頼で開始ビューを埋め、前回の指摘を根拠付きで再確認します",
            ),
        );
        tree.set_accessible_label(again, format!("{} を同じ設定で再レビュー", summary.label));
        actions.push((again, Action::ReviewAgain(Some(dir))));
    }
    if total > past.len() {
        let more = tree.insert(
            Some(parts.past),
            Container::row()
                .align_items(AlignItems::CENTER)
                .gap(crate::appearance::space(10.0)),
        );
        caption(
            tree,
            more,
            format!("全 {total} 件のうち新しい {} 件", past.len()),
        );
        let button = tree.insert(
            Some(more),
            small(&format!(
                "さらに {} 件表示",
                PAST_LIMIT.min(total - past.len())
            )),
        );
        actions.push((button, Action::MorePast));
    }
}

fn dir_name(dir: &Path) -> String {
    dir.file_name().map_or_else(
        || dir.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// How long ago `at` was: `たった今`, `5分前`, `3時間前`, `2日前`.
pub(super) fn age(now: Millis, at: Millis) -> String {
    let minutes = now.saturating_sub(at) / 60_000;
    match minutes {
        0 => "たった今".to_owned(),
        1..60 => format!("{minutes}分前"),
        60..1440 => format!("{}時間前", minutes / 60),
        _ => format!("{}日前", minutes / 1440),
    }
}

/// `typed` with a leading `~` expanded; it must be absolute.
fn expand(typed: &str) -> Result<PathBuf, String> {
    let path = match typed.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            let Some(home) = std::env::var_os("HOME") else {
                return Err("ホームディレクトリが分かりません".into());
            };
            PathBuf::from(home).join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(typed),
    };
    if !path.is_absolute() {
        return Err(format!("{typed} は絶対パスではありません"));
    }
    Ok(path)
}

/// How the form tells whether a typed path is a folder.
pub(crate) type IsDir = fn(&Path) -> bool;

/// A folder on this machine: what every real form goes by.
pub(crate) fn is_dir(path: &Path) -> bool {
    path.is_dir()
}

/// A typed directory, which must exist.
fn dir_path(typed: &str, what: &str, is_dir: IsDir) -> Result<PathBuf, String> {
    if typed.trim().is_empty() {
        return Err(format!("{what}を指定してください"));
    }
    let path = expand(typed)?;
    if !is_dir(&path) {
        return Err(format!("{} はフォルダではありません", path.display()));
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_restricted_to_installed_kinds_says_what_it_left_out() {
        let row = |kind: AgentKind, lens| ReviewerChoice {
            agent: kind.into(),
            lens: LensChoice::Builtin(lens),
        };
        let form = Form {
            lead: AgentKind::Claude.into(),
            panel: vec![
                row(AgentKind::Codex, BuiltinLens::Security),
                row(AgentKind::Claude, BuiltinLens::Correctness),
                row(AgentKind::Codex, BuiltinLens::Design),
            ],
            ..Form::default()
        };
        let (form, left_out) = form.restricted(&[AgentKind::Codex]);
        assert_eq!(left_out, [AgentKind::Claude]);
        assert_eq!(form.lead.kind, AgentKind::Codex);
        assert_eq!(form.panel.len(), 2);
        assert!(form.panel.iter().all(|r| r.agent.kind == AgentKind::Codex));
    }

    #[test]
    fn a_past_review_shows_its_age() {
        let now = 10 * 86_400_000;
        assert_eq!(age(now, now - 30_000), "たった今");
        assert_eq!(age(now, now - 5 * 60_000), "5分前");
        assert_eq!(age(now, now - 3 * 3_600_000), "3時間前");
        assert_eq!(age(now, now - 2 * 86_400_000), "2日前");
        assert_eq!(age(now, now + 1), "たった今");
    }

    #[test]
    fn the_form_turns_into_each_kind_of_target() {
        let dir = std::env::temp_dir();
        let dir_text = dir.display().to_string();
        let git = Form {
            repo: dir_text.clone(),
            head: "feat/x".into(),
            filter: "src/\n\n docs/release notes.md \n".into(),
            ..Form::default()
        };
        let target = git.target().unwrap();
        assert_eq!(target.kind, TargetKind::Git);
        assert_eq!(target.head, Head::Ref("feat/x".into()));
        assert_eq!(target.base, None);
        assert_eq!(target.paths, ["src/", " docs/release notes.md "]);
        assert!(
            Form::default()
                .target()
                .unwrap_err()
                .contains("リポジトリを指定")
        );

        let files = Form {
            kind: TargetKind::Files,
            root: dir_text.clone(),
            paths: "a.rs\n\n b/ \n".into(),
            ..Form::default()
        };
        assert_eq!(files.target().unwrap().paths, ["a.rs", " b/ "]);

        let doc = Form {
            kind: TargetKind::Document,
            text: "\n  plan\n".into(),
            document_workdir: dir_text,
            ..Form::default()
        };
        let target = doc.target().unwrap();
        assert_eq!(target.text.as_deref(), Some("\n  plan\n"), "kept as typed");
        assert_eq!(target.workdir.as_deref(), Some(dir.as_path()));
        let empty = Form {
            kind: TargetKind::Document,
            text: " \n\t\n".into(),
            ..Form::default()
        };
        assert!(empty.target().is_err());
        let relative = Form {
            kind: TargetKind::Document,
            document_file: "plan.md".into(),
            ..Form::default()
        };
        assert!(relative.target().unwrap_err().contains("絶対パス"));
    }
}

/// A narrow form stacks the past reviews under it: a line atop the form
/// then says how many of them can be resumed and leads to them.
fn show_resume_line(tree: &mut UiTree, parts: &Parts, resumable: usize) {
    tree.set_hidden(parts.resume_line, !parts.stacked || resumable == 0);
    tree.update::<noa_gpui_core::widgets::Label, _>(parts.resume_text, |label, cx| {
        label.set_text(
            cx,
            format!(
                "中断したレビューが {resumable} 件あります（フォームの下の一覧から再開できます）"
            ),
        )
    });
    tree.set_accessible_label(
        parts.resume_button,
        format!("過去のレビューへ移動（中断したレビュー {resumable} 件）"),
    );
}

/// Brings the past reviews into view.
pub(super) fn reveal_past(tree: &mut UiTree, parts: &Parts) {
    if let Some(size) = tree.layout(parts.past_card).map(|l| l.rect) {
        tree.reveal(
            parts.past_card,
            noa_gpui_scene::Rect::new(0.0, 0.0, size.width, size.height.min(240.0)),
        );
    }
}

/// Reflow the existing form and history without replacing text inputs.
pub(super) fn adapt(tree: &mut UiTree, parts: &mut Parts, width: f32) {
    use noa_gpui_core::Widget;
    let stacked = width < 1100.0;
    if stacked == parts.stacked {
        return;
    }
    parts.stacked = stacked;
    let resumable = parts.resumable;
    show_resume_line(tree, parts, resumable);
    if let Some(mut style) = tree.get::<Container>(parts.cards).map(Widget::style) {
        style.flex_direction = if stacked {
            FlexDirection::Column
        } else {
            FlexDirection::Row
        };
        tree.update::<Container, _>(parts.cards, |cards, cx| cards.set_style(cx, style));
    }
}
