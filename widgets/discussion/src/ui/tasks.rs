//! An explicit hand-off: inspect a frozen task draft, save it, then open Tasks.
//! Git/filesystem work runs off the UI thread and never starts an agent.

use std::sync::{Arc, mpsc};

use noa_gpui_core::widgets::{Button, Container, ControlSize, Label};
use noa_gpui_core::{Role, UiTree, WidgetId};
use noa_gpui_text::TextStore;

use discussion::model::types::SessionId;
use discussion::task_handoff::{self, Draft, TaskLink};

use super::{Action, Discussion, Source, heading, note, scroll_column};
use crate::sibling::{self, Launcher};

#[derive(Default)]
pub(super) struct Transfer {
    view: Option<View>,
    source: Option<SessionId>,
    pending: Option<Pending>,
}

enum View {
    Loading,
    Preview(Draft),
    Saved {
        link: TaskLink,
        error: Option<String>,
    },
    Error {
        index: usize,
        message: String,
    },
}

struct Pending {
    source: SessionId,
    index: usize,
    receiver: mpsc::Receiver<Completed>,
}

enum Completed {
    Preview(Result<Draft, String>),
    Saved(Result<TaskLink, String>),
    Opened(Result<(), String>),
}

impl Transfer {
    pub(super) fn clear(&mut self) {
        self.view = None;
        self.source = None;
        // A confirmed save may already be writing. Retain its receiver so the
        // person still gets the result even if they leave this discussion.
    }

    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn visible(&self) -> bool {
        self.view.is_some()
    }

    fn spawn(
        &mut self,
        source: SessionId,
        index: usize,
        wake: Arc<dyn Fn() + Send + Sync>,
        work: impl FnOnce() -> Completed + Send + 'static,
    ) -> Result<(), String> {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("discussion-task-handoff".into())
            .spawn(move || {
                let result = work();
                let _ = sender.send(result);
                wake();
            })
            .map_err(|error| format!("タスク連携を開始できません: {error}"))?;
        self.pending = Some(Pending {
            source,
            index,
            receiver,
        });
        Ok(())
    }
}

pub(super) fn task_args(link: &TaskLink) -> Vec<std::ffi::OsString> {
    let mut repo = std::ffi::OsString::from("--repo=");
    repo.push(&link.repo);
    vec![repo, format!("--select={}", link.id).into()]
}

impl Discussion {
    pub(super) fn preview_task(&mut self, index: usize, text: &mut TextStore) {
        if self.task_transfer.busy() {
            return;
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        let channel = match &self.source {
            Source::Live(channel) => channel,
            Source::Demo => {
                self.toast(
                    "[DEMO] アクションを確認して Tasks に登録します（ファイルは作成しません）",
                );
                return;
            }
            Source::Snapshot => {
                self.toast("このウィンドウは記録の表示専用です。開始画面の履歴から開くと Tasks に登録できます");
                return;
            }
        };
        let source = session.id.clone();
        let wake = channel.wake.clone();
        self.task_transfer.source = Some(source.clone());
        self.task_transfer.view = Some(View::Loading);
        if let Err(message) = self.task_transfer.spawn(source, index, wake, move || {
            Completed::Preview(task_handoff::preview(&session, index))
        }) {
            self.task_transfer.view = Some(View::Error { index, message });
        }
        self.rebuild(text);
    }

    pub(super) fn save_task(&mut self, text: &mut TextStore) {
        if self.task_transfer.busy() {
            return;
        }
        let (Some(View::Preview(draft)), Some(source), Source::Live(channel)) = (
            &self.task_transfer.view,
            &self.task_transfer.source,
            &self.source,
        ) else {
            return;
        };
        let source = source.clone();
        if self.session.as_ref().is_none_or(|s| s.id != source) {
            return;
        }
        let draft = draft.clone();
        let index = draft.action_index;
        let wake = channel.wake.clone();
        if let Err(message) = self.task_transfer.spawn(source, index, wake, move || {
            Completed::Saved(task_handoff::publish(&draft))
        }) {
            self.toast(message);
        }
        self.rebuild(text);
    }

    pub(super) fn open_task(&mut self, text: &mut TextStore) {
        if self.task_transfer.busy() {
            return;
        }
        let (Some(View::Saved { link, .. }), Some(source), Source::Live(channel)) = (
            &self.task_transfer.view,
            &self.task_transfer.source,
            &self.source,
        ) else {
            return;
        };
        let args = task_args(link);
        let source = source.clone();
        let wake = channel.wake.clone();
        if let Err(message) = self.task_transfer.spawn(source, 0, wake, move || {
            Completed::Opened(sibling::System.launch(sibling::TASKS, args))
        }) {
            self.toast(message);
        }
        self.rebuild(text);
    }

    pub(super) fn cancel_task(&mut self, text: &mut TextStore) {
        if self.task_transfer.busy() {
            return;
        }
        self.task_transfer.clear();
        self.rebuild(text);
    }

    pub(super) fn poll_tasks(&mut self, text: &mut TextStore) {
        let Some(pending) = &self.task_transfer.pending else {
            return;
        };
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Completed::Saved(Err(
                "タスク連携が中断しました。再度プレビューして保存済みか確認してください".into(),
            )),
        };
        let pending = self.task_transfer.pending.take().unwrap();
        let showing_source = self.task_transfer.source.as_ref() == Some(&pending.source)
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.id == pending.source);
        match result {
            Completed::Preview(result) if showing_source => {
                self.task_transfer.view = Some(match result {
                    Ok(draft) => View::Preview(draft),
                    Err(message) => View::Error {
                        index: pending.index,
                        message,
                    },
                });
            }
            Completed::Saved(Ok(link)) => {
                self.toast(format!(
                    "{}: {}",
                    if link.created {
                        "タスクを保存しました"
                    } else {
                        "作成済みのタスクを使用します"
                    },
                    link.path.display()
                ));
                if showing_source {
                    self.task_transfer.view = Some(View::Saved { link, error: None });
                }
            }
            Completed::Saved(Err(message)) => {
                self.toast(message.clone());
                if showing_source {
                    self.task_transfer.view = Some(View::Error {
                        index: pending.index,
                        message,
                    });
                }
            }
            Completed::Opened(result) => match result {
                Ok(()) => self.toast("Tasks でタスクを開きました"),
                Err(message) => {
                    self.toast(message.clone());
                    if let Some(View::Saved { error, .. }) = &mut self.task_transfer.view {
                        *error = Some(message);
                    }
                }
            },
            Completed::Preview(_) => {}
        }
        self.rebuild(text);
    }
}

