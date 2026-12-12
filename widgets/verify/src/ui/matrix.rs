//! The 基準 tab after round 1 starts: the criteria × verifier matrix. One
//! row per criterion (id, priority, statement, ruling), one column per
//! verifier, each cell that verifier's latest result (✓ ✗ ⊘ –) with a
//! re-run mark and a cross-check outcome. A criterion selects its thread;
//! a result opens the evidence that result cites without losing filters.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, JustifyContent, Rect as LayoutRect, Size as LayoutSize, auto,
    length, percent,
};
use noa_gpui_core::widgets::{Button, Container, ControlSize, Pressable, Tone, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use verify::model::rules::History;
use verify::model::types::{
    Criterion, CrossOutcome, Outcome, PartId, Priority, Rerun, RulingKind, Session, Subject,
};

use crate::chrome::look::Look;
use crate::chrome::text::{STRONG, Text};

use super::{Action, caption, keep_scroll, note, ruling_tone, scroll_column, state, tag};

/// A verifier column's width at 100 % text when there is room; the columns
/// narrow no further than [`CELL_MIN`], which holds a cell's widest line
/// (「⇄✓ 追試で再現」) unbroken.
const CELL: f32 = 96.0;
const CELL_MIN: f32 = 88.0;
/// The space between neighbouring columns, so one cell's lines never run
/// into the next one's.
const COLUMN_GAP: f32 = 8.0;
const RULING: f32 = 80.0;
const NAME: f32 = 140.0;
/// The criterion column's least width at 100 % text in the grid.
const NAME_MIN: f32 = 120.0;
const CELL_SHRINK: f32 = 8.0;

/// Whether the criteria × verifier grid fits a pane `width` wide with
/// `verifiers` columns at the saved text scale; when it does not, each
/// criterion lists its verifiers' results under it instead.
pub(super) fn grid_fits(width: f32, verifiers: usize) -> bool {
    let need = NAME_MIN + CELL_MIN * verifiers as f32 + RULING;
    // The list's and the grid's padding, and the columns' gaps.
    width
        >= crate::appearance::font(need)
            + 48.0
            + crate::appearance::space(COLUMN_GAP) * (verifiers as f32 + 1.0)
}

/// A question a person can ask of the latest results and rulings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    MustPending,
    Failed,
    Differed,
    Blocked,
    Untested,
}

impl Filter {
    const ALL: [Self; 6] = [
        Self::All,
        Self::MustPending,
        Self::Failed,
        Self::Differed,
        Self::Blocked,
        Self::Untested,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "すべて",
            Self::MustPending => "必須・未解決",
            Self::Failed => "不合格",
            Self::Differed => "再実行の相違",
            Self::Blocked => "実行不能",
            Self::Untested => "未実施",
        }
    }

    pub(super) fn passes(self, session: &Session, criterion: &Criterion) -> bool {
        let ruling = session.ruling(&criterion.id).map(|r| r.kind);
        match self {
            Self::All => true,
            Self::MustPending => {
                criterion.priority == Priority::Must
                    && !matches!(
                        ruling,
                        Some(RulingKind::Verified | RulingKind::NotApplicable)
                    )
            }
            Self::Failed => ruling == Some(RulingKind::Failed),
            Self::Differed => session
                .verifiers
                .iter()
                .filter_map(|part| session.latest_result(&part.id, &criterion.id))
                .flat_map(|result| &result.evidence)
                .any(|key| {
                    session
                        .evidence_item(key)
                        .is_some_and(|item| matches!(item.rerun, Some(Rerun::Differed { .. })))
                }),
            Self::Blocked => session.verifiers.iter().any(|part| {
                session
                    .latest_result(&part.id, &criterion.id)
                    .is_some_and(|r| r.outcome == Outcome::Blocked)
            }),
            Self::Untested => session.verifiers.iter().any(|part| {
                session
                    .latest_result(&part.id, &criterion.id)
                    .is_none_or(|r| r.outcome == Outcome::NotTested)
            }),
        }
    }
}

/// The outcomes reported about the result shown, not about an older one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Crossed {
    reproduced: bool,
    not_reproduced: bool,
    disputed: bool,
}

