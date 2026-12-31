//! Session persistence: the window/tab/split topology and per-pane cwd that
//! `window-save-state` saves on exit and restores on launch (Ghostty parity —
//! topology + cwd only, never terminal contents).
//!
//! The schema is a small, versioned JSON document. `noa-config` has no serde
//! (its config parser is hand-written too), so this module carries a minimal
//! self-contained JSON value model, serializer, and parser rather than pulling
//! in a dependency. A missing, malformed, or version-mismatched file parses to
//! `None` so a bad file can never block startup — the app just starts fresh.

use std::fs;
use std::path::Path;

use crate::remote_attach::{RemoteEndpoint, RemotePlace};

/// Current schema version. Version 2 adds per-leaf remote metadata; version 3
/// adds the per-leaf persisted-scrollback key; version 4 adds floating panes
/// (`floats` on a leaf, a tab and a window). The reader intentionally
/// accepts older versions as well, but the writer always emits the current
/// one so an older binary rejects a session it would misinterpret instead of
/// silently respawning its leaves with the wrong shape.
pub const SESSION_VERSION: u32 = 4;
const MIN_SESSION_VERSION: u32 = 1;

/// The whole persisted session: every logical window, plus which one had OS
/// focus at save time.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionState {
    pub windows: Vec<WindowSession>,
    /// Index into `windows` of the focused window, if any.
    pub focused_window: Option<usize>,
}

/// One logical window (an AppKit tab group): its on-screen frame and the tabs
/// it contains.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSession {
    /// Logical (scale-independent) window frame. `None` when the position was
    /// unavailable at save time; the size is still applied, the position left
    /// to the window manager.
    pub frame: Option<WindowFrame>,
    /// Index into `tabs` of the active tab.
    pub focused_tab: usize,
    /// The window-anchored floating panes (floating-panes REQ-017).
    pub floats: Vec<FloatRecord>,
    pub tabs: Vec<TabSession>,
}

/// A floating pane's saved geometry. Where it sits in the document — under a
/// leaf, a tab or a window — is its anchor.
pub type FloatRecord = crate::floating::FloatRecord;

/// A logical-pixel window frame (position optional, size always present).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowFrame {
    pub position: Option<(f64, f64)>,
    pub width: f64,
    pub height: f64,
}

/// One native tab: its split topology and which leaf pane was focused.
#[derive(Debug, Clone, PartialEq)]
pub struct TabSession {
    /// Index (in leaf pre-order, matching [`PaneNode`] traversal) of the
    /// focused pane.
    pub focused_leaf: usize,
    /// The user-set tab title override (tab-title REQ-TTL-10), if any.
    /// Optional in the schema: files predating the field parse to `None`.
    pub title: Option<String>,
    /// The tab-anchored floating panes.
    pub floats: Vec<FloatRecord>,
    pub split: PaneNode,
}

/// The split topology of one tab: a recursive binary tree whose leaves each
/// carry an optional cwd.
#[derive(Debug, Clone, PartialEq)]
pub enum PaneNode {
    Leaf {
        cwd: Option<String>,
        /// Present only for a remote Client Mode leaf. Credentials and
        /// transient connection state are deliberately never persisted.
        remote: Option<RemotePane>,
        /// Key of this leaf's persisted scrollback snapshot, when
        /// `scrollback-persist` captured one. Names a file under
        /// `noa-config::scrollback_dir()`; the contents live there rather
        /// than inline because this document is rewritten on every
        /// structural change, and a megabyte of terminal output is not
        /// something to rewrite on each split.
        scrollback: Option<String>,
        /// The floating panes anchored to this pane.
        floats: Vec<FloatRecord>,
        /// The command that brings back the program this pane ran, as the
        /// program reported it (Program Resume Protocol). Written only when
        /// present, so an older reader restores the pane as a plain shell.
        resume: Option<ResumeCommand>,
    },
    Split {
        orientation: Orientation,
        ratio: f32,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumeCommand {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
}

/// Stable, non-secret identity needed to restore a remote leaf in a detached
/// state. Reconnecting still requires credentials from the current config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemotePane {
    pub endpoint: String,
    pub pane_id: u64,
    pub cached_title: Option<String>,
    pub server_instance: Option<String>,
}

/// Split axis, mirroring `split_tree::SplitOrientation` without depending on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Horizontal,
    Vertical,
}

impl PaneNode {
    /// The cwd of the left-most (first) leaf — the pane that keeps hosting the
    /// tab's initial surface when the topology is rebuilt on restore.
    pub fn first_leaf_cwd(&self) -> Option<String> {
        match self {
            PaneNode::Leaf { cwd, .. } => cwd.clone(),
            PaneNode::Split { first, .. } => first.first_leaf_cwd(),
        }
    }

    /// Remote identity of the left-most leaf, when that leaf is remote.
    pub fn first_leaf_remote(&self) -> Option<RemotePane> {
        match self {
            PaneNode::Leaf { remote, .. } => remote.clone(),
            PaneNode::Split { first, .. } => first.first_leaf_remote(),
        }
    }

    /// Persisted scrollback key of the left-most leaf, when it has one. That
    /// leaf keeps hosting the tab's initial surface on restore, so its record
    /// is loaded there rather than through the split-materialization path.
    pub fn first_leaf_scrollback(&self) -> Option<String> {
        match self {
            PaneNode::Leaf { scrollback, .. } => scrollback.clone(),
            PaneNode::Split { first, .. } => first.first_leaf_scrollback(),
        }
    }

    fn has_resume(&self) -> bool {
        match self {
            PaneNode::Leaf { resume, .. } => resume.is_some(),
            PaneNode::Split { first, second, .. } => first.has_resume() || second.has_resume(),
        }
    }

    fn forget_resume(&mut self) {
        match self {
            PaneNode::Leaf { resume, .. } => *resume = None,
            PaneNode::Split { first, second, .. } => {
                first.forget_resume();
                second.forget_resume();
            }
        }
    }

    pub fn first_leaf_resume(&self) -> Option<ResumeCommand> {
        match self {
            PaneNode::Leaf { resume, .. } => resume.clone(),
            PaneNode::Split { first, .. } => first.first_leaf_resume(),
        }
    }

    /// Number of leaf panes in this subtree.
    pub fn leaf_count(&self) -> usize {
        match self {
            PaneNode::Leaf { .. } => 1,
            PaneNode::Split { first, second, .. } => first.leaf_count() + second.leaf_count(),
        }
    }
}

/// Serialize a session to the on-disk JSON string.
pub fn serialize(state: &SessionState) -> String {
    let mut out = String::new();
    out.push('{');
    push_key(&mut out, "version");
    out.push_str(&SESSION_VERSION.to_string());
    out.push(',');
    push_key(&mut out, "focused_window");
    match state.focused_window {
        Some(index) => out.push_str(&index.to_string()),
        None => out.push_str("null"),
    }
    out.push(',');
    push_key(&mut out, "windows");
    push_array(&mut out, &state.windows, serialize_window);
    out.push('}');
    out
}

fn serialize_window(out: &mut String, window: &WindowSession) {
    out.push('{');
    push_key(out, "frame");
    match &window.frame {
        Some(frame) => serialize_frame(out, frame),
        None => out.push_str("null"),
    }
    out.push(',');
    push_key(out, "focused_tab");
    out.push_str(&window.focused_tab.to_string());
    out.push(',');
    push_key(out, "floats");
    push_array(out, &window.floats, serialize_float);
    out.push(',');
    push_key(out, "tabs");
    push_array(out, &window.tabs, serialize_tab);
    out.push('}');
}

