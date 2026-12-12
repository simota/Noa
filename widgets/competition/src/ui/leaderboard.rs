//! Left pane: leaderboard with score history, current round status, a jump
//! to each agent's pane (the judges' too), and round selector (marking Blind
//! vs Peer-Reveal rounds). With a judge panel the scores are means, and the
//! latest round's score by each judge and their spread show under them.

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, auto, length, percent,
};
use noa_gpui_core::widgets::{Container, ControlSize, Label, Pressable, Tone};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use competition::model::aggregate::{PanelScores, SPREAD_WARN};
use competition::model::types::{Brief, PartId, Participant, Round, RoundKind, RoundNo, Session};

use super::{Action, caption, disclosure, gap, heading, keep_scroll, scroll_column, spacer, tag};
use crate::chrome::emphasis::{Emphasis, button};

pub(super) fn insert(
    tree: &mut UiTree,
    host: WidgetId,
    session: &Session,
    selected_round: Option<RoundNo>,
    filter_part: Option<&PartId>,
    can_focus: bool,
    expanded: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let focus_button = |tree: &mut UiTree, row: WidgetId, actions: &mut Vec<_>, part: &PartId| {
        if can_focus {
            let btn = tree.insert(
                Some(row),
                button("ペインを開く", Emphasis::Quiet).control_size(ControlSize::Small),
            );
            tree.set_accessible_label(btn, format!("{} のペインを Noa で開く", who(session, part)));
            actions.push((btn, Action::FocusPane(part.clone())));
        }
    };
    let header = heading(tree, host, "順位・参加者");
    spacer(tree, header);
    let details = tree.insert(
        Some(header),
        disclosure(
            if expanded {
                "詳細を閉じる"
            } else {
                "スコアの詳細"
            },
            expanded,
        ),
    );
    tree.set_accessible_label(
        details,
        if expanded {
            "スコアの詳細を閉じる"
        } else {
            "スコアの詳細を表示"
        },
    );
    actions.push((details, Action::ToggleScoreDetails));
    let list = scroll_column(tree, host, 10.0);
    keep_scroll(tree, list, session, "leaderboard");

    let ranking = session.current_ranking();
    for (idx, part) in ranking.iter().enumerate() {
        let is_winner = session.winner.as_ref() == Some(part);
        let is_selected = filter_part == Some(part);
        let card = tree.insert(
            Some(list),
            Container::new(Style {
                flex_direction: FlexDirection::Column,
                gap: gap(4.0),
                padding: LayoutRect::length(crate::appearance::space(10.0)),
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            })
            .background(if is_selected {
                Role::Surface
            } else {
                Role::SurfaceAlt
            })
            .border(
                1.0,
                if is_winner {
                    Role::Accent
                } else {
                    Role::Separator
                },
            )
            .radius(8.0),
        );

        let top = tree.insert(
            Some(card),
            Container::row()
                .align_items(AlignItems::CENTER)
                .gap(crate::appearance::space(6.0)),
        );
        tree.insert(
            Some(top),
            Label::new(format!("#{} {part}", idx + 1))
                .font_size(crate::appearance::font(14.0))
                .weight(600),
        );
        if is_winner {
            tag(tree, top, "優勝", Tone::Success);
        }
        spacer(tree, top);
        let score_hist = session.score_history(part);
        // Which model and effort this entry runs on: what tells two entries
        // of one CLI apart.
        if let Some(setup) = session.participant(part).and_then(|p| p.setup.label()) {
            caption(tree, card, setup);
        }
        if session.is_panel() {
            panel_scores(
                tree,
                top,
                card,
                session,
                part,
                &score_hist,
                expanded,
                actions,
            );
        } else if let Some(&(_, score)) = score_hist.last() {
            tag(tree, top, super::score_text(score), Tone::Neutral);
        } else {
            super::state(tree, top, "未採点", Tone::Neutral);
        }

        if expanded && !session.is_panel() && !score_hist.is_empty() {
            let mut line = String::with_capacity(score_hist.len() * 10);
            for (i, (r, s)) in score_hist.iter().enumerate() {
                if i > 0 {
                    line.push_str(" → ");
                }
                let _ = std::fmt::Write::write_fmt(&mut line, format_args!("R{r}:{s}"));
            }
            super::note(tree, card, line);
        }

        let brief = session
            .current_round()
            .and_then(|cur| Some((cur.no, cur.brief(part)?)));
        if brief.is_some() || can_focus {
            if let Some((no, brief)) = brief {
                let state = tree.insert(
                    Some(card),
                    Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
                );
                super::progress::receipt_state(tree, state, &format!("R{no}"), &brief.receipt);
            }
            // The entry's actions on their own line: both stay whole at
            // large text, side by side.
            let row = tree.insert(
                Some(card),
                Container::wrapping_row(4.0, 2.0).align_items(AlignItems::CENTER),
            );
            focus_button(tree, row, actions, part);
            let btn = tree.insert(
                Some(row),
                button(
                    if is_selected {
                        "絞込を解除"
                    } else {
                        "この案だけ表示"
                    },
                    Emphasis::Quiet,
                )
                .tooltip(if is_selected {
                    "比較・タイムライン・マップに全員の案を戻します"
                } else {
                    "比較・タイムライン・マップをこの参加者の案だけにします"
                })
                .control_size(ControlSize::Small)
                .selected(is_selected),
            );
            tree.set_accessible_label(
                btn,
                if is_selected {
                    format!("{part} の絞込を解除")
                } else {
                    format!("{part} の成果物だけを表示")
                },
            );
            let action = if is_selected {
                Action::ClearPartFilter
            } else {
                Action::FilterPart(part.clone())
            };
            actions.push((btn, action));
        }
    }

    for (seat, judge) in session.judges().enumerate() {
        judge_card(tree, list, session, judge, seat, &focus_button, actions);
    }

    let rhead = tree.insert(
        Some(list),
        Container::new(Style {
            padding: LayoutRect {
                top: length(8.0),
                ..LayoutRect::length(crate::appearance::space(0.0))
            },
            ..Default::default()
        }),
    );
    caption(
        tree,
        rhead,
        if session.reveal_interval == 0 {
            "ラウンド履歴（完全ブラインド）".to_owned()
        } else {
            format!("ラウンド履歴（{}R毎に相互閲覧）", session.reveal_interval)
        },
    );

    let active_no = selected_round.or_else(|| session.current_round().map(|r| r.no));
    let current_no = session.current_round().map(|r| r.no);
    let rounds = tree.insert(Some(list), Container::column());
    for round in session.rounds.iter().rev() {
        let is_active = active_no == Some(round.no);
        let kind = match round.kind {
            RoundKind::Blind => "ブラインド",
            RoundKind::Reveal => "相互閲覧",
        };
        let row = tree.insert(
            Some(rounds),
            Pressable::new(Style {
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::CENTER,
                gap: gap(8.0),
                padding: LayoutRect {
                    left: length(crate::appearance::space(10.0)),
                    right: length(crate::appearance::space(10.0)),
                    top: length(crate::appearance::space(5.0)),
                    bottom: length(crate::appearance::space(5.0)),
                },
                size: LayoutSize {
                    width: percent(1.0),
                    height: auto(),
                },
                ..Default::default()
            })
            .label(format!("ラウンド {} ({kind}) を表示", round.no))
            .radius(6.0)
            .selected(is_active),
        );
        tree.insert(
            Some(row),
            Label::new(format!("R{}", round.no))
                .font_size(crate::appearance::font(13.0))
                .weight(600),
        );
        caption(tree, row, kind);
        if current_no == Some(round.no) && !session.closed {
            spacer(tree, row);
            caption(tree, row, "現在");
        }
        actions.push((row, Action::SelectRound(round.no)));
    }
}

