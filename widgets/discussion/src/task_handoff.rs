//! Turn one recorded next action into a local Tasks task. Previewing is
//! read-only; publishing keeps that exact snapshot and never replaces a task.
//! The task's source header is the durable receipt, including after a restart.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::fsx;
use crate::model::types::{IssueState, MsgKind, Session};

const TASKS_DIR: &str = ".noa/tasks";
const LOCK_NAME: &str = ".discussion-handoff.lock";
const MAX_TASK_BYTES: usize = (1 << 20) - 32;
const MAX_ACTION_BYTES: usize = 32 * 1024;
const MAX_HEADER_BYTES: u64 = 256 * 1024;
const MAX_TASK_ENTRIES: usize = 4096;
const MAX_SCAN_BYTES: usize = 16 * 1024 * 1024;
const LOCK_POLL: Duration = Duration::from_millis(5);
const GIT_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_GIT_BYTES: usize = 64 * 1024;

/// The exact file and destination shown before the user chooses to save.
/// It is safe to keep this while the discussion receives another round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub repo: PathBuf,
    pub text: String,
    pub action_index: usize,
    source: Source,
    workdir: PathBuf,
    approved_repo: PathBuf,
    approved_text: String,
    identity: Identity,
}

/// A saved or previously saved task, ready for `tasks --repo --select`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskLink {
    pub repo: PathBuf,
    pub id: String,
    pub path: PathBuf,
    pub created: bool,
}

/// All immutable fields of the selected action, compared without a hash.
/// Titles, states and bodies of the resulting task remain user-editable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Source {
    session: String,
    created_at: u64,
    action: usize,
    text: String,
    issues: Vec<String>,
    since: u32,
    revision: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
}

impl Identity {
    fn of(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        if !meta.is_dir() {
            return Err(io::Error::other("保存先がフォルダではありません"));
        }
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }
}

/// Builds a task without creating a folder, file, agent or helper process.
/// Git root discovery is bounded and should run off the UI thread.
pub fn preview(session: &Session, action_index: usize) -> Result<Draft, String> {
    let item = session
        .minutes
        .actions
        .get(action_index)
        .ok_or("次のアクションが見つかりません。議事録を確認してください")?;
    if item.text.trim().is_empty() {
        return Err("空のアクションはタスクにできません".into());
    }
    if item.text.len() > MAX_ACTION_BYTES {
        return Err(
            "アクションが 32 KiB を超えています。議事録を書き出して分割してください".into(),
        );
    }
    let workdir = session
        .workdir
        .as_deref()
        .ok_or("タスクの作成には Git リポジトリの作業ディレクトリが必要です")?;
    let workdir =
        std::fs::canonicalize(workdir).map_err(|e| format!("作業ディレクトリを開けません: {e}"))?;
    let repo = repository(&workdir)?;
    let identity =
        Identity::of(&open_root(&repo).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let source = Source {
        session: session.id.as_str().to_owned(),
        created_at: session.created_at,
        action: action_index,
        text: item.text.clone(),
        issues: item
            .issues
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect(),
        since: item.since,
        revision: item.rev,
    };
    let text = task_text(session, &source)?;
    if text.len() > MAX_TASK_BYTES {
        return Err(
            "議論の背景を含めるとタスクが 1 MiB を超えます。議事録を書き出してください".into(),
        );
    }
    Ok(Draft {
        repo: repo.clone(),
        approved_repo: repo,
        approved_text: text.clone(),
        text,
        action_index,
        source,
        workdir,
        identity,
    })
}

fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn task_text(session: &Session, source: &Source) -> Result<String, String> {
    use std::fmt::Write as _;

    let title: String = one_line(&source.text).chars().take(160).collect();
    if title.is_empty() {
        return Err("表示できる文字がないアクションはタスクにできません".into());
    }
    // JSON keeps arbitrary text on one header line. Tasks retains unknown
    // headers verbatim when the person edits or closes the task.
    let session_value = serde_json::to_string(&source.session).map_err(|e| e.to_string())?;
    let source_value = serde_json::to_string(source).map_err(|e| e.to_string())?;
    if source_value.len() > MAX_HEADER_BYTES as usize / 2 {
        return Err("アクションの出典が大きすぎます。議事録を書き出してください".into());
    }
    let mut out = format!(
        "---\ntitle: {title}\nstate: open\nlabels: discussion\ndiscussion-session: {session_value}\ndiscussion-action: {}\ndiscussion-source: {source_value}\n---\n\n## 実施するアクション\n\n{}\n",
        source.action + 1,
        source.text.trim(),
    );
    let _ = writeln!(
        out,
        "\n## 議論の出典\n\n- 議論: {}\n- 議題: {}\n- アクション: {}（R{}、記録リビジョン {}）\n- 議論の状態: {}\n",
        one_line(&source.session),
        one_line(&session.topic),
        source.action + 1,
        source.since,
        source.revision,
        if session.closed {
            "終了"
        } else {
            "進行中（確認した時点の記録）"
        },
    );
    out.push_str("このタスクの対象は上記のアクションです。以下は判断の背景です。未解決・対立・保留の論点や条件付き合意は、実施前に内容を確認してください。\n");
    out.push_str("\n## 結論\n\n");
    match session
        .messages
        .iter()
        .rev()
        .find(|m| m.kind == MsgKind::Conclusion)
    {
        Some(message) => {
            let _ = writeln!(
                out,
                "{}\n\n（R{} の結論）",
                message.body.trim(),
                message.round
            );
        }
        None => out.push_str("この時点では結論は記録されていません。\n"),
    }
    out.push_str("\n## 関連する論点\n\n");
    if source.issues.is_empty() {
        out.push_str("アクションに個別の論点は関連付けられていません。\n");
    }
    for id in &source.issues {
        let issue = session
            .issues
            .issues
            .iter()
            .find(|issue| issue.id.as_str() == id);
        match issue {
            Some(issue) => {
                let state = match issue.state {
                    IssueState::Open => "未決",
                    IssueState::Contested => "対立",
                    IssueState::Agreed => "合意",
                    IssueState::Conditional => "条件付き合意",
                    IssueState::Deferred => "保留",
                };
                let _ = writeln!(out, "- [{}] {state}: {}", one_line(id), issue.title);
            }
            None => {
                let _ = writeln!(out, "- [{}] 論点の記録が見つかりません", one_line(id));
            }
        }
    }
    out.push_str("\n## 決定事項\n\n");
    if session.minutes.decisions.is_empty() {
        out.push_str("この時点では決定事項は記録されていません。\n");
    }
    for decision in &session.minutes.decisions {
        let _ = writeln!(out, "- {}", crate::model::export::minute_text(decision));
    }
    Ok(out)
}

/// Publishes only the previewed bytes. Repeated saves return the existing
/// task even if its owner has edited or closed it in Tasks in the meantime.
pub fn publish(draft: &Draft) -> Result<TaskLink, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "現在時刻を取得できません")?
        .as_millis();
    let now = u64::try_from(now).map_err(|_| "現在時刻が範囲外です")?;
    publish_at(draft, now)
}