fn serialize_frame(out: &mut String, frame: &WindowFrame) {
    out.push('{');
    push_key(out, "x");
    push_opt_num(out, frame.position.map(|(x, _)| x));
    out.push(',');
    push_key(out, "y");
    push_opt_num(out, frame.position.map(|(_, y)| y));
    out.push(',');
    push_key(out, "width");
    out.push_str(&frame.width.to_string());
    out.push(',');
    push_key(out, "height");
    out.push_str(&frame.height.to_string());
    out.push('}');
}

fn serialize_tab(out: &mut String, tab: &TabSession) {
    out.push('{');
    push_key(out, "focused_leaf");
    out.push_str(&tab.focused_leaf.to_string());
    out.push(',');
    push_key(out, "title");
    match &tab.title {
        Some(title) => push_string(out, title),
        None => out.push_str("null"),
    }
    out.push(',');
    push_key(out, "floats");
    push_array(out, &tab.floats, serialize_float);
    out.push(',');
    push_key(out, "split");
    serialize_node(out, &tab.split);
    out.push('}');
}

fn serialize_float(out: &mut String, float: &FloatRecord) {
    out.push('{');
    for (key, (a, b)) in [("origin", float.origin), ("size", float.size)] {
        push_key(out, key);
        out.push('[');
        push_opt_num(out, a.is_finite().then_some(a));
        out.push(',');
        push_opt_num(out, b.is_finite().then_some(b));
        out.push_str("],");
    }
    push_key(out, "collapsed");
    out.push_str(if float.collapsed { "true" } else { "false" });
    out.push(',');
    push_key(out, "seq");
    out.push_str(&float.seq.to_string());
    out.push(',');
    push_key(out, "z");
    out.push_str(&float.z.to_string());
    out.push(',');
    push_key(out, "cwd");
    match &float.cwd {
        Some(path) => push_string(out, path),
        None => out.push_str("null"),
    }
    if float.strip_moved {
        out.push(',');
        push_key(out, "strip_moved");
        out.push_str("true");
    }
    out.push('}');
}

fn serialize_resume(out: &mut String, resume: &ResumeCommand) {
    out.push('{');
    push_key(out, "argv");
    push_array(out, &resume.argv, |out, word| push_string(out, word));
    out.push(',');
    push_key(out, "cwd");
    match &resume.cwd {
        Some(path) => push_string(out, path),
        None => out.push_str("null"),
    }
    out.push('}');
}

fn serialize_node(out: &mut String, node: &PaneNode) {
    out.push('{');
    match node {
        PaneNode::Leaf {
            cwd,
            remote,
            scrollback,
            floats,
            resume,
        } => {
            push_key(out, "floats");
            push_array(out, floats, serialize_float);
            out.push(',');
            push_key(out, "type");
            push_string(out, "leaf");
            out.push(',');
            push_key(out, "cwd");
            match cwd {
                Some(path) => push_string(out, path),
                None => out.push_str("null"),
            }
            out.push(',');
            push_key(out, "remote");
            match remote {
                Some(remote) => serialize_remote(out, remote),
                None => out.push_str("null"),
            }
            out.push(',');
            push_key(out, "scrollback");
            match scrollback {
                Some(key) => push_string(out, key),
                None => out.push_str("null"),
            }
            if let Some(resume) = resume {
                out.push(',');
                push_key(out, "resume");
                serialize_resume(out, resume);
            }
        }
        PaneNode::Split {
            orientation,
            ratio,
            first,
            second,
        } => {
            push_key(out, "type");
            push_string(out, "split");
            out.push(',');
            push_key(out, "orientation");
            push_string(
                out,
                match orientation {
                    Orientation::Horizontal => "horizontal",
                    Orientation::Vertical => "vertical",
                },
            );
            out.push(',');
            push_key(out, "ratio");
            out.push_str(&ratio.to_string());
            out.push(',');
            push_key(out, "first");
            serialize_node(out, first);
            out.push(',');
            push_key(out, "second");
            serialize_node(out, second);
        }
    }
    out.push('}');
}

fn serialize_remote(out: &mut String, remote: &RemotePane) {
    out.push('{');
    push_key(out, "endpoint");
    push_string(out, &remote.endpoint);
    out.push(',');
    if let Ok(RemotePlace::Device(_)) = RemotePlace::parse(&remote.endpoint) {
        push_key(out, "device");
        out.push_str("true,");
    }
    push_key(out, "pane_id");
    out.push_str(&remote.pane_id.to_string());
    out.push(',');
    push_key(out, "cached_title");
    match &remote.cached_title {
        Some(title) => push_string(out, title),
        None => out.push_str("null"),
    }
    if let Some(instance) = &remote.server_instance {
        out.push(',');
        push_key(out, "server_instance");
        push_string(out, instance);
    }
    out.push('}');
}

fn push_array<T>(out: &mut String, items: &[T], mut each: impl FnMut(&mut String, &T)) {
    out.push('[');
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        each(out, item);
    }
    out.push(']');
}

fn push_key(out: &mut String, key: &str) {
    push_string(out, key);
    out.push(':');
}

fn push_opt_num(out: &mut String, value: Option<f64>) {
    match value {
        Some(number) => out.push_str(&number.to_string()),
        None => out.push_str("null"),
    }
}

fn push_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Parse a session JSON string. Returns `None` on any malformed input or a
/// unsupported `version`, so the caller always has a clean "no session"
/// signal rather than a partial/garbled state.
pub fn parse(source: &str) -> Option<SessionState> {
    let value = json::parse(source)?;
    let object = value.as_object()?;
    let version = object.field("version")?.as_u64()?;
    if !(u64::from(MIN_SESSION_VERSION)..=u64::from(SESSION_VERSION)).contains(&version) {
        return None;
    }
    let focused_window = match object.field("focused_window") {
        None | Some(json::Value::Null) => None,
        Some(other) => Some(usize::try_from(other.as_u64()?).ok()?),
    };
    let windows = object
        .field("windows")?
        .as_array()?
        .iter()
        .map(|window| parse_window(window, version as u32))
        .collect::<Option<Vec<_>>>()?;
    Some(SessionState {
        windows,
        focused_window,
    })
}

fn parse_window(value: &json::Value, version: u32) -> Option<WindowSession> {
    let object = value.as_object()?;
    let frame = match object.field("frame") {
        None | Some(json::Value::Null) => None,
        Some(frame) => Some(parse_frame(frame)?),
    };
    let focused_tab = usize::try_from(object.field("focused_tab")?.as_u64()?).ok()?;
    let tabs = object
        .field("tabs")?
        .as_array()?
        .iter()
        .map(|tab| parse_tab(tab, version))
        .collect::<Option<Vec<_>>>()?;
    Some(WindowSession {
        frame,
        focused_tab,
        floats: parse_floats(object.field("floats")),
        tabs,
    })
}

fn parse_frame(value: &json::Value) -> Option<WindowFrame> {
    let object = value.as_object()?;
    let width = object.field("width")?.as_f64()?;
    let height = object.field("height")?.as_f64()?;
    let x = object.field("x").and_then(json::Value::as_f64);
    let y = object.field("y").and_then(json::Value::as_f64);
    let position = match (x, y) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    Some(WindowFrame {
        position,
        width,
        height,
    })
}

