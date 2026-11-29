//! Prepare a new discussion from a saved one. The old runner must acknowledge
//! leaving before the form is filled, otherwise its final snapshot clears it.

use noa_gpui_core::widgets::{Button, Container, ControlSize, Label, TextArea, TextField};
use noa_gpui_core::{Role, UiTree};
use noa_gpui_text::TextStore;

use discussion::model::types::{AgentChoice, FollowUp, Session};

use super::{Action, Discussion, Source, caption, clear_children, start};
use crate::live::Command;

pub(super) struct Draft {
    form: start::Form,
    context: Option<FollowUp>,
}

impl Draft {
    fn from_session(session: &Session, with_result: bool) -> Result<Self, String> {
        let choice = |participant: &discussion::model::types::Participant| AgentChoice {
            kind: participant.kind,
            setup: participant.setup.clone(),
        };
        Ok(Self {
            form: start::Form {
                topic: if with_result {
                    String::new()
                } else {
                    session.topic.clone()
                },
                workdir: session
                    .workdir
                    .as_ref()
                    .map_or_else(String::new, |p| p.to_string_lossy().into_owned()),
                max_rounds: session
                    .user_max_rounds
                    .or(session.max_rounds)
                    .unwrap_or(start::DEFAULT_MAX_ROUNDS),
                moderator: choice(&session.moderator),
                panel: session.panelists.iter().map(choice).collect(),
            },
            context: with_result
                .then(|| FollowUp::from_session(session))
                .transpose()?,
        })
    }
}

impl Discussion {
    pub(super) fn reuse_session(&mut self, with_result: bool, text: &mut TextStore) {
        let Some(session) = &self.session else { return };
        if !self.navigates() || (!session.closed && !self.read_only()) {
            return;
        }
        let draft = match Draft::from_session(session, with_result) {
            Ok(draft) => draft,
            Err(why) => {
                self.toast(why);
                return;
            }
        };
        self.pending_reuse = Some(draft);
        match self.source {
            Source::Live(_) => self.send(Command::NewDiscussion, ""),
            Source::Demo => {
                self.switched(true);
                self.session = None;
                self.apply_pending_reuse(text);
                self.rebuild(text);
            }
            Source::Snapshot => {}
        }
    }

    pub(super) fn apply_pending_reuse(&mut self, text: &mut TextStore) {
        let Some(draft) = self.pending_reuse.take() else {
            return;
        };
        fill_form(&mut self.tree, &mut self.start, &draft.form, text);
        let dropped = start::fill_agents(
            &mut self.tree,
            &mut self.start,
            &draft.form.moderator,
            &draft.form.panel,
            text,
        );
        if !dropped.is_empty() {
            self.toast(start::excluded_note(&dropped));
        }
        self.follow_up = draft.context;
        self.context_open = false;
        // set_focus refuses descendants of hidden nodes. The navigation
        // snapshot has already cleared the session, but rebuild has not yet
        // made the form visible.
        self.tree.set_hidden(self.start.root, false);
        self.tree.set_focus(Some(self.start.topic));
    }

    pub(super) fn render_context(&mut self, text: &mut TextStore) {
        clear_children(&mut self.tree, self.start.context, text);
        self.tree
            .set_hidden(self.start.context, self.follow_up.is_none());
        let Some(context) = &self.follow_up else {
            return;
        };
        caption(&mut self.tree, self.start.context, "引き継ぐ議論");
        self.tree.insert(
            Some(self.start.context),
            Label::new(format!(
                "{}（{}）",
                context.source_topic, context.session_id
            ))
            .font_size(crate::appearance::font(12.0))
            .wrap(true)
            .selectable(true),
        );
        self.tree.insert(
            Some(self.start.context),
            Label::new(
                "新しい議題を入力してください。前回の結果は全員の参考資料として保存されます。",
            )
            .font_size(crate::appearance::font(11.0))
            .color(Role::Muted)
            .wrap(true),
        );
        let row = self
            .tree
            .insert(Some(self.start.context), Container::wrapping_row(8.0, 6.0));
        let show = self.tree.insert(
            Some(row),
            Button::new(if self.context_open {
                "内容を閉じる"
            } else {
                "引き継ぐ内容を確認"
            })
            .control_size(ControlSize::Small),
        );
        self.actions.push((show, Action::ToggleContext));
        let clear = self.tree.insert(
            Some(row),
            Button::new("引き継ぎを解除").control_size(ControlSize::Small),
        );
        self.actions.push((clear, Action::ClearContext));
        if self.context_open {
            // This stays inside the start view's scrolling form. The data is
            // bounded by FollowUp::check before the preview can be opened.
            self.tree.insert(
                Some(self.start.context),
                Label::new(context.result_markdown.clone())
                    .font_size(crate::appearance::font(12.0))
                    .wrap(true)
                    .selectable(true),
            );
        }
    }
}

fn fill_form(
    tree: &mut UiTree,
    parts: &mut start::Parts,
    form: &start::Form,
    text: &mut TextStore,
) {
    tree.update::<TextArea, _>(parts.topic, |area, cx| area.set_text(cx, &form.topic));
    tree.update::<TextField, _>(parts.workdir, |field, cx| field.set_text(cx, &form.workdir));
    start::fill_rounds(tree, parts, form.max_rounds, text);
}
