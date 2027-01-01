//! [`Pty`] — owns the PTY master, spawns the child, and wires up the
//! reader/waiter threads.

use std::num::NonZeroUsize;
use std::sync::{Arc, Weak};

use crossbeam_channel::{Receiver, Sender};
use noa_core::GridSize;
use parking_lot::Mutex;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::data::FlowGate;
use crate::reader::{spawn_reader, spawn_waiter};
use crate::shell_integration;
use crate::writer::PtyWriter;
use crate::{PtyError, PtyEvent, Result};

const PTY_EVENT_QUEUE_CAPACITY: usize = 1024;

fn pty_event_channel() -> (Sender<PtyEvent>, Receiver<PtyEvent>) {
    crossbeam_channel::bounded(PTY_EVENT_QUEUE_CAPACITY)
}

/// Configuration for spawning a [`Pty`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyConfig {
    /// Initial terminal size in cells.
    pub size: GridSize,
    /// Shell program to run. `None` uses `$SHELL`, then the passwd entry's
    /// login shell, then the platform default (`/bin/zsh` on macOS,
    /// `/bin/sh` elsewhere).
    pub shell: Option<String>,
    /// Explicit command argv to run *instead of* the shell (the CLI `-e`
    /// flag). When set, `shell`, `login`, and `shell_integration` are all
    /// ignored: the argv is spawned verbatim as the pty child, exactly like
    /// Ghostty's `-e`. Must be non-empty when `Some`.
    pub command: Option<Vec<String>>,
    /// Working directory for the child. `None` inherits the current one.
    pub cwd: Option<String>,
    /// Value for the `TERM` environment variable.
    pub term: String,
    /// Run the shell as a login shell (passes the `-l` flag).
    pub login: bool,
    /// Automatically inject noa's OSC 133 / OSC 7 shell integration for
    /// supported shells (zsh/bash/fish).
    pub shell_integration: bool,
    /// Choose the shell integration for this shell name (`bash`, `zsh`,
    /// `fish`) instead of the spawned shell's own name — Ghostty's
    /// `shell-integration = bash|zsh|fish`, for a wrapper or a shell
    /// installed under another name. `None` detects it from the shell.
    pub integration_shell: Option<String>,
    /// Extra environment for the child, applied after Noa's own `TERM`/
    /// `COLORTERM`/`TERM_PROGRAM` so an explicit request wins (AppleScript
    /// `environment variables`, agent-automation REQ-003).
    pub env: Vec<(String, String)>,
    /// The Program Resume Protocol token, set as `OSC7577_TOKEN` beside
    /// Noa's terminal identity so the child's programs can sign reports.
    pub program_resume_token: Option<String>,
}

impl Default for PtyConfig {
    fn default() -> Self {
        Self {
            size: GridSize::new(80, 24),
            shell: None,
            command: None,
            cwd: None,
            term: "xterm-256color".to_string(),
            login: true,
            shell_integration: true,
            integration_shell: None,
            env: Vec::new(),
            program_resume_token: None,
        }
    }
}

type Master = Mutex<Box<dyn MasterPty + Send>>;

/// A spawned PTY + child shell.
///
/// Holds the master end alive, exposes an event stream of [`PtyEvent`]s, a
/// cloneable [`PtyWriter`], and a [`resize`](Pty::resize) method. Dropping the
/// `Pty` kills the child and tears down the master.
pub struct Pty {
    master: Arc<Master>,
    writer: PtyWriter,
    event_rx: Receiver<PtyEvent>,
    gate: std::sync::Arc<FlowGate>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    child_pid: Option<u32>,
    started_at: std::time::Instant,
    exited_at: std::sync::Arc<std::sync::OnceLock<std::time::Instant>>,
    command_line: String,
    /// The extra environment the child was spawned with (`PtyConfig::env`).
    env: Vec<(String, String)>,
}

impl Pty {
    /// Spawn a PTY and a child shell per `config`.
    ///
    /// The child is spawned **before** any resize (a portable-pty/macOS
    /// quirk), and the slave handle is dropped immediately afterwards so that
    /// EOF is delivered on the master when the child exits.
    pub fn spawn(config: PtyConfig) -> Result<Self> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: config.size.rows,
                cols: config.size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| PtyError::OpenPty(e.to_string()))?;

        let cmd = child_command(&config);

        let command_line = cmd
            .get_argv()
            .iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");

        // Spawn the child FIRST (macOS quirk), then we may resize.
        let started_at = std::time::Instant::now();
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| PtyError::Spawn(e.to_string()))?;

        // Drop the slave so EOF is delivered on the master at child exit.
        drop(pair.slave);
        let master = pair.master;

        // A killer handle so Drop can terminate the child even though the
        // child itself is owned by the waiter thread.
        let killer = child.clone_killer();
        let child_pid = child.process_id();

        let reader = master
            .try_clone_reader()
            .map_err(|e| PtyError::CloneReader(e.to_string()))?;
        let writer = master
            .take_writer()
            .map_err(|e| PtyError::TakeWriter(e.to_string()))?;

        // Independent dups of the master fd for the reader's and writer's
        // readiness polling (see `reader.rs` / `writer.rs`). Owned by those
        // threads so their lifetimes are decoupled from this `Pty`'s. With
        // both dups secured, the master's open file description is switched
        // to `O_NONBLOCK`: the reader then drains the kernel tty queue to
        // `EAGAIN` per wakeup (full chunk coalescing — the legacy
        // poll-before-every-read gate burned more syscall time in `poll`
        // than in `read` under flood) and the writer parks in
        // `poll(POLLOUT)` when the input queue fills. The flag is only ever
        // set when both ends can handle it; on any failure everything
        // degrades to the legacy blocking paths.
        #[cfg(unix)]
        let dup_master = |raw: std::os::fd::RawFd| {
            use std::os::fd::FromRawFd as _;
            // SAFETY: `raw` is a live fd owned by the master; `dup` returns a
            // fresh, exclusively-owned fd (or -1, handled below).
            let dup = unsafe { libc::dup(raw) };
            (dup >= 0).then(|| unsafe { std::os::fd::OwnedFd::from_raw_fd(dup) })
        };
        #[cfg(unix)]
        let (poll_fd, writer_poll_fd, nonblocking) = match master.as_raw_fd() {
            Some(raw) => {
                let reader_fd = dup_master(raw);
                let writer_fd = dup_master(raw);
                let nonblocking = reader_fd.is_some() && writer_fd.is_some() && {
                    // SAFETY: `raw` is a live fd; F_GETFL/F_SETFL are benign.
                    let flags = unsafe { libc::fcntl(raw, libc::F_GETFL) };
                    flags >= 0
                        && unsafe { libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0
                };
                (reader_fd, writer_fd, nonblocking)
            }
            None => (None, None, false),
        };
        #[cfg(not(unix))]
        let (poll_fd, writer_poll_fd, nonblocking) = (None, None, false);

        let (tx, event_rx) = pty_event_channel();
        let reader = spawn_reader(reader, poll_fd, nonblocking, tx.clone())
            .map_err(|e| PtyError::SpawnThread(e.to_string()))?;
        let gate = reader.gate();
        let exited_at = std::sync::Arc::default();
        spawn_waiter(child, tx, reader, std::sync::Arc::clone(&exited_at))
            .map_err(|e| PtyError::SpawnThread(e.to_string()))?;

        let writer = PtyWriter::spawn(writer, writer_poll_fd)
            .map_err(|e| PtyError::SpawnThread(e.to_string()))?;

        Ok(Self {
            master: Arc::new(Mutex::new(master)),
            writer,
            event_rx,
            gate,
            killer,
            child_pid,
            started_at,
            exited_at,
            command_line,
            env: config.env,
        })
    }

    /// How long the child ran: from spawn to when the waiter saw it exit,
    /// or to now while that is not known yet.
    pub fn runtime(&self) -> std::time::Duration {
        let end = self
            .exited_at
            .get()
            .copied()
            .unwrap_or_else(std::time::Instant::now);
        end.saturating_duration_since(self.started_at)
    }

    /// The value of `key` in the extra environment the child was spawned
    /// with (`PtyConfig::env`; the last assignment wins, as in the child).
    /// Inherited variables are not visible here.
    pub fn spawn_env(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// The child's argv joined by spaces, for messages about it.
    pub fn command_line(&self) -> &str {
        &self.command_line
    }

    /// Receiver for the PTY's output/lifecycle events.
    pub fn event_rx(&self) -> &Receiver<PtyEvent> {
        &self.event_rx
    }

    pub fn limit_read_ahead(&self, bytes: Option<NonZeroUsize>) {
        self.gate.limit_read_ahead(bytes);
    }

    /// A cloneable, sendable handle for writing input to the PTY.
    pub fn writer(&self) -> PtyWriter {
        self.writer.clone()
    }

    /// A `Send` probe for the pty's foreground process, usable off the io
    /// thread (FR — running-process display). It holds an independent `dup` of
    /// the master fd so a poller can read the tty's foreground process group
    /// without touching the `Pty` or the io read loop. `None` when the master
    /// exposes no fd or the `dup` fails.
    pub fn foreground_probe(&self) -> Option<ForegroundProcessProbe> {
        ForegroundProcessProbe::from_master(self.master.lock().as_ref())
    }

    /// The direct child's pid (the shell, or the `-e` command), when the
    /// platform reports one.
    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// The slave device path (`/dev/ttysNNN`), when the platform reports one.
    pub fn tty_name(&self) -> Option<String> {
        self.master
            .lock()
            .tty_name()
            .map(|path| path.to_string_lossy().into_owned())
    }

    /// Resize the PTY, informing the kernel and signalling the child.
    pub fn resize(&self, size: GridSize) -> Result<()> {
        self.resizer().resize(size)
    }

    /// A handle that resizes this PTY from another thread.
    pub fn resizer(&self) -> PtyResizer {
        PtyResizer(Arc::downgrade(&self.master))
    }
}

