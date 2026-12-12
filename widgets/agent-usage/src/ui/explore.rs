//! Project discovery and comparisons. The search field survives report
//! rebuilds; only the bounded page of results is replaced.

use agent_usage::export::Format;
use agent_usage::model::Unix;
use agent_usage::stats::types::{Availability, KeyRow, Period, PeriodComparison, StatsReport};
use agent_usage::time::{self, Tz};
use noa_gpui_core::style::{FlexDirection, Rect, Size, auto, length, percent};
use noa_gpui_core::widgets::{
    Button, ButtonClicked, Container, ControlSize, Label, SegmentMode, SegmentedControl,
    SelectionChanged, TextChanged, TextField, TextSubmitted, Truncation,
};
use noa_gpui_core::{Message, Role, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use super::{stats, style};
use crate::chrome::text::Text;

pub const PAGE_SIZE: usize = 5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Tokens,
    Turns,
    Name,
}

/// Searching never truncates the source list; pagination happens last.
pub fn matching<'a>(projects: &'a [KeyRow], query: &str, sort: Sort) -> Vec<&'a KeyRow> {
    let query = query.trim().to_lowercase();
    let mut rows: Vec<_> = projects
        .iter()
        .filter(|row| row.key.to_lowercase().contains(&query))
        .collect();
    rows.sort_by(|a, b| {
        let order = match sort {
            Sort::Tokens => b
                .measured
                .cmp(&a.measured)
                .then(b.counts.c.tokens.total().cmp(&a.counts.c.tokens.total())),
            Sort::Turns => b.counts.c.turns.cmp(&a.counts.c.turns),
            Sort::Name => a.key.to_lowercase().cmp(&b.key.to_lowercase()),
        };
        order.then(a.key.cmp(&b.key))
    });
    rows
}

pub enum Action {
    Select(Option<String>),
    Copy(Format),
}

pub struct Explorer {
    pub toggle: WidgetId,
    pub search: WidgetId,
    pub sort_control: WidgetId,
    pub previous: WidgetId,
    pub next: WidgetId,
    pub clear: WidgetId,
    pub json: WidgetId,
    pub csv: WidgetId,
    pub rows: Vec<(WidgetId, String)>,
    pub open: bool,
    pub query: String,
    pub sort: Sort,
    pub page: usize,
    panel: WidgetId,
    list: WidgetId,
    scope: WidgetId,
    count: WidgetId,
    pub notice: WidgetId,
}

impl Explorer {
    pub fn new(tree: &mut UiTree, parent: WidgetId) -> Self {
        let host = tree.insert(
            Some(parent),
            Container::new(Style {
                padding: Rect {
                    left: length(style::GUTTER),
                    right: length(style::GUTTER),
                    top: length(crate::appearance::space(10.0)),
                    bottom: length(crate::appearance::space(10.0)),
                },
                ..style::column(6.0)
            })
            .background(Role::Surface),
        );
        let actions = tree.insert(
            Some(host),
            Container::new(Style {
                align_items: noa_gpui_core::style::AlignItems::CENTER,
                ..style::wrap_row(8.0)
            }),
        );
        let scope = tree.insert(
            Some(actions),
            Label::new("対象: 全プロジェクト")
                .font_size(crate::appearance::font(13.0))
                .weight(600)
                .wrap(true),
        );
        let toggle = tree.insert(Some(actions), Button::new("プロジェクトを選択 (/)"));
        let clear = tree.insert(Some(actions), Button::new("全プロジェクトに戻す"));
        style::spacer(tree, actions);
        let json = tree.insert(Some(actions), Button::new("JSONをコピー"));
        let csv = tree.insert(Some(actions), Button::new("CSVをコピー"));
        let notice = tree.insert(
            Some(host),
            Label::new("")
                .font_size(Text::Note.size())
                .color(Role::Muted)
                .wrap(true),
        );
        let panel = tree.insert(Some(host), Container::new(style::column(6.0)));
        let filters = tree.insert(Some(panel), Container::new(style::wrap_row(8.0)));
        let search = tree.insert(
            Some(filters),
            TextField::new("プロジェクト名・パスを検索", 280.0),
        );
        let sort_control = tree.insert(
            Some(filters),
            SegmentedControl::new(["トークン順", "ターン順", "名前順"], SegmentMode::SelectOne)
                .control_size(crate::chrome::controls::control_size(ControlSize::Small))
                .with_selected(&[0]),
        );
        let list = tree.insert(Some(panel), Container::new(style::column(3.0)));
        let pages = tree.insert(Some(panel), Container::new(style::row(8.0)));
        let previous = tree.insert(Some(pages), Button::new("前の5件"));
        let count = tree.insert(Some(pages), Label::new(""));
        let next = tree.insert(Some(pages), Button::new("次の5件"));
        tree.set_hidden(panel, true);
        tree.set_hidden(clear, true);
        tree.set_hidden(notice, true);
        Self {
            toggle,
            search,
            sort_control,
            previous,
            next,
            clear,
            json,
            csv,
            rows: Vec::new(),
            open: false,
            query: String::new(),
            sort: Sort::default(),
            page: 0,
            panel,
            list,
            scope,
            count,
            notice,
        }
    }