fn parse_tab(value: &json::Value, version: u32) -> Option<TabSession> {
    let object = value.as_object()?;
    let focused_leaf = usize::try_from(object.field("focused_leaf")?.as_u64()?).ok()?;
    // Absent (pre-field session files) and null both mean "no override".
    let title = match object.field("title") {
        None | Some(json::Value::Null) => None,
        Some(title) => Some(title.as_str()?.to_string()),
    };
    let split = parse_node(object.field("split")?, version)?;
    Some(TabSession {
        focused_leaf,
        title,
        floats: parse_floats(object.field("floats")),
        split,
    })
}

/// The valid float records under a `floats` key. An absent key (files from
/// before version 4) is no floats; a record that is malformed or out of range
/// is dropped alone, the rest restore (floating-panes L2.4).
fn parse_floats(value: Option<&json::Value>) -> Vec<FloatRecord> {
    let Some(items) = value.and_then(json::Value::as_array) else {
        return Vec::new();
    };
    items.iter().filter_map(parse_float).collect()
}

fn parse_float(value: &json::Value) -> Option<FloatRecord> {
    let object = value.as_object()?;
    let pair = |key: &str| -> Option<(f64, f64)> {
        match object.field(key)?.as_array()? {
            [a, b] => Some((a.as_f64()?, b.as_f64()?)),
            _ => None,
        }
    };
    let record = FloatRecord {
        origin: pair("origin")?,
        size: pair("size")?,
        collapsed: matches!(object.field("collapsed"), Some(json::Value::Bool(true))),
        seq: object.field("seq")?.as_u64()?,
        z: object.field("z")?.as_u64()?,
        cwd: object
            .field("cwd")
            .and_then(json::Value::as_str)
            .map(str::to_string),
        strip_moved: matches!(object.field("strip_moved"), Some(json::Value::Bool(true))),
    };
    record.is_valid().then_some(record)
}

fn parse_node(value: &json::Value, version: u32) -> Option<PaneNode> {
    let object = value.as_object()?;
    match object.field("type")?.as_str()? {
        "leaf" => {
            let cwd = match object.field("cwd") {
                None | Some(json::Value::Null) => None,
                Some(cwd) => Some(cwd.as_str()?.to_string()),
            };
            let remote = if version == 1 {
                None
            } else {
                match object.field("remote") {
                    None | Some(json::Value::Null) => None,
                    Some(remote) => Some(parse_remote(remote)?),
                }
            };
            let scrollback = if version < 3 {
                None
            } else {
                match object.field("scrollback") {
                    None | Some(json::Value::Null) => None,
                    Some(key) => Some(key.as_str()?.to_string()),
                }
            };
            Some(PaneNode::Leaf {
                cwd,
                remote,
                scrollback,
                floats: parse_floats(object.field("floats")),
                resume: object.field("resume").and_then(parse_resume),
            })
        }
        "split" => {
            let orientation = match object.field("orientation")?.as_str()? {
                "horizontal" => Orientation::Horizontal,
                "vertical" => Orientation::Vertical,
                _ => return None,
            };
            let ratio = object.field("ratio")?.as_f64()? as f32;
            let first = Box::new(parse_node(object.field("first")?, version)?);
            let second = Box::new(parse_node(object.field("second")?, version)?);
            Some(PaneNode::Split {
                orientation,
                ratio,
                first,
                second,
            })
        }
        _ => None,
    }
}