/// Resizes a [`Pty`] that another thread owns. The new size is in the kernel
/// when [`resize`](Self::resize) returns, so input written afterwards is read
/// at that size. It does not keep the PTY open.
#[derive(Clone)]
pub struct PtyResizer(Weak<Master>);

impl PtyResizer {
    pub fn resize(&self, size: GridSize) -> Result<()> {
        let master = self
            .0
            .upgrade()
            .ok_or_else(|| PtyError::Resize("the pty is closed".to_string()))?;
        master
            .lock()
            .resize(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| PtyError::Resize(e.to_string()))
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.writer.shutdown();
        // Best-effort: terminate the child so the waiter thread unblocks.
        let _ = self.killer.kill();
    }
}

/// A `Send` handle for polling a pty's foreground process, decoupled from the
/// [`Pty`] (which is not `Sync` and lives on the io thread). It owns a `dup` of
/// the master fd, so it can be handed to a background poller and outlives
/// nothing it shouldn't: closing it just drops that extra fd.
pub struct ForegroundProcessProbe {
    #[cfg(unix)]
    fd: std::os::fd::OwnedFd,
    /// Foreground-tree CPU-time diff state for [`Self::poll_metrics`]
    /// (panel-metrics-view FR-4): the previous tick's summed tree CPU time
    /// and when it was sampled, so CPU% is the delta over elapsed wall time
    /// (1 core = 100%, ASSUME-1). `None` until a first sample lands, which is
    /// exactly when `poll_metrics` reports `cpu_permille: None` (FR-8).
    /// `prev_pgid` pins the sample to the foreground group it measured: a
    /// job switch between ticks (different pgid) resets to first-sample
    /// semantics instead of diffing across two unrelated trees (which would
    /// read as a bogus spike or 0%).
    prev_pgid: Option<u32>,
    prev_cpu_ns: Option<u64>,
    prev_sampled_at: Option<std::time::Instant>,
}

