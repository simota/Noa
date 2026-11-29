//! Preparing a request is read-only. Its saved inputs remain visible until an
//! explicit send creates a new run, or the user detaches them from the draft.

use ember::model::{Command, RunKind, RunStatus, Scope};
use ember::reuse::{PreparedReuse, ReuseMode};
use noa_gpui_core::widgets::PopUpButton;

use super::feed::Job;
use super::{Completion, EmberScreen, Page, excerpt, scope_description};

pub(super) struct PendingReuse {
    pub id: String,
    pub run_id: String,
    pub mode: ReuseMode,
    pub scope: Scope,
    pub target: Page,
    pub opened_from: Page,
    pub selected_kind: RunKind,
}

pub(super) fn index(page: Page) -> usize {
    match page {
        Page::Conversation => 0,
        Page::Requests => 1,
        _ => unreachable!(),
    }
}

impl EmberScreen {
    fn reuse_editor(&self, page: Page) -> noa_gpui_core::WidgetId {
        if page == Page::Conversation {
            self.ids.composer
        } else {
            self.ids.objective
        }
    }

    fn empty_reuse_target(&self, page: Page) -> bool {
        let editor = self.reuse_editor(page);
        self.area(editor).is_empty()
            && !self.composing(editor)
            && self.reuse_drafts[index(page)].is_none()
            && self.attachments.is_empty()
            && self.pending.is_none()
    }

    pub(super) fn prepare_reuse(&mut self, run_id: String, mode: ReuseMode) -> Result<(), String> {
        if self.reuse_pending.is_some() {
            return Err("依頼の下書きを準備しています。少し待ってください".into());
        }
        let run = self
            .view
            .state
            .runs
            .iter()
            .find(|run| run.id == run_id && run.scope == self.scope)
            .ok_or("この範囲に元の依頼がありません")?;
        if !run.status.terminal() || run.held {
            return Err("元の依頼の終了とペインの状態を確認してから再利用してください".into());
        }
        if mode == ReuseMode::Result && run.status != RunStatus::Completed {
            return Err("確認済みの完了した結果だけを参照できます".into());
        }
        let target = if run.kind == RunKind::Conversation {
            Page::Conversation
        } else {
            Page::Requests
        };
        if !self.empty_reuse_target(target) {
            return Err(format!(
                "{}の下書きや共有資料を残しています。先に送信するか入力を整理し、利用中の参照を解除してから選んでください",
                target.label()
            ));
        }
        let pending = PendingReuse {
            id: ember::client::request_id(),
            run_id: run_id.clone(),
            mode,
            scope: self.scope.clone(),
            target,
            opened_from: self.page,
            selected_kind: self.selected_kind(),
        };
        self.job(Job::PrepareReuse {
            request_id: pending.id.clone(),
            run_id,
            mode,
        })?;
        self.reuse_pending = Some(pending);
        self.notice = "保存した入力を確認しています。新しい依頼はまだ開始していません。".into();
        Ok(())
    }

    pub(super) fn receive_reuse(&mut self, id: String, result: Result<PreparedReuse, String>) {
        if self
            .reuse_pending
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let pending = self.reuse_pending.take().unwrap();
        let prepared = match result {
            Ok(prepared) => prepared,
            Err(error) => {
                self.notice = error;
                return;
            }
        };
        if pending.scope != self.scope
            || prepared.scope != self.scope
            || prepared.run_id != pending.run_id
            || prepared.mode != pending.mode
            || self.page != pending.opened_from
            || self.preview.is_some()
            || !self.empty_reuse_target(pending.target)
            || (pending.target == Page::Requests && self.selected_kind() != pending.selected_kind)
        {
            self.notice = "準備中に範囲・画面・下書きが変わったため、入力を置き換えていません。必要ならもう一度選んでください。".into();
            return;
        }
        let target = if prepared.kind == RunKind::Conversation {
            Page::Conversation
        } else {
            Page::Requests
        };
        if target != pending.target {
            self.notice = "元の依頼の種類が変わりました。もう一度選んでください。".into();
            return;
        }
        let uncertain = self
            .view
            .state
            .runs
            .iter()
            .any(|run| run.id == prepared.run_id && run.status == RunStatus::Uncertain);
        let result_mode = prepared.mode == ReuseMode::Result;
        let kind = prepared.kind;
        let editor = self.reuse_editor(target);
        self.set_area(editor, prepared.objective.clone());
        self.reuse_drafts[index(target)] = Some(prepared);
        if target == Page::Requests {
            self.tree
                .update::<PopUpButton, _>(self.ids.kind, |picker, cx| {
                    picker.set_selected(
                        cx,
                        match kind {
                            RunKind::Research => 1,
                            RunKind::Change => 2,
                            _ => 0,
                        },
                    )
                });
            self.activity_filter = super::ActivityFilter::All;
        }
        self.page = target;
        self.tree.set_focus(Some(editor));
        self.notice = if uncertain {
            "元の結果は未確定です。元のペインで処理が終わったことを確認し、内容を編集してから送信してください。自動では再実行しません。".into()
        } else if kind == RunKind::Change {
            "元の変更を再利用する下書きを用意しました。種類が「変更」の場合、送信時の HEAD から新しい worktree を作ります。".into()
        } else if result_mode {
            "完了した結果を参照する下書きを用意しました。追加の指示を入力して送信してください。元の結果は変更しません。".into()
        } else {
            "元の依頼を編集できます。添付は当時の保存内容を使います。送信すると別の依頼として開始します。".into()
        };
        self.refresh_needed = true;
    }