fn publish_at(draft: &Draft, now: u64) -> Result<TaskLink, String> {
    if draft.repo != draft.approved_repo
        || draft.text != draft.approved_text
        || draft.action_index != draft.source.action
        || draft.text.len() > MAX_TASK_BYTES
    {
        return Err(
            "確認したタスクの内容または保存先が変更されました。もう一度プレビューしてください"
                .into(),
        );
    }
    if repository(&draft.workdir)? != draft.repo {
        return Err(
            "作業ディレクトリのリポジトリが変わりました。もう一度プレビューしてください".into(),
        );
    }
    let root = open_root(&draft.repo).map_err(|e| format!("保存先を開けません: {e}"))?;
    if Identity::of(&root).map_err(|e| e.to_string())? != draft.identity {
        return Err("保存先のリポジトリが置き換わりました。もう一度プレビューしてください".into());
    }
    // All subsequent filesystem operations stay anchored to these handles.
    let root: OwnedFd = root.into();
    let noa = child_dir(&root, ".noa", true).map_err(|e| format!(".noa を開けません: {e}"))?;
    prepare_ignore(draft, &noa)?;
    let tasks =
        child_dir(&noa, "tasks", true).map_err(|e| format!("タスクフォルダを開けません: {e}"))?;
    let _lock = take_lock(&tasks)?;
    if let Some(id) = existing_task(&tasks, &draft.source)? {
        ensure_attached(draft, &tasks)?;
        return Ok(task_link(draft, id, false));
    }
    ensure_attached(draft, &tasks)?;
    let id =
        write_task(&tasks, &draft.text, now).map_err(|e| format!("タスクを保存できません: {e}"))?;
    Ok(task_link(draft, id, true))
}

fn task_link(draft: &Draft, id: String, created: bool) -> TaskLink {
    TaskLink {
        repo: draft.repo.clone(),
        path: draft.repo.join(TASKS_DIR).join(format!("{id}.md")),
        id,
        created,
    }
}

fn open_root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

fn name(value: &str) -> io::Result<CString> {
    if value.is_empty() || value.contains('/') || value == "." || value == ".." {
        return Err(io::Error::other("ファイル名が不正です"));
    }
    CString::new(value).map_err(|_| io::Error::other("ファイル名に NUL が含まれます"))
}

fn child_dir(parent: &OwnedFd, value: &str, create: bool) -> io::Result<OwnedFd> {
    let value = name(value)?;
    if create {
        // SAFETY: the descriptor and NUL-terminated name are live.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), value.as_ptr(), 0o755) } != 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
    }
    // SAFETY: the returned descriptor is owned exclusively below.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            value.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new, owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn regular_at(dir: &OwnedFd, value: &str, flags: i32) -> io::Result<File> {
    let value = name(value)?;
    // SAFETY: the descriptor/name are live; mode is used only with O_CREAT.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            value.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a descriptor owned by this File.
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(
            "通常のファイルではありません（リンクや特殊ファイルには書きません）",
        ));
    }
    Ok(file)
}