impl Crossed {
    fn mark(self) -> Option<&'static str> {
        match (self.reproduced, self.not_reproduced, self.disputed) {
            (false, false, false) => None,
            (true, false, false) => Some("⇄✓"),
            (false, true, false) => Some("⇄✗"),
            (false, false, true) => Some("⇄?"),
            _ => Some("⇄±"),
        }
    }

    fn label(self) -> &'static str {
        match self.mark() {
            None => "追試なし",
            Some("⇄✓") => "追試: 再現",
            Some("⇄✗") => "追試: 再現せず",
            Some("⇄?") => "追試: 異議・未解決",
            _ => "追試: 結果が分かれています",
        }
    }

    fn line(self) -> Option<String> {
        let word = match self.mark()? {
            "⇄✓" => "追試で再現",
            "⇄✗" => "再現せず",
            "⇄?" => "異議あり",
            _ => "追試が混在",
        };
        Some(format!("{} {word}", self.mark()?))
    }

    fn needs_attention(self) -> bool {
        self.not_reproduced || self.disputed
    }
}

/// What one cell shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Cell {
    /// The latest result; `None` when the verifier reported none.
    pub outcome: Option<Outcome>,
    /// A re-run problem takes precedence over a match; ↻! is a matched
    /// exit code whose log was not stored, ↻ a match with its log stored.
    pub rerun: Option<&'static str>,
    /// Another verifier cross-checked the result shown: a check is about
    /// the result its verifier had as of the round before the check (L1-6
    /// rule 1), so one on an earlier result marks nothing here.
    pub crossed: Crossed,
}

impl Cell {
    pub(super) fn lines(&self) -> Vec<String> {
        let mut lines = vec![match self.outcome {
            Some(outcome) => format!("{} {}", outcome.mark(), outcome.label()),
            None => "· 結果なし".to_owned(),
        }];
        lines.extend(self.rerun.map(|mark| {
            let word = match mark {
                "≠" => "再実行相違",
                "↻" => "再実行一致",
                "↻!" => "ログ未保存",
                "⏱" => "時間切れ",
                _ => "未再実行",
            };
            format!("{mark} {word}")
        }));
        lines.extend(self.crossed.line());
        lines
    }

    /// The lines under the result, each with whether it needs a look.
    fn marks(&self) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        if let Some(mark) = self.rerun {
            let line = self.lines()[1].clone();
            out.push((line, matches!(mark, "≠" | "⏱" | "↻–" | "↻!")));
        }
        if let Some(line) = self.crossed.line() {
            out.push((line, self.crossed.needs_attention()));
        }
        out
    }

    /// The result's own tone: a reported pass stays a pass; what needs a
    /// look is marked on its own line ([`Self::marks`]).
    fn result_tone(&self) -> Tone {
        outcome_tone(self.outcome)
    }

    /// Whether anything in the cell needs a look (the result, a re-run or a
    /// cross-check).
    pub(super) fn tone(&self) -> Tone {
        if self.outcome == Some(Outcome::Fail) {
            Tone::Critical
        } else if matches!(self.rerun, Some("≠" | "⏱" | "↻–" | "↻!"))
            || self.crossed.needs_attention()
        {
            Tone::Warning
        } else {
            outcome_tone(self.outcome)
        }
    }

    fn description(&self) -> String {
        let rerun = match self.rerun {
            Some("≠") => "再実行の終了コードが相違（出力内容は未比較）",
            Some("↻") => "再実行の終了コードが一致・ログ保存済み（出力内容は未比較）",
            Some("↻!") => "再実行の終了コードが一致・ログ未保存（出力内容は未比較）",
            Some("⏱") => "再実行が時間切れ",
            Some("↻–") => "再実行されていません",
            _ => "再実行の結果なし",
        };
        format!(
            "{} · {rerun} · {}",
            self.outcome.map_or("結果なし", Outcome::label),
            self.crossed.label()
        )
    }
}