impl ForegroundProcessProbe {
    #[cfg(unix)]
    fn from_master(master: &(dyn MasterPty + Send)) -> Option<Self> {
        use std::os::fd::FromRawFd;
        let raw = master.as_raw_fd()?;
        // Duplicate so the probe's fd is independent of the master's lifetime.
        // SAFETY: `raw` is a live fd owned by the master; `dup` returns a new
        // owned fd (or -1, handled below).
        let dup = unsafe { libc::dup(raw) };
        if dup < 0 {
            return None;
        }
        // SAFETY: `dup` is a fresh, exclusively-owned fd from `libc::dup`.
        let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(dup) };
        Some(Self {
            fd,
            prev_pgid: None,
            prev_cpu_ns: None,
            prev_sampled_at: None,
        })
    }

    #[cfg(not(unix))]
    fn from_master(_master: &(dyn MasterPty + Send)) -> Option<Self> {
        None
    }

    /// The name of the tty's foreground process — the leader of the current
    /// foreground process group (e.g. `zsh`, `cargo`, `claude`). Known generic
    /// runtime wrappers (`bun`, `node`, …) are canonicalized only when their
    /// argv identifies a supported coding agent. `None` when there is no
    /// foreground group (the session ended) or on a platform without the query
    /// (macOS and Linux are implemented; NFR-5 graceful degradation).
    pub fn poll(&self) -> Option<String> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use std::os::fd::AsRawFd;
            foreground_process_name(self.fd.as_raw_fd())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            None
        }
    }

    /// Poll the tty's foreground process-group *tree* metrics
    /// (panel-metrics-view FR-4/FR-7/FR-8): CPU% (1 core = 100%, `None`
    /// before this probe's first sample), summed physical-footprint memory,
    /// process count, and the tree's start time. `snap` is a whole-process
    /// snapshot the caller captures once per tick and shares across every
    /// pane's probe (NFR-2) — this call makes no syscalls of its own beyond
    /// `tcgetpgrp` and one `proc_pid_rusage` per tree member. `None` when
    /// there is no foreground group (session ended) or on a platform without
    /// a process table query (FR-8, AC-15). Linux reads `/proc`.
    pub fn poll_metrics(&mut self, snap: &crate::ProcSnapshot) -> Option<crate::PaneMetrics> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use std::os::fd::AsRawFd;
            let pgid = unsafe { libc::tcgetpgrp(self.fd.as_raw_fd()) };
            if pgid <= 0 {
                self.reset_cpu_diff();
                return None;
            }
            let pgid = pgid as u32;
            // A foreground job switch since the last tick: the stored CPU sum
            // belongs to a different tree, so drop back to first-sample
            // semantics (`cpu_permille: None`) rather than diffing across it.
            if self.prev_pgid != Some(pgid) {
                self.reset_cpu_diff();
            }
            let tree = crate::foreground_tree(pgid, &snap.procs);
            if tree.is_empty() {
                self.reset_cpu_diff();
                return None;
            }

            let mut cpu_ns_total: u64 = 0;
            let mut mem_bytes: u64 = 0;
            for &pid in &tree {
                // A pid that vanished between the snapshot and this rusage
                // call contributes 0 rather than aborting the tree sum (FR-8).
                if let Some((cpu_ns, footprint)) = crate::metrics::rusage_ns_and_footprint(pid) {
                    cpu_ns_total = cpu_ns_total.saturating_add(cpu_ns);
                    mem_bytes = mem_bytes.saturating_add(footprint);
                }
            }

            let now = std::time::Instant::now();
            let cpu_permille = match (self.prev_cpu_ns, self.prev_sampled_at) {
                (Some(prev_ns), Some(prev_at)) => {
                    let elapsed_ns = now.duration_since(prev_at).as_nanos();
                    (elapsed_ns > 0).then(|| {
                        let delta_ns = cpu_ns_total.saturating_sub(prev_ns) as u128;
                        ((delta_ns * 1000) / elapsed_ns) as u32
                    })
                }
                _ => None,
            };
            self.prev_pgid = Some(pgid);
            self.prev_cpu_ns = Some(cpu_ns_total);
            self.prev_sampled_at = Some(now);

            let started_at = crate::metrics::tree_started_at(pgid, &snap.procs, &tree);
            Some(crate::PaneMetrics {
                cpu_permille,
                mem_bytes,
                proc_count: tree.len() as u32,
                started_at,
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = snap;
            None
        }
    }

    /// Drop the CPU-diff state back to first-sample semantics (no foreground
    /// group, an empty tree, or a foreground job switch).
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(dead_code))]
    fn reset_cpu_diff(&mut self) {
        self.prev_pgid = None;
        self.prev_cpu_ns = None;
        self.prev_sampled_at = None;
    }
}

impl std::fmt::Debug for ForegroundProcessProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ForegroundProcessProbe")
            .finish_non_exhaustive()
    }
}

/// Last-resort shell when neither `$SHELL` nor the passwd entry names one.
#[cfg(target_os = "macos")]
const DEFAULT_SHELL: &str = "/bin/zsh";
#[cfg(not(target_os = "macos"))]
const DEFAULT_SHELL: &str = "/bin/sh";

/// The child's command line and environment for `config`: an explicit `-e`
/// argv verbatim, or the (login) shell with optional integration. Pure (no pty),
/// so its argv is testable without `openpty`.
fn child_command(config: &PtyConfig) -> CommandBuilder {
    // Build the child command: an explicit `-e` argv verbatim, or the
    // (login) shell with optional integration.
    let mut cmd = if let Some(argv) = config.command.as_deref().filter(|argv| !argv.is_empty()) {
        // Explicit command (`-e`): no login flag, no shell integration —
        // the argv is the child, exactly as given (Ghostty parity).
        let mut cmd = CommandBuilder::new(&argv[0]);
        for arg in &argv[1..] {
            cmd.arg(arg);
        }
        cmd
    } else {
        let shell = config
            .shell
            .clone()
            .or_else(|| std::env::var("SHELL").ok().filter(|s| !s.is_empty()))
            .or_else(passwd_login_shell)
            .unwrap_or_else(|| DEFAULT_SHELL.to_string());

        let mut cmd = CommandBuilder::new(&shell);

        // Resolve shell integration first: it can add flags/env and, for
        // bash, take over login-shell startup (so we skip our own `-l`).
        let integration = if config.shell_integration {
            shell_integration::resources_dir().and_then(|dir| {
                shell_integration::integration_for(
                    config.integration_shell.as_deref().unwrap_or(&shell),
                    dir,
                    config.login,
                    std::env::var("ZDOTDIR").ok().as_deref(),
                    std::env::var("XDG_DATA_DIRS").ok().as_deref(),
                )
            })
        } else {
            None
        };
        let suppress_login = integration.as_ref().is_some_and(|i| i.suppress_login_flag);

        if config.login && !suppress_login {
            // Login shell. NOTE: portable-pty's CommandBuilder does not let us
            // override argv[0], so the classic "-<shell>" argv[0] convention
            // isn't available — passing "-zsh" as an argument makes zsh treat
            // it as options ("bad option: -z") and exit. Use the `-l` flag,
            // which zsh/bash/sh all accept. Interactivity comes from stdin
            // being a tty (the pty slave), so no explicit `-i` is needed.
            cmd.arg("-l");
        }
        if let Some(integration) = &integration {
            for arg in &integration.args {
                cmd.arg(arg);
            }
            for (key, value) in &integration.env {
                cmd.env(key, value);
            }
        }
        cmd
    };

    cmd.env("TERM", &config.term);
    cmd.env("COLORTERM", "truecolor");
    // Replace any inherited terminal identity with Noa's so child
    // programs can identify the terminal without seeing the parent.
    cmd.env("TERM_PROGRAM", "Noa");
    cmd.env_remove("TERM_PROGRAM_VERSION");
    if let Some(token) = &config.program_resume_token {
        cmd.env("OSC7577_TOKEN", token);
    }
    for (key, value) in &config.env {
        cmd.env(key, value);
    }
    if let Some(cwd) = &config.cwd {
        cmd.cwd(cwd);
    }

    cmd
}

/// The current user's login shell from the passwd database (`pw_shell`) — a
/// desktop-launched session (a `.desktop` file, a GNOME launcher) does not
/// always export `$SHELL`.
#[cfg(unix)]
fn passwd_login_shell() -> Option<String> {
    // SAFETY: `getpwuid` returns NULL or a pointer to static storage that
    // stays valid until the next passwd call; the shell is copied out at once.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_shell.is_null() {
            return None;
        }
        let shell = std::ffi::CStr::from_ptr((*entry).pw_shell).to_str().ok()?;
        (!shell.is_empty()).then(|| shell.to_string())
    }
}

#[cfg(not(unix))]
fn passwd_login_shell() -> Option<String> {
    None
}

