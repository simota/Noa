//! The footer keeps the current state and next step in view. Result tools
//! and less frequent controls share an expandable panel above it.

use noa_gpui_core::WidgetId;
use noa_gpui_core::style::AlignItems;
use noa_gpui_core::widgets::{Container, ControlSize, Label, Switch, Tone};
use noa_gpui_text::TextStore;

use super::{
    Action, Discussion, EXTEND_BY, Link, Source, caption, clear_children, note, phase_label,
};
use crate::chrome::controls::control_size;
use crate::chrome::destructive;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::link;
use crate::chrome::look::{Look, state_mark};
use crate::chrome::status::{Presence, show_status};

impl Discussion {
    pub(super) fn rebuild_tools(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.tools_host, text);
        self.tree
            .set_hidden(self.tools_host, !self.tools_open || self.session.is_none());
        let Some(session) = self.session.clone() else {
            return;
        };
        let read_only = self.read_only();
        let navigates = self.navigates();
        let kinds = self.available_kinds();
        let small = |label: &str| button(label, Emphasis::Normal).control_size(ControlSize::Small);

        let result = self.tree.insert(
            Some(self.tools_host),
            Container::wrapping_row(8.0, 6.0).align_items(AlignItems::CENTER),
        );
        caption(&mut self.tree, result, "結果");
        let copy = self.tree.insert(Some(result), small("結果をコピー"));
        self.actions.push((copy, Action::CopyResult));
        let export = self.tree.insert(Some(result), small("議事録を書き出す…"));
        self.actions.push((export, Action::ExportMinutes));
        if navigates && (session.closed || read_only) {
            let reuse = self.tree.insert(Some(result), small("設定を再利用"));
            self.tree
                .set_accessible_label(reuse, "この議論の設定で新しい議論を準備");
            self.actions.push((reuse, Action::ReuseSettings));
            if session.closed {
                let follow_up = self.tree.insert(Some(result), small("この結果から議論"));
                self.tree
                    .set_accessible_label(follow_up, "この結果を引き継いで新しい議論を準備");
                self.actions.push((follow_up, Action::FollowUp));
            }
        }
        if let Some(source) = &session.follow_up {
            let short = |text: &str, limit: usize| {
                let mut chars = text.chars();
                let mut label: String = chars.by_ref().take(limit).collect();
                if chars.next().is_some() {
                    label.push('…');
                }
                label.replace(['\n', '\r'], " ")
            };
            note(
                &mut self.tree,
                self.tools_host,
                format!(
                    "引き継ぎ元: {}（{}）",
                    short(&source.source_topic, 80),
                    short(source.session_id.as_str(), 48)
                ),
            );
        }
        if !read_only && session.workdir.is_some() {
            caption(&mut self.tree, result, "実装を依頼");
            for kind in kinds {
                let button = self.tree.insert(Some(result), small(kind.command()));
                self.actions.push((button, Action::Implement(kind)));
            }
        } else if !read_only {
            caption(
                &mut self.tree,
                result,
                "実装の依頼には作業ディレクトリが必要です",
            );
        }