pub(super) fn insert(
    tree: &mut UiTree,
    host: WidgetId,
    transfer: &Transfer,
    actions: &mut Vec<(WidgetId, Action)>,
) {
    heading(tree, host, "Tasks に登録");
    let buttons = tree.insert(
        Some(host),
        Container::wrapping_row(6.0, 6.0).padding(crate::appearance::space(12.0)),
    );
    let busy = transfer.busy();
    let mut button = |label: &str, action| {
        let id = tree.insert(
            Some(buttons),
            Button::new(label).control_size(ControlSize::Small),
        );
        tree.set_enabled(id, !busy);
        actions.push((id, action));
    };
    match &transfer.view {
        Some(View::Preview(_)) => button("タスクを保存", Action::SaveTask),
        Some(View::Saved { .. }) => button("Tasks を開く", Action::OpenTask),
        Some(View::Error { index, .. }) => button("再確認", Action::PreviewTask(*index)),
        _ => {}
    }
    button("議事録に戻る", Action::CancelTask);
    let body = scroll_column(tree, host, 12.0);
    if busy {
        note(tree, body, "処理しています…");
    }
    match &transfer.view {
        Some(View::Preview(draft)) => {
            note(
                tree,
                body,
                "この時点の議論を保存します。内容と保存先を確認してください。保存後、Tasks で優先順位や実行方法を設定できます。",
            );
            tree.insert(
                Some(body),
                Label::new(format!(
                    "保存先: {}",
                    draft.repo.join(".noa/tasks").display()
                ))
                .font_size(crate::appearance::font(12.0))
                .wrap(true)
                .selectable(true),
            );
            // The private source header exists for repeat-safe saves; the
            // preview shows the action and its human-readable provenance.
            let preview = draft
                .text
                .split_once("\n---\n")
                .map_or(draft.text.as_str(), |(_, body)| body);
            tree.insert(
                Some(body),
                Label::new(preview.to_owned())
                    .font_size(crate::appearance::font(13.0))
                    .wrap(true)
                    .selectable(true),
            );
        }
        Some(View::Saved { link, error }) => {
            tree.insert(
                Some(body),
                Label::new(if link.created {
                    "タスクを保存しました"
                } else {
                    "このアクションのタスクは作成済みです"
                })
                .font_size(crate::appearance::font(14.0))
                .weight(600)
                .wrap(true),
            );
            tree.insert(
                Some(body),
                Label::new(link.path.display().to_string())
                    .font_size(crate::appearance::font(12.0))
                    .wrap(true)
                    .selectable(true),
            );
            note(
                tree,
                body,
                "エージェントの実行は Tasks で選択します。既存タスクの内容は上書きしません。",
            );
            if let Some(error) = error {
                note(tree, body, error.clone());
            }
        }
        Some(View::Error { message, .. }) => {
            super::tag(
                tree,
                body,
                "登録できません",
                noa_gpui_core::widgets::Tone::Critical,
            );
            tree.insert(
                Some(body),
                Label::new(message.clone())
                    .font_size(crate::appearance::font(13.0))
                    .color(Role::Text)
                    .wrap(true)
                    .selectable(true),
            );
        }
        Some(View::Loading) | None => {}
    }
}
