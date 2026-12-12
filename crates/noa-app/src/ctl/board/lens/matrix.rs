//! The Matrix lens: which directories each worker's checkout changed, a
//! column per checkout, and the files two checkouts both changed.
//!
//! What a checkout changed comes from git, which is never run while a frame
//! is drawn: [`Board::refresh_worktrees`] starts one look at every checkout
//! on a thread of its own, at most every [`GIT_EVERY`] and only while the
//! Matrix is shown, and the frame draws the last look that finished.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;

use super::*;

pub(super) const SPEC: Spec = Spec {
    render,
    order: tree_order,
    key: no_keys,
    help: &[],
};

/// How often the checkouts are looked at again while the Matrix is shown.
const GIT_EVERY: Duration = Duration::from_secs(5);
/// The longest one look at every checkout may take; a git still running
/// then is killed and its checkout says it timed out.
const SCAN_LIMIT: Duration = Duration::from_secs(8);
const TIMED_OUT: &str = "timed out";
const POLL: Duration = Duration::from_millis(5);

/// The narrowest a checkout's column is drawn; narrower, the Matrix is a
/// list of checkouts.
const COLUMN_MIN_COLS: usize = 3;
const COLUMN_MAX_COLS: usize = 16;
const PATH_MIN_COLS: usize = 10;
const PATH_MAX_COLS: usize = 48;
/// The header, the selected checkout's line and the legend.
const CHROME_ROWS: usize = 3;
/// The fewest grid rows drawn; fewer, the Matrix is a list of checkouts.
const GRID_MIN_ROWS: usize = 2;

// ---------------------------------------------------------------------------
// Looking at the checkouts

/// What a look at the checkouts needs from the board: the orchestrator's
/// directory, and each worker's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Inputs {
    base: Option<String>,
    cwds: Vec<(u64, String)>,
}

fn inputs(board: &Board) -> Inputs {
    Inputs {
        base: board
            .of
            .and_then(|of| board.panel(of))
            .map(|panel| panel.cwd.clone()),
        cwds: board
            .workers()
            .iter()
            .map(|panel| (panel.pane_id.0, panel.cwd.clone()))
            .collect(),
    }
}

/// One look at every checkout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Scan {
    /// The orchestrator's checkout and its HEAD, or why git could not say.
    base: Option<Result<(String, String), String>>,
    /// Each worker's directory as asked, and its checkout's top as git
    /// named it, or why git could not say.
    tops: HashMap<u64, (String, Result<String, String>)>,
    /// The files each checkout changed, relative to its top.
    changes: HashMap<String, Result<BTreeSet<String>, String>>,
}

fn scan(inputs: &Inputs, deadline: Instant) -> Scan {
    let mut asked: HashMap<String, Result<String, String>> = HashMap::new();
    let mut top_of = |cwd: &str| {
        asked
            .entry(cwd.to_string())
            .or_insert_with(|| {
                git(Path::new(cwd), &["rev-parse", "--show-toplevel"], deadline)
                    .map(|out| out.trim_end_matches('\n').to_string())
            })
            .clone()
    };
    let base = inputs.base.as_deref().map(|cwd| {
        let top = top_of(cwd)?;
        let head = git(Path::new(&top), &["rev-parse", "HEAD"], deadline)?;
        Ok((top, head.trim().to_string()))
    });
    let tops: HashMap<u64, (String, Result<String, String>)> = inputs
        .cwds
        .iter()
        .map(|(pane, cwd)| (*pane, (cwd.clone(), top_of(cwd))))
        .collect();
    let checkouts: BTreeSet<&String> = tops
        .values()
        .filter_map(|(_, top)| top.as_ref().ok())
        .collect();
    let changes = checkouts
        .into_iter()
        .map(|top| (top.clone(), changed_files(top, base.as_ref(), deadline)))
        .collect();
    Scan {
        base,
        tops,
        changes,
    }
}

/// The files the checkout at `top` changed: committed on its branch since
/// it forked from the orchestrator's HEAD (when the board has one), staged,
/// changed in the working tree, and untracked (ignored files aside).
fn changed_files(
    top: &str,
    base: Option<&Result<(String, String), String>>,
    deadline: Instant,
) -> Result<BTreeSet<String>, String> {
    let dir = Path::new(top);
    let mut files = BTreeSet::new();
    match base {
        Some(Err(why)) => return Err(format!("orchestrator: {why}")),
        Some(Ok((base_top, head))) if base_top != top => {
            let fork = git(dir, &["merge-base", "HEAD", head], deadline)?;
            let range = [
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                fork.trim(),
                "HEAD",
                "--",
            ];
            files.extend(names(&git(dir, &range, deadline)?));
        }
        Some(Ok(_)) | None => {}
    }
    let staged = [
        "diff",
        "--name-only",
        "-z",
        "--no-renames",
        "--cached",
        "HEAD",
        "--",
    ];
    files.extend(names(&git(dir, &staged, deadline)?));
    let unstaged = ["diff", "--name-only", "-z", "--no-renames", "--"];
    files.extend(names(&git(dir, &unstaged, deadline)?));
    let untracked = ["ls-files", "-z", "--others", "--exclude-standard"];
    files.extend(names(&git(dir, &untracked, deadline)?));
    Ok(files)
}

fn names(out: &str) -> impl Iterator<Item = String> + '_ {
    out.split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