/// The foreground process name for `fd`'s tty (macOS): `tcgetpgrp` gives the
/// foreground process-group id, then `proc_name` maps that pid to its command
/// name. Any failure (no foreground group, dead pid) degrades to `None`.
#[cfg(target_os = "macos")]
fn foreground_process_name(fd: std::os::fd::RawFd) -> Option<String> {
    // SAFETY: `fd` is a valid tty fd; `tcgetpgrp` returns -1 on error.
    let pgid = unsafe { libc::tcgetpgrp(fd) };
    if pgid <= 0 {
        return None;
    }
    // `proc_name` copies the (NUL-terminated) accounting name; its buffer is up
    // to 2*MAXCOMLEN. SAFETY: valid pid + writable buffer + its length.
    let mut buf = [0u8; libc::MAXCOMLEN * 2 + 1];
    let len = unsafe {
        libc::proc_name(
            pgid,
            buf.as_mut_ptr() as *mut libc::c_void,
            (buf.len() - 1) as u32,
        )
    };
    if len <= 0 {
        return None;
    }
    let name = std::str::from_utf8(&buf[..len as usize]).ok()?.trim();
    if name.is_empty() {
        return None;
    }
    let args = if wrapper_can_host_agent(name) {
        foreground_process_args(pgid)
    } else {
        None
    };
    Some(canonical_process_name(name, args.as_deref()))
}

/// The foreground process name for `fd`'s tty (Linux): `tcgetpgrp` gives the
/// foreground process-group id, then `/proc/<pgid>/comm` names it.
#[cfg(target_os = "linux")]
fn foreground_process_name(fd: std::os::fd::RawFd) -> Option<String> {
    // SAFETY: `fd` is a valid tty fd; `tcgetpgrp` returns -1 on error.
    let pgid = unsafe { libc::tcgetpgrp(fd) };
    if pgid <= 0 {
        return None;
    }
    let comm = std::fs::read_to_string(format!("/proc/{pgid}/comm")).ok()?;
    let name = comm.trim();
    if name.is_empty() {
        return None;
    }
    let args = if wrapper_can_host_agent(name) {
        foreground_process_args(pgid)
    } else {
        None
    };
    Some(canonical_process_name(name, args.as_deref()))
}

/// `/proc/<pid>/cmdline`: the argv, NUL-separated (and NUL-terminated).
#[cfg(target_os = "linux")]
fn foreground_process_args(pid: libc::pid_t) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|arg| !arg.is_empty())
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    (!args.is_empty()).then_some(args)
}

#[cfg(target_os = "macos")]
fn foreground_process_args(pid: libc::pid_t) -> Option<Vec<String>> {
    parse_procargs2(&procargs2(pid)?)
}

/// What a process was started with. Another user's process, and on macOS a
/// platform binary's environment, cannot be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessStart {
    pub args: Vec<String>,
    /// `KEY=value` entries.
    pub env: Vec<String>,
}

impl ProcessStart {
    #[cfg(target_os = "macos")]
    pub fn of(pid: i32) -> Option<Self> {
        parse_process_start(&procargs2(pid)?)
    }

    #[cfg(target_os = "linux")]
    pub fn of(pid: i32) -> Option<Self> {
        let read = |file: &str| {
            let raw = std::fs::read(format!("/proc/{pid}/{file}")).ok()?;
            Some(
                raw.split(|&byte| byte == 0)
                    .filter(|entry| !entry.is_empty())
                    .map(|entry| String::from_utf8_lossy(entry).into_owned())
                    .collect(),
            )
        };
        Some(Self {
            args: read("cmdline")?,
            env: read("environ").unwrap_or_default(),
        })
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    pub fn of(_pid: i32) -> Option<Self> {
        None
    }

    pub fn var(&self, key: &str) -> Option<&str> {
        self.env
            .iter()
            .find_map(|entry| entry.strip_prefix(key)?.strip_prefix('='))
    }
}

#[cfg(target_os = "macos")]
fn parse_process_start(buf: &[u8]) -> Option<ProcessStart> {
    let (argc, rest) = buf.split_first_chunk::<{ std::mem::size_of::<libc::c_int>() }>()?;
    let argc = usize::try_from(libc::c_int::from_ne_bytes(*argc)).ok()?;
    let path_end = rest.iter().position(|&byte| byte == 0)?;
    let padding = rest[path_end..].iter().position(|&byte| byte != 0)?;
    let mut entries = rest[path_end + padding..]
        .split(|&byte| byte == 0)
        .map(|entry| String::from_utf8_lossy(entry).into_owned());
    Some(ProcessStart {
        args: entries.by_ref().take(argc).collect(),
        env: entries.take_while(|entry| !entry.is_empty()).collect(),
    })
}

#[cfg(target_os = "macos")]
fn procargs2(pid: libc::pid_t) -> Option<Vec<u8>> {
    let arg_max = unsafe { libc::sysconf(libc::_SC_ARG_MAX) };
    if arg_max <= 0 {
        return None;
    }
    let mut buf = vec![0u8; arg_max as usize];
    let mut size = buf.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as u32,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 || size == 0 {
        return None;
    }
    buf.truncate(size);
    Some(buf)
}

fn canonical_process_name(name: &str, args: Option<&[String]>) -> String {
    if wrapper_can_host_agent(name)
        && let Some(agent) = args.and_then(wrapper_agent_from_argv)
    {
        return agent.to_string();
    }
    name.to_string()
}

fn wrapper_can_host_agent(name: &str) -> bool {
    matches!(
        executable_basename(name).as_str(),
        "bun" | "bunx" | "node" | "npx"
    )
}

/// A coding agent that ships as an npm package and therefore shows up to the
/// tty as its runtime wrapper (`node`, `bun`, …) rather than under its own
/// name. `name` is the canonical process name handed to the app layer (it must
/// stay in step with `classify_agent` in `noa-app`), `package` the scoped npm
/// name, `stem` the executable basename's leading token, and `vendor_stem` an
/// optional vendor-prefixed basename form (`openai-codex`).
struct WrappedAgent {
    name: &'static str,
    package: &'static str,
    stem: &'static str,
    vendor_stem: Option<(&'static str, &'static str)>,
}

const WRAPPED_AGENTS: &[WrappedAgent] = &[
    WrappedAgent {
        name: "codex",
        package: "@openai/codex",
        stem: "codex",
        vendor_stem: Some(("openai", "codex")),
    },
    WrappedAgent {
        name: "claude",
        package: "@anthropic-ai/claude-code",
        stem: "claude",
        vendor_stem: None,
    },
];

/// Resolve which agent a runtime wrapper is hosting from its argv.
///
/// Two passes, because the evidence differs in strength: an explicit npm
/// package reference (`npx @openai/codex`, `…/node_modules/@anthropic-ai/
/// claude-code/cli.js`) is unambiguous and wins outright, even when a later
/// argument happens to look like another agent's executable (`--add-dir
/// ~/codex`). Only when no argument names a package do we fall back to the
/// executable-basename heuristic, which is what the common install path needs:
/// `npm i -g` puts a `bin/claude` symlink in front of a `#!/usr/bin/env node`
/// script, and execve hands the interpreter the *unresolved* symlink path, so
/// argv is `["node", "/opt/homebrew/bin/claude"]` with no package name in it.
/// The heuristic only looks at the leading positional arguments — everything
/// before the first `-` flag — so a flag value such as `--plugin claude-code`
/// cannot brand an unrelated script.
fn wrapper_agent_from_argv(args: &[String]) -> Option<&'static str> {
    let lowered: Vec<String> = args
        .iter()
        .map(|arg| arg.trim().to_ascii_lowercase())
        .collect();
    lowered
        .iter()
        .find_map(|arg| {
            WRAPPED_AGENTS
                .iter()
                .find(|agent| arg_mentions_package(arg, agent.package))
        })
        .or_else(|| {
            lowered
                .iter()
                .take_while(|arg| !arg.starts_with('-'))
                .find_map(|arg| {
                    WRAPPED_AGENTS
                        .iter()
                        .find(|agent| looks_like_agent_executable(arg, agent))
                })
        })
        .map(|agent| agent.name)
}

