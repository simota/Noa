//! User-selected handoffs. File reads run off the UI thread; only one
//! capture and one save dialog can be outstanding. The preview owns the
//! text rather than referring back to a worker that may have changed.

use std::sync::mpsc::{self, TryRecvError};

use noa_gpui_core::widgets::ScrollView;
use noa_gpui_platform::{FileDialogRequest, FileDialogResult};
use noa_gpui_scene::Point;
use noa_gpui_text::TextStore;

use super::{Dashboard, report};
use crate::handoff;
use crate::live::Link;

impl Dashboard {
    pub(super) fn request_report(&mut self, pane: Option<u64>, text: &mut TextStore) {
        if self.report_pending.is_some() {
            self.show_notice("引継ぎを作成しています。結果が届くまでお待ちください".into());
            return;
        }
        let panes = pane.map_or_else(|| self.walk_order(), |pane| vec![pane]);
        if panes.is_empty() {
            self.show_notice("この表示範囲には引き継ぐワーカーがありません".into());
            return;
        }
        self.cancel_press(text);
        self.disarm_close(text);
        self.report_notice.clear();
        let scope = match pane {
            Some(_) => "選択したワーカー".to_owned(),
            None => format!("一覧: {}（画面外のページも含む）", self.view.scope.title()),
        };
        let connection = match &self.feed.link {
            None => "DEMO: 実データではありません".to_owned(),
            Some(Link::Live) => {
                let age = self
                    .feed
                    .synced_at
                    .map_or(self.feed.synced_secs, |at| at.elapsed().as_secs());
                format!(
                    "Noa 接続中・最後の受信から {age} 秒。実行中の状態は作成後に変わることがあります"
                )
            }
            Some(link) => format!("未同期・最後に取得したデータです: {link:?}"),
        };
        let fleet = self.feed.fleet.clone();
        let filter = self.filter.query.clone();
        let (sender, receiver) = mpsc::channel();
        let wake = self.wake.clone();
        let started = std::thread::Builder::new()
            .name("dashboard-handoff".into())
            .spawn(move || {
                let workers: Vec<_> = panes
                    .iter()
                    .filter_map(|pane| fleet.worker(*pane))
                    .collect();
                let frozen = report::capture(&fleet, &workers, &scope, &filter, &connection);
                let _ = sender.send(frozen);
                wake();
            });
        match started {
            Ok(_) => {
                self.report_pending = Some(receiver);
                self.show_notice("引継ぎを作成中です。依頼と結果ファイルを読み込んでいます".into());
            }
            Err(err) => self.show_notice(format!("引継ぎを作成できません: {err}")),
        }
    }

    pub(super) fn poll_report(&mut self, text: &mut TextStore) {
        // Disabling the editor below a modal ends its IME composition.
        // Keep the frozen result queued until the person commits or cancels it.
        if self.composing() {
            return;
        }
        let Some(pending) = &self.report_pending else {
            return;
        };
        match pending.try_recv() {
            Ok(frozen) => {
                self.report_pending = None;
                if self.view.help {
                    self.close_help(text);
                }
                self.close_report(text);
                self.report = Some(frozen);
                self.cancel_press(text);
                self.open_report();
                self.lay_out_again(text);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.report_pending = None;
                self.show_notice("引継ぎの作成に失敗しました。もう一度お試しください".into());
            }
        }
    }

    pub(super) fn open_report(&mut self) {
        if self.report_parts.is_some() {
            return;
        }
        let Some(frozen) = &self.report else {
            return;
        };
        let beneath: Vec<_> = self
            .tree
            .root()
            .into_iter()
            .chain(self.tree.overlays())
            .collect();
        let parts = report::build(&mut self.tree, frozen, self.viewport);
        super::style::set_label(&mut self.tree, parts.status, self.report_notice.clone());
        for root in beneath {
            if self.tree.is_enabled(root) {
                self.tree.set_enabled(root, false);
                self.report_shielded.push(root);
            }
        }
        if self.report_save.is_some() {
            self.tree.set_enabled(parts.save, false);
        }
        self.report_parts = Some(parts);
    }

    pub(super) fn close_report(&mut self, text: &mut TextStore) {
        for root in std::mem::take(&mut self.report_shielded) {
            self.tree.set_enabled(root, true);
        }
        if let Some(parts) = self.report_parts.take() {
            self.tree.close_overlay(parts.root, text);
        }
        self.report = None;
    }

    pub(super) fn save_report(&mut self) {
        if self.report_save.is_some() {
            return;
        }
        let Some(frozen) = &self.report else {
            return;
        };
        self.report_save = Some(frozen.markdown.clone());
        self.file_dialogs.push(FileDialogRequest {
            save: true,
            title: "引継ぎを新しい Markdown ファイルに保存".into(),
            file_name: format!("noa-handoff-{}.md", frozen.captured_at),
            filters: vec![("Markdown".into(), vec!["md".into()])],
        });
        if let Some(parts) = &self.report_parts {
            self.tree.set_enabled(parts.save, false);
        }
    }

    pub(super) fn finish_report_save(&mut self, result: FileDialogResult) {
        let Some(markdown) = self.report_save.take() else {
            return;
        };
        if let Some(parts) = &self.report_parts {
            self.tree.set_enabled(parts.save, true);
        }
        let notice = match result {
            FileDialogResult::Saved(path) => match handoff::safe_save(&path, &markdown) {
                Ok(()) => format!("引継ぎを保存しました: {}", path.display()),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    "同じ名前のファイルが存在します。内容を保護したため、別の名前で保存してください"
                        .into()
                }
                Err(err) => format!(
                    "保存できません: {err}（プレビューを保持しています。再試行またはコピーできます）"
                ),
            },
            FileDialogResult::Cancelled => {
                "保存をキャンセルしました。プレビューはそのまま使えます".into()
            }
            FileDialogResult::Opened(_) => return,
        };
        self.report_feedback(notice);
    }

    pub(super) fn report_feedback(&mut self, message: String) {
        self.report_notice = crate::fleet::one_line(&message);
        if let Some(parts) = &self.report_parts {
            super::style::set_label(&mut self.tree, parts.status, self.report_notice.clone());
        }
        self.show_notice(message);
    }

    pub(super) fn report_position(&self) -> Option<Point> {
        self.report_parts
            .as_ref()
            .and_then(|parts| self.tree.get::<ScrollView>(parts.scroll))
            .map(ScrollView::scroll_position)
    }

    /// Semantic focus survives a live rebuild whose widget ids all change.
    pub(super) fn report_focus(&self) -> Option<usize> {
        let parts = self.report_parts.as_ref()?;
        [parts.copy, parts.save, parts.close]
            .iter()
            .position(|id| Some(*id) == self.tree.focused())
    }

    pub(super) fn restore_report(&mut self, position: Option<Point>, focus: Option<usize>) {
        let Some(parts) = &self.report_parts else {
            return;
        };
        if let Some(position) = position {
            self.tree
                .update::<ScrollView, _>(parts.scroll, |scroll, cx| {
                    scroll.set_scroll_position(cx, position)
                });
        }
        if let Some(at) = focus {
            self.tree
                .set_focus(Some([parts.copy, parts.save, parts.close][at]));
        }
    }
}