/// Run `git args` in `dir`, killed at `deadline`; `Err` is a short reason.
fn git(dir: &Path, args: &[&str], deadline: Instant) -> Result<String, String> {
    if !dir.is_dir() {
        return Err("no such directory".to_string());
    }
    let mut child = Command::new("git")
        .arg("--no-optional-locks")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("cannot run git: {err}"))?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|err| err.to_string())? {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().ok();
            child.wait().map_err(|err| err.to_string())?;
            return Err(TIMED_OUT.to_string());
        }
        std::thread::sleep(POLL);
    };
    let room = deadline.saturating_duration_since(Instant::now());
    let out = stdout
        .recv_timeout(room)
        .map_err(|_| TIMED_OUT.to_string())?;
    if status.success() {
        return Ok(String::from_utf8_lossy(&out).into_owned());
    }
    let err = stderr.recv_timeout(room).unwrap_or_default();
    Err(short_reason(&String::from_utf8_lossy(&err), status))
}

/// A pipe read to its end on a thread of its own, so a full pipe never
/// holds the child up.
fn drain(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.read_to_end(&mut bytes).ok();
            tx.send(bytes).ok();
        });
    }
    rx
}

/// git's first line of complaint without its `fatal: ` and the bracketed
/// tail: "not a git repository".
fn short_reason(stderr: &str, status: std::process::ExitStatus) -> String {
    let line = stderr.lines().find(|line| !line.trim().is_empty());
    let Some(line) = line else {
        return format!("git exited {status}");
    };
    let line = line.trim();
    let line = line
        .strip_prefix("fatal: ")
        .or_else(|| line.strip_prefix("error: "))
        .unwrap_or(line);
    line.split(" (").next().unwrap_or(line).to_string()
}

/// The last look that finished, and the one under way.
#[derive(Default)]
pub(in super::super) struct Worktrees {
    scan: Option<Scan>,
    running: Option<mpsc::Receiver<Scan>>,
    asked: Option<Instant>,
}

impl Board {
    /// Take a look at the checkouts that finished, and while the Matrix is
    /// shown start the next one every [`GIT_EVERY`]. Returns whether a look
    /// finished.
    pub(in super::super) fn refresh_worktrees(&mut self, now: Instant) -> bool {
        let mut finished = false;
        if let Some(running) = &self.worktrees.running {
            match running.try_recv() {
                Ok(scan) => {
                    self.worktrees.scan = Some(scan);
                    self.worktrees.running = None;
                    finished = true;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => self.worktrees.running = None,
            }
        }
        let shown = self.view == View::Lens(Lens::Matrix);
        let due = self
            .worktrees
            .asked
            .is_none_or(|at| now.saturating_duration_since(at) >= GIT_EVERY);
        if shown && due {
            self.worktrees.asked = Some(now);
            let inputs = inputs(self);
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                tx.send(scan(&inputs, Instant::now() + SCAN_LIMIT)).ok();
            });
            self.worktrees.running = Some(rx);
        }
        finished
    }
}

// ---------------------------------------------------------------------------
// Columns

#[derive(Clone, Debug, PartialEq, Eq)]
enum Cells<'a> {
    /// Not looked at yet, or looked at in another directory.
    Waiting,
    Failed(String),
    Files(&'a BTreeSet<String>),
}

/// One checkout: the workers in it, whether the orchestrator works in it
/// too, and what it changed.
struct Column<'a> {
    members: Vec<Worker<'a>>,
    lead: bool,
    top: Option<&'a str>,
    cells: Cells<'a>,
}

impl Column<'_> {
    /// "◆,2,5": the orchestrator's mark and the workers' numbers.
    fn tags(&self) -> String {
        let lead = self.lead.then(|| "◆".to_string());
        lead.into_iter()
            .chain(self.members.iter().map(|worker| worker.tag()))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// The branch of its first worker that has one, else `orch/<label>`
    /// where the worker is in its label's worktree.
    fn branch(&self) -> Option<String> {
        self.members.iter().find_map(|worker| {
            branch_of(worker.panel).or_else(|| {
                let label = worker.panel.label.as_deref()?;
                in_label_worktree(&worker.panel.cwd, label)
                    .then(|| crate::ctl::worktree::branch_name(label))
            })
        })
    }

    /// The branch, else the tags.
    fn name(&self) -> String {
        self.branch().unwrap_or_else(|| self.tags())
    }

    fn selected(&self, board: &Board) -> bool {
        self.members.iter().any(|worker| worker.selected())
            || (self.lead && board.selected.is_some() && board.selected == board.orchestrator())
    }

    fn files(&self) -> Option<&BTreeSet<String>> {
        match self.cells {
            Cells::Files(files) => Some(files),
            _ => None,
        }
    }
}