/// Whether one lower-cased argv element refers to the npm package `pkg`: the
/// bare name, a versioned spec, or a path into its installed tree.
fn arg_mentions_package(lower: &str, pkg: &str) -> bool {
    lower == pkg
        || lower
            .strip_prefix(pkg)
            .is_some_and(|rest| rest.starts_with('@') || rest.starts_with('/'))
        || lower.contains(&format!("/{pkg}/"))
        || lower.ends_with(&format!("/{pkg}"))
}

/// Whether one lower-cased argv element's basename is `agent`'s executable:
/// its leading alphanumeric token equals the stem (so `codex-aarch64-apple-
/// darwin` and `claude` both qualify, `codexify` does not), or it carries the
/// vendor-prefixed form (`openai-codex`).
fn looks_like_agent_executable(value: &str, agent: &WrappedAgent) -> bool {
    let base = executable_basename(value);
    let mut tokens = base
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty());
    let first = tokens.next().unwrap_or(&base);
    if let Some((vendor, stem)) = agent.vendor_stem
        && first == vendor
        && tokens.next() == Some(stem)
    {
        return true;
    }
    first == agent.stem
}

fn executable_basename(value: &str) -> String {
    value
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(value)
        .trim()
        .to_ascii_lowercase()
}

#[cfg(target_os = "macos")]
fn parse_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    let argc_len = std::mem::size_of::<libc::c_int>();
    if buf.len() <= argc_len {
        return None;
    }
    let argc = libc::c_int::from_ne_bytes(buf[..argc_len].try_into().ok()?) as usize;
    if argc == 0 {
        return None;
    }

    let mut index = argc_len;
    while index < buf.len() && buf[index] != 0 {
        index += 1;
    }
    while index < buf.len() && buf[index] == 0 {
        index += 1;
    }

    let mut args = Vec::new();
    while index < buf.len() && args.len() < argc {
        let start = index;
        while index < buf.len() && buf[index] != 0 {
            index += 1;
        }
        if start < index {
            let arg = std::str::from_utf8(&buf[start..index]).ok()?.to_string();
            args.push(arg);
        }
        while index < buf.len() && buf[index] == 0 {
            index += 1;
        }
    }

    (!args.is_empty()).then_some(args)
}

impl std::fmt::Debug for Pty {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pty").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {

    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_start_separates_arguments_from_the_environment() {
        let mut buf = 3_i32.to_ne_bytes().to_vec();
        buf.extend(b"/bin/codex\0\0\0\0codex\0\0--flag\0NOA_SURFACE_ID=0x1\0HOME=/h\0\0junk=1\0");
        let start = parse_process_start(&buf).unwrap();
        assert_eq!(start.args, ["codex", "", "--flag"]);
        assert_eq!(start.env, ["NOA_SURFACE_ID=0x1", "HOME=/h"]);
        assert_eq!(start.var("NOA_SURFACE_ID"), Some("0x1"));
        assert_eq!(start.var("NOA_SURFACE"), None);
    }

    #[test]
    fn a_running_child_shows_what_it_was_started_with() {
        let exe = std::env::current_exe().unwrap();
        let mut child = std::process::Command::new(exe)
            .args(["--exact", "pty::tests::sleeps_when_asked", "--nocapture"])
            .env("NOA_TEST_SLEEP", "0x7")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // Linux fills in /proc/<pid>/environ only after spawn has returned.
        let mut printed = [0];
        let mut stdout = child.stdout.take().unwrap();
        std::io::Read::read_exact(&mut stdout, &mut printed).unwrap();
        let start = ProcessStart::of(child.id() as i32);
        child.kill().unwrap();
        child.wait().unwrap();
        let start = start.unwrap();
        assert_eq!(start.var("NOA_TEST_SLEEP"), Some("0x7"));
        assert!(start.args.contains(&"--exact".to_string()), "{start:?}");
    }

    #[test]
    fn sleeps_when_asked() {
        if std::env::var_os("NOA_TEST_SLEEP").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    fn login_shell_config(shell: &str) -> PtyConfig {
        PtyConfig {
            program_resume_token: None,
            size: GridSize::new(80, 24),
            shell: Some(shell.to_string()),
            command: None,
            cwd: None,
            term: "xterm-256color".to_string(),
            login: true,
            shell_integration: false,
            integration_shell: None,
            env: Vec::new(),
        }
    }

    // portable-pty cannot replace argv[0], so the `-zsh` login convention would
    // reach the shell as an option ("bad option") and exit at launch. A login
    // shell is the shell plus `-l`, and no argument is a `-<shell>` name.
    #[test]
    fn login_shell_uses_the_l_flag_not_a_dash_argv0() {
        for shell in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
            let cmd = child_command(&login_shell_config(shell));
            let argv: Vec<String> = cmd
                .get_argv()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(argv, [shell, "-l"], "argv for {shell}");
            let name = shell.rsplit('/').next().unwrap();
            assert!(!argv.iter().any(|a| *a == format!("-{name}")), "{argv:?}");
        }
    }
    use super::*;
    use std::time::Duration;

    #[test]
    fn event_channel_is_bounded_for_reader_backpressure() {
        let (tx, rx) = pty_event_channel();
        for code in 0..PTY_EVENT_QUEUE_CAPACITY {
            tx.try_send(PtyEvent::Exit(code as i32))
                .expect("queue has capacity");
        }

        match tx.try_send(PtyEvent::Exit(-1)) {
            Err(crossbeam_channel::TrySendError::Full(PtyEvent::Exit(code))) => {
                assert_eq!(code, -1);
            }
            other => panic!("expected a full event queue, got {other:?}"),
        }
        assert_eq!(rx.len(), PTY_EVENT_QUEUE_CAPACITY);
    }

