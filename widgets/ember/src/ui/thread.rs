use ember::model::{Delegation, Role as MessageRole, Run, RunKind, RunStatus, Scope};
use ember::reuse::ReuseMode;
use noa_gpui_core::style::{AlignItems, FlexDirection, Size as LayoutSize, auto, length, percent};
use noa_gpui_core::widgets::{Container, Label};
use noa_gpui_core::{Role, Style, UiTree, WidgetId};

use super::views::{button, label, muted, quiet_button, row};
use super::{Action, EmberScreen, Page, Suggestion, excerpt, runcard, style};
use crate::chrome::text::Text;

fn space(value: f32) -> f32 {
    crate::appearance::space(value)
}

impl EmberScreen {
    pub(super) fn history(&mut self) {
        let parent = self.ids.history;
        style::reading_width(&mut self.tree, parent, 760.0);
        let all_messages = self.history_matches();
        let (start, end) = self.history_range(&all_messages);
        let messages: Vec<_> = all_messages[start..end]
            .iter()
            .map(|message| (*message).clone())
            .collect();
        // Work started from this conversation leads, so the end of the scroll (where
        // it rests) is the newest exchange. Without messages, the welcome leads.
        let leads = !messages.is_empty();
        if leads {
            self.recent_activity(parent);
        }

        if messages.is_empty() && !self.history_query.is_empty() {
            muted(
                &mut self.tree,
                parent,
                "一致する会話はありません。検索語を変更するか「解除」で全会話に戻れます。",
            );
        } else if messages.is_empty() {
            let welcome = self.tree.insert(
                Some(parent),
                Container::column()
                    .align_items(AlignItems::CENTER)
                    .padding(space(24.0))
                    .gap(space(14.0)),
            );
            style::wide(&mut self.tree, welcome);
            style::avatar(&mut self.tree, welcome, 52.0, self.avatar);
            // Ember's greeting keeps its display size (larger than the Screen role);
            // it follows the text scale like every other line.
            self.tree.insert(
                Some(welcome),
                Label::new("今日は、何を進めましょう。")
                    .font_size(crate::appearance::font(23.0))
                    .weight(crate::chrome::text::STRONG)
                    .wrap(true),
            );
            muted(
                &mut self.tree,
                welcome,
                "考えを整理したり、次の一歩を一緒に考えたり。\nまずは気軽に話しかけてください。",
            );
            let suggestions = row(&mut self.tree, welcome);
            for (title, suggestion) in [
                ("考えを整理する", Suggestion::Conversation),
                ("文書をまとめる", Suggestion::Document),
                ("資料を調べる", Suggestion::Research),
                ("変更を依頼", Suggestion::Change),
            ] {
                button(
                    &mut self.tree,
                    suggestions,
                    title,
                    Action::Suggest(suggestion),
                    &mut self.actions,
                );
            }
        } else {
            for message in messages {
                let user = message.role == MessageRole::User;
                let group = self.tree.insert(
                    Some(parent),
                    Container::new(Style {
                        flex_direction: FlexDirection::Column,
                        align_self: Some(if user {
                            AlignItems::END
                        } else {
                            AlignItems::START
                        }),
                        flex_shrink: 0.0,
                        min_size: LayoutSize {
                            width: length(0.0),
                            height: length(0.0),
                        },
                        max_size: LayoutSize {
                            width: percent(0.82),
                            height: auto(),
                        },
                        ..Default::default()
                    })
                    .gap(space(7.0)),
                );
                self.tree
                    .set_accessible_label(group, format!("{}のメッセージ", message.role.label()));
                label(&mut self.tree, group, message.role.label(), Text::Note);
                let bubble = self.tree.insert(
                    Some(group),
                    Container::column()
                        .padding(space(17.0))
                        .background(if user { Role::Accent } else { Role::Surface })
                        .radius(space(20.0)),
                );
                let body = self.tree.insert(
                    Some(bubble),
                    Text::Body
                        .label(excerpt(&message.content, 1800))
                        .color(if user { Role::OnAccent } else { Role::Text })
                        .wrap(true),
                );
                style::wide(&mut self.tree, body);
                if message.role == MessageRole::Assistant
                    && let Some(delegation) = self
                        .view
                        .state
                        .runs
                        .iter()
                        .find(|run| run.id == message.run_id)
                        .and_then(|run| run.delegation.clone())
                {
                    let text = match delegation {
                        Delegation::Started { run_id } => {
                            let worktree = self
                                .view
                                .state
                                .runs
                                .iter()
                                .find(|run| run.id == run_id)
                                .and_then(|run| run.worktree.as_deref())
                                .map(runcard::short_path);
                            format!(
                                "エンバーが変更の依頼 {run_id} を開始しました{}",
                                worktree
                                    .map(|path| format!(" · 作業用 worktree: {path}"))
                                    .unwrap_or_default()
                            )
                        }
                        Delegation::Refused { reason } => {
                            format!(
                                "エンバーは変更の依頼を開始していません: {}",
                                excerpt(&reason, 300)
                            )
                        }
                    };
                    label(&mut self.tree, group, text, Text::Note);
                }
                let controls = row(&mut self.tree, group);
                quiet_button(
                    &mut self.tree,
                    controls,
                    "全文を表示",
                    Action::ReadMessage(message.id.clone()),
                    &mut self.actions,
                );
                quiet_button(
                    &mut self.tree,
                    controls,
                    "記憶に保存…",
                    Action::Remember(message.id.clone()),
                    &mut self.actions,
                );
                if let Some(run) = self
                    .view
                    .state
                    .runs
                    .iter()
                    .find(|run| run.id == message.run_id)
                {
                    if run.status.terminal() && !run.held && user {
                        button(
                            &mut self.tree,
                            controls,
                            "依頼を編集して再利用",
                            Action::PrepareReuse(run.id.clone(), ReuseMode::Request),
                            &mut self.actions,
                        );
                    } else if !user && run.status == RunStatus::Completed && !run.held {
                        button(
                            &mut self.tree,
                            controls,
                            "この結果で依頼",
                            Action::PrepareReuse(run.id.clone(), ReuseMode::Result),
                            &mut self.actions,
                        );
                    }
                    if let Some(origin) = &run.origin {
                        label(
                            &mut self.tree,
                            group,
                            format!(
                                "{} · 元の依頼 {}",
                                if origin.mode == ReuseMode::Request {
                                    "編集して再依頼"
                                } else {
                                    "結果を参照した依頼"
                                },
                                excerpt(&origin.run_id, 60)
                            ),
                            Text::Note,
                        );
                    }
                }
                runcard::name_controls(
                    &mut self.tree,
                    controls,
                    &format!(
                        "{}のメッセージ「{}」",
                        message.role.label(),
                        message.content
                    ),
                );
            }
        }

        if let Some(id) = self.active_conversation()
            && let Some(run) = self.view.state.runs.iter().find(|run| run.id == id)
        {
            label(
                &mut self.tree,
                parent,
                format!("エンバー · {}", run.status.label()),
                Text::Note,
            );
        }
        if let Some(run) = self
            .view
            .state
            .runs
            .iter()
            .rev()
            .find(|run| run.kind == RunKind::Conversation && run.scope == self.scope)
        {
            run_notice(&mut self.tree, parent, run);
        }

        if !leads {
            self.recent_activity(parent);
        }
    }