/// A column per checkout, in the list's tree order of their first worker;
/// a worker git could not place has a column of its own.
fn columns(board: &Board) -> Vec<Column<'_>> {
    let scan = board.worktrees.scan.as_ref();
    let base_top = scan
        .and_then(|scan| scan.base.as_ref())
        .and_then(|base| base.as_ref().ok())
        .map(|(top, _)| top.as_str());
    let mut columns: Vec<Column<'_>> = Vec::new();
    let workers = tree_workers(board)
        .into_iter()
        .filter(|worker| worker.number().is_some());
    for worker in workers {
        let looked = scan
            .and_then(|scan| scan.tops.get(&worker.pane()))
            .filter(|(cwd, _)| *cwd == worker.panel.cwd)
            .map(|(_, top)| top);
        let (top, cells) = match looked {
            None => (None, Cells::Waiting),
            Some(Err(why)) => (None, Cells::Failed(why.clone())),
            Some(Ok(top)) => {
                if let Some(column) = columns
                    .iter_mut()
                    .find(|column| column.top == Some(top.as_str()))
                {
                    column.members.push(worker);
                    continue;
                }
                let cells = match scan.and_then(|scan| scan.changes.get(top)) {
                    None => Cells::Waiting,
                    Some(Err(why)) => Cells::Failed(why.clone()),
                    Some(Ok(files)) => Cells::Files(files),
                };
                (Some(top.as_str()), cells)
            }
        };
        columns.push(Column {
            members: vec![worker],
            lead: top.is_some() && top == base_top,
            top,
            cells,
        });
    }
    columns
}

/// Every file two or more checkouts changed, with the columns that did.
fn overlaps<'a>(columns: &[Column<'a>]) -> Vec<(&'a str, Vec<usize>)> {
    let mut by_file: BTreeMap<&'a str, Vec<usize>> = BTreeMap::new();
    for (index, column) in columns.iter().enumerate() {
        if let Cells::Files(files) = column.cells {
            for file in files {
                by_file.entry(file.as_str()).or_default().push(index);
            }
        }
    }
    by_file
        .into_iter()
        .filter(|(_, columns)| columns.len() > 1)
        .collect()
}

/// The grid's rows for `files`: the files themselves when `room` holds
/// them, else their directories at the deepest level that fits (`src/`),
/// a file above that level as itself.
fn grid_rows(files: &BTreeSet<&str>, room: usize) -> Vec<String> {
    if files.len() <= room {
        return files.iter().map(|file| file.to_string()).collect();
    }
    let deepest = files
        .iter()
        .map(|file| file.split('/').count())
        .max()
        .unwrap_or(1);
    let at_depth = |depth: usize| -> Vec<String> {
        let rows: BTreeSet<String> = files.iter().map(|file| prefix(file, depth)).collect();
        rows.into_iter().collect()
    };
    (1..deepest)
        .rev()
        .map(at_depth)
        .find(|rows| rows.len() <= room)
        .unwrap_or_else(|| at_depth(1))
}

/// `file`'s first `depth` directories with a trailing `/`, or `file` when
/// it is no deeper.
fn prefix(file: &str, depth: usize) -> String {
    let parts: Vec<&str> = file.split('/').collect();
    if parts.len() <= depth {
        return file.to_string();
    }
    format!("{}/", parts[..depth].join("/"))
}

fn under(file: &str, row: &str) -> bool {
    if row.ends_with('/') {
        file.starts_with(row)
    } else {
        file == row
    }
}

/// What a cell says: `M` when the column changed something under `row`,
/// `!` when one of those files another column changed too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cell {
    Clean,
    Modified,
    Overlap,
    Waiting,
    Failed,
}

fn cell(column: &Column<'_>, row: &str, overlapping: &BTreeSet<&str>) -> Cell {
    let files = match column.cells {
        Cells::Waiting => return Cell::Waiting,
        Cells::Failed(_) => return Cell::Failed,
        Cells::Files(files) => files,
    };
    let mut changed = files.iter().filter(|file| under(file, row)).peekable();
    if changed.peek().is_none() {
        return Cell::Clean;
    }
    if changed.any(|file| overlapping.contains(file.as_str())) {
        Cell::Overlap
    } else {
        Cell::Modified
    }
}

// ---------------------------------------------------------------------------
// Drawing

fn render(board: &Board, cols: usize, rows: usize, _now: Instant) -> Vec<String> {
    let columns = columns(board);
    if columns.is_empty() {
        return vec![no_checkouts(board, cols)];
    }
    let overlaps = overlaps(&columns);
    let grid_room = rows.saturating_sub(CHROME_ROWS);
    let warn_rows = if overlaps.is_empty() {
        0
    } else {
        overlaps.len().min((grid_room / 4).max(1))
    };
    let files: BTreeSet<&str> = columns
        .iter()
        .filter_map(Column::files)
        .flatten()
        .map(String::as_str)
        .collect();
    let path_cols = files
        .iter()
        .map(|file| file.width())
        .max()
        .unwrap_or(0)
        .min(PATH_MAX_COLS.min(cols * 2 / 5))
        .max(PATH_MIN_COLS);
    let column_room = cols.saturating_sub(1 + path_cols + 1);
    let column_cols = (column_room / columns.len()).min(COLUMN_MAX_COLS);
    let failures = failures(&columns, cols);
    let row_room = grid_room.saturating_sub(warn_rows + usize::from(failures.is_some()));
    if column_cols < COLUMN_MIN_COLS || row_room < GRID_MIN_ROWS {
        return list(board, &columns, &overlaps, cols, rows);
    }
    let mut out = warnings(board, &columns, &overlaps, warn_rows, cols);
    out.extend(grid(
        board,
        &columns,
        &overlaps,
        &files,
        (path_cols, column_cols),
        row_room,
        cols,
    ));
    out.extend(failures);
    out.push(selected_line(board, &columns, cols));
    out.push(legend(board, cols));
    out
}