    pub fn set_open(&mut self, tree: &mut UiTree, open: bool) {
        self.open = open;
        tree.set_hidden(self.panel, !open);
        if open {
            tree.set_focus(Some(self.search));
        } else {
            tree.set_focus(Some(self.toggle));
        }
    }

    pub fn notice(&self, tree: &mut UiTree, text: impl Into<String>) {
        let text = text.into();
        tree.set_hidden(self.notice, text.is_empty());
        tree.update::<Label, _>(self.notice, |label, cx| label.set_text(cx, text));
    }

    pub fn update(
        &mut self,
        tree: &mut UiTree,
        text: &mut TextStore,
        projects: &[KeyRow],
        selected: Option<&str>,
    ) {
        let scope = match selected {
            Some(project) if !projects.iter().any(|p| p.key == project) => {
                format!("対象: {project} · この期間・エージェントの記録がありません")
            }
            Some(project) => format!("対象: {project}"),
            None => "対象: 全プロジェクト".into(),
        };
        tree.update::<Label, _>(self.scope, |label, cx| label.set_text(cx, scope));
        tree.set_hidden(self.clear, selected.is_none());
        let matches = matching(projects, &self.query, self.sort);
        let pages = matches.len().div_ceil(PAGE_SIZE).max(1);
        self.page = self.page.min(pages - 1);
        let focused = tree.focused();
        let restore = self
            .rows
            .iter()
            .find(|(id, _)| Some(*id) == focused)
            .map(|(_, p)| p.clone());
        for child in tree.children(self.list).to_vec() {
            tree.remove(child, text);
        }
        self.rows.clear();
        for project in matches.iter().skip(self.page * PAGE_SIZE).take(PAGE_SIZE) {
            let row = tree.insert(Some(self.list), Container::new(style::row(8.0)));
            let name = tree.insert(
                Some(row),
                Container::new(Style {
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    min_size: Size {
                        width: length(0.0),
                        height: length(0.0),
                    },
                    size: Size {
                        width: percent(1.0),
                        height: auto(),
                    },
                    ..style::column(0.0)
                }),
            );
            tree.insert(
                Some(name),
                style::CellText::new(
                    Label::new(project.key.clone()).font_size(crate::appearance::font(12.0)),
                    Truncation::Middle,
                ),
            );
            let tokens = if project.measured {
                format!(
                    "{} tokens{}",
                    style::tokens(project.counts.c.tokens.total()),
                    if project.unmeasured { " (一部)" } else { "" }
                )
            } else {
                "トークン不明".into()
            };
            style::caption(
                tree,
                name,
                format!("{}ターン · {tokens}", style::count(project.counts.c.turns)),
            );
            let button = tree.insert(
                Some(row),
                Button::new(if selected == Some(project.key.as_str()) {
                    "選択中"
                } else {
                    "詳細を見る"
                }),
            );
            self.rows.push((button, project.key.clone()));
        }
        if matches.is_empty() {
            style::caption(
                tree,
                self.list,
                if projects.is_empty() {
                    "この期間・エージェントのプロジェクト記録がありません"
                } else {
                    "検索に一致するプロジェクトはありません"
                },
            );
        }
        let count = format!(
            "{}件 / 全{}件 · {} / {}ページ",
            matches.len(),
            projects.len(),
            self.page + 1,
            pages
        );
        tree.update::<Label, _>(self.count, |label, cx| label.set_text(cx, count));
        tree.set_enabled(self.previous, self.page > 0);
        tree.set_enabled(self.next, self.page + 1 < pages);
        if let Some(project) = restore {
            tree.set_focus(
                self.rows
                    .iter()
                    .find(|(_, p)| *p == project)
                    .map(|r| r.0)
                    .or(Some(self.search)),
            );
        }
    }

    pub fn handle(
        &mut self,
        tree: &mut UiTree,
        message: &Message,
        text: &mut TextStore,
        projects: &[KeyRow],
        selected: Option<&str>,
    ) -> Option<Action> {
        if let Some(TextChanged(value)) = message.downcast_ref::<TextChanged>() {
            if message.source == self.search {
                self.query = value.clone();
                self.page = 0;
                self.update(tree, text, projects, selected);
            }
            return None;
        }
        if message.source == self.search && message.downcast_ref::<TextSubmitted>().is_some() {
            if let Some((id, _)) = self.rows.first() {
                tree.set_focus(Some(*id));
            }
            return None;
        }
        if let Some(SelectionChanged(index)) = message.downcast_ref::<SelectionChanged>() {
            if message.source == self.sort_control {
                self.sort = match index {
                    1 => Sort::Turns,
                    2 => Sort::Name,
                    _ => Sort::Tokens,
                };
                self.page = 0;
                self.update(tree, text, projects, selected);
            }
            return None;
        }
        if message.downcast_ref::<ButtonClicked>().is_none() {
            return None;
        }
        let source = message.source;
        if source == self.toggle {
            self.set_open(tree, !self.open);
        } else if source == self.clear {
            return Some(Action::Select(None));
        } else if source == self.json {
            return Some(Action::Copy(Format::Json));
        } else if source == self.csv {
            return Some(Action::Copy(Format::Csv));
        } else if source == self.previous {
            self.page = self.page.saturating_sub(1);
            self.update(tree, text, projects, selected);
        } else if source == self.next {
            self.page = self.page.saturating_add(1);
            self.update(tree, text, projects, selected);
        } else if let Some((_, project)) = self.rows.iter().find(|(id, _)| *id == source) {
            let project = project.clone();
            self.set_open(tree, false);
            return Some(Action::Select(Some(project)));
        }
        None
    }
}