/// `part`'s cell for `criterion`.
pub(super) fn cell(session: &Session, part: &PartId, criterion: &str) -> Cell {
    let latest = session.latest_result(part, criterion);
    let reruns: Vec<&Rerun> = latest
        .into_iter()
        .flat_map(|r| &r.evidence)
        .filter_map(|key| session.evidence_item(key)?.rerun.as_ref())
        .collect();
    let rerun = if reruns.iter().any(|r| matches!(r, Rerun::Differed { .. })) {
        Some("≠")
    } else if reruns.iter().any(|r| matches!(r, Rerun::TimedOut { .. })) {
        Some("⏱")
    } else if reruns.iter().any(|r| matches!(r, Rerun::NotRun { .. })) {
        Some("↻–")
    } else if reruns
        .iter()
        .any(|r| matches!(r, Rerun::Matched { log: None, .. }))
    {
        Some("↻!")
    } else if reruns.iter().any(|r| matches!(r, Rerun::Matched { .. })) {
        Some("↻")
    } else {
        None
    };
    let mut crossed = Crossed::default();
    if let Some(latest) = latest {
        for c in History::of(session, criterion).checks {
            if matches!(&c.check.subject, Subject::Result { part: p, .. } if p == part)
                && c.about.is_some_and(|about| std::ptr::eq(about, latest))
            {
                match c.check.outcome {
                    CrossOutcome::Reproduced => crossed.reproduced = true,
                    CrossOutcome::NotReproduced => crossed.not_reproduced = true,
                    CrossOutcome::Disputed => crossed.disputed = true,
                }
            }
        }
    }
    Cell {
        outcome: latest.map(|r| r.outcome),
        rerun,
        crossed,
    }
}

fn outcome_tone(outcome: Option<Outcome>) -> Tone {
    match outcome {
        Some(Outcome::Pass) => Tone::Success,
        Some(Outcome::Fail) => Tone::Critical,
        Some(Outcome::Blocked) => Tone::Warning,
        Some(Outcome::NotTested) | None => Tone::Neutral,
    }
}

/// One verifier's latest result for `criterion`: the result in its own tone,
/// then each re-run and cross-check line, those that need a look in the
/// warning ink. Pressed, it shows the evidence the result cites.
fn result(
    tree: &mut UiTree,
    parent: WidgetId,
    session: &Session,
    criterion: &Criterion,
    part: &PartId,
    centered: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let cell = cell(session, part, &criterion.id);
    if cell.outcome.is_none() {
        tree.insert(Some(parent), Text::Note.label("· 結果なし"));
        return;
    }
    let press = tree.insert(
        Some(parent),
        Pressable::new(Style {
            flex_direction: FlexDirection::Column,
            align_items: if centered {
                AlignItems::CENTER
            } else {
                AlignItems::START
            },
            gap: super::gap(2.0),
            ..Default::default()
        })
        .label(format!(
            "{} {}: {}{}。引用した証跡を表示",
            criterion.id,
            part,
            cell.description(),
            if cell.tone() != cell.result_tone() {
                "（要確認）"
            } else {
                ""
            }
        ))
        .tooltip(cell.description())
        .radius(4.0),
    );
    if let Some(result) = cell.lines().into_iter().next() {
        state(tree, press, result, cell.result_tone());
    }
    for (line, attention) in cell.marks() {
        let label = if attention {
            Look::new(Tone::Warning, line)
                .text(tree.theme(), Text::Note)
                .wrap(true)
        } else {
            Text::Note.label(line).wrap(true)
        };
        tree.insert(Some(press), label);
    }
    actions.push((
        press,
        Action::ShowResultEvidence(part.clone(), criterion.id.clone()),
    ));
}

fn cell_box(tree: &mut UiTree, parent: WidgetId, basis: f32, min: f32) -> WidgetId {
    tree.insert(
        Some(parent),
        Container::new(Style {
            min_size: LayoutSize {
                width: length(crate::appearance::font(min)),
                height: length(28.0),
            },
            flex_basis: length(basis),
            flex_grow: 0.0,
            flex_shrink: CELL_SHRINK,
            align_items: AlignItems::CENTER,
            justify_content: JustifyContent::CENTER,
            ..Default::default()
        }),
    )
}

