//! The board around the center pane: the left cards with スナップショットを開く,
//! the header (target, status, verdict; コピー, レポート保存, 証跡ごと書き出す,
//! 新しい検証) and the status bar with the round controls, ペインをすべて閉じる
//! and ワークツリーを削除.

use crate::chrome::text::Text;
use noa_gpui_core::style::AlignItems;
use noa_gpui_core::widgets::{Button, Container, ControlSize, Switch, Tone, Truncation};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use noa_gpui_core::style::{Size as LayoutSize, auto, length};
use verify::model::types::{Phase, Session, WorktreeState};
use verify::task_links;

use super::{
    Action, EXTEND_BY, Source, Verify, caption, cards, clear_children, decision_tone, state, tag,
};
use crate::chrome;
use crate::chrome::emphasis::{Emphasis, button as button_of};
use crate::chrome::status::Presence;
use crate::live::Link;

/// Whether 再試行 has something to take up: exactly what the engine's
/// `UserRetry` takes (`Engine::user_retry`). The judge's criteria brief
/// that gave up, while the criteria are not accepted; worktrees that could
/// not be made, between rounds (round 1 included); a work brief that gave
/// up without a reply while the round is briefed or verified; the judge's
/// ruling brief that gave up while the round is ruled.
pub(super) fn retryable(session: &Session) -> bool {
    if session.closed {
        return false;
    }
    if let Some(brief) = &session.criteria_brief
        && !session.criteria_accepted
    {
        return brief.receipt.failed.is_some();
    }
    let between = session
        .current_round()
        .is_none_or(|r| r.phase == Phase::Closed);
    if session.frozen_at.is_some()
        && between
        && session
            .worktrees
            .values()
            .any(|t| matches!(t.state, WorktreeState::Failed { .. }))
    {
        return true;
    }
    let Some(round) = session.current_round() else {
        return false;
    };
    match round.phase {
        Phase::Briefing | Phase::Verifying => round
            .briefs
            .iter()
            .any(|b| b.receipt.failed.is_some() && b.receipt.replied.is_none()),
        Phase::Ruling => round.judge_brief.iter().any(|b| b.receipt.failed.is_some()),
        _ => false,
    }
}

fn small(label: &str) -> Button {
    Button::new(label).control_size(ControlSize::Small)
}

fn button(
    tree: &mut UiTree,
    parent: WidgetId,
    button: Button,
    action: Action,
    actions: &mut Vec<(WidgetId, Action)>,
) -> WidgetId {
    let id = tree.insert(Some(parent), button);
    actions.push((id, action));
    id
}