fn take_lock(dir: &OwnedFd) -> Result<File, String> {
    let file = regular_at(dir, LOCK_NAME, libc::O_RDWR | libc::O_CREAT)
        .map_err(|e| format!("タスク作成のロックを開けません: {e}"))?;
    if file.metadata().map_err(|e| e.to_string())?.nlink() != 1 {
        return Err("タスク作成のロックが別のファイルと共有されています".into());
    }
    lock_with_retry(&file, || std::thread::sleep(LOCK_POLL))?;
    Ok(file)
}

fn lock_with_retry(file: &File, mut wait: impl FnMut()) -> Result<(), String> {
    // As with the session log, a child started on another thread can keep
    // an inherited lock alive until exec closes its CLOEXEC descriptor.
    // Wait through that short interval before claiming another window owns
    // it. A real owner still gives a bounded, actionable busy response.
    let until = Instant::now() + crate::store::LOCK_GRACE;
    loop {
        // SAFETY: the file is live; closing its final descriptor releases
        // the lock, including copies inherited between fork and exec.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock if Instant::now() < until => wait(),
            io::ErrorKind::WouldBlock => {
                return Err(
                    "別のウィンドウがタスクを保存しています。少し待って再試行してください".into(),
                );
            }
            _ => return Err(format!("タスク作成のロックを取得できません: {error}")),
        }
    }
}

fn prepare_ignore(draft: &Draft, noa: &OwnedFd) -> Result<(), String> {
    match fsx::write_new_at(noa, OsStr::new(".gitignore"), b"*\n") {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            regular_at(noa, ".gitignore", libc::O_RDONLY)
                .map_err(|e| format!(".noa/.gitignore を確認できません: {e}"))?;
        }
        Err(e) => return Err(format!(".noa/.gitignore を作成できません: {e}")),
    }
    if ignored(&draft.repo)? {
        return Ok(());
    }
    let mut file = regular_at(noa, ".gitignore", libc::O_RDWR | libc::O_APPEND)
        .map_err(|e| format!(".noa/.gitignore を開けません: {e}"))?;
    if file.metadata().map_err(|e| e.to_string())?.nlink() != 1 {
        return Err(".noa/.gitignore が別のファイルと共有されているため変更しません".into());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_HEADER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_HEADER_BYTES {
        return Err(".noa/.gitignore が読み取り上限を超えています".into());
    }
    let separator = if bytes.is_empty() || bytes.ends_with(b"\n") {
        ""
    } else {
        "\n"
    };
    file.write_all(format!("{separator}/tasks/\n").as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("タスクの Git 除外設定を保存できません: {e}"))?;
    if !ignored(&draft.repo)? {
        return Err(".noa/tasks/ が Git に無視されません。タスクは保存していません".into());
    }
    Ok(())
}

fn ignored(repo: &Path) -> Result<bool, String> {
    let output = git(repo, &["check-ignore", "-q", "--", ".noa/tasks/"])?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(format!(
            "タスクの Git 除外設定を確認できません: {}",
            output.reason()
        )),
    }
}

/// A directory moved or replaced while the preview/save ran must not
/// produce a successful receipt naming another directory.
fn ensure_attached(draft: &Draft, tasks: &OwnedFd) -> Result<(), String> {
    let root = open_root(&draft.repo).map_err(|e| e.to_string())?;
    if Identity::of(&root).map_err(|e| e.to_string())? != draft.identity {
        return Err("保存先のリポジトリが変更されました。再試行してください".into());
    }
    let root: OwnedFd = root.into();
    let noa = child_dir(&root, ".noa", false).map_err(|e| e.to_string())?;
    let current = File::from(child_dir(&noa, "tasks", false).map_err(|e| e.to_string())?);
    let held = File::from(tasks.try_clone().map_err(|e| e.to_string())?);
    if Identity::of(&current).map_err(|e| e.to_string())?
        != Identity::of(&held).map_err(|e| e.to_string())?
    {
        return Err("タスクフォルダが変更されました。再試行してください".into());
    }
    Ok(())
}

struct Directory(*mut libc::DIR);

impl Drop for Directory {
    fn drop(&mut self) {
        // SAFETY: this guard owns the DIR returned by fdopendir.
        unsafe { libc::closedir(self.0) };
    }
}

#[cfg(target_os = "linux")]
fn errno_pointer() -> *mut libc::c_int {
    // SAFETY: libc returns this thread's errno pointer.
    unsafe { libc::__errno_location() }
}

#[cfg(target_os = "macos")]
fn errno_pointer() -> *mut libc::c_int {
    // SAFETY: libc returns this thread's errno pointer.
    unsafe { libc::__error() }
}

