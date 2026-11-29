//! Capture the chosen workers off the UI thread, then inspect the frozen
//! Markdown in a modal. Copy and save use `Frozen::markdown`, not live data
//! or the shorter, safely rendered preview.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use noa_gpui_core::style::{
    AlignItems, FlexDirection, Rect as LayoutRect, Size as LayoutSize, length,
};
use noa_gpui_core::widgets::{Button, Container, ControlSize, Label, ScrollView};
use noa_gpui_core::{OverlayOptions, Placement, Role, Style, UiTree, WidgetId};
use noa_gpui_scene::Size;

use crate::fleet::{Fleet, Worker, one_line};
use crate::handoff::{self, Content, RecordedText, Report, WorkerReport};
use crate::instruction::Completeness;

use super::drawer;
use super::style::{fill_remaining, gap, spacer};

const PREVIEW_MAX_BYTES: usize = 32 * 1024;
const PREVIEW_MAX_LINES: usize = 200;
const PREVIEW_LINE_CHARS: usize = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Frozen {
    pub markdown: String,
    pub captured_at: u64,
    /// Selected workers, including those the document's limits omit. The
    /// report's final section says exactly how many were included.
    pub workers: usize,
}

/// The caller takes a copy of its fleet before spawning a capture thread.
/// Only the first 50 selected workers' result files are read, at most
/// 64 KiB + 1 each. This neither sends to a pane nor starts another helper.
pub(super) fn capture(
    fleet: &Fleet,
    workers: &[&Worker],
    scope: &str,
    filter: &str,
    connection: &str,
) -> Frozen {
    let captured_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let reports = workers
        .iter()
        .take(handoff::MAX_WORKERS)
        .map(|worker| worker_report(fleet, worker))
        .collect();
    let report = Report {
        captured_at,
        scope: scope.to_owned(),
        filter: filter.to_owned(),
        connection: connection.to_owned(),
        workers: reports,
        omitted: workers.len().saturating_sub(handoff::MAX_WORKERS),
    };
    Frozen {
        markdown: report.markdown(),
        captured_at,
        workers: workers.len(),
    }
}

fn worker_report(fleet: &Fleet, worker: &Worker) -> WorkerReport {
    WorkerReport {
        pane: worker.closed_pane.unwrap_or(worker.pane),
        closed: worker.is_closed(),
        label: worker.label.clone(),
        kind: worker.kind.clone(),
        model: if worker.is_agent() {
            worker.model_line()
        } else {
            String::new()
        },
        branch: worker.branch.clone(),
        cwd: worker.cwd.clone(),
        parent: fleet.parent_name(worker),
        status: worker.status().title().to_owned(),
        instruction: worker.instruction.as_ref().map(|instruction| RecordedText {
            text: instruction.text.clone(),
            recorded_at: instruction.recorded_at,
            completeness: match instruction.completeness {
                Completeness::Complete => "全文が記録されています",
                Completeness::Truncated => "先頭のみ記録されています（全文は復元できません）",
                Completeness::Unknown => "記録の完全性は不明です",
            }
            .to_owned(),
        }),
        detail: worker.detail.clone(),
        result_path: worker.result.clone(),
        result: worker.result.as_deref().map_or_else(
            || Content::Unavailable("結果ファイルの場所を取得できていません".into()),
            read_result,
        ),
    }
}

/// The handle is checked by the same no-follow/nonblocking regular-file
/// reader as the drawer. Malformed UTF-8 is reported, never silently
/// replaced; only a character cut by the byte limit is left out whole.
fn read_result(path: &Path) -> Content {
    match drawer::open_regular(path) {
        Ok(file) => handoff::read_result(file),
        Err(reason) => Content::Unavailable(reason),
    }
}

pub(super) struct Parts {
    pub root: WidgetId,
    pub scroll: WidgetId,
    pub status: WidgetId,
    pub close: WidgetId,
    pub copy: WidgetId,
    pub save: WidgetId,
}