fn verifier_box(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
    cell_box(tree, parent, crate::appearance::font(CELL), CELL_MIN)
}

fn ruling_box(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
    cell_box(tree, parent, crate::appearance::font(RULING), RULING)
}

/// The criterion column: takes what the cells leave.
fn name_box(tree: &mut UiTree, parent: WidgetId) -> WidgetId {
    tree.insert(
        Some(parent),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: length(crate::appearance::font(NAME)),
            min_size: LayoutSize {
                width: length(0.0),
                height: auto(),
            },
            gap: super::gap(2.0),
            padding: LayoutRect {
                left: length(6.0),
                right: length(4.0),
                top: length(4.0),
                bottom: length(4.0),
            },
            ..Default::default()
        }),
    )
}

pub(super) fn insert(
    tree: &mut UiTree,
    host: WidgetId,
    session: &Session,
    selected: Option<&str>,
    filter: Filter,
    grid: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let list = scroll_column(tree, host, 10.0);
    keep_scroll(tree, list, session, "matrix");
    tree.insert(
        Some(list),
        Text::Heading.label("受け入れ基準 × 検証者（各検証者の最新の結果）"),
    );
    let filters = tree.insert(Some(list), Container::wrapping_row(6.0, 4.0));
    for candidate in Filter::ALL {
        let count = session
            .criteria
            .iter()
            .filter(|c| candidate.passes(session, c))
            .count();
        let button = tree.insert(
            Some(filters),
            Button::new(format!("{} · {count}", candidate.label()))
                .control_size(ControlSize::Small)
                .selected(filter == candidate),
        );
        actions.push((button, Action::FilterCriteria(candidate)));
    }
    let shown = session
        .criteria
        .iter()
        .filter(|c| filter.passes(session, c))
        .count();
    caption(
        tree,
        list,
        format!("表示 {shown} / 全 {} 基準", session.criteria.len()),
    );
    if !grid {
        stacked(tree, list, session, selected, filter, actions);
        legend(tree, list);
        return;
    }
    let grid = tree.insert(
        Some(list),
        Container::column()
            .gap(crate::appearance::space(2.0))
            .padding(crate::appearance::space(8.0))
            .background(Role::Surface)
            .border(1.0, Role::Separator)
            .radius(8.0),
    );
    let header = tree.insert(
        Some(grid),
        Container::row()
            .gap(crate::appearance::space(COLUMN_GAP))
            .align_items(AlignItems::CENTER),
    );
    let h = name_box(tree, header);
    caption(tree, h, "基準");
    for part in &session.verifiers {
        let c = verifier_box(tree, header);
        tree.insert(
            Some(c),
            Text::Note
                .label(part.id.to_string())
                .color(Role::Muted)
                .truncation(Truncation::Tail),
        );
    }
    let c = ruling_box(tree, header);
    caption(tree, c, "判定");
    if session.criteria.is_empty() {
        note(tree, list, "受け入れ基準はまだありません");
    }
    if shown == 0 && !session.criteria.is_empty() {
        note(
            tree,
            list,
            "条件に合う基準はありません。「すべて」で全基準に戻れます",
        );
    }
    for criterion in session
        .criteria
        .iter()
        .filter(|c| filter.passes(session, c))
    {
        let is_selected = selected == Some(criterion.id.as_str());
        let press = tree.insert(
            Some(grid),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            })
            .radius(6.0),
        );
        let row = tree.insert(
            Some(press),
            Container::row()
                .gap(crate::appearance::space(COLUMN_GAP))
                .align_items(AlignItems::CENTER)
                .background(if is_selected {
                    Role::SurfaceAlt
                } else {
                    Role::Surface
                })
                .radius(6.0)
                .grow(1.0),
        );
        let name = name_box(tree, row);
        let name = tree.insert(
            Some(name),
            Pressable::new(Style {
                flex_direction: FlexDirection::Column,
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            })
            .label(format!("{} {}", criterion.id, criterion.statement))
            .tooltip(criterion.statement.clone())
            .selected(is_selected)
            .radius(6.0),
        );
        actions.push((
            name,
            Action::SelectCriterion((!is_selected).then(|| criterion.id.clone())),
        ));
        let line = tree.insert(
            Some(name),
            Container::wrapping_row(crate::appearance::space(4.0), 2.0)
                .align_items(AlignItems::CENTER),
        );
        tree.insert(
            Some(line),
            Text::Note
                .label(criterion.id.clone())
                .weight(STRONG)
                .color(Role::Text),
        );
        tag(
            tree,
            line,
            criterion.priority.label(),
            match criterion.priority {
                verify::model::types::Priority::Must => Tone::Neutral,
                verify::model::types::Priority::Should => Tone::Neutral,
            },
        );
        tree.insert(
            Some(name),
            Text::Note
                .label(criterion.statement.clone())
                .wrap(true)
                .max_lines(2)
                .truncation(Truncation::Tail)
                .color(Role::Text),
        );
        for part in &session.verifiers {
            let at = verifier_box(tree, row);
            result(tree, at, session, criterion, &part.id, true, actions);
        }
        let at = ruling_box(tree, row);
        match session.ruling(&criterion.id) {
            Some(r) => state(tree, at, r.kind.label(), ruling_tone(r.kind)),
            None => caption(tree, at, "未判定"),
        }
    }
    legend(tree, list);
}

