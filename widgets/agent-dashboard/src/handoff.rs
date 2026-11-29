//! A frozen, bounded hand-off of the workers the person chose. This module
//! never opens worker paths or talks to Noa: the caller supplies the
//! captured facts, renders them once, and keeps that same text for copying
//! and saving while the live dashboard continues to change.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub const MAX_WORKERS: usize = 50;
pub const MAX_REPORT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_RESULT_BYTES: usize = 64 * 1024;
const MAX_TEXT_BYTES: usize = MAX_RESULT_BYTES;
const MAX_METADATA_BYTES: usize = 4 * 1024;
// Leave room to name every omitted worker count and explain the limits,
// without ever cutting a Markdown fence or a UTF-8 character.
const FOOTER_RESERVE: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// Unix seconds, rendered as UTC rather than an inferred local time.
    pub captured_at: u64,
    pub scope: String,
    pub filter: String,
    /// The connection state at capture, including any stale-data warning.
    pub connection: String,
    pub workers: Vec<WorkerReport>,
    /// Matching workers the caller could not include in this capture.
    pub omitted: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerReport {
    /// The original pane id, also for a worker whose pane has closed.
    pub pane: u64,
    pub closed: bool,
    pub label: String,
    pub kind: String,
    pub model: String,
    pub branch: String,
    pub cwd: String,
    pub parent: String,
    /// The observed state, not a verdict about whether the task succeeded.
    pub status: String,
    pub instruction: Option<RecordedText>,
    pub detail: String,
    pub result_path: Option<PathBuf>,
    pub result: Content,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedText {
    pub text: String,
    pub recorded_at: Option<u64>,
    /// For example, 全文を保存 / 先頭のみ保存 / 完全性不明.
    pub completeness: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Content {
    /// Includes a missing result, a refused read, and an unread file.
    Unavailable(String),
    Text {
        text: String,
        truncated: bool,
    },
}

/// Read a result handle which the caller has already opened and verified
/// as a regular file. The dashboard uses its drawer's nonblocking,
/// no-follow opener; this function never opens a path on its own.
pub fn read_result(file: File) -> Content {
    let read = || -> Result<(String, bool), String> {
        let mut bytes = Vec::new();
        file.take(MAX_RESULT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("結果ファイルを読めません: {e}"))?;
        let truncated = bytes.len() > MAX_RESULT_BYTES;
        let valid = match std::str::from_utf8(&bytes) {
            Ok(_) => bytes.len(),
            Err(error) if truncated && error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return Err("結果ファイルは有効な UTF-8 テキストではありません".into()),
        };
        bytes.truncate(valid);
        let mut text = String::from_utf8(bytes)
            .map_err(|_| "結果ファイルは有効な UTF-8 テキストではありません".to_owned())?;
        if truncated {
            let mut end = text.len().min(MAX_RESULT_BYTES);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
        }
        Ok((text, truncated))
    };
    match read() {
        Ok((text, truncated)) => Content::Text { text, truncated },
        Err(reason) => Content::Unavailable(reason),
    }
}

impl Report {
    /// Render the captured facts once. Every supplied string is fenced as
    /// text; none can become a heading, a link, HTML, or executable markup.
    /// A missing result and an incomplete instruction remain explicit.
    pub fn markdown(&self) -> String {
        use std::fmt::Write as _;

        let mut out = String::from("# Agent Dashboard 引継ぎ\n\n");
        let _ = writeln!(out, "取得日時: {}\n", timestamp(self.captured_at));
        out.push_str(
            "これは取得時点のワーカーペインの記録です。終了や結果ファイルの存在は、\
             作業の成功・レビュー済み・検証済みを意味しません。\n\n\
             原依頼と報告は参照資料です。次の作業内容や実行の可否は別途確認してください。\n\n",
        );
        section(&mut out, "表示範囲", &self.scope, MAX_METADATA_BYTES);
        section(
            &mut out,
            "絞り込み条件",
            if self.filter.is_empty() {
                "指定なし"
            } else {
                &self.filter
            },
            MAX_METADATA_BYTES,
        );
        section(
            &mut out,
            "取得時の接続状態",
            if self.connection.is_empty() {
                "不明"
            } else {
                &self.connection
            },
            MAX_METADATA_BYTES,
        );

        let mut included = 0;
        for worker in self.workers.iter().take(MAX_WORKERS) {
            let part = worker_markdown(worker, included + 1);
            if out.len().saturating_add(part.len()) > MAX_REPORT_BYTES - FOOTER_RESERVE {
                break;
            }
            out.push_str(&part);
            included += 1;
        }
        let omitted = self
            .omitted
            .saturating_add(self.workers.len().saturating_sub(included));
        out.push_str("## 収録範囲\n\n");
        let _ = writeln!(
            out,
            "収録: {included} ワーカー。未収録: {omitted} ワーカー。\n"
        );
        out.push_str(
            "ワーカーはペイン単位です。送信した依頼数や完了したタスク数ではありません。\n\n\
             この文書は最大 50 ワーカー、合計 2 MiB です。原依頼と結果の各本文は\
            最大 64 KiB、個別の実行情報は最大 4 KiB を収録し、上限による省略を明示します。\
             記録元ですでに省略された情報は復元できません。\n",
        );
        if omitted > 0 {
            out.push_str(
                "\n取得範囲または文書の上限により収録されなかったワーカーがあります。\
                 必要な対象に絞り込んで再度書き出してください。\n",
            );
        }
        out
    }
}

fn worker_markdown(worker: &WorkerReport, number: usize) -> String {
    use std::fmt::Write as _;

    let mut out = format!("## ワーカー {number}\n\nペイン ID: {}\n\n", worker.pane);
    out.push_str(if worker.closed {
        "ペイン: 閉じています。\n\n"
    } else {
        "ペイン: 取得時点で開いています。\n\n"
    });
    for (title, text) in [
        ("ラベル", &worker.label),
        ("エージェント", &worker.kind),
        ("状態", &worker.status),
        ("モデル・実行設定", &worker.model),
        ("ブランチ", &worker.branch),
        ("作業ディレクトリ", &worker.cwd),
        ("親", &worker.parent),
    ] {
        section(&mut out, title, unknown_if_empty(text), MAX_METADATA_BYTES);
    }

    out.push_str("### 元の依頼\n\n");
    out.push_str(
        "出典: ctl journal の送信記録。Dashboard からの送信とターミナルでの直接入力は\
         含まれず、最新の依頼とは限りません。結果ファイルがこの依頼への回答であることは\
         自動確認していません。\n\n",
    );
    match &worker.instruction {
        Some(instruction) => {
            out.push_str("記録日時: ");
            match instruction.recorded_at {
                Some(at) => {
                    let _ = writeln!(out, "{}\n", timestamp(at));
                }
                None => out.push_str("不明\n\n"),
            }
            field(
                &mut out,
                unknown_if_empty(&instruction.completeness),
                MAX_METADATA_BYTES,
            );
            if instruction.text.is_empty() {
                out.push_str("依頼本文は記録されていません。\n\n");
            } else {
                field(&mut out, &instruction.text, MAX_TEXT_BYTES);
            }
        }
        None => out.push_str("依頼は取得できていません。\n\n"),
    }

    section(
        &mut out,
        "最新の報告",
        if worker.detail.is_empty() {
            "報告は取得できていません。"
        } else {
            &worker.detail
        },
        MAX_TEXT_BYTES,
    );
    out.push_str("### 結果\n\n");
    if let Some(path) = &worker.result_path {
        out.push_str("結果ファイルのパス:\n\n");
        field(&mut out, &path.to_string_lossy(), MAX_METADATA_BYTES);
    } else {
        out.push_str("結果ファイルのパス: 不明\n\n");
    }
    match &worker.result {
        Content::Unavailable(reason) => {
            out.push_str("結果本文は収録していません。\n\n");
            field(&mut out, unknown_if_empty(reason), MAX_METADATA_BYTES);
        }
        Content::Text { text, truncated } => {
            if *truncated {
                out.push_str("結果は先頭部分のみです。取得上限により後続は含まれていません。\n\n");
            }
            if text.is_empty() {
                out.push_str("取得した結果本文は空です。\n\n");
            } else {
                field(&mut out, text, MAX_TEXT_BYTES);
            }
        }
    }
    out
}

fn unknown_if_empty(text: &str) -> &str {
    if text.is_empty() { "不明" } else { text }
}

fn section(out: &mut String, title: &str, text: &str, limit: usize) {
    // Only static, application-owned section titles reach this function.
    out.push_str("### ");
    out.push_str(title);
    out.push_str("\n\n");
    field(out, text, limit);
}

/// Make non-printing control characters visible without changing stored
/// source data. Paragraph separators are ordinary line breaks here: every
/// supplied text is inside a dynamically chosen fenced block.
fn visible_text(text: &str, limit: usize) -> (String, bool) {
    let mut out = String::with_capacity(text.len().min(limit));
    for ch in text.chars() {
        let escaped;
        let mut utf8 = [0; 4];
        let rendered = if (ch.is_control() && ch != '\n' && ch != '\t')
            || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        {
            escaped = format!("[U+{:04X}]", ch as u32);
            escaped.as_str()
        } else if matches!(ch, '\u{2028}' | '\u{2029}') {
            "\n"
        } else {
            ch.encode_utf8(&mut utf8)
        };
        if out.len().saturating_add(rendered.len()) > limit {
            return (out, true);
        }
        out.push_str(rendered);
    }
    (out, false)
}

fn longest_run(text: &str, symbol: u8) -> usize {
    let mut run = 0;
    let mut longest = 0;
    for byte in text.bytes() {
        run = if byte == symbol { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

fn field(out: &mut String, text: &str, limit: usize) {
    let (text, cut) = visible_text(text, limit);
    // Choose the shorter safe delimiter. A malicious run of backticks
    // cannot make an enormous fence when a short tilde fence is enough.
    let ticks = longest_run(&text, b'`');
    let tildes = longest_run(&text, b'~');
    let (symbol, size) = if ticks <= tildes {
        ('`', ticks.saturating_add(1).max(3))
    } else {
        ('~', tildes.saturating_add(1).max(3))
    };
    let fence = symbol.to_string().repeat(size);
    out.push_str(&fence);
    out.push_str("text\n");
    out.push_str(&text);
    if !text.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&fence);
    out.push_str("\n\n");
    if cut {
        out.push_str("この項目は文書の上限により先頭部分のみ収録しています。\n\n");
    }
}

/// UTC Gregorian date for Unix seconds. This does not read a clock or the
/// machine's locale, so copies of a frozen report have identical dates.
pub(crate) fn timestamp(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let in_day = seconds % 86_400;
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = month_part + if month_part < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        in_day / 3600,
        (in_day % 3600) / 60,
        in_day % 60
    )
}

/// Save a previously rendered report under a new name, never overwriting
/// an existing file, symlink, FIFO, or directory. `create_new` combines the
/// existence check and creation. Cleanup after a failed write checks the
/// file's identity before removing its path.
pub fn safe_save(path: &Path, text: &str) -> io::Result<()> {
    if text.len() > MAX_REPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "引継ぎ文書が 2 MiB を超えています",
        ));
    }
    save_new(path, |file| file.write_all(text.as_bytes()))
}