    fn recent_activity(&mut self, parent: WidgetId) {
        let activity = activity_runs(&self.view.state.runs, &self.scope);
        if !activity.is_empty() {
            let heading = row(&mut self.tree, parent);
            label(&mut self.tree, heading, "最近のアクティビティ", Text::Note);
            quiet_button(
                &mut self.tree,
                heading,
                "すべて見る",
                Action::Page(Page::Requests),
                &mut self.actions,
            );
        }
        for run in activity {
            let card = self.tree.insert(
                Some(parent),
                Container::column()
                    .padding(space(17.0))
                    .gap(space(9.0))
                    .background(Role::Surface)
                    .border(1.0, Role::Separator)
                    .radius(space(16.0)),
            );
            style::wide(&mut self.tree, card);
            runcard::heading(&mut self.tree, card, &run, run.kind.label().to_owned());
            let title = run
                .artifact
                .as_ref()
                .map(|artifact| artifact.title.as_str())
                .filter(|title| !title.trim().is_empty())
                .unwrap_or(&run.objective);
            label(&mut self.tree, card, excerpt(title, 140), Text::Heading);
            run_notice(&mut self.tree, card, &run);
            runcard::details(&mut self.tree, card, &run);
            let controls = row(&mut self.tree, card);
            runcard::controls(
                &mut self.tree,
                controls,
                &run,
                &self.view.state.messages,
                &self.view.focusable_runs,
                &mut self.actions,
            );
            if run.kind == RunKind::Change
                && run.status == RunStatus::Completed
                && matches!(run.scope, Scope::Project { .. })
            {
                button(
                    &mut self.tree,
                    controls,
                    runcard::handoff_title(&run),
                    Action::PrepareHandoff(run.id.clone()),
                    &mut self.actions,
                );
            }
            if run.artifact.is_some() {
                button(
                    &mut self.tree,
                    controls,
                    "成果物を見る",
                    Action::Artifact(run.id.clone()),
                    &mut self.actions,
                );
            }
            if !run.status.terminal() && run.status != RunStatus::CancelRequested {
                button(
                    &mut self.tree,
                    controls,
                    "停止",
                    Action::Cancel(run.id),
                    &mut self.actions,
                );
            }
            quiet_button(
                &mut self.tree,
                controls,
                "依頼の詳細",
                Action::Page(Page::Requests),
                &mut self.actions,
            );
            runcard::name_controls(&mut self.tree, controls, title);
        }
    }
}