/// A panel entry's mean scores: the latest mean as its tag, the means by
/// round, and the latest round's score by each judge with their spread
/// (a warning from [`SPREAD_WARN`] up).
fn panel_scores(
    tree: &mut UiTree,
    top: WidgetId,
    card: WidgetId,
    session: &Session,
    part: &PartId,
    score_hist: &[(RoundNo, u8)],
    expanded: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let label = |no: RoundNo| {
        session
            .score_label(no, part)
            .unwrap_or_else(|| "—".to_owned())
    };
    let Some(&(last, _)) = score_hist.last() else {
        super::state(tree, top, "未採点", Tone::Neutral);
        return;
    };
    tag(tree, top, super::score_text(label(last)), Tone::Neutral);
    if expanded {
        let hist: Vec<String> = score_hist
            .iter()
            .map(|(no, _)| format!("R{no}:{}", label(*no)))
            .collect();
        super::note(tree, card, hist.join(" → "));
    }
    if let Some(panel) = session.panel_scores(last, part) {
        if panel.spread() >= SPREAD_WARN {
            // The spread as its own tag: a whole line would not fit.
            let row = tree.insert(
                Some(card),
                Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
            );
            if expanded {
                super::note(tree, row, judge_scores(session, &panel));
            }
            tag(
                tree,
                row,
                format!("審判間の差 {}", panel.spread()),
                Tone::Warning,
            );
            let open = tree.insert(
                Some(row),
                button("審判別の評価", Emphasis::Quiet)
                    .tooltip(super::judge::spread_hint())
                    .control_size(ControlSize::Small),
            );
            tree.set_accessible_label(
                open,
                format!(
                    "{part} の R{last} の審判別の評価を表示（審判間の差 {}）",
                    panel.spread()
                ),
            );
            actions.push((open, Action::ShowJudgeDetails(last)));
        } else if expanded {
            super::note(tree, card, judge_line(session, &panel));
        }
    }
}