fn save_new(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let result = write(&mut file).and_then(|()| file.sync_all());
    if result.is_err() {
        remove_created_file(path, &file);
    }
    result
}

fn remove_created_file(path: &Path, file: &File) {
    // Do not remove a replacement already present at this check (including
    // a symlink to the original). This is not an atomic unlink-by-inode
    // primitive against an adversary concurrently replacing the path.
    if let (Ok(created), Ok(current)) = (file.metadata(), std::fs::symlink_metadata(path))
        && current.is_file()
        && created.dev() == current.dev()
        && created.ino() == current.ino()
    {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn worker() -> WorkerReport {
        WorkerReport {
            pane: 42,
            closed: false,
            label: "parser".into(),
            kind: "codex".into(),
            model: "model · high".into(),
            branch: "orch/parser".into(),
            cwd: "/work/parser".into(),
            parent: "orchestrator".into(),
            status: "終了".into(),
            instruction: Some(RecordedText {
                text: "パーサを修正\n回帰テストも追加する".into(),
                recorded_at: Some(1_700_000_000),
                completeness: "全文を保存".into(),
            }),
            detail: "変更を確認してください".into(),
            result_path: Some("/work/parser/.noa/result.md".into()),
            result: Content::Text {
                text: "修正した内容\n未検証: 実機".into(),
                truncated: false,
            },
        }
    }

    fn report() -> Report {
        Report {
            captured_at: 1_700_000_001,
            scope: "終了".into(),
            filter: "agent:codex".into(),
            connection: "同期済み".into(),
            workers: vec![worker()],
            omitted: 0,
        }
    }

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "noa-dashboard-handoff-{}-{}",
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
    fn report_keeps_the_request_result_provenance_and_observed_state() {
        let markdown = report().markdown();
        for expected in [
            "2023-11-14 22:13:21 UTC",
            "2023-11-14 22:13:20 UTC",
            "ペイン ID: 42",
            "agent:codex",
            "同期済み",
            "全文を保存",
            "パーサを修正\n回帰テストも追加する",
            "/work/parser/.noa/result.md",
            "修正した内容\n未検証: 実機",
            "収録: 1 ワーカー。未収録: 0 ワーカー。",
        ] {
            assert!(markdown.contains(expected), "missing {expected:?}");
        }
        assert!(!markdown.contains("状態\n\n```text\n成功"));
        assert!(markdown.contains("作業の成功・レビュー済み・検証済みを意味しません"));
    }

    #[test]
    fn recorded_instructions_state_their_source_and_result_association_limits() {
        let markdown = report().markdown();
        assert!(markdown.contains(
            "### 元の依頼\n\n\
             出典: ctl journal の送信記録。Dashboard からの送信とターミナルでの直接入力は\
             含まれず、最新の依頼とは限りません。結果ファイルがこの依頼への回答であることは\
             自動確認していません。\n\n"
        ));
    }

    #[test]
    fn incomplete_and_unavailable_information_is_never_presented_as_complete() {
        let mut report = report();
        report.connection = "切断: 最後の受信から 35 秒".into();
        let worker = &mut report.workers[0];
        worker.closed = true;
        worker.instruction.as_mut().unwrap().recorded_at = None;
        worker.instruction.as_mut().unwrap().completeness = "先頭のみ保存".into();
        worker.result = Content::Unavailable("結果ファイルが見つかりません".into());
        let markdown = report.markdown();
        for expected in [
            "切断: 最後の受信から 35 秒",
            "ペイン: 閉じています",
            "記録日時: 不明",
            "先頭のみ保存",
            "結果本文は収録していません",
            "結果ファイルが見つかりません",
        ] {
            assert!(markdown.contains(expected), "missing {expected:?}");
        }
        report.workers[0].instruction = None;
        assert!(report.markdown().contains("依頼は取得できていません"));
    }

    #[test]
    fn a_truncated_result_is_marked_even_when_its_text_is_short() {
        let mut report = report();
        report.workers[0].result = Content::Text {
            text: "先頭".into(),
            truncated: true,
        };
        let markdown = report.markdown();
        assert!(markdown.contains("取得上限により後続は含まれていません"));
        assert!(markdown.contains("先頭"));
    }

    #[test]
    fn an_empty_result_is_distinguished_from_an_unavailable_result() {
        let mut report = report();
        report.workers[0].result = Content::Text {
            text: String::new(),
            truncated: false,
        };
        let markdown = report.markdown();
        assert!(markdown.contains("取得した結果本文は空です"));
        assert!(!markdown.contains("結果本文は収録していません"));
    }

    #[test]
    fn arbitrary_markup_stays_inside_dynamic_fences() {
        let hostile = "```\n</script><img src=x onerror=alert(1)>\n~~~\n# false heading\n````";
        let mut out = String::new();
        field(&mut out, hostile, MAX_TEXT_BYTES);
        assert_eq!(out, format!("~~~~text\n{hostile}\n~~~~\n\n"));
        let mut out = String::new();
        field(&mut out, "~~~\n~~~~", MAX_TEXT_BYTES);
        assert!(out.starts_with("```text\n"));
        assert!(out.ends_with("\n```\n\n"));
    }

    #[test]
    fn metadata_cannot_add_headings_or_render_hidden_controls() {
        let mut report = report();
        report.workers[0].label = "worker\n## injected\n\u{202e}\u{0000}".into();
        let markdown = report.markdown();
        assert!(markdown.contains("```text\nworker\n## injected\n[U+202E][U+0000]\n```"));
        assert!(!markdown.contains('\u{202e}'));
        assert!(!markdown.contains('\u{0000}'));
    }

    #[test]
    fn text_limits_preserve_unicode_and_close_the_fence() {
        let (text, cut) = visible_text("界界界", 8);
        assert_eq!(text, "界界");
        assert!(cut);
        let mut out = String::new();
        field(&mut out, "界界界", 8);
        assert!(out.contains("\n界界\n```\n\n"));
        assert!(out.contains("文書の上限により先頭部分のみ"));
        let (text, cut) = visible_text("a\u{0000}b", 5);
        assert_eq!(text, "a");
        assert!(cut);
    }

    #[test]
    fn long_fences_and_many_workers_stay_inside_the_report_limit() {
        let mut report = report();
        let hostile = format!("{}{}", "`".repeat(32 * 1024), "~".repeat(32 * 1024));
        let mut worker = worker();
        worker.instruction.as_mut().unwrap().text = hostile.clone();
        worker.detail = hostile.clone();
        worker.result = Content::Text {
            text: hostile,
            truncated: false,
        };
        report.workers = vec![worker; 100];
        report.omitted = 3;
        let markdown = report.markdown();
        assert!(markdown.len() <= MAX_REPORT_BYTES, "{}", markdown.len());
        assert!(markdown.contains("未収録:"));
        assert!(markdown.contains("必要な対象に絞り込んで"));
        assert!(markdown.ends_with("再度書き出してください。\n"));
        assert!(!markdown.contains("## ワーカー 51\n"));
    }

    #[test]
    fn worker_limit_counts_caller_and_renderer_omissions() {
        let mut report = report();
        report.workers = vec![worker(); MAX_WORKERS + 2];
        report.omitted = 3;
        let markdown = report.markdown();
        assert!(markdown.contains("収録: 50 ワーカー。未収録: 5 ワーカー。"));
        report.workers.clear();
        assert!(
            report
                .markdown()
                .contains("収録: 0 ワーカー。未収録: 3 ワーカー。")
        );
    }

    #[test]
    fn a_rendered_report_stays_frozen_when_the_source_changes() {
        let mut source = report();
        let frozen = source.markdown();
        let copy = frozen.clone();
        source.workers[0].detail = "a later report".into();
        source.workers.clear();
        source.captured_at += 60;
        assert_eq!(frozen, copy);
        assert!(!frozen.contains("a later report"));
        let dir = Temp::new();
        let path = dir.0.join("frozen.md");
        safe_save(&path, &frozen).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), copy);
    }

    #[test]
    fn utc_dates_cover_the_epoch_leap_day_and_day_boundaries() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(timestamp(86_399), "1970-01-01 23:59:59 UTC");
        assert_eq!(timestamp(86_400), "1970-01-02 00:00:00 UTC");
        assert_eq!(timestamp(951_782_400), "2000-02-29 00:00:00 UTC");
        assert_eq!(timestamp(1_709_164_800), "2024-02-29 00:00:00 UTC");
        assert!(timestamp(u64::MAX).ends_with("UTC"));
    }

    #[test]
    fn saving_is_private_and_never_overwrites_an_existing_file() {
        let dir = Temp::new();
        let path = dir.0.join("handoff.md");
        safe_save(&path, "frozen text").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let error = safe_save(&path, "replacement").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "frozen text");
    }

    #[test]
    fn saving_refuses_symlinks_and_directories_without_changing_them() {
        let dir = Temp::new();
        let target = dir.0.join("existing.md");
        std::fs::write(&target, "keep").unwrap();
        let link = dir.0.join("link.md");
        symlink(&target, &link).unwrap();
        assert!(safe_save(&link, "replace").is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        let missing = dir.0.join("missing.md");
        let dangling = dir.0.join("dangling.md");
        symlink(&missing, &dangling).unwrap();
        assert!(safe_save(&dangling, "create").is_err());
        assert!(!missing.exists());
        assert!(safe_save(&dir.0, "replace directory").is_err());
        assert!(dir.0.is_dir());
    }

    #[test]
    fn saving_refuses_a_fifo_without_waiting_for_a_reader() {
        let dir = Temp::new();
        let path = dir.0.join("pipe");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(safe_save(&path, "never written").is_err());
        assert!(!std::fs::metadata(&path).unwrap().is_file());
    }

    #[test]
    fn oversize_documents_fail_before_creating_anything() {
        let dir = Temp::new();
        let path = dir.0.join("large.md");
        let error = safe_save(&path, &"x".repeat(MAX_REPORT_BYTES + 1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!path.exists());
    }

    #[test]
    fn cleanup_only_removes_the_file_this_save_created() {
        let dir = Temp::new();
        let path = dir.0.join("partial.md");
        let file = File::create(&path).unwrap();
        let moved = dir.0.join("moved.md");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::write(&path, "someone else's file").unwrap();
        remove_created_file(&path, &file);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "someone else's file"
        );
        remove_created_file(&moved, &file);
        assert!(!moved.exists());
    }

    #[test]
    fn a_write_failure_removes_its_partial_file_and_preserves_the_error() {
        let dir = Temp::new();
        let path = dir.0.join("partial.md");
        let error = save_new(&path, |file| {
            file.write_all(b"part of the report")?;
            Err(io::Error::other("disk write failed"))
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "disk write failed");
        assert!(!path.exists());
    }

    #[test]
    fn result_reading_rejects_invalid_utf8_and_preserves_a_known_empty_result() {
        let dir = Temp::new();
        let path = dir.0.join("result.md");
        for bytes in [&[0xff, b'a'][..], &[0xe7, 0x95][..]] {
            std::fs::write(&path, bytes).unwrap();
            let Content::Unavailable(reason) = read_result(File::open(&path).unwrap()) else {
                panic!("malformed UTF-8 was accepted");
            };
            assert!(reason.contains("UTF-8"));
        }
        std::fs::write(&path, "").unwrap();
        assert_eq!(
            read_result(File::open(path).unwrap()),
            Content::Text {
                text: String::new(),
                truncated: false
            }
        );
    }

    #[test]
    fn result_reading_bounds_the_file_without_replacing_a_split_unicode_character() {
        let dir = Temp::new();
        let path = dir.0.join("result.md");
        let text = format!("{}界b", "a".repeat(MAX_RESULT_BYTES - 1));
        std::fs::write(&path, text).unwrap();
        let Content::Text { text, truncated } = read_result(File::open(&path).unwrap()) else {
            panic!("a UTF-8 character crossing the limit is valid");
        };
        assert!(truncated);
        assert_eq!(text.len(), MAX_RESULT_BYTES - 1);
        assert!(!text.contains('\u{fffd}'));
        std::fs::write(&path, "b".repeat(MAX_RESULT_BYTES)).unwrap();
        assert_eq!(
            read_result(File::open(path).unwrap()),
            Content::Text {
                text: "b".repeat(MAX_RESULT_BYTES),
                truncated: false
            }
        );
    }

    #[test]
    fn result_read_errors_stay_explicit() {
        let dir = Temp::new();
        let path = dir.0.join("write-only.md");
        let file = File::create(path).unwrap();
        let Content::Unavailable(reason) = read_result(file) else {
            panic!("a write-only handle was accepted as a readable result");
        };
        assert!(reason.contains("結果ファイルを読めません"));
    }
}