fn task_names(dir: &OwnedFd) -> Result<Vec<String>, String> {
    // A separate open description starts enumeration at zero on every call.
    let dot = CString::new(".").expect("literal");
    // SAFETY: the descriptor and literal name are live.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            dot.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    // SAFETY: fdopendir takes ownership on success.
    let raw = unsafe { libc::fdopendir(fd) };
    if raw.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: fdopendir failed, so fd is still ours.
        unsafe { libc::close(fd) };
        return Err(error.to_string());
    }
    let entries = Directory(raw);
    let mut names = Vec::new();
    let mut count = 0;
    loop {
        // SAFETY: this is this thread's errno; readdir owns the returned entry.
        unsafe { *errno_pointer() = 0 };
        let entry = unsafe { libc::readdir(entries.0) };
        if entry.is_null() {
            // SAFETY: errno is thread-local.
            let errno = unsafe { *errno_pointer() };
            if errno != 0 {
                return Err(io::Error::from_raw_os_error(errno).to_string());
            }
            break;
        }
        // SAFETY: readdir returns a NUL-terminated d_name until its next call.
        let bytes = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if matches!(bytes, b"." | b"..") {
            continue;
        }
        count += 1;
        if count > MAX_TASK_ENTRIES {
            return Err(
                "タスクフォルダの探索上限を超えています。既存タスクを確認してください".into(),
            );
        }
        if let Ok(value) = std::str::from_utf8(bytes)
            && value.starts_with("t-")
            && value.ends_with(".md")
        {
            names.push(value.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

fn existing_task(dir: &OwnedFd, source: &Source) -> Result<Option<String>, String> {
    let mut found = None;
    let mut scanned_bytes = 0usize;
    for value in task_names(dir)? {
        let file = regular_at(dir, &value, libc::O_RDONLY)
            .map_err(|e| format!("既存タスク {value} を確認できません: {e}"))?;
        let bytes = read_header(file).map_err(|e| format!("既存タスク {value}: {e}"))?;
        scanned_bytes += bytes.len();
        if scanned_bytes > MAX_SCAN_BYTES {
            return Err("既存タスクのヘッダーの合計が読み取り上限を超えています".into());
        }
        if !matching_source(&bytes, source)
            .map_err(|error| format!("既存タスク {value}: {error}"))?
        {
            continue;
        }
        let id = value.strip_suffix(".md").expect("task_names checked");
        if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(format!(
                "既存タスク {value} の識別子が不正です。名前を確認してください"
            ));
        }
        if found.is_some() {
            return Err(
                "同じアクションに複数のタスクが関連付いています。Tasks で確認してください".into(),
            );
        }
        found = Some(id.to_owned());
    }
    Ok(found)
}

/// Only headers participate in deduplication. A large task body does not
/// increase the scan cost, and even an unterminated header has a fixed cap.
fn read_header(file: File) -> io::Result<Vec<u8>> {
    let mut input = BufReader::new(file.take(MAX_HEADER_BYTES + 1));
    let mut bytes = Vec::new();
    let mut first = true;
    loop {
        let begin = bytes.len();
        if input.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        if bytes.len() as u64 > MAX_HEADER_BYTES {
            return Err(io::Error::other("ヘッダーが読み取り上限を超えています"));
        }
        let line = bytes[begin..]
            .strip_suffix(b"\n")
            .unwrap_or(&bytes[begin..]);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if (first && line != b"---") || (!first && line == b"---") {
            break;
        }
        first = false;
    }
    Ok(bytes)
}

fn matching_source(bytes: &[u8], expected: &Source) -> Result<bool, String> {
    let mut lines = bytes
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line));
    if lines.next() != Some(b"---".as_slice()) {
        return Ok(false);
    }
    let mut session = None;
    let mut action = None;
    let mut source = None;
    let mut title = false;
    let mut valid = true;
    let mut closed = false;
    for line in lines {
        if line == b"---" {
            closed = true;
            break;
        }
        let Ok(line) = std::str::from_utf8(line) else {
            valid = false;
            continue;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            valid = false;
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "title" => title = !value.is_empty(),
            "state" if !matches!(value, "open" | "closed") => valid = false,
            "discussion-session" => {
                if session.is_some() {
                    valid = false;
                }
                session = Some(
                    serde_json::from_str::<String>(value)
                        .map_err(|_| "議論の出典ヘッダーが壊れています")?,
                );
            }
            "discussion-action" => {
                if action.is_some() {
                    valid = false;
                }
                action = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| "議論のアクション番号が壊れています")?,
                );
            }
            "discussion-source" => {
                if source.is_some() {
                    valid = false;
                }
                source = Some(
                    serde_json::from_str::<Source>(value)
                        .map_err(|_| "議論のアクションの出典が壊れています")?,
                );
            }
            _ => {}
        }
    }
    if !closed {
        return Err("既存タスクのヘッダーが閉じていないか、読み取り上限を超えています".into());
    }
    let header_matches = session.as_deref() == Some(expected.session.as_str())
        && action == Some(expected.action + 1);
    let snapshot_matches = source.as_ref().is_some_and(|source| {
        source.session == expected.session && source.action == expected.action
    });
    if !header_matches && !snapshot_matches {
        return Ok(false);
    }
    if !valid || !title || !header_matches || source.as_ref() != Some(expected) {
        return Err(
            "このアクションの既存タスクの出典が変更されています。上書きせず停止しました".into(),
        );
    }
    Ok(true)
}