    #[test]
    fn echo_hello_then_exit() {
        // Run a shell that echoes "hello" and exits, so we exercise the same
        // spawn path the real terminal uses.
        let cfg = PtyConfig {
            program_resume_token: None,
            size: GridSize::new(80, 24),
            shell: Some("/bin/sh".to_string()),
            command: None,
            cwd: None,
            term: "xterm-256color".to_string(),
            login: false,
            shell_integration: false,
            integration_shell: None,
            env: Vec::new(),
        };
        let pty = Pty::spawn(cfg).expect("spawn pty");

        // Feed a command into the shell's stdin.
        let w = pty.writer();
        w.write(b"echo hello\nexit\n").expect("write");
        w.flush().expect("flush");

        let mut collected = Vec::new();
        let mut saw_exit = false;
        let deadline = Duration::from_secs(5);

        loop {
            match pty.event_rx().recv_timeout(deadline) {
                Ok(PtyEvent::Data(chunk)) => collected.extend_from_slice(&chunk),
                Ok(PtyEvent::Exit(_)) => {
                    saw_exit = true;
                    break;
                }
                Ok(PtyEvent::Error(e)) => panic!("pty error: {e}"),
                Err(_) => break, // timeout guard so we never hang
            }
        }

        let text = String::from_utf8_lossy(&collected);
        assert!(
            text.contains("hello"),
            "expected 'hello' in output: {text:?}"
        );
        assert!(saw_exit, "expected an Exit event");
    }