impl Verify {
    pub(super) fn rebuild_left(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.left_host, text);
        let Some(session) = self.session.clone() else {
            return;
        };
        let live = matches!(self.source, Source::Live(_) | Source::Demo) && !self.read_only;
        let target = cards::insert(
            &mut self.tree,
            self.left_host,
            &session,
            live,
            super::system_now(),
            &mut self.actions,
        );
        // L1-7: the target card opens the snapshot, when there is one.
        if self.reply_root.is_some() {
            let row = self.tree.insert(Some(target), Container::row());
            button(
                &mut self.tree,
                row,
                small("スナップショットを開く"),
                Action::OpenSnapshot,
                &mut self.actions,
            );
        }
    }

    pub(super) fn rebuild_header(&mut self, text: &mut TextStore) {
        for host in [self.header.tags, self.header.actions, self.header_rows] {
            clear_children(&mut self.tree, host, text);
        }
        self.build_header();
        let empty = self.tree.children(self.header_rows).is_empty();
        self.tree.set_hidden(self.header_rows, empty);
    }

    fn build_header(&mut self) {
        let Some(session) = self.session.clone() else {
            chrome::header::set_context(&mut self.tree, &self.header, "新しい検証");
            return;
        };
        chrome::header::set_context(&mut self.tree, &self.header, &session.manifest.label);
        let row = self.header.tags;
        tag(
            &mut self.tree,
            row,
            session.target.kind.label(),
            Tone::Neutral,
        );
        let (status, tone) = super::progress::session_word(&session);
        state(&mut self.tree, row, status, tone);
        if let Some(verdict) = session.verdict() {
            state(
                &mut self.tree,
                row,
                format!("総合判定: {}", verdict.decision.label()),
                decision_tone(verdict.decision),
            );
        } else if session.ended_by_user() {
            state(&mut self.tree, row, "判定なし", Tone::Neutral);
        }
        // A running verification's runner sends what is pending; a stored
        // one has none, so 再試行 is what sends it (not from a `--session`
        // viewer, which posts nothing to Noa).
        let retry = if self.read_only {
            self.stored_dir.is_some() && !self.noa_viewer() && self.timeline.unsent()
        } else {
            self.timeline.failed()
        };
        if let Some(label) = self.timeline.label() {
            let line = self.tree.insert(
                Some(self.header_rows),
                Container::row()
                    .align_items(AlignItems::CENTER)
                    .gap(crate::appearance::space(8.0)),
            );
            let tone = if self.timeline.failed() {
                Tone::Warning
            } else {
                Tone::Neutral
            };
            state(&mut self.tree, line, label, tone);
            if let Some(detail) = self.timeline.detail() {
                let detail_box = self.tree.insert(
                    Some(line),
                    Container::new(Style {
                        flex_shrink: 1.0,
                        min_size: LayoutSize {
                            width: length(0.0),
                            height: auto(),
                        },
                        ..Default::default()
                    }),
                );
                self.tree.insert(
                    Some(detail_box),
                    Text::Note
                        .label(detail)
                        .color(Role::Muted)
                        .truncation(Truncation::Tail),
                );
            }
            if retry {
                let retry = button(
                    &mut self.tree,
                    line,
                    small("タイムラインに再投稿").tooltip("タイムラインへの投稿をもう一度送ります"),
                    Action::RetryTimeline,
                    &mut self.actions,
                );
                self.tree
                    .set_accessible_label(retry, "タイムラインへの投稿を再試行");
            }
        }
        button(
            &mut self.tree,
            self.header.actions,
            small(if self.actions_expanded {
                "操作を閉じる"
            } else {
                "操作"
            })
            .selected(self.actions_expanded)
            .tooltip("コピー・保存・書き出し・ラウンド追加・再検証"),
            Action::ToggleActions,
            &mut self.actions,
        );
        if !self.actions_expanded {
            return;
        }
        let buttons = self.tree.insert(
            Some(self.header_rows),
            Container::wrapping_row(6.0, 4.0).align_items(AlignItems::CENTER),
        );
        button(
            &mut self.tree,
            buttons,
            small("コピー"),
            Action::CopyReport,
            &mut self.actions,
        );
        button(
            &mut self.tree,
            buttons,
            small("レポート保存…").tooltip(
                "レポートだけを保存します（画像・動画はこのマシンの .noa/verify を指す絶対パスのリンク）",
            ),
            Action::SaveReport,
            &mut self.actions,
        );
        button(
            &mut self.tree,
            buttons,
            small("証跡ごと書き出す…").tooltip(
                "新しいフォルダにレポートと引用した証跡のコピーを書き出します（相対リンク・共有用）",
            ),
            Action::ExportBundle,
            &mut self.actions,
        );
        button(
            &mut self.tree,
            buttons,
            small("新しい検証"),
            Action::NewVerification,
            &mut self.actions,
        );
        if !session.closed {
            button(
                &mut self.tree,
                buttons,
                small("同じ設定で再検証").tooltip(
                    "同じ対象・基準・パネルで開始ビューを埋めます（前回の総合判定と要対応を依頼に添えます）",
                ),
                Action::VerifyAgain(None),
                &mut self.actions,
            );
        }
        self.round_controls(buttons, &session);
        if !self.read_only && !session.closed {
            let close = button(
                &mut self.tree,
                buttons,
                chrome::destructive::button("検証を終了")
                    .control_size(ControlSize::Small)
                    .tooltip("総合判定なしで終わります（確認してから終了します）"),
                Action::Close,
                &mut self.actions,
            );
            chrome::destructive::set_armed(&mut self.tree, close, false);
        }
    }

    fn round_controls(&mut self, parent: WidgetId, session: &Session) {
        let stored_free = self.read_only
            && self.stored_dir.is_some()
            && self.stored_free
            && !self.extending
            && matches!(self.source, Source::Live(_));
        // As the engine takes +N: not while an ended verification's
        // worktree is still there (its removal failed).
        if session.extendable_now().is_err()
            || (self.read_only && !(session.closed && stored_free && !self.noa_viewer()))
        {
            return;
        }
        let group = self.tree.insert(
            Some(parent),
            Container::row()
                .align_items(AlignItems::CENTER)
                .gap(crate::appearance::space(6.0)),
        );
        caption(
            &mut self.tree,
            group,
            format!("ラウンド上限 {}・追加:", session.max_rounds),
        );
        for by in EXTEND_BY {
            let more = button(
                &mut self.tree,
                group,
                small(&format!("+{by}")).tooltip(if self.read_only {
                    "再開してラウンドを追加します（エージェントが起動します）"
                } else {
                    "ラウンド上限を増やします。上限で終了していれば検証を続けます"
                }),
                Action::Extend(by),
                &mut self.actions,
            );
            self.tree
                .set_accessible_label(more, format!("ラウンドを {by} 追加"));
        }
    }

    pub(super) fn rebuild_status(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.status_trailing, text);
        let presence = if self.read_only {
            crate::chrome::readonly::read_only("")
        } else {
            match (&self.source, &self.link) {
                (Source::Demo, _) => Presence::demo("実エージェントは起動しません"),
                (_, Link::Live) => chrome::link::connected(""),
                (_, Link::Connecting) => chrome::link::connecting(""),
                (_, Link::Down(why)) => chrome::link::disconnected(why.clone()),
            }
        };
        let phase = self.session.as_deref().map(|session| {
            if session.closed {
                super::progress::session_word(session).0.to_owned()
            } else if let Some(r) = session.current_round() {
                format!(
                    "R{} ({}) · {}",
                    r.no,
                    r.kind.label(),
                    super::progress::round_word(r.phase)
                )
            } else {
                session.phase().label().to_owned()
            }
        });
        chrome::status::show_status(
            &mut self.tree,
            &self.status,
            Some(&presence),
            phase.as_deref().unwrap_or(""),
        );
        let Some(session) = self.session.clone() else {
            return;
        };
        let live_window = matches!(self.source, Source::Live(_));
        // What starts agents or closes panes in Noa: never in a `--session`
        // window's read-only view.
        let noa = live_window && !self.noa_viewer();
        let trailing = self.status_trailing;
        let tree = &mut self.tree;
        let actions = &mut self.actions;
        let stored_free = self.read_only
            && self.stored_dir.is_some()
            && self.stored_free
            && !self.extending
            && live_window;
        if !self.read_only && !session.closed {
            if session.waits_to_continue() {
                button(
                    tree,
                    trailing,
                    button_of("次のラウンドへ", Emphasis::Primary)
                        .default_button(true)
                        .control_size(ControlSize::Small),
                    Action::Continue,
                    actions,
                );
            }
            if session.phase() == Phase::Confirming {
                let start = button(
                    tree,
                    trailing,
                    button_of("検証を開始", Emphasis::Primary)
                        .control_size(ControlSize::Small)
                        .tooltip(
                            "未保存の変更と追加欄をまとめて保存し、基準を確定して R1 を始めます",
                        ),
                    Action::StartVerify,
                    actions,
                );
                tree.set_accessible_label(start, "変更を保存して検証を開始");
            }
        }
        if stored_free && noa && !session.closed {
            button(
                tree,
                trailing,
                small("再開").tooltip("この検証を続けます（エージェントが起動します）"),
                Action::ResumeShown,
                actions,
            );
        }
        // L1-3: an ended or interrupted stored verification's worktrees go
        // on demand (an interrupted one rebuilds them on 再開).
        if stored_free
            && session
                .worktrees
                .values()
                .any(|w| w.state == WorktreeState::Made)
        {
            let remove = button(
                tree,
                trailing,
                chrome::destructive::button("ワークツリーを削除…")
                    .control_size(ControlSize::Small)
                    .tooltip(
                        "この検証が作った検証者の worktree を削除します（確認が出ます。中断した検証は再開時に作り直します）",
                    ),
                Action::RemoveWorktrees,
                actions,
            );
            chrome::destructive::set_armed(tree, remove, false);
        }
        if self.read_only && self.report_stale && self.stored_free && !self.extending {
            button(
                tree,
                trailing,
                small("レポートを再生成").tooltip(
                    "保存されたレポートがログと一致しません（書き出し前に止まった可能性があります）。ログから書き直します",
                ),
                Action::RegenerateReport,
                actions,
            );
        }
        if !self.read_only && retryable(&session) {
            button(tree, trailing, small("再試行"), Action::Retry, actions);
        }
        if session.closed {
            button(
                tree,
                trailing,
                small("同じ設定で再検証").tooltip(
                    "同じ対象・基準・パネルで開始ビューを埋めます（前回の総合判定と要対応を依頼に添えます）",
                ),
                Action::VerifyAgain(None),
                actions,
            );
        }
        // Requirement A: once finished (a verdict, or 終了), in a live
        // window: the runner's own panes, or a stored verification's that
        // Noa says are still open.
        let stored_open = self.read_only
            && self
                .stored_panes
                .as_ref()
                .is_some_and(|(dir, n)| *n > 0 && self.stored_dir.as_ref() == Some(dir));
        if noa && session.closed && (!self.read_only || stored_open) {
            let close = button(
                tree,
                trailing,
                chrome::destructive::button("ペインをすべて閉じる…")
                    .control_size(ControlSize::Small)
                    .tooltip(
                        "判定役と検証者のペインを Noa でまとめて閉じ、エージェントを終了します（確認が出ます。修正依頼のタブは残します）",
                    ),
                Action::ClosePanes,
                actions,
            );
            chrome::destructive::set_armed(tree, close, false);
            tree.set_accessible_label(close, "判定役と検証者のペインをすべて閉じる…");
        }
        // docs/specs/task-links.md L1-7: back to the task the verification
        // is linked to, disabled with why when Tasks cannot be pointed at it.
        if let Some(origin) = &self.origin {
            let (tooltip, enabled) = match task_links::tasks_args(origin) {
                Ok(_) => ("このタスクを Tasks で開きます".to_owned(), true),
                Err(why) => (why, false),
            };
            let open = button(
                tree,
                trailing,
                small("元のタスクを開く").tooltip(tooltip),
                Action::OpenOrigin,
                actions,
            );
            tree.set_enabled(open, enabled);
        }
    }
}

/// ラウンドごとに停止, beside the rounds it holds.
pub(super) fn hold_switch(
    tree: &mut UiTree,
    parent: WidgetId,
    hold: bool,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    let row = tree.insert(
        Some(parent),
        Container::row()
            .align_items(AlignItems::CENTER)
            .gap(crate::appearance::space(6.0)),
    );
    caption(tree, row, "ラウンドごとに停止");
    let switch = tree.insert(
        Some(row),
        Switch::new(hold).control_size(ControlSize::Small),
    );
    tree.set_accessible_label(switch, hold_switch_label(hold));
    actions.push((switch, Action::SetHold(!hold)));
}

pub(super) fn hold_switch_label(on: bool) -> &'static str {
    if on {
        "ラウンドごとに停止: オン。判定のあと次のラウンドを始める前に止まります"
    } else {
        "ラウンドごとに停止: オフ。オンにすると、判定のあと次のラウンドを始める前に止まります"
    }
}