/// "× 5 git: no such directory · 6 git: …": every checkout git could not
/// read, on one line; none when git read them all.
fn failures(columns: &[Column<'_>], cols: usize) -> Option<String> {
    let failed: Vec<String> = columns
        .iter()
        .filter_map(|column| match &column.cells {
            Cells::Failed(why) => Some(format!("{} git: {why}", column.tags())),
            _ => None,
        })
        .collect();
    if failed.is_empty() {
        return None;
    }
    let mut line = Line::default();
    line.plain(" ")
        .fg(RED, "× ")
        .fg(RED, &fit(&failed.join(" · "), cols.saturating_sub(3)));
    Some(line.finish(cols))
}

fn no_checkouts(board: &Board, cols: usize) -> String {
    let mut line = Line::default();
    line.fg(
        DIM,
        board.lang.pick(
            " 作業ディレクトリのあるワーカーはいません",
            " no worker has a checkout",
        ),
    );
    line.finish(cols)
}

/// `! OVERLAP: <a> ↔ <b> / <path>`, one line per file, the last one saying
/// how many more there are when they do not fit in `room`.
fn warnings(
    board: &Board,
    columns: &[Column<'_>],
    overlaps: &[(&str, Vec<usize>)],
    room: usize,
    cols: usize,
) -> Vec<String> {
    let word = board.lang.pick("重複", "OVERLAP");
    let shown = if overlaps.len() > room {
        room.saturating_sub(1)
    } else {
        room
    };
    let mut out: Vec<String> = overlaps
        .iter()
        .take(shown)
        .map(|(file, owners)| {
            let names: Vec<String> = owners.iter().map(|&at| columns[at].name()).collect();
            let mut line = Line::default();
            line.plain(" ").fg(RED, &format!("! {word}: ")).plain(&fit(
                &format!("{} / {}", names.join(" ↔ "), clean(file)),
                cols.saturating_sub(word.width() + 5),
            ));
            line.finish(cols)
        })
        .collect();
    let hidden = overlaps.len() - shown;
    if hidden > 0 && room > 0 {
        let mut line = Line::default();
        line.plain(" ").fg(
            RED,
            &board.lang.pick(
                format!("! {word}: ほか {hidden} 件"),
                format!("! {word}: +{hidden} more"),
            ),
        );
        out.push(line.finish(cols));
    }
    out
}

/// The header of checkout names over a row per path, cut with a line
/// saying how many rows more there are when they do not fit in `room`.
fn grid(
    board: &Board,
    columns: &[Column<'_>],
    overlaps: &[(&str, Vec<usize>)],
    files: &BTreeSet<&str>,
    (path_cols, column_cols): (usize, usize),
    room: usize,
    cols: usize,
) -> Vec<String> {
    let lang = board.lang;
    let mut header = Line::default();
    header
        .plain(" ")
        .fg(DIM, &pad(lang.pick("パス", "path"), path_cols))
        .plain(" ");
    for column in columns {
        let selected = column.selected(board);
        let detail = match &column.cells {
            Cells::Waiting => Some("…".to_string()),
            Cells::Failed(why) => Some(format!("git: {why}")),
            Cells::Files(_) => column.branch(),
        };
        let text = match detail {
            Some(detail) => format!("{} {detail}", column.tags()),
            None => column.tags(),
        };
        let text = pad(&fit(&text, column_cols - 2), column_cols - 1);
        if selected {
            header.fg(BLUE, "▶").fg(BLUE, &text);
        } else {
            header.plain(" ").bold(&text);
        }
    }
    let mut out = vec![header.finish(cols)];
    let body_room = room - 1;
    if files.is_empty() {
        let all_known = columns.iter().all(|column| column.files().is_some());
        if all_known {
            let mut line = Line::default();
            line.plain(" ").fg(DIM, lang.pick("変更なし", "no changes"));
            out.push(line.finish(cols));
        }
        return out;
    }
    let rows = grid_rows(files, body_room);
    let shown = if rows.len() > body_room {
        body_room - 1
    } else {
        rows.len()
    };
    let overlapping: BTreeSet<&str> = overlaps.iter().map(|(file, _)| *file).collect();
    for row in &rows[..shown] {
        let mut line = Line::default();
        line.plain(" ")
            .plain(&pad(&fit_tail(&clean(row), path_cols), path_cols))
            .plain(" ");
        for column in columns {
            let selected = column.selected(board);
            let (glyph, color) = match cell(column, row, &overlapping) {
                Cell::Clean if selected => ("┆", Some(BLUE)),
                Cell::Clean => ("·", Some(BORDER)),
                Cell::Modified if selected => ("M", Some(BLUE)),
                Cell::Modified => ("M", None),
                Cell::Overlap => ("!", Some(RED)),
                Cell::Waiting => ("…", Some(DIM)),
                Cell::Failed => ("×", Some(RED)),
            };
            line.plain(" ");
            match color {
                Some(color) => line.fg(color, glyph),
                None => line.bold(glyph),
            };
            line.plain(&" ".repeat(column_cols - 2));
        }
        out.push(line.finish(cols));
    }
    let hidden = rows.len() - shown;
    if hidden > 0 {
        let mut line = Line::default();
        line.fg(
            DIM,
            &lang.pick(
                format!(" ↓ あと {hidden} 行"),
                format!(" ↓ {hidden} more rows"),
            ),
        );
        out.push(line.finish(cols));
    }
    out
}

/// `path` cut from its start, keeping its end: `…/lens/matrix.rs`.
fn fit_tail(path: &str, width: usize) -> String {
    if path.width() <= width || width == 0 {
        return fit(path, width);
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 1;
    for ch in path.chars().rev() {
        let w = ch.width().unwrap_or(0);
        if used + w > width {
            break;
        }
        kept.push(ch);
        used += w;
    }
    std::iter::once('…').chain(kept.into_iter().rev()).collect()
}

/// What the selected worker's checkout is: its workers, branch and how
/// many files it changed, or why that is not known.
fn selected_line(board: &Board, columns: &[Column<'_>], cols: usize) -> String {
    let mut line = Line::default();
    if let Some(column) = columns.iter().find(|column| column.selected(board)) {
        line.plain(" ").fg(BLUE, "▶ ");
        column_text(board, column, &mut line);
    }
    line.finish(cols)
}

/// "◆,2 orch/fix  M 12 files" or "3  git: not a git repository".
fn column_text(board: &Board, column: &Column<'_>, line: &mut Line) {
    let lang = board.lang;
    line.bold(&column.tags());
    if let Some(branch) = column.branch() {
        line.plain(&format!(" {branch}"));
    }
    line.plain("  ");
    match &column.cells {
        Cells::Waiting => {
            line.fg(DIM, lang.pick("… git を確認中", "… asking git"));
        }
        Cells::Failed(why) => {
            line.fg(RED, &format!("git: {why}"));
        }
        Cells::Files(files) => {
            line.plain(&lang.pick(
                format!("M {} ファイル", files.len()),
                format!("M {} files", files.len()),
            ));
        }
    }
}

fn legend(board: &Board, cols: usize) -> String {
    let lang = board.lang;
    let mut line = Line::default();
    line.plain(" ")
        .bold("M")
        .fg(DIM, lang.pick(": 変更あり  ", ": Modified  "))
        .fg(RED, "!")
        .fg(
            DIM,
            lang.pick(": 重複する変更  ", ": Overlapping changes  "),
        )
        .fg(DIM, lang.pick("…: 確認中  ", "…: asking git  "))
        .fg(RED, "×")
        .fg(DIM, lang.pick(": git 失敗", ": git failed"));
    line.finish(cols)
}

/// A line per checkout, scrolled to the selected one, where the grid does
/// not fit: what it changed and how many of those files overlap.
fn list(
    board: &Board,
    columns: &[Column<'_>],
    overlaps: &[(&str, Vec<usize>)],
    cols: usize,
    rows: usize,
) -> Vec<String> {
    let at = columns.iter().position(|column| column.selected(board));
    let window = Window::around(columns.len(), at, rows, 1);
    let mut out = Vec::new();
    if window.start > 0 {
        out.push(hidden_line(
            board,
            "↑",
            &members(&columns[..window.start]),
            cols,
        ));
    }
    for (index, column) in columns
        .iter()
        .enumerate()
        .take(window.end)
        .skip(window.start)
    {
        let mut line = Line::default();
        line.plain(" ");
        if column.selected(board) {
            line.fg(BLUE, "▶ ");
        } else {
            line.plain("  ");
        }
        column_text(board, column, &mut line);
        let shared = overlaps
            .iter()
            .filter(|(_, owners)| owners.contains(&index))
            .count();
        if shared > 0 {
            line.fg(RED, &format!("  ! {shared}"));
        }
        out.push(line.finish(cols));
    }
    if window.end < columns.len() {
        out.push(hidden_line(
            board,
            "↓",
            &members(&columns[window.end..]),
            cols,
        ));
    }
    out.truncate(rows);
    out
}

fn members<'a>(columns: &[Column<'a>]) -> Vec<Worker<'a>> {
    columns
        .iter()
        .flat_map(|column| column.members.iter().copied())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::fixture::{self, plain};
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn renders_every_line_at_the_pane_width() {
        fixture::assert_renders(Lens::Matrix);
    }

    fn run_git(cwd: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// `<tmp>/repo` with `src/a.rs`, `src/b.rs` and `docs/x.md` committed,
    /// and a worktree `<tmp>/repo-wt/<label>` on `orch/<label>` for each
    /// of `labels`.
    fn repo(name: &str, labels: &[&str]) -> PathBuf {
        let base = std::env::temp_dir().join(format!("noa-matrix-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&base).ok();
        std::fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        for file in ["src/a.rs", "src/b.rs", "docs/x.md"] {
            write(&repo.join(file), "one\n");
        }
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-q", "-m", "init"]);
        for label in labels {
            let path = base.join("repo-wt").join(label);
            let branch = format!("orch/{label}");
            run_git(
                &repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &branch,
                    path.to_str().unwrap(),
                    "HEAD",
                ],
            );
        }
        base
    }

    fn worker(id: u64, cwd: &Path, branch: Option<&str>) -> Panel {
        let mut panel = fixture::panel(id, Some(1), &format!("w{id}"), "running");
        panel.cwd = cwd.to_string_lossy().into_owned();
        panel.branch = branch.map(str::to_string);
        panel
    }

    /// A board of orchestrator 1 in `<base>/repo` and `workers`, the
    /// Matrix open and its checkouts looked at.
    fn looked_at(base: &Path, workers: Vec<Panel>) -> Board {
        let mut lead = fixture::panel(1, None, "lead", "running");
        lead.cwd = base.join("repo").to_string_lossy().into_owned();
        let mut panels = vec![lead];
        panels.extend(workers);
        let mut board = Board::new(Some(1), Some(99));
        board.update(panels, Instant::now());
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Matrix));
        board.worktrees.scan = Some(scan(&inputs(&board), Instant::now() + SCAN_LIMIT));
        board
    }

    fn text(board: &Board, cols: usize, rows: usize) -> String {
        render(board, cols, rows, Instant::now())
            .iter()
            .map(|line| plain(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn files(board: &Board, top: &Path) -> BTreeSet<String> {
        let top = top.to_string_lossy().into_owned();
        board.worktrees.scan.as_ref().unwrap().changes[&top]
            .clone()
            .unwrap()
    }

    #[test]
    fn the_same_file_changed_in_two_checkouts_is_an_overlap() {
        let base = repo("overlap", &["one", "two"]);
        let one = base.join("repo-wt/one");
        let two = base.join("repo-wt/two");
        write(&one.join("src/a.rs"), "one changed\n");
        run_git(&one, &["commit", "-q", "-am", "one"]);
        write(&one.join("src/new.rs"), "untracked\n");
        write(&two.join("src/a.rs"), "two changed\n");
        write(&two.join("src/b.rs"), "two changed\n");
        let board = looked_at(
            &base,
            vec![
                worker(2, &one, Some("orch/one")),
                worker(3, &two, Some("orch/two")),
            ],
        );
        assert_eq!(
            files(&board, &one),
            BTreeSet::from(["src/a.rs".to_string(), "src/new.rs".to_string()])
        );
        assert_eq!(
            files(&board, &two),
            BTreeSet::from(["src/a.rs".to_string(), "src/b.rs".to_string()])
        );
        let all = text(&board, 120, 40);
        assert!(
            all.contains("! OVERLAP: orch/one ↔ orch/two / src/a.rs"),
            "{all}"
        );
        assert_eq!(all.matches("OVERLAP").count(), 1, "{all}");
        let row = |path: &str| -> Vec<String> {
            let line = all
                .lines()
                .find(|line| line.trim_start().starts_with(path))
                .unwrap_or_else(|| panic!("{path}: {all}"));
            line.split_whitespace()
                .skip(1)
                .map(str::to_string)
                .collect()
        };
        assert_eq!(row("src/a.rs"), ["!", "!"], "{all}");
        assert_eq!(row("src/b.rs"), ["┆", "M"], "{all}");
        assert_eq!(row("src/new.rs"), ["M", "·"], "{all}");
        assert!(all.contains("M: Modified  !: Overlapping changes"), "{all}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn different_files_in_one_directory_are_no_overlap() {
        let base = repo("apart", &["one", "two"]);
        let one = base.join("repo-wt/one");
        let two = base.join("repo-wt/two");
        write(&one.join("src/a.rs"), "one changed\n");
        write(&two.join("src/b.rs"), "two changed\n");
        write(&two.join("docs/x.md"), "two changed\n");
        let board = looked_at(
            &base,
            vec![
                worker(2, &one, Some("orch/one")),
                worker(3, &two, Some("orch/two")),
            ],
        );
        let columns = columns(&board);
        assert!(overlaps(&columns).is_empty());
        let all = text(&board, 120, 40);
        assert!(!all.contains("OVERLAP"), "{all}");
        let files: BTreeSet<&str> = ["src/a.rs", "src/b.rs", "docs/x.md"].into();
        assert_eq!(grid_rows(&files, 2), ["docs/", "src/"]);
        let short = text(&board, 120, 6);
        let cells = |path: &str| -> Vec<&str> {
            short
                .lines()
                .find(|line| line.trim_start().starts_with(path))
                .unwrap_or_else(|| panic!("{path}: {short}"))
                .split_whitespace()
                .skip(1)
                .collect()
        };
        assert_eq!(cells("src/"), ["M", "M"], "{short}");
        assert_eq!(cells("docs/"), ["┆", "M"], "{short}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn workers_in_one_checkout_share_a_column() {
        let base = repo("shared", &["one"]);
        let one = base.join("repo-wt/one");
        std::fs::create_dir_all(one.join("src")).unwrap();
        write(&base.join("repo/src/a.rs"), "lead changed\n");
        let board = looked_at(
            &base,
            vec![
                worker(2, &one, None),
                worker(3, &one.join("src"), None),
                worker(4, &base.join("repo"), None),
            ],
        );
        let columns = columns(&board);
        let tags: Vec<String> = columns.iter().map(Column::tags).collect();
        assert_eq!(tags, ["1,2", "◆,3"]);
        assert_eq!(columns[1].files().unwrap().len(), 1);
        let all = text(&board, 120, 40);
        assert!(all.contains("▶1,2"), "{all}");
        assert!(all.contains("◆,3"), "{all}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn a_checkout_git_cannot_read_says_so() {
        let base = repo("broken", &[]);
        let plain_dir = base.join("not-a-repo");
        std::fs::create_dir_all(&plain_dir).unwrap();
        let board = looked_at(
            &base,
            vec![
                worker(2, &plain_dir, None),
                worker(3, &base.join("gone"), None),
            ],
        );
        let columns = columns(&board);
        assert!(
            matches!(&columns[0].cells, Cells::Failed(why) if why == "not a git repository"),
            "{:?}",
            columns[0].cells
        );
        assert_eq!(
            columns[1].cells,
            Cells::Failed("no such directory".to_string())
        );
        let mut board = board;
        board.select(2);
        let all = text(&board, 120, 40);
        assert!(all.contains("▶ 1  git: not a git repository"), "{all}");
        assert!(all.contains('×'), "{all}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn a_checkout_not_looked_at_yet_is_waiting_not_clean() {
        let mut board = fixture::board(2);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Matrix));
        board.select(2);
        let all = text(&board, 120, 40);
        assert!(all.contains("… asking git"), "{all}");
        assert!(!all.contains("no changes"), "{all}");
    }

    #[test]
    fn the_selected_column_is_marked() {
        let base = repo("selected", &["one", "two"]);
        let one = base.join("repo-wt/one");
        let two = base.join("repo-wt/two");
        write(&one.join("src/a.rs"), "one changed\n");
        let mut board = looked_at(
            &base,
            vec![
                worker(2, &one, Some("orch/one")),
                worker(3, &two, Some("orch/two")),
            ],
        );
        board.select(3);
        let all = text(&board, 120, 40);
        assert!(all.contains("▶2 orch/two"), "{all}");
        assert!(!all.contains("▶1"), "{all}");
        let row: Vec<&str> = all
            .lines()
            .find(|line| line.trim_start().starts_with("src/a.rs"))
            .unwrap()
            .split_whitespace()
            .skip(1)
            .collect();
        assert_eq!(row, ["M", "┆"], "{all}");
        board.key(Key::Char('k'));
        assert_eq!(board.selected, Some(2));
        let all = text(&board, 120, 40);
        assert!(all.contains("▶1 orch/one"), "{all}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn the_board_loop_looks_at_the_checkouts_only_while_the_matrix_is_shown() {
        let base = repo("loop", &["one"]);
        let one = base.join("repo-wt/one");
        write(&one.join("src/a.rs"), "one changed\n");
        let mut lead = fixture::panel(1, None, "lead", "running");
        lead.cwd = base.join("repo").to_string_lossy().into_owned();
        let mut board = Board::new(Some(1), Some(99));
        board.update(vec![lead, worker(2, &one, None)], Instant::now());
        assert!(!board.refresh_worktrees(Instant::now()));
        assert!(board.worktrees.running.is_none());
        board.open_overview(View::Lens(Lens::Matrix));
        let start = Instant::now();
        assert!(!board.refresh_worktrees(start));
        while !board.refresh_worktrees(start) {
            assert!(start.elapsed() < SCAN_LIMIT * 2, "no look finished");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            files(&board, &one),
            BTreeSet::from(["src/a.rs".to_string()])
        );
        assert!(board.worktrees.running.is_none());
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn a_file_name_with_control_characters_is_drawn_without_them() {
        let base = repo("control", &["one", "two"]);
        let one = base.join("repo-wt/one");
        let two = base.join("repo-wt/two");
        let name = "src/\u{1b}[2Jevil.rs";
        write(&one.join(name), "untracked\n");
        write(&two.join(name), "untracked\n");
        let board = looked_at(
            &base,
            vec![
                worker(2, &one, Some("orch/one")),
                worker(3, &two, Some("orch/two")),
            ],
        );
        assert!(files(&board, &one).contains(name));
        for (cols, rows) in [(120, 40), (30, 12)] {
            let drawn = render(&board, cols, rows, Instant::now()).join("\n");
            assert!(!drawn.contains("\u{1b}[2J"), "{cols}x{rows}: {drawn:?}");
        }
        let all = text(&board, 120, 40);
        assert!(all.contains("src/[2Jevil.rs"), "{all}");
        assert!(
            all.contains("OVERLAP: orch/one ↔ orch/two / src/[2Jevil.rs"),
            "{all}"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn a_change_staged_then_undone_in_the_working_tree_is_counted() {
        let base = repo("staged", &["one"]);
        let one = base.join("repo-wt/one");
        write(&one.join("src/a.rs"), "staged\n");
        run_git(&one, &["add", "src/a.rs"]);
        write(&one.join("src/a.rs"), "one\n");
        let board = looked_at(&base, vec![worker(2, &one, Some("orch/one"))]);
        assert_eq!(
            files(&board, &one),
            BTreeSet::from(["src/a.rs".to_string()])
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn without_an_orchestrator_what_is_not_committed_is_still_listed() {
        let base = repo("nolead", &["one"]);
        let one = base.join("repo-wt/one");
        write(&one.join("src/a.rs"), "one changed\n");
        write(&one.join("src/new.rs"), "untracked\n");
        let mut panel = fixture::panel(2, Some(7), "w2", "running");
        panel.cwd = one.to_string_lossy().into_owned();
        let mut board = Board::new(None, Some(99));
        board.update(vec![panel], Instant::now());
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Matrix));
        board.worktrees.scan = Some(scan(&inputs(&board), Instant::now() + SCAN_LIMIT));
        assert_eq!(
            files(&board, &one),
            BTreeSet::from(["src/a.rs".to_string(), "src/new.rs".to_string()])
        );
        let all = text(&board, 120, 40);
        assert!(!all.contains("git:"), "{all}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn no_look_starts_while_a_detail_or_the_timeline_covers_the_matrix() {
        let mut board = fixture::board(2);
        board.open_overview(View::Lens(Lens::Matrix));
        for covering in [View::Detail(2), View::Timeline] {
            board.view = covering.clone();
            board.refresh_worktrees(Instant::now());
            assert!(board.worktrees.running.is_none(), "{covering:?}");
        }
    }

    #[test]
    fn git_past_its_deadline_is_stopped() {
        let dir = std::env::temp_dir();
        assert_eq!(
            git(&dir, &["--version"], Instant::now()),
            Err(TIMED_OUT.to_string())
        );
    }

    /// A look made up for `board`'s workers: every worker in a checkout of
    /// its own that changed `src/shared.rs` and a file of its own.
    fn made_up(board: &mut Board) {
        let mut scan = Scan {
            base: Some(Ok(("/r".to_string(), "abc".to_string()))),
            ..Scan::default()
        };
        for panel in board.workers() {
            let pane = panel.pane_id.0;
            let top = format!("/r-wt/w{pane}");
            scan.tops.insert(pane, (panel.cwd.clone(), Ok(top.clone())));
            let files = BTreeSet::from([
                "src/shared.rs".to_string(),
                format!("crates/w{pane}/src/lib.rs"),
            ]);
            scan.changes.insert(top, Ok(files));
        }
        board.worktrees.scan = Some(scan);
    }

    #[test]
    fn every_line_is_the_pane_width_with_checkouts_looked_at() {
        for workers in [0, 1, 6, 20] {
            let mut board = fixture::board(workers);
            made_up(&mut board);
            board.open_overview(View::Lens(Lens::Matrix));
            if let Some(&last) = board.picks().last() {
                board.select(last);
            }
            for lang in [Lang::Ja, Lang::En] {
                board.lang = lang;
                for (cols, rows) in [(80, 24), (120, 40), (200, 60), (24, 6)] {
                    let lines = board.render(cols, rows, Instant::now());
                    assert_eq!(lines.len(), rows);
                    for line in &lines {
                        assert_eq!(
                            plain(line).width(),
                            cols,
                            "{workers} workers {cols}x{rows}: {line:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_grid_too_wide_for_the_pane_becomes_a_list() {
        let mut board = fixture::board(20);
        made_up(&mut board);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Matrix));
        let last = *board.picks().last().unwrap();
        board.select(last);
        let all = text(&board, 80, 16);
        assert!(all.contains(&format!("▶ {} ", board.number(last))), "{all}");
        assert!(all.contains("M 2 files  ! 1"), "{all}");
        assert!(all.contains('↑'), "{all}");
        let wide = text(&board, 200, 60);
        assert_eq!(wide.matches("! OVERLAP: ").count(), 1, "{wide}");
        assert!(wide.contains("/ src/shared.rs"), "{wide}");
    }

    #[test]
    fn overlaps_past_the_room_end_in_a_count() {
        let mut board = fixture::board(2);
        made_up(&mut board);
        let scan = board.worktrees.scan.as_mut().unwrap();
        for files in scan.changes.values_mut() {
            let files = files.as_mut().unwrap();
            files.extend((0..5).map(|n| format!("lib/shared{n}.rs")));
        }
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Matrix));
        let all = text(&board, 120, 20);
        let warnings: Vec<&str> = all
            .lines()
            .filter(|line| line.contains("OVERLAP"))
            .collect();
        assert_eq!(warnings.len(), 4, "{all}");
        assert!(warnings[0].contains("/ lib/shared0.rs"), "{all}");
        assert_eq!(warnings[3].trim(), "! OVERLAP: +3 more", "{all}");
    }

    #[test]
    fn nothing_is_drawn_from_a_spawn_the_panel_does_not_have() {
        let mut board = fixture::board(3);
        made_up(&mut board);
        board.lang = Lang::En;
        board.open_overview(View::Lens(Lens::Matrix));
        let all = fixture::screen(&board, 120, 40);
        assert!(!all.contains("up "), "{all}");
    }

    /// Printed for a person to read with `--nocapture`.
    #[test]
    fn a_sample_board_reads_as_a_matrix() {
        let base = repo("sample", &["api", "ui", "docs"]);
        let api = base.join("repo-wt/api");
        let ui = base.join("repo-wt/ui");
        let docs = base.join("repo-wt/docs");
        write(&api.join("src/a.rs"), "api\n");
        run_git(&api, &["commit", "-q", "-am", "api"]);
        write(&api.join("src/server/routes.rs"), "api\n");
        write(&ui.join("src/a.rs"), "ui\n");
        write(&ui.join("web/app.tsx"), "ui\n");
        write(&docs.join("docs/x.md"), "docs\n");
        write(&docs.join("docs/guide/intro.md"), "docs\n");
        let mut board = looked_at(
            &base,
            vec![
                worker(2, &api, Some("orch/api")),
                worker(3, &ui, Some("orch/ui")),
                worker(4, &docs, Some("orch/docs")),
                worker(5, &docs, Some("orch/docs")),
                worker(6, &base.join("nowhere"), None),
            ],
        );
        board.select(3);
        let all = fixture::screen(&board, 120, 40);
        println!("{all}");
        assert!(
            all.contains("! OVERLAP: orch/api ↔ orch/ui / src/a.rs"),
            "{all}"
        );
        assert!(all.contains("3,4 orch/docs"), "{all}");
        assert!(all.contains("5 git: no such directory"), "{all}");
        std::fs::remove_dir_all(&base).ok();
    }
}