    // The command line and start time describe the spawned child, and its
    // exit code arrives with the exit (the child-exited notice reads both).
    #[test]
    fn exit_reports_the_code_and_the_command_line_is_kept() {
        let pty = Pty::spawn(PtyConfig {
            command: Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "exit 3".to_string(),
            ]),
            ..PtyConfig::default()
        })
        .expect("spawn pty");
        assert_eq!(pty.command_line(), "/bin/sh -c exit 3");

        let mut code = None;
        while let Ok(event) = pty.event_rx().recv_timeout(Duration::from_secs(5)) {
            if let PtyEvent::Exit(exit) = event {
                code = Some(exit);
                break;
            }
        }
        assert_eq!(code, Some(3));
        // Fixed at the exit, not still growing.
        let runtime = pty.runtime();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(pty.runtime(), runtime);
    }

    // `-e` path: an explicit command argv is spawned verbatim as the pty
    // child (no shell wrapping, args passed through) and its exit is
    // delivered like any child's.
    #[test]
    fn explicit_command_argv_runs_instead_of_the_shell() {
        let cfg = PtyConfig {
            program_resume_token: None,
            size: GridSize::new(80, 24),
            // A shell that would loop forever proves `command` wins over it.
            shell: Some("/bin/zsh".to_string()),
            command: Some(vec![
                "/bin/echo".to_string(),
                "argv-passthrough".to_string(),
            ]),
            cwd: None,
            term: "xterm-256color".to_string(),
            login: true,
            shell_integration: true,
            integration_shell: None,
            env: Vec::new(),
        };
        let pty = Pty::spawn(cfg).expect("spawn pty");

        let mut collected = Vec::new();
        let mut saw_exit = false;
        let deadline = Duration::from_secs(5);
        loop {
            match pty.event_rx().recv_timeout(deadline) {
                Ok(PtyEvent::Data(chunk)) => collected.extend_from_slice(&chunk),
                Ok(PtyEvent::Exit(_)) => {
                    saw_exit = true;
                    break;
                }
                Ok(PtyEvent::Error(e)) => panic!("pty error: {e}"),
                Err(_) => break, // timeout guard so we never hang
            }
        }

        let text = String::from_utf8_lossy(&collected);
        assert!(
            text.contains("argv-passthrough"),
            "expected the command's own output: {text:?}"
        );
        assert!(saw_exit, "expected an Exit event when the command finishes");
    }

    #[test]
    fn terminal_environment_is_exported_to_the_child() {
        // noa-vt fully supports 24-bit truecolor SGR, so the child should see
        // COLORTERM=truecolor alongside TERM (needed by tools that gate
        // truecolor support on COLORTERM rather than the terminfo entry).
        let cfg = PtyConfig {
            program_resume_token: None,
            size: GridSize::new(80, 24),
            shell: Some("/bin/sh".to_string()),
            command: None,
            cwd: None,
            term: "xterm-256color".to_string(),
            login: false,
            shell_integration: false,
            integration_shell: None,
            env: Vec::new(),
        };
        let pty = Pty::spawn(cfg).expect("spawn pty");

        let w = pty.writer();
        w.write(b"echo \"$TERM $COLORTERM $TERM_PROGRAM\"\nexit\n")
            .expect("write");
        w.flush().expect("flush");

        let mut collected = Vec::new();
        let deadline = Duration::from_secs(5);
        loop {
            match pty.event_rx().recv_timeout(deadline) {
                Ok(PtyEvent::Data(chunk)) => collected.extend_from_slice(&chunk),
                Ok(PtyEvent::Exit(_)) => break,
                Ok(PtyEvent::Error(e)) => panic!("pty error: {e}"),
                Err(_) => break, // timeout guard so we never hang
            }
        }

        let text = String::from_utf8_lossy(&collected);
        assert!(
            text.contains("xterm-256color truecolor Noa"),
            "expected Noa's terminal environment in child: {text:?}"
        );
    }

    #[test]
    fn configured_env_reaches_the_child_and_identity_is_reported() {
        // AppleScript `environment variables` (agent-automation REQ-003) and
        // the `pid`/`tty` properties (REQ-001).
        let pty = Pty::spawn(PtyConfig {
            program_resume_token: None,
            size: GridSize::new(80, 24),
            shell: None,
            command: Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "printf 'ENV-%s-%s\\n' \"$FOO\" \"$TERM_PROGRAM\"".to_string(),
            ]),
            cwd: None,
            term: "xterm-256color".to_string(),
            login: false,
            shell_integration: false,
            integration_shell: None,
            env: vec![
                ("FOO".to_string(), "bar".to_string()),
                // An explicit request wins over Noa's own identity.
                ("TERM_PROGRAM".to_string(), "custom".to_string()),
            ],
        })
        .expect("spawn");
        assert!(pty.child_pid().is_some_and(|pid| pid > 0));
        assert!(
            // macOS names pty slaves /dev/ttysNNN, Linux /dev/pts/N.
            pty.tty_name()
                .is_some_and(|tty| tty.starts_with("/dev/tty") || tty.starts_with("/dev/pts/")),
            "tty = {:?}",
            pty.tty_name()
        );

        let mut collected = Vec::new();
        loop {
            match pty.event_rx().recv_timeout(Duration::from_secs(5)) {
                Ok(PtyEvent::Data(chunk)) => collected.extend_from_slice(&chunk),
                Ok(PtyEvent::Exit(_)) | Err(_) => break,
                Ok(PtyEvent::Error(e)) => panic!("pty error: {e}"),
            }
        }
        let text = String::from_utf8_lossy(&collected);
        assert!(text.contains("ENV-bar-custom"), "child output: {text:?}");
    }

    #[test]
    fn the_program_resume_token_reaches_the_child() {
        let pty = Pty::spawn(PtyConfig {
            command: Some(vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "printf 'TOKEN-%s\\n' \"$OSC7577_TOKEN\"".to_string(),
            ]),
            program_resume_token: Some("abcdefghijklmnopqrstuv".to_string()),
            ..PtyConfig::default()
        })
        .expect("spawn");
        let mut collected = Vec::new();
        loop {
            match pty.event_rx().recv_timeout(Duration::from_secs(5)) {
                Ok(PtyEvent::Data(chunk)) => collected.extend_from_slice(&chunk),
                Ok(PtyEvent::Exit(_)) | Err(_) => break,
                Ok(PtyEvent::Error(e)) => panic!("pty error: {e}"),
            }
        }
        let text = String::from_utf8_lossy(&collected);
        assert!(
            text.contains("TOKEN-abcdefghijklmnopqrstuv"),
            "child output: {text:?}"
        );
    }

    #[test]
    fn foreground_probe_reports_the_shell_process() {
        // The probe reads the tty's foreground process group leader, which for a
        // freshly spawned interactive shell is the shell itself. macOS-only; on
        // other platforms `poll` degrades to `None` (NFR-5).
        let pty = Pty::spawn(PtyConfig {
            program_resume_token: None,
            size: GridSize::new(80, 24),
            shell: Some("/bin/sh".to_string()),
            command: None,
            cwd: None,
            term: "xterm-256color".to_string(),
            login: false,
            shell_integration: false,
            integration_shell: None,
            env: Vec::new(),
        })
        .expect("spawn");
        let probe = pty.foreground_probe().expect("a unix master exposes an fd");

        if !cfg!(target_os = "macos") {
            return; // poll() is a documented `None` off macOS.
        }

        // Wait for the child to become the tty's foreground group leader (it
        // sets its controlling terminal in a pre-exec step, so immediately after
        // spawn the foreground group can still be this test's).
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut last = None;
        while std::time::Instant::now() < deadline {
            let name = probe.poll();
            if name.as_deref().is_some_and(|n| n.contains("sh")) {
                return; // saw the shell as the foreground process
            }
            last = name;
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("never saw the shell as the foreground process; last = {last:?}");
    }

    #[test]
    fn canonical_process_name_detects_codex_through_runtime_wrappers() {
        assert_eq!(
            canonical_process_name(
                "bun",
                Some(&[
                    "bun".to_string(),
                    "x".to_string(),
                    "@openai/codex".to_string()
                ])
            ),
            "codex"
        );
        assert_eq!(
            canonical_process_name(
                "node",
                Some(&[
                    "node".to_string(),
                    "/opt/homebrew/lib/node_modules/@openai/codex/bin/codex.js".to_string()
                ])
            ),
            "codex"
        );
        assert_eq!(
            canonical_process_name(
                "bun",
                Some(&["bun".to_string(), "/tmp/openai-codex".to_string()])
            ),
            "codex"
        );

        assert_eq!(
            canonical_process_name(
                "bun",
                Some(&["bun".to_string(), "run".to_string(), "build".to_string()])
            ),
            "bun"
        );
        assert_eq!(
            canonical_process_name(
                "bun",
                Some(&["bun".to_string(), "my-openai-codex".to_string()])
            ),
            "bun"
        );
        assert_eq!(
            canonical_process_name("node", Some(&["node".to_string(), "codexify".to_string()])),
            "node"
        );
    }

    #[test]
    fn canonical_process_name_detects_claude_code_through_runtime_wrappers() {
        let node = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            canonical_process_name("node", Some(&owned))
        };
        let bun = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            canonical_process_name("bun", Some(&owned))
        };

        // The common install path: `npm i -g` leaves a `bin/claude` symlink in
        // front of a `#!/usr/bin/env node` script, and execve passes the
        // unresolved symlink path — no package name appears in argv.
        assert_eq!(node(&["node", "/opt/homebrew/bin/claude"]), "claude");
        assert_eq!(
            node(&["node", "/Users/me/.bun/bin/claude", "--resume"]),
            "claude"
        );
        // npx / bunx by package or by bin name.
        assert_eq!(
            node(&[
                "node",
                "/opt/homebrew/lib/node_modules/npm/bin/npx-cli.js",
                "claude"
            ]),
            "claude"
        );
        assert_eq!(
            node(&[
                "node",
                "/opt/homebrew/lib/node_modules/npm/bin/npx-cli.js",
                "@anthropic-ai/claude-code@latest"
            ]),
            "claude"
        );
        assert_eq!(bun(&["bun", "x", "@anthropic-ai/claude-code"]), "claude");
        // Direct script launch.
        assert_eq!(
            node(&[
                "node",
                "/opt/homebrew/lib/node_modules/@anthropic-ai/claude-code/cli.js"
            ]),
            "claude"
        );

        // Near misses stay unbranded.
        assert_eq!(
            node(&[
                "node",
                "/x/node_modules/@anthropic-ai/claude-code-sdk/index.js"
            ]),
            "node"
        );
        assert_eq!(bun(&["bun", "run", "claudette"]), "bun");
        assert_eq!(
            node(&["node", "build.js", "--plugin", "claude-code"]),
            "node"
        );
        // A non-wrapper name ignores argv entirely.
        assert_eq!(
            canonical_process_name("zsh", Some(&["zsh".to_string(), "claude".to_string()])),
            "zsh"
        );
    }

    #[test]
    fn canonical_process_name_prefers_explicit_package_over_basename_heuristic() {
        let node = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            canonical_process_name("node", Some(&owned))
        };
        // A Claude Code launch whose arguments merely mention a codex-looking
        // path must not be branded Codex.
        assert_eq!(
            node(&[
                "node",
                "/opt/homebrew/lib/node_modules/@anthropic-ai/claude-code/cli.js",
                "--add-dir",
                "/Users/me/codex-migration"
            ]),
            "claude"
        );
        // …and symmetrically for Codex.
        assert_eq!(
            node(&[
                "node",
                "/opt/homebrew/lib/node_modules/@openai/codex/bin/codex.js",
                "--cd",
                "/Users/me/claude"
            ]),
            "codex"
        );
        // Without any package reference the earliest executable-looking
        // argument decides.
        assert_eq!(
            node(&["node", "/opt/homebrew/bin/claude", "--resume", "codex-fix"]),
            "claude"
        );
    }

    #[test]
    fn default_login_shell_stays_interactive() {
        // Regression: the default config spawns a login shell; a broken login
        // argument once made zsh exit 1 immediately ("bad option: -z"), so the
        // app quit on launch. An interactive shell must wait for input, not
        // exit on its own.
        let pty = Pty::spawn(PtyConfig::default()).expect("spawn");
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_millis(1500) {
            match pty.event_rx().recv_timeout(Duration::from_millis(300)) {
                Ok(PtyEvent::Exit(c)) => panic!("login shell exited early with code {c}"),
                Ok(PtyEvent::Error(e)) => panic!("pty error: {e}"),
                _ => {} // Data (a prompt) or a timeout — both mean it's alive
            }
        }
    }

    #[test]
    fn zsh_shell_integration_emits_osc133_and_osc7() {
        // End-to-end: spawn real zsh with integration and confirm the injected
        // hooks emit OSC 133 prompt marks and an OSC 7 cwd report. Skips where
        // zsh isn't installed so the suite stays portable.
        if !std::path::Path::new("/bin/zsh").exists() {
            return;
        }
        let pty = Pty::spawn(PtyConfig {
            shell: Some("/bin/zsh".to_string()),
            login: true,
            shell_integration: true,
            integration_shell: None,
            ..Default::default()
        })
        .expect("spawn");

        let w = pty.writer();
        w.write(b"print noa-marker\n").expect("write");
        w.flush().expect("flush");

        let mut collected = Vec::new();
        let start = std::time::Instant::now();
        // zsh's interactive init (async plugins/prompt) can pause between
        // chunks, so keep polling until the overall deadline rather than
        // stopping on the first idle gap.
        while start.elapsed() < Duration::from_secs(8) {
            match pty.event_rx().recv_timeout(Duration::from_millis(300)) {
                Ok(PtyEvent::Data(chunk)) => {
                    collected.extend_from_slice(&chunk);
                    if collected.windows(7).any(|w| w == b"\x1b]133;A")
                        && collected
                            .windows(22)
                            .any(|w| w == b"\x1b]7;kitty-shell-cwd://".as_ref())
                    {
                        break;
                    }
                }
                Ok(PtyEvent::Exit(_)) | Ok(PtyEvent::Error(_)) => break,
                Err(_) => {} // idle gap during shell init — keep waiting
            }
        }
        w.write(b"exit\n").ok();

        assert!(
            collected.windows(7).any(|w| w == b"\x1b]133;A"),
            "expected an OSC 133;A prompt mark in zsh output"
        );
        assert!(
            collected
                .windows(22)
                .any(|w| w == b"\x1b]7;kitty-shell-cwd://"),
            "expected an OSC 7 cwd report in zsh output"
        );
    }

    #[test]
    fn bash_shell_integration_emits_osc133_and_osc7() {
        // End-to-end: spawn real bash with integration and confirm the hooks
        // emit OSC 133 + OSC 7. Skips where bash isn't installed.
        let bash = ["/bin/bash", "/opt/homebrew/bin/bash", "/usr/local/bin/bash"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists());
        let Some(bash) = bash else {
            return;
        };
        let pty = Pty::spawn(PtyConfig {
            shell: Some(bash.to_string()),
            login: true,
            shell_integration: true,
            integration_shell: None,
            ..Default::default()
        })
        .expect("spawn");

        let w = pty.writer();
        w.write(b"echo noa-marker\n").expect("write");
        w.flush().expect("flush");

        let mut collected = Vec::new();
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(8) {
            match pty.event_rx().recv_timeout(Duration::from_millis(300)) {
                Ok(PtyEvent::Data(chunk)) => {
                    collected.extend_from_slice(&chunk);
                    if collected.windows(7).any(|w| w == b"\x1b]133;A")
                        && collected
                            .windows(22)
                            .any(|w| w == b"\x1b]7;kitty-shell-cwd://".as_ref())
                    {
                        break;
                    }
                }
                Ok(PtyEvent::Exit(_)) | Ok(PtyEvent::Error(_)) => break,
                Err(_) => {}
            }
        }
        w.write(b"exit\n").ok();

        assert!(
            collected.windows(7).any(|w| w == b"\x1b]133;A"),
            "expected an OSC 133;A prompt mark in bash output"
        );
        assert!(
            collected
                .windows(22)
                .any(|w| w == b"\x1b]7;kitty-shell-cwd://"),
            "expected an OSC 7 cwd report in bash output"
        );
    }

    #[test]
    fn forced_integration_applies_to_a_shell_under_another_name() {
        // `shell-integration = bash`: a bash reached through a name the
        // detection does not know (a wrapper, a renamed install) still gets
        // the bash integration, and so emits OSC 133 prompt marks.
        let bash = ["/bin/bash", "/opt/homebrew/bin/bash", "/usr/local/bin/bash"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists());
        let Some(bash) = bash else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("noa-forced-si-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let renamed = dir.join("my-shell");
        let _ = std::fs::remove_file(&renamed);
        std::os::unix::fs::symlink(bash, &renamed).expect("symlink");
        let renamed = renamed.to_string_lossy().into_owned();

        let detected = Pty::spawn(PtyConfig {
            shell: Some(renamed.clone()),
            login: false,
            ..Default::default()
        })
        .expect("spawn");
        assert!(!detected.command_line().contains("--rcfile"));
        drop(detected);

        let pty = Pty::spawn(PtyConfig {
            shell: Some(renamed),
            login: false,
            integration_shell: Some("bash".to_string()),
            ..Default::default()
        })
        .expect("spawn");
        assert!(
            pty.command_line().contains("--rcfile"),
            "{}",
            pty.command_line()
        );

        let mut collected = Vec::new();
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(8) {
            match pty.event_rx().recv_timeout(Duration::from_millis(300)) {
                Ok(PtyEvent::Data(chunk)) => {
                    collected.extend_from_slice(&chunk);
                    if collected.windows(7).any(|w| w == b"\x1b]133;A") {
                        break;
                    }
                }
                Ok(PtyEvent::Exit(_)) | Ok(PtyEvent::Error(_)) => break,
                Err(_) => {}
            }
        }
        pty.writer().write(b"exit\n").ok();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            collected.windows(7).any(|w| w == b"\x1b]133;A"),
            "expected an OSC 133;A prompt mark from the renamed bash"
        );
    }

    #[test]
    fn write_never_blocks_on_a_raw_mode_child_that_stops_reading() {
        // Regression: pty writes used to run as a blocking `write_all` on the
        // caller's thread (the io read loop). macOS caps the raw-mode tty
        // input queue at ~1KB, so >1KB of input (a paste) against a child not
        // reading stdin blocked the write — freezing the pane's reads and
        // redraws, and deadlocking permanently once the child also blocked
        // writing output. Writes must queue to the writer thread and return
        // immediately instead.
        let pty = Pty::spawn(PtyConfig {
            shell: Some("/bin/sh".to_string()),
            login: false,
            shell_integration: false,
            integration_shell: None,
            ..Default::default()
        })
        .expect("spawn");
        let w = pty.writer();

        // Put the slave tty in raw mode and stop reading stdin, like a busy
        // full-screen app (vim/fzf/an AI CLI) mid-computation.
        w.write(b"stty raw -echo; sleep 5\n")
            .expect("write command");
        std::thread::sleep(Duration::from_millis(500));

        let start = std::time::Instant::now();
        w.write(&vec![b'x'; 4096]).expect("write 4KB");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "a 4KB write against a non-reading raw-mode child must not block the caller"
        );
    }

    #[test]
    fn resize_ok() {
        let pty = Pty::spawn(PtyConfig {
            shell: Some("/bin/sh".to_string()),
            login: false,
            ..Default::default()
        })
        .expect("spawn");
        pty.resize(GridSize::new(120, 40)).expect("resize");
    }

    #[test]
    fn a_resizer_does_not_outlive_its_pty() {
        let pty = Pty::spawn(PtyConfig {
            command: Some(vec!["/bin/cat".to_string()]),
            ..Default::default()
        })
        .expect("spawn");
        let resizer = pty.resizer();
        resizer.resize(GridSize::new(120, 40)).expect("resize");
        let size = pty.master.lock().get_size().expect("size");
        assert_eq!((size.cols, size.rows), (120, 40));

        drop(pty);
        assert!(resizer.resize(GridSize::new(80, 24)).is_err());
    }
}