/// The narrow form of the grid: each criterion with its ruling, then one
/// line per verifier with that verifier's result.
fn stacked(
    tree: &mut UiTree,
    list: WidgetId,
    session: &Session,
    selected: Option<&str>,
    filter: Filter,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    for criterion in session
        .criteria
        .iter()
        .filter(|c| filter.passes(session, c))
    {
        let is_selected = selected == Some(criterion.id.as_str());
        let card = tree.insert(
            Some(list),
            Container::column()
                .gap(crate::appearance::space(6.0))
                .padding(crate::appearance::space(8.0))
                .background(if is_selected {
                    Role::SurfaceAlt
                } else {
                    Role::Surface
                })
                .border(1.0, Role::Separator)
                .radius(8.0),
        );
        let name = tree.insert(
            Some(card),
            Pressable::new(Style {
                flex_direction: FlexDirection::Column,
                gap: super::gap(2.0),
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            })
            .label(format!("{} {}", criterion.id, criterion.statement))
            .tooltip(criterion.statement.clone())
            .selected(is_selected)
            .radius(6.0),
        );
        actions.push((
            name,
            Action::SelectCriterion((!is_selected).then(|| criterion.id.clone())),
        ));
        let line = tree.insert(
            Some(name),
            Container::wrapping_row(crate::appearance::space(6.0), 2.0)
                .align_items(AlignItems::CENTER),
        );
        tree.insert(Some(line), Text::Heading.label(criterion.id.clone()));
        tag(tree, line, criterion.priority.label(), Tone::Neutral);
        caption(tree, line, "判定");
        match session.ruling(&criterion.id) {
            Some(r) => state(tree, line, r.kind.label(), ruling_tone(r.kind)),
            None => caption(tree, line, "未判定"),
        }
        tree.insert(
            Some(name),
            Text::Body
                .label(criterion.statement.clone())
                .wrap(true)
                .max_lines(2)
                .truncation(Truncation::Tail),
        );
        for part in &session.verifiers {
            let row = tree.insert(
                Some(card),
                Container::row()
                    .align_items(AlignItems::START)
                    .gap(crate::appearance::space(8.0)),
            );
            let who = tree.insert(
                Some(row),
                Container::new(Style {
                    flex_shrink: 0.0,
                    min_size: LayoutSize {
                        width: length(crate::appearance::font(84.0)),
                        height: auto(),
                    },
                    padding: LayoutRect {
                        left: length(0.0),
                        right: length(0.0),
                        top: length(4.0),
                        bottom: length(0.0),
                    },
                    ..Default::default()
                }),
            );
            tree.insert(
                Some(who),
                Text::Note
                    .label(part.id.to_string())
                    .truncation(Truncation::Tail),
            );
            let at = tree.insert(
                Some(row),
                Container::new(Style {
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: length(0.0),
                    min_size: LayoutSize {
                        width: length(0.0),
                        height: auto(),
                    },
                    ..Default::default()
                }),
            );
            result(tree, at, session, criterion, &part.id, false, actions);
        }
    }
}