/// The root is modal; Dashboard disables its underlying screen and drawer
/// for assistive technology and restores them when it removes this root.
pub(super) fn build(tree: &mut UiTree, frozen: &Frozen, viewport: Option<Size>) -> Parts {
    let viewport = viewport.unwrap_or(Size::new(1100.0, 700.0));
    let root = tree.open_overlay(
        Container::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(8.0),
            padding: LayoutRect::length(crate::appearance::space(16.0)),
            size: LayoutSize {
                width: length((viewport.width - 32.0).clamp(1.0, 760.0)),
                height: length((viewport.height - 32.0).clamp(1.0, 720.0)),
            },
            min_size: LayoutSize {
                width: length(0.0),
                height: length(0.0),
            },
            ..Default::default()
        })
        .background(Role::Surface)
        .border(1.0, Role::Separator)
        .radius(10.0),
        Placement::Center,
        OverlayOptions::MODAL,
    );
    tree.insert(
        Some(root),
        Label::new("引継ぎプレビュー")
            .font_size(crate::appearance::font(16.0))
            .weight(700),
    );
    tree.insert(
        Some(root),
        Label::new(format!(
            "{} ワーカーを対象に内容を固定しました。コピー・保存にはこの文書全体を使います。",
            frozen.workers
        ))
        .font_size(crate::appearance::font(12.0))
        .wrap(true),
    );
    let (lines, cut) = preview_lines(&frozen.markdown);
    tree.insert(
        Some(root),
        Label::new(if cut {
            "プレビューは先頭 32 KiB・200 行までです。長い行も表示を省略します。コピー・保存には表示されない部分も含みます。"
        } else {
            "収録件数・未収録件数と内容の省略理由は文書内に記載しています。"
        })
        .font_size(crate::appearance::font(11.0))
        .color(Role::Muted)
        .wrap(true),
    );
    let scroll = tree.insert(
        Some(root),
        ScrollView::new(Style {
            flex_direction: FlexDirection::Column,
            gap: gap(2.0),
            ..fill_remaining()
        }),
    );
    for line in lines {
        tree.insert(
            Some(scroll),
            Label::new(if line.is_empty() { " ".into() } else { line })
                .font_size(crate::appearance::font(12.0))
                .wrap(true),
        );
    }
    tree.insert(
        Some(root),
        Label::new("保存は新しいファイル名を指定してください。既存ファイルは上書きしません。")
            .font_size(crate::appearance::font(11.0))
            .color(Role::Muted)
            .wrap(true),
    );
    let status_row = tree.insert(
        Some(root),
        Container::new(Style {
            min_size: LayoutSize {
                width: length(0.0),
                height: length(crate::appearance::font(12.0) * 1.4),
            },
            flex_shrink: 0.0,
            ..Default::default()
        }),
    );
    let status = tree.insert(
        Some(status_row),
        Label::new("")
            .font_size(crate::appearance::font(12.0))
            .max_lines(3),
    );
    let footer = tree.insert(
        Some(root),
        Container::wrapping_row(8.0, 6.0).align_items(AlignItems::CENTER),
    );
    let copy = tree.insert(
        Some(footer),
        Button::new("全文をコピー").control_size(ControlSize::Small),
    );
    let save = tree.insert(
        Some(footer),
        Button::new("Markdown を保存…").control_size(ControlSize::Small),
    );
    spacer(tree, footer);
    let close = tree.insert(
        Some(footer),
        Button::new("閉じる").control_size(ControlSize::Small),
    );
    Parts {
        root,
        scroll,
        status,
        close,
        copy,
        save,
    }
}