fn run_notice(tree: &mut UiTree, parent: WidgetId, run: &Run) {
    if let Some(error) = &run.error {
        label(
            tree,
            parent,
            format!("{}：{}", run.status.label(), excerpt(error, 500)),
            Text::Note,
        );
    }
    match run.status {
        RunStatus::Canceled => {
            label(
                tree,
                parent,
                "停止しました。この依頼の結果は保存していません。",
                Text::Note,
            );
        }
        RunStatus::Uncertain => {
            label(
                tree,
                parent,
                "結果が確定していないため、自動では同じ処理をやり直しません。",
                Text::Note,
            );
        }
        _ => {}
    }
}

fn activity_runs(runs: &[Run], scope: &Scope) -> Vec<Run> {
    let recent = runs
        .iter()
        .rev()
        .filter(|run| run.kind != RunKind::Conversation && !run.archived && run.scope == *scope)
        .collect::<Vec<_>>();
    let completed = recent
        .iter()
        .copied()
        .find(|run| run.status == RunStatus::Completed && run.artifact.is_some());
    let active_limit = if completed.is_some() { 2 } else { 3 };
    let mut selected = recent
        .iter()
        .copied()
        .filter(|run| !run.status.terminal())
        .take(active_limit)
        .collect::<Vec<_>>();
    // Keep a completed document reachable when newer work is still running.
    if let Some(completed) = completed {
        selected.push(completed);
    }
    for run in recent {
        if selected.len() == 3 {
            break;
        }
        if !selected.iter().any(|selected| selected.id == run.id) {
            selected.push(run);
        }
    }
    selected.into_iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ember::model::Artifact;

    fn run(id: &str, status: RunStatus) -> Run {
        Run {
            id: id.into(),
            kind: RunKind::Document,
            status,
            ..Default::default()
        }
    }

    #[test]
    fn completed_artifact_stays_visible_alongside_newer_active_work() {
        let mut completed = run("document", RunStatus::Completed);
        completed.artifact = Some(Artifact::default());
        let selected = activity_runs(
            &[
                completed,
                run("queued-1", RunStatus::Queued),
                run("queued-2", RunStatus::Queued),
                run("running", RunStatus::Running),
            ],
            &Scope::Global,
        );
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].id, "running");
        assert_eq!(selected[1].id, "queued-2");
        assert_eq!(selected[2].id, "document");
    }

    #[test]
    fn activity_excludes_other_scopes_archived_runs_and_conversations() {
        let mut project = run("other-project", RunStatus::Running);
        project.scope = Scope::Project {
            root: "/other".into(),
        };
        let mut archived = run("archived", RunStatus::Completed);
        archived.archived = true;
        let mut conversation = run("conversation", RunStatus::Running);
        conversation.kind = RunKind::Conversation;
        let selected = activity_runs(
            &[
                run("visible", RunStatus::Failed),
                project,
                archived,
                conversation,
            ],
            &Scope::Global,
        );
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "visible");
    }
}