const LEGEND: [(&str, &str); 3] = [
    (
        "結果",
        "検証者が報告した最新の結果（✓ 成功 · ✗ 失敗 · ⊘ 実行不能 · – 未実施）。要確認の再実行・追試は、その行を黄の太字で示します",
    ),
    (
        "再実行",
        "証跡のコマンドを再実行して終了コードだけを比べた結果（出力内容は未比較）。↻ 再実行一致 · ↻! 一致したがログ未保存 · ≠ 再実行相違 · ⏱ 時間切れ · ↻– 未再実行",
    ),
    (
        "追試",
        "次のラウンドで別の検証者が試した結果。⇄✓ 追試で再現 · ⇄✗ 再現せず · ⇄? 異議あり · ⇄± 追試が混在",
    ),
];

fn legend(tree: &mut UiTree, list: WidgetId) {
    let block = tree.insert(
        Some(list),
        Container::column().gap(crate::appearance::space(4.0)),
    );
    caption(tree, block, "セルの読み方");
    for (key, text) in LEGEND {
        let row = tree.insert(
            Some(block),
            Container::row()
                .gap(crate::appearance::space(8.0))
                .align_items(AlignItems::START),
        );
        let key_box = tree.insert(
            Some(row),
            Container::new(Style {
                flex_shrink: 0.0,
                min_size: LayoutSize {
                    width: length(crate::appearance::font(48.0)),
                    height: auto(),
                },
                ..Default::default()
            }),
        );
        tree.insert(
            Some(key_box),
            Text::Note.label(key).weight(600).color(Role::Text),
        );
        let text_box = tree.insert(
            Some(row),
            Container::new(Style {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: length(0.0),
                min_size: LayoutSize {
                    width: length(0.0),
                    height: auto(),
                },
                ..Default::default()
            }),
        );
        tree.insert(
            Some(text_box),
            Text::Note.label(text).color(Role::Muted).wrap(true),
        );
    }
    note(
        tree,
        block,
        "基準を選ぶと右に詳細、結果を選ぶと引用した証跡を表示します",
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_reads_the_latest_result_its_reruns_and_its_cross_checks() {
        let s = crate::demo::session();
        let at = |part: &str, c: &str| cell(&s, &PartId::new(part), c).lines().join(" / ");
        // claude's fail matched on re-run; nobody cross-checked it.
        assert_eq!(at("claude", "AC-1"), "✗ 失敗 / ↻ 再実行一致");
        // claude-2's pass differed on re-run, and codex cross-checked it.
        assert_eq!(
            at("claude-2", "AC-1"),
            "✓ 成功 / ≠ 再実行相違 / ⇄✗ 再現せず"
        );
        // codex's fail matched and claude-2 reproduced it.
        assert_eq!(at("codex", "AC-1"), "✗ 失敗 / ↻ 再実行一致 / ⇄✓ 追試で再現");
        // claude's AC-5: the round-2 update, not the round-1 not_tested.
        assert_eq!(at("claude", "AC-5"), "✓ 成功 / ↻ 再実行一致");
        assert_eq!(at("codex", "AC-3"), "⊘ 実行不能");
        assert_eq!(at("claude-2", "AC-3"), "– 未実施");
    }

    #[test]
    fn a_reported_pass_with_a_different_or_incomplete_rerun_is_a_warning() {
        let mut session = crate::demo::session();
        let part = PartId::new("claude-2");
        let key = session.latest_result(&part, "AC-1").unwrap().evidence[0].clone();
        session.cross_checks.clear();
        for (rerun, mark) in [
            (
                Rerun::Differed {
                    exit: Some(1),
                    log: None,
                },
                "≠",
            ),
            (Rerun::TimedOut { log: None }, "⏱"),
            (
                Rerun::NotRun {
                    why: "pane gone".into(),
                    log: None,
                },
                "↻–",
            ),
        ] {
            session.evidence_item_mut(&key).unwrap().rerun = Some(rerun);
            let shown = cell(&session, &part, "AC-1");
            assert_eq!(shown.rerun, Some(mark));
            assert!(matches!(shown.tone(), Tone::Warning));
        }
    }

    #[test]
    fn a_matched_exit_without_its_log_warns_and_a_reported_failure_stays_critical() {
        let mut session = crate::demo::session();
        let part = PartId::new("claude-2");
        let key = session.latest_result(&part, "AC-1").unwrap().evidence[0].clone();
        session.cross_checks.clear();
        let item = session.evidence_item_mut(&key).unwrap();
        let stored = item.stored.clone().unwrap();
        item.rerun = Some(Rerun::Matched { exit: 0, log: None });
        let mut shown = cell(&session, &part, "AC-1");
        assert_eq!(shown.rerun, Some("↻!"));
        assert!(
            shown
                .description()
                .contains("ログ未保存（出力内容は未比較）")
        );
        assert!(matches!(shown.tone(), Tone::Warning));
        shown.outcome = Some(Outcome::Fail);
        assert!(matches!(shown.tone(), Tone::Critical));

        session.evidence_item_mut(&key).unwrap().rerun = Some(Rerun::Matched {
            exit: 0,
            log: Some(stored),
        });
        let shown = cell(&session, &part, "AC-1");
        assert_eq!(shown.rerun, Some("↻"));
        assert!(
            shown
                .description()
                .contains("ログ保存済み（出力内容は未比較）")
        );
        assert!(matches!(shown.tone(), Tone::Success));
    }

    #[test]
    fn a_pass_reads_as_a_pass_and_its_differed_rerun_is_the_line_that_warns() {
        let s = crate::demo::session();
        let shown = cell(&s, &PartId::new("claude-2"), "AC-1");
        assert_eq!(shown.result_tone(), Tone::Success);
        assert_eq!(shown.tone(), Tone::Warning);
        assert_eq!(
            shown.marks(),
            vec![
                ("≠ 再実行相違".to_owned(), true),
                ("⇄✗ 再現せず".to_owned(), true)
            ]
        );
        let matched = cell(&s, &PartId::new("codex"), "AC-1");
        assert_eq!(
            matched.marks(),
            vec![
                ("↻ 再実行一致".to_owned(), false),
                ("⇄✓ 追試で再現".to_owned(), false)
            ]
        );
    }

    #[test]
    fn the_grid_gives_way_to_the_list_when_its_columns_do_not_fit() {
        assert!(grid_fits(600.0, 3));
        assert!(!grid_fits(400.0, 3));
        // Six columns that each hold a cell's widest line need more than
        // the smallest window's width.
        assert!(grid_fits(840.0, 6));
        assert!(!grid_fits(720.0, 6));
        assert!(!grid_fits(600.0, 6));
    }

    #[test]
    fn mixed_cross_checks_do_not_look_like_an_unqualified_reproduction() {
        let mut session = crate::demo::session();
        let part = PartId::new("claude-2");
        let check = session.cross_checks.iter().find(|check| {
            matches!(&check.subject, Subject::Result { part: p, criterion } if p == &part && criterion == "AC-1")
        }).unwrap().clone();
        let mut reproduced = check;
        reproduced.outcome = CrossOutcome::Reproduced;
        session.cross_checks.push(reproduced);
        let shown = cell(&session, &part, "AC-1");
        assert!(shown.lines().contains(&"⇄± 追試が混在".to_owned()));
        assert!(matches!(shown.tone(), Tone::Warning));
    }

    #[test]
    fn filters_distinguish_unresolved_musts_differed_runs_and_blocked_checks() {
        let session = crate::demo::session();
        let ac1 = session.criterion("AC-1").unwrap();
        let ac2 = session.criterion("AC-2").unwrap();
        let ac3 = session.criterion("AC-3").unwrap();
        assert!(Filter::MustPending.passes(&session, ac1));
        assert!(!Filter::MustPending.passes(&session, ac2));
        assert!(!Filter::MustPending.passes(&session, ac3));
        assert!(Filter::Differed.passes(&session, ac1));
        assert!(Filter::Blocked.passes(&session, ac3));
        assert!(Filter::Untested.passes(&session, ac3));
    }
}