        let controls = self.tree.insert(
            Some(self.tools_host),
            Container::wrapping_row(8.0, 6.0).align_items(AlignItems::CENTER),
        );
        caption(&mut self.tree, controls, "議論");
        if self.hold_in_tools.is_some() && !session.closed && !read_only {
            self.insert_hold(controls, session.hold);
        }
        // A completed stored session can resume with more rounds; a
        // one-off snapshot cannot start the runner needed to do that.
        if session.extendable().is_ok() && (!read_only || (session.closed && navigates)) {
            for by in EXTEND_BY {
                let more = self.tree.insert(
                    Some(controls),
                    small(&format!("+{by} ラウンド")).tooltip(if read_only {
                        "再開してラウンドを追加します（エージェントが起動します）"
                    } else {
                        "ラウンド数の上限を増やします。終了していれば議論を続けます"
                    }),
                );
                self.tree
                    .set_accessible_label(more, format!("ラウンドを {by} 追加"));
                self.actions.push((more, Action::Extend(by)));
            }
        }
        if !read_only {
            if session.closed {
                let close = self.tree.insert(
                    Some(controls),
                    destructive::button(super::CLOSE_PANES_LABEL)
                        .control_size(ControlSize::Small)
                        .tooltip("司会とパネリストのペインを Noa でまとめて閉じ、中のエージェントを終了します。確認が出ます"),
                );
                destructive::set_armed(&mut self.tree, close, false);
                self.tree.set_accessible_label(
                    close,
                    "司会とパネリストのペインをすべて閉じ、エージェントを終了する（確認あり）",
                );
                self.actions.push((close, Action::ClosePanes));
            } else {
                let end = self.tree.insert(Some(controls), small("議論を終える"));
                self.actions.push((end, Action::Close));
            }
        }
        if navigates && !session.closed {
            let new = self.tree.insert(Some(controls), small("新しい議論"));
            self.tree
                .set_accessible_label(new, "この議論を離れて開始画面に戻る");
            self.actions.push((new, Action::NewDiscussion));
        }
        let limit = session.max_rounds.map_or_else(
            || "ラウンド上限なし".to_owned(),
            |n| format!("上限 {n} ラウンド"),
        );
        caption(
            &mut self.tree,
            controls,
            format!(
                "論点 {} · 発言 {} · 討論 {} · {limit}",
                session.issues.issues.len(),
                session.messages.len(),
                session.debates.len(),
            ),
        );
        if let Link::Down(why) = &self.link {
            note(&mut self.tree, self.tools_host, why.clone());
        }
        if let Some(status) = &self.timeline_state {
            use crate::live::timeline::Status;
            use noa_ipc::timeline_outbox::PublishState;
            match status {
                Status::Waiting { why } => {
                    note(&mut self.tree, self.tools_host, why.clone());
                }
                Status::Publish(PublishState::Published { post_id, .. }) => {
                    note(
                        &mut self.tree,
                        self.tools_host,
                        format!("タイムライン postId: {post_id}"),
                    );
                }
                Status::Publish(PublishState::Failed { message, .. }) => {
                    note(&mut self.tree, self.tools_host, message.clone());
                }
                Status::Publish(PublishState::Pending) => {}
            };
        }
    }

    /// The hold switch with its caption, in `parent`; returns the row.
    fn insert_hold(&mut self, parent: WidgetId, hold: bool) -> WidgetId {
        let row = self.tree.insert(
            Some(parent),
            Container::row()
                .align_items(AlignItems::CENTER)
                .gap(crate::appearance::space(6.0)),
        );
        caption(&mut self.tree, row, "ラウンドごとに停止");
        let switch = self.tree.insert(
            Some(row),
            Switch::new(hold).control_size(control_size(ControlSize::Small)),
        );
        self.tree
            .set_accessible_label(switch, super::hold_label(hold));
        self.actions.push((switch, Action::SetHold(!hold)));
        row
    }

    /// Whether the status bar shows less than its current state: the notice
    /// (round and phase) or the presence sentence cut short.
    fn status_cut(&self) -> bool {
        [self.status.notice, self.status.sentence]
            .into_iter()
            .filter_map(|id| self.tree.get::<Label>(id))
            .any(|label| label.shown_text() != label.text())
    }

    /// Keeps the status bar's state whole after a layout at `width`: when
    /// the trailing controls leave it too little room, the hold switch (a
    /// setting, not the next step) moves into the 操作 panel, and comes
    /// back once the window is wide enough for it again. True when it moved
    /// and the screen was rebuilt.
    pub(super) fn fit_status(&mut self, width: f32, text: &mut TextStore) -> bool {
        match self.hold_in_tools {
            None => {
                let Some(row) = self.status_hold else {
                    return false;
                };
                if !self.status_cut() {
                    return false;
                }
                let room = self.tree.layout(row).map_or(0.0, |l| l.rect.width)
                    + crate::appearance::space(8.0);
                self.hold_in_tools = Some(width + room);
            }
            // As wide as the bar was with the switch moved out, plus the
            // switch: what fitted then fits with it back.
            Some(back_at) if width >= back_at => self.hold_in_tools = None,
            Some(_) => return false,
        }
        self.rebuild(text);
        true
    }

    pub(super) fn rebuild_status(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.header.tags, text);
        clear_children(&mut self.tree, self.status_trailing, text);
        let presence = match (&self.source, &self.link) {
            (Source::Demo, _) => Presence::demo("実エージェントは起動しません"),
            (_, Link::Live) => link::connected(""),
            (_, Link::Connecting) => link::connecting(""),
            (_, Link::Down(why)) => link::disconnected(why.clone()),
            (_, Link::Stored(_)) => crate::chrome::readonly::read_only(if self.stored_running {
                "別のウィンドウで実行中です。この画面からは操作できません"
            } else {
                "エージェントは動いていません"
            }),
        };
        let Some(session) = self.session.clone() else {
            show_status(&mut self.tree, &self.status, Some(&presence), "");
            return;
        };
        let mut notice: Vec<String> = session
            .current_round()
            .map(|round| format!("R{} · {}", round.no, phase_label(round.phase)))
            .into_iter()
            .collect();
        if session.closed {
            state_mark(
                &mut self.tree,
                self.header.tags,
                Look::new(Tone::Neutral, "終了"),
            );
        } else if session.waits_to_continue() {
            state_mark(
                &mut self.tree,
                self.header.tags,
                Look::new(Tone::Warning, "一時停止中"),
            );
        }
        if let Some(status) = &self.timeline_state {
            use crate::live::timeline::Status;
            use noa_ipc::timeline_outbox::PublishState;
            match status {
                Status::Waiting { why } => {
                    state_mark(
                        &mut self.tree,
                        self.header.tags,
                        Look::new(Tone::Warning, "タイムライン: 要確認"),
                    );
                    let reason = self.tree.insert(
                        Some(self.status_trailing),
                        button("理由を確認", Emphasis::Normal)
                            .control_size(ControlSize::Small)
                            .tooltip(why.clone()),
                    );
                    self.tree.set_accessible_label(
                        reason,
                        format!("タイムラインに投稿できません。{why}。理由を表示"),
                    );
                    self.actions.push((reason, Action::ShowTimelineDetails));
                }
                Status::Publish(state) => {
                    let label = crate::live::timeline::label(state);
                    if let PublishState::Failed { message, .. } = state {
                        let button = self.tree.insert(
                            Some(self.status_trailing),
                            button(label, Emphasis::Normal)
                                .tooltip(message.clone())
                                .control_size(ControlSize::Small),
                        );
                        self.actions.push((button, Action::RetryTimeline));
                    } else {
                        notice.push(label);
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
        self.status_hold = None;
        if !session.closed && !self.read_only() {
            // In the bar unless the bar is too short for it and the state
            // beside it (see `Discussion::fit_status`).
            if self.hold_in_tools.is_none() {
                self.status_hold = Some(self.insert_hold(self.status_trailing, session.hold));
            }
            if session.waits_to_continue() {
                let go = self.tree.insert(
                    Some(self.status_trailing),
                    button("次のラウンドへ", Emphasis::Primary)
                        .default_button(true)
                        .control_size(ControlSize::Small),
                );
                self.actions.push((go, Action::Continue));
            }
        }
        if let (false, Link::Stored(dir), true, false) = (
            session.closed,
            &self.link,
            self.navigates(),
            self.stored_running,
        ) {
            let resume = self.tree.insert(
                Some(self.status_trailing),
                button("再開", Emphasis::Primary)
                    .default_button(true)
                    .control_size(ControlSize::Small),
            );
            self.actions.push((resume, Action::Resume(dir.clone())));
        }
        if session.closed && self.navigates() {
            let new = self.tree.insert(
                Some(self.status_trailing),
                button("新しい議論", Emphasis::Primary)
                    .default_button(true)
                    .control_size(ControlSize::Small),
            );
            self.tree
                .set_accessible_label(new, "この議論を離れて開始画面に戻る");
            self.actions.push((new, Action::NewDiscussion));
        }
        let tools = self.tree.insert(
            Some(self.status_trailing),
            // Open or not is said in words: a selected look would read as a
            // second accent-filled action beside the next step.
            button(
                if self.tools_open {
                    "操作を閉じる"
                } else {
                    "操作"
                },
                Emphasis::Normal,
            )
            .control_size(ControlSize::Small)
            .tooltip("結果のコピー・書き出し、実装の依頼、ラウンドの追加など"),
        );
        self.tree.set_accessible_label(
            tools,
            if self.tools_open {
                "議論の操作を閉じる"
            } else {
                "議論の操作を表示"
            },
        );
        self.actions.push((tools, Action::ToggleTools));
    }
}