/// A malformed record is dropped alone: the pane still restores, as a shell.
fn parse_resume(value: &json::Value) -> Option<ResumeCommand> {
    let object = value.as_object()?;
    let argv = object
        .field("argv")?
        .as_array()?
        .iter()
        .map(|word| word.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()?;
    if argv.is_empty() {
        return None;
    }
    let cwd = match object.field("cwd") {
        None | Some(json::Value::Null) => None,
        Some(cwd) => Some(cwd.as_str()?.to_string()),
    };
    Some(ResumeCommand { argv, cwd })
}

fn parse_remote(value: &json::Value) -> Option<RemotePane> {
    let object = value.as_object()?;
    let marked_as_device = match object.field("device") {
        None | Some(json::Value::Null) => false,
        Some(marked) => marked.as_bool()?,
    };
    let place = parse_remote_place(object.field("endpoint")?.as_str()?, marked_as_device)?;
    let pane_id = object.field("pane_id")?.as_u64()?;
    let cached_title = match object.field("cached_title") {
        None | Some(json::Value::Null) => None,
        Some(title) => Some(title.as_str()?.to_string()),
    };
    let server_instance = match object.field("server_instance") {
        None | Some(json::Value::Null) => None,
        Some(instance) => Some(instance.as_str()?.to_string()),
    };
    Some(RemotePane {
        endpoint: place.to_string(),
        pane_id,
        cached_title,
        server_instance,
    })
}

fn parse_remote_place(text: &str, marked_as_device: bool) -> Option<RemotePlace> {
    if !marked_as_device && let Ok(address) = RemoteEndpoint::parse(text.trim()) {
        return Some(RemotePlace::Address(address));
    }
    RemotePlace::parse(text)
        .ok()
        .filter(|place| matches!(place, RemotePlace::Device(_)))
}

/// Rewrite the session at `path` without its resume commands, once they are
/// being restored: a command runs once, and a later launch that finds the
/// file unchanged (the last window closed, a crash) must not run it again.
pub fn forget_resume_commands(path: &Path, state: &SessionState) -> std::io::Result<()> {
    let mut forgotten = state.clone();
    if forgotten.forget_resume_commands() {
        save(path, &forgotten)?;
    }
    Ok(())
}

impl SessionState {
    /// Drop every leaf's resume command; whether there was any.
    pub fn forget_resume_commands(&mut self) -> bool {
        let mut had_any = false;
        for tab in self.windows.iter_mut().flat_map(|window| &mut window.tabs) {
            had_any |= tab.split.has_resume();
            tab.split.forget_resume();
        }
        had_any
    }
}

/// Atomically write the session to `path`, readable by its owner only (a
/// resume command can carry a secret), creating the parent directory
/// (staging file + rename, unique per process and call — see
/// [`crate::atomic_write`], B03 2026-09 audit #2). Which of two concurrent
/// whole-file saves lands last is still unordered; only corruption is ruled
/// out here.
pub fn save(path: &Path, state: &SessionState) -> std::io::Result<()> {
    crate::atomic_write::write_atomic_private(path, serialize(state).as_bytes())
}

/// Load and parse the session at `path`, or `None` if it is absent, unreadable,
/// malformed, or a different schema version.
pub fn load(path: &Path) -> Option<SessionState> {
    // Refuse to even read an implausibly large file: `load` runs on every
    // launch before `window-save-state` is consulted (the scrollback GC needs
    // the referenced keys either way), so a corrupt or hostile file must fail
    // as a plain "no session" rather than exhaust memory (B05, 2026-09 audit).
    let len = fs::metadata(path).ok()?.len();
    if len > MAX_SESSION_FILE_BYTES {
        log::warn!(
            "session: ignoring {} ({len} bytes exceeds the {MAX_SESSION_FILE_BYTES}-byte limit)",
            path.display()
        );
        return None;
    }
    let source = fs::read_to_string(path).ok()?;
    parse(&source)
}

/// Upper bound on a session file `load` will read. A real session is a few
/// KiB per pane; this leaves three orders of magnitude of headroom.
const MAX_SESSION_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// A minimal JSON value model + recursive-descent parser, scoped to what the
/// session schema needs. Not a general JSON library — no number exponent
/// corner cases beyond what `f64::from_str` accepts, and objects preserve
/// insertion order via a `Vec` (the schema never needs fast key lookup).
mod json {
    #[derive(Debug, Clone, PartialEq)]
    pub enum Value {
        Null,
        Bool(bool),
        Number(f64),
        String(String),
        Array(Vec<Value>),
        Object(Vec<(String, Value)>),
    }

    impl Value {
        pub fn as_object(&self) -> Option<&[(String, Value)]> {
            match self {
                Value::Object(entries) => Some(entries),
                _ => None,
            }
        }

        pub fn as_array(&self) -> Option<&[Value]> {
            match self {
                Value::Array(items) => Some(items),
                _ => None,
            }
        }

        pub fn as_str(&self) -> Option<&str> {
            match self {
                Value::String(text) => Some(text),
                _ => None,
            }
        }

        pub fn as_bool(&self) -> Option<bool> {
            match self {
                Value::Bool(value) => Some(*value),
                _ => None,
            }
        }

        pub fn as_f64(&self) -> Option<f64> {
            match self {
                Value::Number(number) => Some(*number),
                _ => None,
            }
        }

        pub fn as_u64(&self) -> Option<u64> {
            match self {
                Value::Number(number) if *number >= 0.0 && number.fract() == 0.0 => {
                    Some(*number as u64)
                }
                _ => None,
            }
        }
    }

    /// Object-entry lookup by key. Defined as an extension so callers can write
    /// `object.field("key")` against the `&[(String, Value)]` slice.
    pub trait ObjectExt {
        fn field(&self, key: &str) -> Option<&Value>;
    }

    impl ObjectExt for &[(String, Value)] {
        fn field(&self, key: &str) -> Option<&Value> {
            self.iter()
                .find(|(entry_key, _)| entry_key == key)
                .map(|(_, value)| value)
        }
    }

    pub fn parse(source: &str) -> Option<Value> {
        let mut parser = Parser {
            source,
            pos: 0,
            depth: 0,
        };
        parser.skip_whitespace();
        let value = parser.parse_value()?;
        parser.skip_whitespace();
        // Trailing non-whitespace means the document is malformed.
        if parser.pos != source.len() {
            return None;
        }
        Some(value)
    }

    /// Nesting cap for arrays/objects. The session schema nests a handful of
    /// levels plus one per split; a document deeper than this is not a
    /// session, and the recursive-descent parser must return `None` instead
    /// of recursing until the stack overflows (an abort, not a panic, so it
    /// would take the whole launch down).
    const MAX_DEPTH: usize = 128;

    /// Walks the source's bytes in place. Every byte the grammar matches is
    /// ASCII, so a non-ASCII byte only ever lands inside a string (copied
    /// through whole) or fails the parse, exactly as its char would.
    struct Parser<'a> {
        source: &'a str,
        pos: usize,
        depth: usize,
    }

    impl Parser<'_> {
        fn peek(&self) -> Option<u8> {
            self.source.as_bytes().get(self.pos).copied()
        }

        fn bump(&mut self) -> Option<u8> {
            let byte = self.peek()?;
            self.pos += 1;
            Some(byte)
        }

        fn skip_whitespace(&mut self) {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                self.pos += 1;
            }
        }

        fn parse_value(&mut self) -> Option<Value> {
            self.skip_whitespace();
            match self.peek()? {
                b'{' => self.nested(Self::parse_object),
                b'[' => self.nested(Self::parse_array),
                b'"' => self.parse_string().map(Value::String),
                b't' | b'f' => self.parse_bool(),
                b'n' => self.parse_null(),
                _ => self.parse_number(),
            }
        }

        fn nested(&mut self, parse: fn(&mut Self) -> Option<Value>) -> Option<Value> {
            if self.depth >= MAX_DEPTH {
                return None;
            }
            self.depth += 1;
            let value = parse(self);
            self.depth -= 1;
            value
        }

        fn parse_object(&mut self) -> Option<Value> {
            self.expect(b'{')?;
            let mut entries = Vec::new();
            self.skip_whitespace();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Some(Value::Object(entries));
            }
            loop {
                self.skip_whitespace();
                let key = self.parse_string()?;
                self.skip_whitespace();
                self.expect(b':')?;
                let value = self.parse_value()?;
                entries.push((key, value));
                self.skip_whitespace();
                match self.bump()? {
                    b',' => continue,
                    b'}' => break,
                    _ => return None,
                }
            }
            Some(Value::Object(entries))
        }

        fn parse_array(&mut self) -> Option<Value> {
            self.expect(b'[')?;
            let mut items = Vec::new();
            self.skip_whitespace();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Some(Value::Array(items));
            }
            loop {
                let value = self.parse_value()?;
                items.push(value);
                self.skip_whitespace();
                match self.bump()? {
                    b',' => continue,
                    b']' => break,
                    _ => return None,
                }
            }
            Some(Value::Array(items))
        }

        fn parse_string(&mut self) -> Option<String> {
            self.expect(b'"')?;
            let mut out = String::new();
            loop {
                // Copy the run up to the next quote or escape whole: both are
                // ASCII, so the run ends on a char boundary.
                let run = self.source.as_bytes()[self.pos..]
                    .iter()
                    .position(|&byte| byte == b'"' || byte == b'\\')?;
                out.push_str(&self.source[self.pos..self.pos + run]);
                self.pos += run;
                if self.bump()? == b'"' {
                    break;
                }
                match self.bump()? {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        out.push(char::from_u32(u32::from(code))?);
                    }
                    _ => return None,
                }
            }
            Some(out)
        }

        fn parse_hex4(&mut self) -> Option<u16> {
            let mut value: u16 = 0;
            for _ in 0..4 {
                let digit = char::from(self.bump()?).to_digit(16)?;
                value = value * 16 + digit as u16;
            }
            Some(value)
        }

        fn parse_bool(&mut self) -> Option<Value> {
            if self.consume("true") {
                Some(Value::Bool(true))
            } else if self.consume("false") {
                Some(Value::Bool(false))
            } else {
                None
            }
        }

        fn parse_null(&mut self) -> Option<Value> {
            self.consume("null").then_some(Value::Null)
        }

        fn parse_number(&mut self) -> Option<Value> {
            let start = self.pos;
            while matches!(
                self.peek(),
                Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
            ) {
                self.pos += 1;
            }
            if self.pos == start {
                return None;
            }
            self.source[start..self.pos]
                .parse::<f64>()
                .ok()
                .map(Value::Number)
        }

        fn expect(&mut self, expected: u8) -> Option<()> {
            (self.bump()? == expected).then_some(())
        }

        fn consume(&mut self, literal: &str) -> bool {
            if self.source.as_bytes()[self.pos..].starts_with(literal.as_bytes()) {
                self.pos += literal.len();
                true
            } else {
                false
            }
        }
    }
}