fn write_task(dir: &OwnedFd, text: &str, now: u64) -> io::Result<String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let (temporary, mut file) = loop {
        let value = format!(
            ".discussion-{}-{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        match regular_at(dir, &value, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL) {
            Ok(file) => break (value, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    };
    if let Err(error) = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = fsx::remove_if_same_at(dir, OsStr::new(&temporary), &file);
        return Err(error);
    }
    let from = name(&temporary)?;
    let published = (1..=MAX_TASK_ENTRIES)
        .find_map(|number| {
            let id = if number == 1 {
                format!("t-{now}")
            } else {
                format!("t-{now}-{number}")
            };
            let to = name(&format!("{id}.md")).expect("generated name");
            // SAFETY: both names and the directory descriptor are live. linkat
            // never replaces an existing file, including a symbolic link.
            if unsafe {
                libc::linkat(
                    dir.as_raw_fd(),
                    from.as_ptr(),
                    dir.as_raw_fd(),
                    to.as_ptr(),
                    0,
                )
            } == 0
            {
                // A changed temporary name must never be accepted as the
                // complete file we wrote. Leave any foreign file untouched.
                Some(
                    regular_at(dir, &format!("{id}.md"), libc::O_RDONLY).and_then(|published| {
                        let expected = file.metadata()?;
                        let actual = published.metadata()?;
                        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
                            return Err(io::Error::other("保存途中のタスクが変更されました"));
                        }
                        Ok(id)
                    }),
                )
            } else {
                let error = io::Error::last_os_error();
                (error.kind() != io::ErrorKind::AlreadyExists).then_some(Err(error))
            }
        })
        .unwrap_or_else(|| Err(io::Error::other("新しいタスク ID を確保できません")));
    let removed = fsx::remove_if_same_at(dir, OsStr::new(&temporary), &file);
    match (published, removed) {
        (Ok(id), _) => {
            // Persist the directory entry as well as the file contents.
            let directory = File::from(dir.try_clone()?);
            directory.sync_all()?;
            Ok(id)
        }
        (Err(error), _) => Err(error),
    }
}

fn repository(workdir: &Path) -> Result<PathBuf, String> {
    if !workdir.is_dir() {
        return Err("作業ディレクトリが見つかりません".into());
    }
    let output = git(workdir, &["rev-parse", "--show-toplevel"])?;
    if !output.status.success() {
        return Err(format!(
            "Tasks の作成には Git 作業ツリーが必要です: {}",
            output.reason()
        ));
    }
    let mut bytes = output.stdout;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    if bytes.is_empty() || bytes.contains(&0) {
        return Err("Git が有効な保存先を返しませんでした".into());
    }
    let repo = std::fs::canonicalize(PathBuf::from(OsString::from_vec(bytes)))
        .map_err(|e| format!("Git 作業ツリーを開けません: {e}"))?;
    if !workdir.starts_with(&repo) {
        return Err("Git が別の作業ツリーを返したため、タスクを作成しません".into());
    }
    Ok(repo)
}

#[derive(Debug)]
struct GitOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl GitOutput {
    fn reason(&self) -> String {
        let stderr = String::from_utf8_lossy(&self.stderr);
        if stderr.trim().is_empty() {
            self.status.to_string()
        } else {
            stderr.trim().to_owned()
        }
    }
}

fn git(repo: &Path, args: &[&str]) -> Result<GitOutput, String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for (key, _) in std::env::vars_os() {
        if key.as_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    run_bounded(&mut command, GIT_TIMEOUT)
}