fn partial(report: &StatsReport) -> bool {
    report
        .per_agent
        .iter()
        .any(|(_, _, availability)| *availability == Availability::NoTokens)
}

/// The change from `previous` to `current`, its size written by `show`
/// like the values themselves ("-9.32M (-6.7%)", "-22 (-6.0%)"). A zero
/// baseline has no percentage denominator.
pub fn delta(current: u64, previous: u64, show: fn(u64) -> String) -> String {
    if current == previous {
        return "変化なし".into();
    }
    if previous == 0 {
        return format!("+{} · 前期間は0", show(current));
    }
    let sign = if current > previous { '+' } else { '-' };
    let size = current.abs_diff(previous);
    let difference = i128::from(current) - i128::from(previous);
    format!(
        "{sign}{} ({:+.1}%)",
        show(size),
        difference as f64 * 100.0 / previous as f64
    )
}

pub fn range_label(range: (Unix, Unix), tz: &dyn Tz) -> String {
    let at = |ts| {
        let local = time::local(ts, tz);
        let minutes = (ts + i64::from(tz.offset_secs(ts))).rem_euclid(3600) / 60;
        format!(
            "{:04}/{:02}/{:02} {:02}:{minutes:02}",
            local.date.year, local.date.month, local.date.day, local.hour
        )
    };
    format!("{} → {} 未満", at(range.0), at(range.1.saturating_add(1)))
}

pub fn comparison(
    tree: &mut UiTree,
    parent: WidgetId,
    comparison: Option<&PeriodComparison>,
    period: Period,
    tz: &dyn Tz,
) {
    let card = style::card(tree, parent, Style::default());
    style::heading(tree, card, "前期間との比較");
    let Some(comparison) = comparison else {
        style::caption(
            tree,
            card,
            if period == Period::All {
                "全期間には比較期間がありません。今日・7日・30日を選ぶと比較できます。"
            } else {
                "比較できる完了時間帯がまだありません。"
            },
        );
        return;
    };
    let (current, previous) = (&comparison.current, &comparison.previous);
    tree.insert(Some(card), Label::new(format!(
        "今回: {}\n前回: {}\n同じ条件・完了したUTC時間帯を比較（集計は1時間単位）。上の現在値とは終端が異なります。",
        range_label(current.range, tz), range_label(previous.range, tz),
    )).font_size(Text::Note.size()).color(Role::Muted).wrap(true));
    let metrics = tree.insert(Some(card), Container::new(style::wrap_row(16.0)));
    let tokens: fn(u64) -> String = style::tokens;
    let count: fn(u64) -> String = style::count;
    for (title, current_value, previous_value, known, show) in [
        (
            "トークン",
            current.total.c.tokens.total(),
            previous.total.c.tokens.total(),
            stats::tokens_known(current) && stats::tokens_known(previous),
            tokens,
        ),
        (
            "ターン",
            current.total.c.turns,
            previous.total.c.turns,
            stats::logs_known(current) && stats::logs_known(previous),
            count,
        ),
        (
            "セッション",
            current.total.sessions,
            previous.total.sessions,
            stats::logs_known(current) && stats::logs_known(previous),
            count,
        ),
    ] {
        let column = tree.insert(
            Some(metrics),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                ..style::wrap_item(220.0, 1.0)
            }),
        );
        let suffix = if title == "トークン" && (partial(current) || partial(previous)) {
            "（計測できた分）"
        } else {
            ""
        };
        style::caption(tree, column, format!("{title}{suffix}"));
        tree.insert(
            Some(column),
            Label::new(if known {
                format!("{} → {}", show(previous_value), show(current_value))
            } else {
                "—".into()
            })
            .font_size(Text::Body.size())
            .weight(crate::chrome::text::STRONG),
        );
        style::caption(
            tree,
            column,
            if known {
                delta(current_value, previous_value, show)
            } else {
                "比較に必要なログがありません".into()
            },
        );
    }
    let costs = format!(
        "API換算コスト: {} → {}（請求額ではありません）",
        stats::cost_text(&previous.total, stats::tokens_known(previous)),
        stats::cost_text(&current.total, stats::tokens_known(current))
    );
    tree.insert(
        Some(card),
        Label::new(costs)
            .font_size(Text::Note.size())
            .color(Role::Muted)
            .wrap(true),
    );
    if partial(current) || partial(previous) {
        style::caption(tree, card, "agyのトークン・コストは不明のため含みません。");
    }
    if current.coverage.running || previous.coverage.running {
        style::caption(tree, card, "ログ集計中の暫定比較です。");
    }
}