use json::ObjectExt;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deeply_nested_json_is_rejected_not_overflowed() {
        let deep = "[".repeat(100_000);
        assert!(json::parse(&deep).is_none());
        let deep_closed = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
        assert!(json::parse(&deep_closed).is_none());
        // Realistic nesting still parses.
        let ok = format!("{}1{}", "[".repeat(50), "]".repeat(50));
        assert!(json::parse(&ok).is_some());
    }

    /// Pins the JSON reader's edge cases — escapes, raw non-ASCII, invalid
    /// escapes and hex digits, number shapes, literals, trailing garbage — so
    /// a change to how it walks the source cannot change what it accepts.
    #[test]
    fn json_reader_edge_cases_are_pinned() {
        use json::Value::{Array, Bool, Null, Number, Object, String as Str};
        let s = |text: &str| Str(text.to_string());
        let cases: Vec<(&str, Option<json::Value>)> = vec![
            (r#""\u00e9\u65e5""#, Some(s("é日"))),
            ("\"日本 🚀\"", Some(s("日本 🚀"))),
            (r#""\ud83d\ude80""#, None),
            (r#""\u12G4""#, None),
            ("\"\\u12é4\"", None),
            ("\"\\é\"", None),
            (
                r#""a\/b\b\f\n\r\t\"\\""#,
                Some(s("a/b\u{8}\u{c}\n\r\t\"\\")),
            ),
            ("\"raw\u{1}ctl\"", Some(s("raw\u{1}ctl"))),
            (r#""\u0000""#, Some(s("\0"))),
            ("\"unterminated", None),
            ("\"ends in escape\\", None),
            (
                "[1, -2.5e3, +1]",
                Some(Array(vec![Number(1.0), Number(-2500.0), Number(1.0)])),
            ),
            ("[1.2.3]", None),
            ("[1e]", None),
            ("-", None),
            ("tru", None),
            ("nul", None),
            ("truex", None),
            (" true \n", Some(Bool(true))),
            ("false", Some(Bool(false))),
            ("null", Some(Null)),
            ("{\"a\":1,}", None),
            ("[1,]", None),
            (" { } ", Some(Object(Vec::new()))),
            ("[ ]", Some(Array(Vec::new()))),
            ("\u{feff}{}", None),
            ("é", None),
            ("{}é", None),
            (
                "{\"日\" : [null , \"x\"]}",
                Some(Object(vec![("日".to_string(), Array(vec![Null, s("x")]))])),
            ),
            ("{\"a\" 1}", None),
            ("{1:2}", None),
            ("", None),
            ("   ", None),
        ];
        for (source, expected) in cases {
            assert_eq!(json::parse(source), expected, "{source:?}");
        }
    }

    #[test]
    fn oversized_session_file_is_ignored() {
        let dir = std::env::temp_dir().join(format!("noa-session-oversize-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.json");
        let file = fs::File::create(&path).unwrap();
        file.set_len(MAX_SESSION_FILE_BYTES + 1).unwrap();
        assert!(load(&path).is_none());
        fs::remove_dir_all(&dir).ok();
    }

    fn sample() -> SessionState {
        SessionState {
            focused_window: Some(1),
            windows: vec![
                WindowSession {
                    frame: Some(WindowFrame {
                        position: Some((100.0, 50.0)),
                        width: 800.0,
                        height: 600.0,
                    }),
                    focused_tab: 0,
                    floats: Vec::new(),
                    tabs: vec![TabSession {
                        focused_leaf: 0,
                        floats: Vec::new(),
                        title: Some("api server \u{65e5}\u{672c}\u{8a9e} \u{1f680}".to_string()),
                        split: PaneNode::Leaf {
                            resume: None,
                            cwd: Some("/home/user".to_string()),
                            remote: None,
                            scrollback: None,
                            floats: Vec::new(),
                        },
                    }],
                },
                WindowSession {
                    frame: None,
                    focused_tab: 1,
                    floats: Vec::new(),
                    tabs: vec![
                        TabSession {
                            focused_leaf: 2,
                            floats: Vec::new(),
                            title: None,
                            split: PaneNode::Split {
                                orientation: Orientation::Horizontal,
                                ratio: 0.4,
                                first: Box::new(PaneNode::Leaf {
                                    resume: None,
                                    cwd: Some("/a".to_string()),
                                    remote: None,
                                    scrollback: None,
                                    floats: Vec::new(),
                                }),
                                second: Box::new(PaneNode::Split {
                                    orientation: Orientation::Vertical,
                                    ratio: 0.25,
                                    first: Box::new(PaneNode::Leaf {
                                        resume: None,
                                        cwd: None,
                                        remote: None,
                                        scrollback: None,
                                        floats: Vec::new(),
                                    }),
                                    second: Box::new(PaneNode::Leaf {
                                        resume: None,
                                        cwd: Some("/b/c".to_string()),
                                        remote: None,
                                        scrollback: None,
                                        floats: Vec::new(),
                                    }),
                                }),
                            },
                        },
                        TabSession {
                            focused_leaf: 0,
                            floats: Vec::new(),
                            title: Some("logs \"quoted\"\\slash".to_string()),
                            split: PaneNode::Leaf {
                                resume: None,
                                cwd: None,
                                remote: None,
                                scrollback: None,
                                floats: Vec::new(),
                            },
                        },
                    ],
                },
            ],
        }
    }

    #[test]
    fn roundtrips_a_nested_session() {
        let state = sample();
        let text = serialize(&state);
        let parsed = parse(&text).expect("serialized session must parse");
        assert_eq!(parsed, state);
    }

    #[test]
    fn recursive_split_tree_roundtrips_exactly() {
        // A deeper, asymmetric tree exercises the recursive first/second paths.
        let split = PaneNode::Split {
            orientation: Orientation::Vertical,
            ratio: 0.7,
            first: Box::new(PaneNode::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.33,
                first: Box::new(PaneNode::Leaf {
                    resume: None,
                    cwd: Some("/one".to_string()),
                    remote: None,
                    scrollback: None,
                    floats: Vec::new(),
                }),
                second: Box::new(PaneNode::Leaf {
                    resume: None,
                    cwd: Some("/two".to_string()),
                    remote: None,
                    scrollback: None,
                    floats: Vec::new(),
                }),
            }),
            second: Box::new(PaneNode::Leaf {
                resume: None,
                cwd: None,
                remote: None,
                scrollback: None,
                floats: Vec::new(),
            }),
        };
        assert_eq!(split.leaf_count(), 3);
        assert_eq!(split.first_leaf_cwd(), Some("/one".to_string()));

        let state = SessionState {
            focused_window: None,
            windows: vec![WindowSession {
                frame: None,
                focused_tab: 0,
                floats: Vec::new(),
                tabs: vec![TabSession {
                    focused_leaf: 1,
                    floats: Vec::new(),
                    title: None,
                    split,
                }],
            }],
        };
        assert_eq!(parse(&serialize(&state)), Some(state));
    }

    #[test]
    fn cwd_with_special_characters_is_escaped_and_restored() {
        let state = SessionState {
            focused_window: Some(0),
            windows: vec![WindowSession {
                frame: None,
                focused_tab: 0,
                floats: Vec::new(),
                tabs: vec![TabSession {
                    focused_leaf: 0,
                    floats: Vec::new(),
                    title: None,
                    split: PaneNode::Leaf {
                        resume: None,
                        cwd: Some("/path/with \"quote\"\tand\\slash".to_string()),
                        remote: None,
                        scrollback: None,
                        floats: Vec::new(),
                    },
                }],
            }],
        };
        assert_eq!(parse(&serialize(&state)), Some(state));
    }

    #[test]
    fn tab_without_title_field_parses_to_none_override() {
        // A session file written before the tab-title field existed
        // (tab-title AC-TTL-10 backward compatibility).
        let source = concat!(
            "{\"version\":1,\"focused_window\":0,\"windows\":[",
            "{\"frame\":null,\"focused_tab\":0,\"tabs\":[",
            "{\"focused_leaf\":0,\"split\":{\"type\":\"leaf\",\"cwd\":null}}",
            "]}]}",
        );
        let state = parse(source).expect("pre-title session must parse");
        assert_eq!(state.windows[0].tabs[0].title, None);
        assert!(matches!(
            &state.windows[0].tabs[0].split,
            PaneNode::Leaf { remote: None, .. }
        ));
    }

    #[test]
    fn remote_leaf_roundtrips_without_credentials() {
        let state = SessionState {
            focused_window: Some(0),
            windows: vec![WindowSession {
                frame: None,
                focused_tab: 0,
                floats: Vec::new(),
                tabs: vec![TabSession {
                    focused_leaf: 0,
                    floats: Vec::new(),
                    title: None,
                    split: PaneNode::Leaf {
                        resume: None,
                        cwd: None,
                        remote: Some(RemotePane {
                            endpoint: "server.local:61771".to_string(),
                            pane_id: 42,
                            cached_title: Some("remote shell".to_string()),
                            server_instance: None,
                        }),
                        scrollback: None,
                        floats: Vec::new(),
                    },
                }],
            }],
        };

        let text = serialize(&state);
        assert!(text.contains(&format!("\"version\":{SESSION_VERSION}")));
        assert!(!text.contains("token"));
        assert_eq!(parse(&text), Some(state));
    }

    #[test]
    fn a_leaf_scrollback_key_roundtrips() {
        let state = SessionState {
            focused_window: Some(0),
            windows: vec![WindowSession {
                frame: None,
                focused_tab: 0,
                floats: Vec::new(),
                tabs: vec![TabSession {
                    focused_leaf: 0,
                    floats: Vec::new(),
                    title: None,
                    split: PaneNode::Split {
                        orientation: Orientation::Horizontal,
                        ratio: 0.5,
                        first: Box::new(PaneNode::Leaf {
                            resume: None,
                            cwd: Some("/a".to_string()),
                            remote: None,
                            scrollback: Some("3f1c8a02b7d94e56".to_string()),
                            floats: Vec::new(),
                        }),
                        second: Box::new(PaneNode::Leaf {
                            resume: None,
                            cwd: None,
                            remote: None,
                            scrollback: None,
                            floats: Vec::new(),
                        }),
                    },
                }],
            }],
        };

        let text = serialize(&state);
        assert!(text.contains("\"scrollback\":\"3f1c8a02b7d94e56\""));
        assert_eq!(parse(&text), Some(state.clone()));
        assert_eq!(
            state.windows[0].tabs[0]
                .split
                .first_leaf_scrollback()
                .as_deref(),
            Some("3f1c8a02b7d94e56"),
            "the first leaf's key is what the restored root pane loads"
        );
    }

    #[test]
    fn a_v2_session_parses_with_no_record_rather_than_being_rejected() {
        // A file written by a build that predates scrollback persistence must
        // still restore its topology; it simply has no record to show.
        let v2 = r#"{"version":2,"focused_window":0,"windows":[{"frame":null,
            "focused_tab":0,"tabs":[{"focused_leaf":0,"title":null,
            "split":{"type":"leaf","cwd":"/a","remote":null}}]}]}"#;
        let parsed = parse(v2).expect("a v2 session still parses");
        assert!(matches!(
            parsed.windows[0].tabs[0].split,
            PaneNode::Leaf {
                scrollback: None,
                ..
            }
        ));
    }

    #[test]
    fn malformed_v2_remote_metadata_never_becomes_a_local_leaf() {
        for remote in [
            "{}",
            "{\"endpoint\":\"\",\"pane_id\":1}",
            "{\"endpoint\":\"server:61771\"}",
            "{\"endpoint\":\"server:61771\",\"pane_id\":\"1\"}",
        ] {
            let source = format!(
                "{{\"version\":2,\"focused_window\":0,\"windows\":[{{\"frame\":null,\"focused_tab\":0,\"tabs\":[{{\"focused_leaf\":0,\"title\":null,\"split\":{{\"type\":\"leaf\",\"cwd\":null,\"remote\":{remote}}}}}]}}]}}"
            );
            assert!(parse(&source).is_none(), "{source}");
        }
    }

    fn with_remote(remote: &str) -> String {
        format!(
            r#"{{"version":4,"focused_window":0,"windows":[{{"frame":null,"focused_tab":0,
            "tabs":[{{"focused_leaf":0,"title":null,"split":{{"type":"leaf","cwd":null,
            "remote":{remote}}}}}]}}]}}"#
        )
    }

    fn saved_endpoint(source: &str) -> Option<String> {
        let remote = parse(source)?.windows[0].tabs[0].split.first_leaf_remote();
        Some(remote.expect("a remote leaf").endpoint)
    }

    #[test]
    fn an_address_saved_before_devices_existed_is_never_read_as_a_device() {
        let saved_by_older_noa =
            with_remote(r#"{"endpoint":"device:61771","pane_id":19,"cached_title":null}"#);
        let state = parse(&saved_by_older_noa).unwrap();
        let endpoint = saved_endpoint(&saved_by_older_noa).unwrap();
        let Ok(RemotePlace::Address(address)) = RemotePlace::parse(&endpoint) else {
            panic!("{endpoint} is not an address");
        };
        assert!(address.authority().eq_ignore_ascii_case("device:61771"));
        assert_eq!(parse(&serialize(&state)), Some(state));
    }

    #[test]
    fn a_device_whose_name_is_a_number_stays_a_device_after_saving() {
        let source = with_remote(
            r#"{"endpoint":"device:61771","device":true,"pane_id":19,"cached_title":null}"#,
        );
        let state = parse(&source).unwrap();
        for text in [source, serialize(&state)] {
            let endpoint = saved_endpoint(&text).unwrap();
            assert_eq!(endpoint, "device:61771");
            assert!(matches!(
                RemotePlace::parse(&endpoint),
                Ok(RemotePlace::Device(_))
            ));
        }
    }

    #[test]
    fn the_server_that_listed_a_pane_is_saved_with_it_and_unknown_in_an_older_file() {
        for (saved, expected) in [(r#","server_instance":"a\"b""#, Some("a\"b")), ("", None)] {
            let state = parse(&with_remote(&format!(
                r#"{{"endpoint":"device:home-mini","device":true,"pane_id":19{saved}}}"#
            )))
            .unwrap();
            let remote = state.windows[0].tabs[0].split.first_leaf_remote().unwrap();
            assert_eq!(remote.server_instance.as_deref(), expected);
            assert_eq!(parse(&serialize(&state)), Some(state));
        }
    }

    #[test]
    fn a_device_mark_belongs_to_a_valid_device_only() {
        for remote in [
            r#"{"endpoint":"server.local:61771","device":true,"pane_id":19}"#,
            r#"{"endpoint":"device:61771 ","device":true,"pane_id":19}"#,
            r#"{"endpoint":"device:home-mini","device":"yes","pane_id":19}"#,
        ] {
            assert_eq!(parse(&with_remote(remote)), None, "{remote}");
        }
    }

    #[test]
    fn a_saved_remote_place_is_an_address_or_a_device() {
        let source = |endpoint: &str| {
            format!(
                "{{\"version\":2,\"focused_window\":0,\"windows\":[{{\"frame\":null,\"focused_tab\":0,\"tabs\":[{{\"focused_leaf\":0,\"title\":null,\"split\":{{\"type\":\"leaf\",\"cwd\":null,\"remote\":{{\"endpoint\":\"{endpoint}\",\"pane_id\":19,\"cached_title\":null}}}}}}]}}]}}"
            )
        };
        for endpoint in ["server.local:61771", "device:home-mini"] {
            let state = parse(&source(endpoint)).unwrap();
            let remote = state.windows[0].tabs[0].split.first_leaf_remote().unwrap();
            assert_eq!(remote.endpoint, endpoint);
            assert_eq!(remote.pane_id, 19);
            assert_eq!(parse(&serialize(&state)), Some(state));
        }
        for endpoint in [
            "device:",
            "device:Home",
            "device:a/b",
            "device:home-mini ",
            " device:home-mini",
            "home-mini",
            "a b:1",
        ] {
            assert_eq!(parse(&source(endpoint)), None, "{endpoint}");
        }
    }

    #[test]
    fn malformed_input_parses_to_none() {
        for source in [
            "",
            "{",
            "not json",
            "{\"version\": 1",
            "{\"version\": 1, \"windows\": [}",
            "{\"version\": 1, \"focused_window\": 0}", // missing windows
            "[]",
        ] {
            assert!(parse(source).is_none(), "{source:?} should be None");
        }
    }

    fn float_record(seq: u64, collapsed: bool) -> FloatRecord {
        FloatRecord {
            origin: (0.25, 0.125),
            size: (0.5, 0.75),
            collapsed,
            seq,
            z: seq + 10,
            cwd: Some(format!("/float/{seq}")),
            strip_moved: false,
        }
    }

    fn leaf(floats: Vec<FloatRecord>) -> PaneNode {
        PaneNode::Leaf {
            resume: None,
            cwd: None,
            remote: None,
            scrollback: None,
            floats,
        }
    }

    #[test]
    fn tc_020_floats_roundtrip_under_their_leaf_tab_and_window() {
        let state = SessionState {
            focused_window: Some(0),
            windows: vec![WindowSession {
                frame: None,
                focused_tab: 0,
                floats: vec![float_record(3, false)],
                tabs: vec![TabSession {
                    focused_leaf: 0,
                    title: None,
                    floats: vec![float_record(2, true)],
                    split: PaneNode::Split {
                        orientation: Orientation::Horizontal,
                        ratio: 0.5,
                        first: Box::new(leaf(Vec::new())),
                        second: Box::new(leaf(vec![float_record(1, false)])),
                    },
                }],
            }],
        };
        let text = serialize(&state);
        assert!(text.contains(&format!("\"version\":{SESSION_VERSION}")));
        assert_eq!(SESSION_VERSION, 4);
        assert_eq!(parse(&text), Some(state));
    }

    #[test]
    fn tc_021_bad_float_record_is_dropped_alone_and_a_v3_file_has_no_floats() {
        let tab = |floats: &str| {
            format!(
                r#"{{"version":4,"focused_window":0,"windows":[{{"frame":null,"focused_tab":0,
                "tabs":[{{"focused_leaf":0,"title":null,"floats":[{floats}],
                "split":{{"type":"leaf","cwd":null,"remote":null,"scrollback":null}}}}]}}]}}"#
            )
        };
        let good =
            r#"{"origin":[0.1,0.2],"size":[0.3,0.4],"collapsed":false,"seq":1,"z":1,"cwd":null}"#;
        for bad in [
            // A non-finite coordinate is written as null.
            r#"{"origin":[null,0.2],"size":[0.3,0.4],"collapsed":false,"seq":2,"z":2,"cwd":null}"#,
            r#"{"origin":[1.5,0.2],"size":[0.3,0.4],"collapsed":false,"seq":2,"z":2,"cwd":null}"#,
            r#"{"origin":[0.1,0.2],"size":[0.0,0.4],"collapsed":false,"seq":2,"z":2,"cwd":null}"#,
            r#"{"origin":[0.1,0.2],"collapsed":false,"seq":2,"z":2,"cwd":null}"#,
        ] {
            let parsed = parse(&tab(&format!("{good},{bad}"))).expect("the session still parses");
            let floats = &parsed.windows[0].tabs[0].floats;
            assert_eq!(floats.len(), 1, "{bad}");
            assert_eq!(floats[0].seq, 1);
        }

        // review4_4: a dragged collapsed strip survives the round trip.
        let moved = FloatRecord {
            strip_moved: true,
            ..float_record(3, true)
        };
        let mut out = String::new();
        serialize_float(&mut out, &moved);
        let value = json::parse(&out).expect("float json");
        assert_eq!(parse_float(&value), Some(moved));

        let nan = FloatRecord {
            origin: (f64::NAN, 0.2),
            ..float_record(2, false)
        };
        let mut out = String::new();
        serialize_float(&mut out, &nan);
        assert!(out.contains(r#""origin":[null,0.2]"#), "{out}");

        let v3 = r#"{"version":3,"focused_window":0,"windows":[{"frame":null,
            "focused_tab":0,"tabs":[{"focused_leaf":0,"title":null,
            "split":{"type":"leaf","cwd":"/a","remote":null,"scrollback":null}}]}]}"#;
        let parsed = parse(v3).expect("a v3 session still parses");
        assert!(parsed.windows[0].floats.is_empty());
        assert!(parsed.windows[0].tabs[0].floats.is_empty());
        assert!(matches!(
            &parsed.windows[0].tabs[0].split,
            PaneNode::Leaf { floats, .. } if floats.is_empty()
        ));
    }

    #[test]
    fn version_mismatch_parses_to_none() {
        let mut state = sample();
        state.focused_window = None;
        let text = serialize(&state);
        assert!(parse(&text).is_some());

        let bumped = text.replacen(
            &format!("\"version\":{SESSION_VERSION}"),
            "\"version\":999",
            1,
        );
        assert_ne!(bumped, text);
        assert!(parse(&bumped).is_none());
    }

    #[test]
    fn save_then_load_roundtrips_through_the_filesystem() {
        let dir = std::env::temp_dir().join(format!("noa-session-test-{}", std::process::id()));
        let path = dir.join("noa").join("session.json");
        let state = sample();

        save(&path, &state).expect("save must succeed");
        let loaded = load(&path).expect("load must return the saved session");
        assert_eq!(loaded, state);
        // Staging files never outlive a successful save.
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "leftover staging files: {leftovers:?}"
        );

        // Loading a path with no file yields None rather than erroring.
        let _ = fs::remove_dir_all(&dir);
        assert!(load(&path).is_none());
    }

    #[test]
    fn save_ignores_stale_staging_file_from_another_writer() {
        let dir =
            std::env::temp_dir().join(format!("noa-session-stale-tmp-{}", std::process::id()));
        let path = dir.join("session.json");
        fs::create_dir_all(&dir).unwrap();
        // A crashed writer's leftover under the old fixed name, plus a
        // half-written file under a foreign pid's staging name.
        fs::write(dir.join("session.json.tmp"), "{\"garbage\"").unwrap();
        fs::write(dir.join(".session.json.1.0.tmp"), "{\"garbage\"").unwrap();
        let state = sample();

        save(&path, &state).expect("save must succeed");
        assert_eq!(load(&path), Some(state));
        // Foreign staging files are neither adopted nor removed.
        assert!(dir.join("session.json.tmp").exists());
        assert!(dir.join(".session.json.1.0.tmp").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    /// A restore-sized session: `windows` windows of `tabs` tabs, each tab a
    /// three-pane split with long cwds, a titled tab every third, and a
    /// float on every fourth.
    fn large_sample(windows: usize, tabs: usize) -> SessionState {
        let leaf = |w: usize, t: usize, p: usize| PaneNode::Leaf {
            resume: None,
            cwd: Some(format!(
                "/Users/someone/src/github.com/org/project-{w}-{t}/crates/part-{p}"
            )),
            remote: None,
            scrollback: (p == 0).then(|| format!("{w:04x}{t:04x}{p:04x}deadbeefcafef00d")),
            floats: Vec::new(),
        };
        let float = |w: usize, t: usize| FloatRecord {
            origin: (0.125, 0.5),
            size: (0.333_333_333_333_333_3, 0.25),
            collapsed: t.is_multiple_of(2),
            seq: (w * 100 + t) as u64,
            z: (w * 1000 + t) as u64,
            cwd: Some(format!("/tmp/float-{w}-{t}")),
            strip_moved: false,
        };
        SessionState {
            focused_window: Some(0),
            windows: (0..windows)
                .map(|w| WindowSession {
                    frame: Some(WindowFrame {
                        position: Some((12.5 * w as f64, 40.0)),
                        width: 1440.0,
                        height: 900.0,
                    }),
                    focused_tab: tabs / 2,
                    floats: Vec::new(),
                    tabs: (0..tabs)
                        .map(|t| TabSession {
                            focused_leaf: t % 3,
                            title: t
                                .is_multiple_of(3)
                                .then(|| format!("build \"{t}\" \u{65e5}\u{672c} \u{1f680}")),
                            floats: if t.is_multiple_of(4) {
                                vec![float(w, t)]
                            } else {
                                Vec::new()
                            },
                            split: PaneNode::Split {
                                orientation: Orientation::Horizontal,
                                ratio: 0.618,
                                first: Box::new(leaf(w, t, 0)),
                                second: Box::new(PaneNode::Split {
                                    orientation: Orientation::Vertical,
                                    ratio: 0.5,
                                    first: Box::new(leaf(w, t, 1)),
                                    second: Box::new(leaf(w, t, 2)),
                                }),
                            },
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    /// Perf harness (session save/restore): `serialize` (the persist
    /// worker's per-topology-change cost) and `parse` (the launch-time
    /// restore cost) of a 3-window x 8-tab session, printing a digest of the
    /// text and of the parsed state so a before/after pair can be checked
    /// for identical results. `#[ignore]`d so `cargo test` stays fast; run
    /// explicitly with:
    /// `cargo test -p noa-app --offline --release session::tests::bench_session_json -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_session_json() {
        use std::hash::{Hash, Hasher};
        use std::time::Instant;
        const ITERS: u32 = 5_000;
        let state = large_sample(3, 8);
        let text = serialize(&state);
        let parsed = parse(&text).expect("the sample parses");
        assert_eq!(parsed, state);
        let mut digest = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut digest);
        format!("{parsed:?}").hash(&mut digest);
        let digest = digest.finish();

        let start = Instant::now();
        for _ in 0..ITERS {
            std::hint::black_box(serialize(std::hint::black_box(&state)));
        }
        let elapsed = start.elapsed();
        eprintln!(
            "bench_session_json[serialize]: {:.1} ns/op bytes={} digest={digest:016x}",
            elapsed.as_nanos() as f64 / f64::from(ITERS),
            text.len()
        );
        let start = Instant::now();
        for _ in 0..ITERS {
            std::hint::black_box(parse(std::hint::black_box(&text)));
        }
        let elapsed = start.elapsed();
        eprintln!(
            "bench_session_json[parse]: {:.1} ns/op bytes={} digest={digest:016x}",
            elapsed.as_nanos() as f64 / f64::from(ITERS),
            text.len()
        );
    }

    fn resumed_session(resume: Option<ResumeCommand>) -> SessionState {
        let mut state = sample();
        if let PaneNode::Leaf { resume: slot, .. } = &mut state.windows[0].tabs[0].split {
            *slot = resume;
        }
        state
    }

    #[test]
    fn a_leafs_resume_command_round_trips() {
        let state = resumed_session(Some(ResumeCommand {
            argv: vec![
                "claude".to_string(),
                "--resume".to_string(),
                "id \"quoted\" \u{65e5}".to_string(),
            ],
            cwd: Some("/home/user/project".to_string()),
        }));
        assert_eq!(parse(&serialize(&state)), Some(state.clone()));
        assert_eq!(
            state.windows[0].tabs[0]
                .split
                .first_leaf_resume()
                .map(|resume| resume.argv[0].clone()),
            Some("claude".to_string())
        );
    }

    #[test]
    fn a_leaf_without_a_resume_command_writes_no_resume_key() {
        let text = serialize(&resumed_session(None));
        assert!(!text.contains("\"resume\""), "{text}");
    }

    #[test]
    fn a_malformed_resume_command_is_dropped_alone() {
        let leaf = |resume: &str| {
            format!(
                r#"{{"version":4,"focused_window":0,"windows":[{{"frame":null,"focused_tab":0,
                "tabs":[{{"focused_leaf":0,"title":null,
                "split":{{"type":"leaf","cwd":"/a","remote":null,"scrollback":null,"resume":{resume}}}}}]}}]}}"#
            )
        };
        for bad in [
            r#"{"argv":[],"cwd":null}"#,
            r#"{"argv":["claude",1],"cwd":null}"#,
            r#"{"argv":"claude","cwd":null}"#,
            r#"{"cwd":"/a"}"#,
            r#"{"argv":["claude"],"cwd":7}"#,
        ] {
            let parsed = parse(&leaf(bad)).expect("the session still parses");
            assert!(
                matches!(
                    &parsed.windows[0].tabs[0].split,
                    PaneNode::Leaf { resume: None, cwd: Some(cwd), .. } if cwd == "/a"
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_saved_session_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("noa-session-mode-{}", std::process::id()));
        let path = dir.join("noa").join("session.json");
        save(&path, &sample()).expect("save must succeed");
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_session_read_for_restore_keeps_no_resume_command_on_disk() {
        let dir = std::env::temp_dir().join(format!("noa-session-resume-{}", std::process::id()));
        let path = dir.join("noa").join("session.json");
        let state = resumed_session(Some(ResumeCommand {
            argv: vec!["claude".to_string()],
            cwd: None,
        }));
        save(&path, &state).expect("save must succeed");
        let restored = load(&path);
        forget_resume_commands(&path, restored.as_ref().unwrap()).expect("rewrite must succeed");
        let on_disk = load(&path);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(restored, Some(state));
        assert_eq!(
            on_disk.map(|state| state.windows[0].tabs[0].split.first_leaf_resume()),
            Some(None)
        );
    }
}