/// The brief a judge card shows the status of: the judge's brief of
/// `round`, the lead's verdict brief while it is awaited. A verdict the
/// competition ended without (終了, or a winner chosen by hand) is not
/// awaited, so the lead's card then shows its scorecard brief.
fn judge_status_brief<'a>(
    session: &Session,
    round: &'a Round,
    judge: &Participant,
) -> Option<&'a Brief> {
    if judge.id == session.judge.id
        && round.verdict_pending()
        && !super::judge::awaits_verdict(session, round)
    {
        round.judge_brief.as_ref()
    } else {
        round.brief(&judge.id)
    }
}

/// `リード 80 · 審判2 83 · 審判3 81`.
fn judge_scores(session: &Session, panel: &PanelScores) -> String {
    let parts: Vec<String> = panel
        .scores
        .iter()
        .map(|(judge, score)| {
            let seat = session.judges().position(|j| &j.id == judge);
            format!(
                "{} {score}",
                seat.map_or_else(|| judge.to_string(), seat_short)
            )
        })
        .collect();
    parts.join(" · ")
}

/// `リード 80 · 審判2 83 · 審判3 81 · 差 3`.
fn judge_line(session: &Session, panel: &PanelScores) -> String {
    format!("{} · 差 {}", judge_scores(session, panel), panel.spread())
}

/// A judge's seat in a table's narrow column: `リード`, `審判2`.
pub(super) fn seat_short(seat: usize) -> String {
    if seat == 0 {
        "リード".to_owned()
    } else {
        format!("審判{}", seat + 1)
    }
}

/// A judge, below the contestants: its seat (`name`), its agent, what it
/// is doing this round (the lead's verdict once asked), and the jump to
/// its pane.
fn judge_card(
    tree: &mut UiTree,
    list: WidgetId,
    session: &Session,
    judge: &Participant,
    seat: usize,
    focus_button: &impl Fn(&mut UiTree, WidgetId, &mut Vec<(WidgetId, Action)>, &PartId),
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let card = tree.insert(
        Some(list),
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(4.0),
            padding: LayoutRect::length(crate::appearance::space(10.0)),
            size: LayoutSize {
                width: percent(1.0),
                height: auto(),
            },
            ..Default::default()
        })
        .background(Role::SurfaceAlt)
        .border(1.0, Role::Separator)
        .radius(8.0),
    );
    let name = seat_name(session, seat);
    let label = match judge.setup.label() {
        Some(setup) => format!("{name} ({setup})"),
        None => name,
    };
    tree.insert(
        Some(card),
        Label::new(label)
            .font_size(crate::appearance::font(13.0))
            .weight(600)
            .wrap(true),
    );
    let row = tree.insert(
        Some(card),
        Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
    );
    if let Some(cur) = session.current_round()
        && let Some(brief) = judge_status_brief(session, cur, judge)
    {
        super::progress::receipt_state(tree, row, &format!("R{}", cur.no), &brief.receipt);
    }
    spacer(tree, row);
    focus_button(tree, row, actions, &judge.id);
}

/// Who `id` is, as the window names it: a contestant by its id, a judge
/// by its seat ([`seat_name`]).
pub(super) fn who(session: &Session, id: &PartId) -> String {
    session
        .judges()
        .position(|judge| &judge.id == id)
        .map_or_else(|| id.to_string(), |seat| seat_name(session, seat))
}

/// The judge in `seat` (0 is the lead) as the window names it everywhere:
/// `リード審判 · claude`, `審判 2 · codex`, `審判 · claude` alone.
pub(super) fn seat_name(session: &Session, seat: usize) -> String {
    let kind = session
        .judges()
        .nth(seat)
        .map_or("", |judge| judge.kind.command());
    let title = match seat {
        _ if !session.is_panel() => "審判".to_owned(),
        0 => "リード審判".to_owned(),
        n => format!("審判 {}", n + 1),
    };
    format!("{title} · {kind}")
}