    fn reuse_kind(&self, page: Page) -> RunKind {
        if page == Page::Conversation {
            RunKind::Conversation
        } else {
            self.selected_kind()
        }
    }

    pub(super) fn reuse_summary(&self, draft: &PreparedReuse, page: Page) -> String {
        format!(
            "{} · {} · 保存資料 {}件{}{}",
            if draft.mode == ReuseMode::Request {
                "依頼を再利用"
            } else {
                "結果を参照"
            },
            excerpt(&draft.run_id, 48),
            draft.attachments.len(),
            if draft.reference.is_some() {
                " · 結果の全文あり"
            } else {
                ""
            },
            if self.reuse_kind(page) == RunKind::Change {
                " · 新しい worktree を作成"
            } else if draft
                .reference
                .as_ref()
                .is_some_and(|r| r.kind == RunKind::Change)
            {
                " · 変更報告を参照"
            } else {
                ""
            },
        )
    }

    pub(super) fn review_reuse(&mut self, page: Page) -> Result<(), String> {
        let draft = self.reuse_drafts[index(page)]
            .as_ref()
            .ok_or("利用中の参照はありません")?;
        let current_kind = self.reuse_kind(page);
        let source_kind = if draft.mode == ReuseMode::Result {
            draft
                .reference
                .as_ref()
                .map_or(draft.kind, |reference| reference.kind)
        } else {
            draft.kind
        };
        let mut body = format!(
            "元の依頼: {}\n範囲: {}\n元の依頼の種類: {}\n今回の依頼の種類: {}\n\n",
            draft.run_id,
            scope_description(&draft.scope),
            source_kind.label(),
            current_kind.label(),
        );
        if draft.mode == ReuseMode::Request {
            body.push_str(&format!("元の依頼文:\n{}\n\n", draft.objective));
        }
        if current_kind == RunKind::Change {
            body.push_str("送信すると現在の HEAD から新しい作業用 worktree を作ります。元の worktree の続きを進める操作は Workflow への引き継ぎで行えます。\n\n");
        } else if draft
            .reference
            .as_ref()
            .is_some_and(|r| r.kind == RunKind::Change)
        {
            body.push_str("変更報告を資料として参照します。元の worktree の続きを進める操作は Workflow への引き継ぎで行えます。\n\n");
        }
        if let Some(reference) = &draft.reference {
            body.push_str(&format!(
                "結果の参照元: {}\n元の目的:\n{}\n\n結果の全文:\n{}\n\n",
                reference.run_id, reference.objective, reference.text
            ));
        }
        for attachment in &draft.attachments {
            body.push_str(&format!(
                "保存資料: {}\n{} bytes · SHA-256 {}\n\n{}\n\n",
                attachment.path, attachment.bytes, attachment.digest, attachment.text
            ));
        }
        if draft.reference.is_none() && draft.attachments.is_empty() {
            body.push_str(
                "保存した資料・結果の参照はありません。元の依頼文を編集して送信できます。\n",
            );
        }
        self.open_text(
            "次の依頼に引き継ぐ内容".into(),
            body,
            "保存済みのコピーを参照します。新しく選んだ資料は送信時に読み取ります。送信するまで新しい依頼は始まりません。",
        );
        Ok(())
    }

    pub(super) fn reuse_command(
        &self,
        page: Page,
        kind: RunKind,
        objective: &str,
        paths: &[String],
    ) -> Result<Option<(Command, Completion)>, String> {
        let Some(draft) = &self.reuse_drafts[index(page)] else {
            return Ok(None);
        };
        if draft.scope != self.scope {
            return Err("元の依頼の範囲へ戻すか、利用を解除してから送信してください".into());
        }
        Ok(Some((
            Command::StartFromRun {
                source_run_id: draft.run_id.clone(),
                mode: draft.mode,
                kind,
                objective: objective.into(),
                scope: self.scope.clone(),
                attachments: paths.to_vec(),
            },
            Completion::Reused {
                page,
                kind,
                source: draft.run_id.clone(),
                mode: draft.mode,
                scope: self.scope.clone(),
                objective: objective.into(),
                paths: paths.to_vec(),
            },
        )))
    }
}