fn preview_lines(markdown: &str) -> (Vec<String>, bool) {
    let mut end = markdown.len().min(PREVIEW_MAX_BYTES);
    while !markdown.is_char_boundary(end) {
        end -= 1;
    }
    let mut cut = end < markdown.len();
    let mut rows = Vec::new();
    for line in markdown[..end].lines() {
        if rows.len() == PREVIEW_MAX_LINES {
            cut = true;
            break;
        }
        let line = one_line(line);
        let mut chars = line.chars();
        let mut row: String = chars.by_ref().take(PREVIEW_LINE_CHARS).collect();
        if chars.next().is_some() {
            row.push_str(" …（この行の表示を省略）");
            cut = true;
        }
        rows.push(row);
    }
    (rows, cut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::MAX_RESULT_BYTES as RESULT_MAX_BYTES;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "noa-dashboard-report-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn missing_link_directory_and_fifo_results_are_unavailable() {
        let dir = Temp::new();
        let target = dir.0.join("result.md");
        assert!(matches!(read_result(&target), Content::Unavailable(_)));
        assert!(matches!(read_result(&dir.0), Content::Unavailable(_)));
        std::fs::write(&target, "private result").unwrap();
        let link = dir.0.join("link.md");
        symlink(&target, &link).unwrap();
        assert!(matches!(read_result(&link), Content::Unavailable(_)));
        let pipe = dir.0.join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        assert!(matches!(read_result(&pipe), Content::Unavailable(_)));
        assert_eq!(std::fs::read_to_string(target).unwrap(), "private result");
    }

    #[test]
    fn invalid_utf8_is_an_error_and_an_empty_file_is_a_known_empty_result() {
        let dir = Temp::new();
        let path = dir.0.join("result.md");
        for bytes in [&[0xff, b'a'][..], &[0xe7, 0x95][..]] {
            std::fs::write(&path, bytes).unwrap();
            let Content::Unavailable(reason) = read_result(&path) else {
                panic!("malformed UTF-8 was accepted");
            };
            assert!(reason.contains("UTF-8"));
        }
        std::fs::write(&path, "").unwrap();
        assert_eq!(
            read_result(&path),
            Content::Text {
                text: String::new(),
                truncated: false
            }
        );
    }

    #[test]
    fn the_result_bound_is_utf8_safe_and_keeps_more_than_the_drawer() {
        let dir = Temp::new();
        let path = dir.0.join("result.md");
        let text = format!("{}界b", "a".repeat(RESULT_MAX_BYTES - 1));
        std::fs::write(&path, text).unwrap();
        let Content::Text { text, truncated } = read_result(&path) else {
            panic!("a UTF-8 character crossing the limit is valid");
        };
        assert!(truncated);
        assert_eq!(text.len(), RESULT_MAX_BYTES - 1);
        assert!(!text.contains('\u{fffd}'));
        std::fs::write(&path, "b".repeat(RESULT_MAX_BYTES)).unwrap();
        assert_eq!(
            read_result(&path),
            Content::Text {
                text: "b".repeat(RESULT_MAX_BYTES),
                truncated: false
            }
        );
    }

    #[test]
    fn capture_keeps_original_closed_pane_identity_and_instruction_completeness() {
        let fleet = crate::fleet::canned_with_closed();
        let original = fleet.workers.iter().find(|w| w.is_closed()).unwrap();
        let mut worker = original.clone();
        worker.result = None;
        worker.instruction = Some(crate::instruction::Instruction {
            text: "第一行\n元の依頼の第二行".into(),
            recorded_at: Some(1),
            completeness: Completeness::Truncated,
        });
        let source = worker_report(&fleet, &worker);
        assert_eq!(source.pane, worker.closed_pane.unwrap());
        assert!(source.closed);
        assert_eq!(source.cwd, worker.cwd);
        assert_eq!(source.branch, worker.branch);
        let instruction = source.instruction.unwrap();
        assert_eq!(instruction.text, "第一行\n元の依頼の第二行");
        assert_eq!(instruction.recorded_at, Some(1));
        assert!(instruction.completeness.contains("先頭のみ"));
        assert!(matches!(source.result, Content::Unavailable(_)));
        let frozen = capture(&fleet, &[&worker], "終了", "state:closed", "切断: 35 秒");
        assert_eq!(frozen.workers, 1);
        assert!(frozen.markdown.contains("元の依頼の第二行"));
        assert!(frozen.markdown.contains("切断: 35 秒"));
        assert!(frozen.markdown.contains("state:closed"));
    }

    #[test]
    fn capture_does_not_read_workers_beyond_its_selection_limit() {
        let mut fleet = crate::fleet::canned();
        let mut worker = fleet.workers[0].clone();
        worker.result = None;
        fleet.workers = vec![worker; handoff::MAX_WORKERS + 1];
        let last = fleet.workers.last_mut().unwrap();
        last.label = "not included".into();
        last.result = Some("/not/read/by/this/capture".into());
        let workers: Vec<&Worker> = fleet.workers.iter().collect();
        let frozen = capture(&fleet, &workers, "現在", "", "同期済み");
        assert_eq!(frozen.workers, handoff::MAX_WORKERS + 1);
        assert!(!frozen.markdown.contains("not included"));
        assert!(!frozen.markdown.contains("/not/read/by/this/capture"));
        assert!(
            frozen
                .markdown
                .contains("収録: 50 ワーカー。未収録: 1 ワーカー。")
        );
    }

    #[test]
    fn capture_freezes_the_result_and_does_not_reopen_it_for_copying() {
        let dir = Temp::new();
        let path = dir.0.join("result.md");
        std::fs::write(&path, "captured result").unwrap();
        let mut fleet = crate::fleet::canned();
        fleet.workers[0].result = Some(path.clone());
        let frozen = capture(&fleet, &[&fleet.workers[0]], "選択中", "", "同期済み");
        std::fs::write(&path, "later result").unwrap();
        assert!(frozen.markdown.contains("captured result"));
        assert!(!frozen.markdown.contains("later result"));
    }

    #[test]
    fn preview_bounds_do_not_cut_unicode_or_change_the_document() {
        let document = format!("{}界", "a".repeat(PREVIEW_MAX_BYTES - 1));
        let original = document.clone();
        let (lines, cut) = preview_lines(&document);
        assert!(cut);
        assert_eq!(document, original);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].ends_with("（この行の表示を省略）"));
        let (lines, cut) = preview_lines(&"line\n".repeat(PREVIEW_MAX_LINES + 1));
        assert!(cut);
        assert_eq!(lines.len(), PREVIEW_MAX_LINES);
        let (lines, cut) = preview_lines("first\n\nparagraph\u{2029}separator");
        assert!(!cut);
        assert_eq!(lines, ["first", "", "paragraph separator"]);
    }
}