fn nonblocking(fd: i32) -> io::Result<()> {
    // SAFETY: fcntl changes only the live pipe's file-status flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn drain(input: &mut impl Read, output: &mut Vec<u8>) -> io::Result<()> {
    let mut buffer = [0u8; 8192];
    // Bound each poll too: a process writing forever cannot evade timeout.
    for _ in 0..16 {
        match input.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                if output.len() + count > MAX_GIT_BYTES {
                    return Err(io::Error::other("Git の出力が読み取り上限を超えています"));
                }
                output.extend_from_slice(&buffer[..count]);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn terminate(child: &mut Child) {
    // SAFETY: the child remains unreaped on all error paths; its process
    // group was created by process_group(0), and cannot be another child.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
}

fn run_bounded(command: &mut Command, timeout: Duration) -> Result<GitOutput, String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("Git を起動できません: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    if let Err(error) =
        nonblocking(stdout.as_raw_fd()).and_then(|()| nonblocking(stderr.as_raw_fd()))
    {
        terminate(&mut child);
        return Err(error.to_string());
    }
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut err = Vec::new();
    loop {
        if let Err(error) = drain(&mut stdout, &mut out).and_then(|()| drain(&mut stderr, &mut err))
        {
            terminate(&mut child);
            return Err(error.to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                drain(&mut stdout, &mut out)
                    .and_then(|()| drain(&mut stderr, &mut err))
                    .map_err(|e| e.to_string())?;
                return Ok(GitOutput {
                    status,
                    stdout: out,
                    stderr: err,
                });
            }
            Ok(None) => {}
            Err(error) => {
                terminate(&mut child);
                return Err(error.to_string());
            }
        }
        if Instant::now() >= deadline {
            terminate(&mut child);
            return Err(
                "Git の応答が制限時間を超えました。保存先を確認して再試行してください".into(),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Config, Engine, Setup};
    use crate::model::types::{AgentKind, MinuteItem, SessionId};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "noa-discussion-handoff-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(std::fs::canonicalize(path).unwrap())
        }

        fn repo() -> Self {
            let temp = Self::new();
            assert!(git(&temp.0, &["init", "-q"]).unwrap().status.success());
            temp
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session(repo: &Path) -> Session {
        let setup = Setup {
            topic: "永続化の方針",
            workdir: Some(repo.to_owned()),
            max_rounds: Some(5),
            moderator: AgentKind::Claude.into(),
            panel: &[AgentKind::Codex.into()],
        };
        let (engine, _) = Engine::create_in(
            SessionId::new("disc-42"),
            setup,
            Path::new("/unused"),
            Config::default(),
            42,
        )
        .unwrap();
        let mut session = engine.session().clone();
        session.minutes.actions.push(MinuteItem {
            text: "読み取り性能を測定する\n結果と条件を報告する".into(),
            issues: Vec::new(),
            since: 1,
            rev: 3,
            verdict: None,
        });
        session
    }

    fn tasks(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir.join(TASKS_DIR)) else {
            return Vec::new();
        };
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b"t-")
            })
            .collect()
    }

    #[test]
    fn generated_task_matches_the_fixture_read_by_tasks() {
        use crate::model::types::{Author, Issue, IssueId, Message, MessageId, PartId};

        let repo = Temp::repo();
        let mut input = session(&repo.0);
        input.closed = true;
        input.minutes.actions[0].issues.push(IssueId::new("A"));
        input.issues.issues.push(Issue {
            id: IssueId::new("A"),
            parent: None,
            title: "SQLite のままで十分か".into(),
            state: IssueState::Conditional,
            stances: Default::default(),
            opened_in: 1,
            added_rev: 2,
            changed_rev: 4,
            history: vec![(1, IssueState::Open), (2, IssueState::Conditional)],
        });
        input.minutes.decisions.push(MinuteItem {
            text: "現行データと同じ件数で比較する。".into(),
            issues: vec![IssueId::new("A")],
            since: 2,
            rev: 4,
            verdict: None,
        });
        input.messages.push(Message {
            id: MessageId::new("m4"),
            round: 2,
            author: Author::Part(PartId::new("noa")),
            kind: MsgKind::Conclusion,
            issues: vec![IssueId::new("A")],
            reply_to: Vec::new(),
            to: Vec::new(),
            debate: None,
            body: "移行前に同じ条件で読み取り性能を比較する。".into(),
            at: 100,
        });
        let draft = preview(&input, 0).unwrap();
        assert_eq!(draft.text, include_str!("testdata/action-task.md"));
    }

    #[test]
    fn preview_is_read_only_and_finds_the_worktree_root() {
        let repo = Temp::repo();
        let nested = repo.0.join("src/nested");
        std::fs::create_dir_all(&nested).unwrap();
        let draft = preview(&session(&nested), 0).unwrap();
        assert_eq!(draft.repo, repo.0);
        assert!(!repo.0.join(".noa").exists());
        assert!(draft.text.contains("state: open\n"));
        assert!(draft.text.contains("永続化の方針"));
        assert!(draft.text.contains("discussion-action: 1\n"));
        assert!(
            draft
                .text
                .contains("\n\n読み取り性能を測定する\n結果と条件を報告する\n")
        );
    }

    #[test]
    fn publish_is_idempotent_even_after_tasks_edits_or_closes_the_file() {
        let repo = Temp::repo();
        let draft = preview(&session(&repo.0), 0).unwrap();
        let first = publish_at(&draft, 100).unwrap();
        assert!(first.created);
        assert_eq!(first.id, "t-100");
        let edited = draft.text.replace("state: open", "state: closed").replace(
            "title: 読み取り性能を測定する 結果と条件を報告する",
            "title: 利用者が変更した題名",
        );
        std::fs::write(&first.path, &edited).unwrap();
        let after_restart = preview(&session(&repo.0), 0).unwrap();
        let second = publish_at(&after_restart, 101).unwrap();
        assert!(!second.created);
        assert_eq!(second.path, first.path);
        assert_eq!(std::fs::read_to_string(first.path).unwrap(), edited);
        assert_eq!(tasks(&repo.0).len(), 1);
        assert!(ignored(&repo.0).unwrap());
    }

    #[test]
    fn another_action_or_session_gets_a_distinct_task_without_replacing_names() {
        let repo = Temp::repo();
        let mut first = session(&repo.0);
        let one = publish_at(&preview(&first, 0).unwrap(), 100).unwrap();
        first.minutes.actions.push(first.minutes.actions[0].clone());
        let two = publish_at(&preview(&first, 1).unwrap(), 100).unwrap();
        first.id = SessionId::new("disc-43");
        let three = publish_at(&preview(&first, 0).unwrap(), 100).unwrap();
        assert_eq!([one.id, two.id, three.id], ["t-100", "t-100-2", "t-100-3"]);
        assert_eq!(tasks(&repo.0).len(), 3);
    }

    #[test]
    fn an_action_changed_at_the_same_source_is_refused() {
        let repo = Temp::repo();
        let mut session = session(&repo.0);
        let first = publish_at(&preview(&session, 0).unwrap(), 100).unwrap();
        let original = std::fs::read(&first.path).unwrap();
        session.minutes.actions[0].text = "別の依頼".into();
        assert!(
            publish_at(&preview(&session, 0).unwrap(), 101)
                .unwrap_err()
                .contains("出典が変更")
        );
        assert_eq!(std::fs::read(first.path).unwrap(), original);
        assert_eq!(tasks(&repo.0).len(), 1);
    }

    #[test]
    fn changed_preview_fields_and_replaced_repository_are_refused() {
        let repo = Temp::repo();
        let draft = preview(&session(&repo.0), 0).unwrap();
        let mut changed = draft.clone();
        changed.text.push_str("unapproved");
        assert!(publish_at(&changed, 1).is_err());
        changed = draft.clone();
        changed.action_index += 1;
        assert!(publish_at(&changed, 1).is_err());
        changed = draft.clone();
        changed.repo = repo.0.join("elsewhere");
        assert!(publish_at(&changed, 1).is_err());
        assert!(!repo.0.join(".noa").exists());
        let moved = repo.0.with_extension("old");
        std::fs::rename(&repo.0, &moved).unwrap();
        std::fs::create_dir(&repo.0).unwrap();
        assert!(git(&repo.0, &["init", "-q"]).unwrap().status.success());
        assert!(publish_at(&draft, 1).unwrap_err().contains("置き換わ"));
        assert!(!repo.0.join(".noa").exists());
        std::fs::remove_dir_all(moved).unwrap();
    }

    #[test]
    fn missing_non_git_empty_and_oversized_inputs_are_refused_without_writes() {
        let outside = Temp::new();
        let mut input = session(&outside.0);
        assert!(preview(&input, 0).unwrap_err().contains("Git"));
        input.workdir = None;
        assert!(preview(&input, 0).is_err());
        let repo = Temp::repo();
        input.workdir = Some(repo.0.clone());
        assert!(preview(&input, 1).is_err());
        input.minutes.actions[0].text = " \n ".into();
        assert!(preview(&input, 0).is_err());
        input.minutes.actions[0].text = "\0\u{7}".into();
        assert!(preview(&input, 0).unwrap_err().contains("表示できる文字"));
        input.minutes.actions[0].text = "x".repeat(MAX_ACTION_BYTES + 1);
        assert!(preview(&input, 0).is_err());
        assert!(!repo.0.join(".noa").exists());
    }

    #[test]
    fn symlink_directories_ignore_files_locks_and_tasks_are_never_followed() {
        use std::os::unix::fs::symlink;
        for target in [
            ".noa",
            ".noa/tasks",
            ".noa/.gitignore",
            ".noa/tasks/.discussion-handoff.lock",
            ".noa/tasks/t-1.md",
        ] {
            let repo = Temp::repo();
            let outside = Temp::new();
            let precious = outside.0.join("keep");
            std::fs::write(&precious, "keep").unwrap();
            let draft = preview(&session(&repo.0), 0).unwrap();
            let link = repo.0.join(target);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            let directory = matches!(target, ".noa" | ".noa/tasks");
            symlink(if directory { &outside.0 } else { &precious }, &link).unwrap();
            assert!(publish_at(&draft, 1).is_err(), "{target}");
            assert_eq!(std::fs::read_to_string(&precious).unwrap(), "keep");
            assert_eq!(std::fs::read_dir(&outside.0).unwrap().count(), 1);
        }
    }

    #[test]
    fn simultaneous_savers_reuse_one_task_after_the_lock_releases() {
        let repo = Temp::repo();
        let draft = preview(&session(&repo.0), 0).unwrap();
        let first = publish_at(&draft, 1).unwrap();
        let root: OwnedFd = open_root(&repo.0).unwrap().into();
        let noa = child_dir(&root, ".noa", false).unwrap();
        let dir = child_dir(&noa, "tasks", false).unwrap();
        let held = take_lock(&dir).unwrap();
        let began = Instant::now();
        assert!(
            publish_at(&draft, 2)
                .unwrap_err()
                .contains("別のウィンドウ")
        );
        assert!(began.elapsed() >= crate::store::LOCK_GRACE);
        drop(held);
        assert_eq!(publish_at(&draft, 2).unwrap().id, first.id);
    }

    #[test]
    fn a_short_lived_inherited_lock_is_retried_before_reporting_busy() {
        let repo = Temp::repo();
        let draft = preview(&session(&repo.0), 0).unwrap();
        publish_at(&draft, 1).unwrap();
        let root: OwnedFd = open_root(&repo.0).unwrap().into();
        let noa = child_dir(&root, ".noa", false).unwrap();
        let dir = child_dir(&noa, "tasks", false).unwrap();
        let original = take_lock(&dir).unwrap();
        // A duplicate shares flock ownership exactly as an inherited FD
        // does. Dropping the parent's handle alone does not release it.
        let mut inherited = Some(original.try_clone().unwrap());
        drop(original);
        let candidate = regular_at(&dir, LOCK_NAME, libc::O_RDWR).unwrap();
        let mut retries = 0;
        lock_with_retry(&candidate, || {
            retries += 1;
            drop(inherited.take());
            // Other parallel tests may have started their own short-lived
            // children, so all later retries use the production poll delay.
            std::thread::sleep(LOCK_POLL);
        })
        .unwrap();
        assert!(retries >= 1);
        drop(candidate);
        assert!(!publish_at(&draft, 2).unwrap().created);
    }

    #[test]
    fn an_existing_ignore_file_is_kept_and_tasks_are_added_on_a_new_line() {
        let repo = Temp::repo();
        std::fs::create_dir(repo.0.join(".noa")).unwrap();
        std::fs::write(repo.0.join(".noa/.gitignore"), "keep-this").unwrap();
        publish_at(&preview(&session(&repo.0), 0).unwrap(), 1).unwrap();
        assert_eq!(
            std::fs::read_to_string(repo.0.join(".noa/.gitignore")).unwrap(),
            "keep-this\n/tasks/\n"
        );
        assert!(ignored(&repo.0).unwrap());
    }

    #[test]
    fn source_headers_are_not_confused_with_body_text_and_keep_multiline_unicode() {
        let repo = Temp::repo();
        let mut input = session(&repo.0);
        input.id = SessionId::new("議論\nstate: closed");
        input.minutes.actions[0].text = "題名\r\nstate: closed\n---\n本文 🐈".into();
        let draft = preview(&input, 0).unwrap();
        assert!(matching_source(draft.text.as_bytes(), &draft.source).unwrap());
        let body_only = format!("---\ntitle: other\n---\n{}", draft.text);
        assert!(!matching_source(body_only.as_bytes(), &draft.source).unwrap());
        let link = publish_at(&draft, 1).unwrap();
        assert_eq!(std::fs::read_to_string(link.path).unwrap(), draft.text);
    }

    #[test]
    fn deduplication_reads_only_bounded_headers_and_rejects_changed_markers() {
        let repo = Temp::repo();
        let draft = preview(&session(&repo.0), 0).unwrap();
        let source = &draft.source;
        let changed = draft
            .text
            .replace("discussion-action: 1", "discussion-action: 2");
        assert!(matching_source(changed.as_bytes(), source).is_err());

        let path = repo.0.join("large-body.md");
        let header = "---\ntitle: unrelated\n---\n";
        std::fs::write(&path, format!("{header}{}", "x".repeat(MAX_TASK_BYTES))).unwrap();
        assert_eq!(
            read_header(File::open(&path).unwrap()).unwrap(),
            header.as_bytes()
        );
        std::fs::write(
            &path,
            format!("---\ntitle: {}", "x".repeat(MAX_HEADER_BYTES as usize)),
        )
        .unwrap();
        assert!(read_header(File::open(path).unwrap()).is_err());
    }

    #[test]
    fn process_output_and_time_are_bounded() {
        fn shell(script: &str) -> Command {
            let mut command = Command::new("/bin/sh");
            command
                .args(["-c", script])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
            command
        }
        assert!(
            run_bounded(&mut shell("sleep 2"), Duration::from_millis(30))
                .unwrap_err()
                .contains("制限時間")
        );
        assert!(
            run_bounded(&mut shell("yes x"), Duration::from_secs(2))
                .unwrap_err()
                .contains("読み取り上限")
        );
    }
}
