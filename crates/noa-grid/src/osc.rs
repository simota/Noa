//! OSC terminal state handled by the grid layer.

use noa_core::{DEFAULT_BG, DEFAULT_CURSOR, DEFAULT_FG, Rgb, xterm_palette};

const MAX_COLOR_OSC_BYTES: usize = 4096;
const DEFAULT_OSC52_MAX_DECODED_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Osc52Policy {
    pub allow_write: bool,
    pub allow_read: bool,
    pub max_decoded_bytes: usize,
}

/// A parsed OSC 8, borrowing the sequence's bytes: the registry only copies
/// a link it hasn't seen (see `Terminal::intern_hyperlink`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HyperlinkOsc<'a> {
    Start { uri: &'a str, id: Option<&'a str> },
    End,
    Malformed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CwdOsc {
    Set(String),
    /// An empty OSC 7 value (`OSC 7 ; ST`): resets `Terminal.cwd` to `None`
    /// rather than leaving it untouched like a malformed sequence (REQ-OSC-1).
    Reset,
    Malformed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShellIntegrationOscKind {
    PromptStart,
    InputStart,
    CommandStart,
    CommandEnd,
}

/// Kitty's OSC 133;A `click_events` option: a click in the prompt is sent to
/// the shell as an SGR left press, with the row counted from the top of the
/// viewport (`1`) or from the prompt's first row (`2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromptClickEvents {
    Absolute,
    Relative,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ShellIntegrationOsc {
    Mark {
        kind: ShellIntegrationOscKind,
        exit_status: Option<i32>,
        click_events: Option<PromptClickEvents>,
        /// 133;A with `k=c` or `k=s`: a continuation of the prompt above.
        continuation: bool,
    },
    Malformed,
}

impl Default for Osc52Policy {
    fn default() -> Self {
        Self {
            allow_write: true,
            allow_read: false,
            max_decoded_bytes: DEFAULT_OSC52_MAX_DECODED_BYTES,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TerminalColors {
    base_fg: Rgb,
    base_bg: Rgb,
    base_cursor: Rgb,
    base_palette: [Rgb; 256],
    palette: [Option<Rgb>; 256],
    default_fg: Option<Rgb>,
    default_bg: Option<Rgb>,
    cursor: Option<Rgb>,
}

impl Default for TerminalColors {
    fn default() -> Self {
        Self {
            base_fg: DEFAULT_FG,
            base_bg: DEFAULT_BG,
            base_cursor: DEFAULT_CURSOR,
            base_palette: xterm_palette(),
            palette: [None; 256],
            default_fg: None,
            default_bg: None,
            cursor: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerColors {
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub palette: Box<[Rgb; 256]>,
}

impl TerminalColors {
    pub fn base_default_fg(&self) -> Rgb {
        self.base_fg
    }

    pub fn base_default_bg(&self) -> Rgb {
        self.base_bg
    }

    pub fn base_cursor(&self) -> Rgb {
        self.base_cursor
    }

    pub fn base_palette(&self, index: u8) -> Rgb {
        self.base_palette[index as usize]
    }

    pub fn palette(&self, index: u8) -> Option<Rgb> {
        self.palette[index as usize]
    }

    pub fn default_fg(&self) -> Option<Rgb> {
        self.default_fg
    }

    pub fn default_bg(&self) -> Option<Rgb> {
        self.default_bg
    }

    pub fn cursor(&self) -> Option<Rgb> {
        self.cursor
    }

    pub fn set_base_colors(
        &mut self,
        default_fg: Rgb,
        default_bg: Rgb,
        cursor: Rgb,
        palette: [Rgb; 256],
    ) {
        self.base_fg = default_fg;
        self.base_bg = default_bg;
        self.base_cursor = cursor;
        self.base_palette = palette;
    }

    pub fn set_palette(&mut self, index: u8, rgb: Rgb) {
        self.palette[index as usize] = Some(rgb);
    }

    pub fn reset_palette(&mut self, index: u8) {
        self.palette[index as usize] = None;
    }

    pub fn reset_all_palette(&mut self) {
        self.palette.fill(None);
    }

    pub fn reset_dynamic_overrides(&mut self) {
        self.palette.fill(None);
        self.default_fg = None;
        self.default_bg = None;
        self.cursor = None;
    }

    pub fn set_default_fg(&mut self, rgb: Rgb) {
        self.default_fg = Some(rgb);
    }

    pub fn set_default_bg(&mut self, rgb: Rgb) {
        self.default_bg = Some(rgb);
    }

    pub fn set_cursor(&mut self, rgb: Rgb) {
        self.cursor = Some(rgb);
    }

    pub fn reset_default_fg(&mut self) {
        self.default_fg = None;
    }

    pub fn reset_default_bg(&mut self) {
        self.default_bg = None;
    }

    pub fn reset_cursor(&mut self) {
        self.cursor = None;
    }

    fn query_palette(&self, index: u8, answers: Option<&AnswerColors>) -> Rgb {
        self.palette(index).unwrap_or_else(|| {
            answers.map_or_else(
                || self.base_palette(index),
                |answers| answers.palette[usize::from(index)],
            )
        })
    }

    fn query_default_fg(&self, answers: Option<&AnswerColors>) -> Rgb {
        let base = answers.map_or(self.base_fg, |answers| answers.foreground);
        self.default_fg.unwrap_or(base)
    }

    pub(crate) fn query_default_bg(&self, answers: Option<&AnswerColors>) -> Rgb {
        let base = answers.map_or(self.base_bg, |answers| answers.background);
        self.default_bg.unwrap_or(base)
    }

    fn query_cursor(&self, answers: Option<&AnswerColors>) -> Rgb {
        let base = answers.map_or(self.base_cursor, |answers| answers.cursor);
        self.cursor.unwrap_or(base)
    }
}

#[derive(Clone, Copy)]
enum ColorSlot {
    DefaultFg,
    DefaultBg,
    Cursor,
}

/// Handle OSC 4/10/11/12 color set/query and OSC 104/110/111/112 reset forms.
///
/// Returns true when `data` names a color OSC command, even if individual
/// arguments are rejected.
pub(crate) fn handle_color_osc(
    data: &[u8],
    colors: &mut TerminalColors,
    answers: Option<&AnswerColors>,
    pending_writes: &mut Vec<u8>,
) -> bool {
    if data.len() > MAX_COLOR_OSC_BYTES || !data.iter().all(|b| (0x20..=0x7e).contains(b)) {
        return false;
    }

    let parts: Vec<&[u8]> = data.split(|&b| b == b';').collect();
    let Some((&code, params)) = parts.split_first() else {
        return false;
    };

    match code {
        b"4" => {
            handle_palette(params, colors, answers, pending_writes);
            true
        }
        b"10" => {
            handle_single_color(b"10", params, colors, answers, pending_writes);
            true
        }
        b"11" => {
            handle_single_color(b"11", params, colors, answers, pending_writes);
            true
        }
        b"12" => {
            handle_single_color(b"12", params, colors, answers, pending_writes);
            true
        }
        b"104" => {
            handle_palette_reset(params, colors);
            true
        }
        b"110" => {
            if params.is_empty() {
                colors.reset_default_fg();
            }
            true
        }
        b"111" => {
            if params.is_empty() {
                colors.reset_default_bg();
            }
            true
        }
        b"112" => {
            if params.is_empty() {
                colors.reset_cursor();
            }
            true
        }
        _ => false,
    }
}

/// Handle OSC 52 clipboard read/write. Returns true for any OSC 52 payload,
/// even when the policy rejects the request.
pub(crate) fn handle_clipboard_osc(
    data: &[u8],
    policy: &Osc52Policy,
    pending_clipboard_writes: &mut Vec<String>,
    pending_clipboard_reads: &mut Vec<String>,
) -> bool {
    let Some(rest) = data.strip_prefix(b"52;") else {
        return false;
    };
    if !rest.iter().all(|b| (0x20..=0x7e).contains(b)) {
        return true;
    }

    let Some(separator) = rest.iter().position(|&b| b == b';') else {
        return true;
    };
    let target = &rest[..separator];
    let payload = &rest[separator + 1..];
    let Some(kind) = osc52_clipboard_kind(target) else {
        return true;
    };

    if payload == b"?" {
        // The grid can't read the system clipboard synchronously; queue a
        // request for the app layer to fulfill (and possibly prompt for).
        if policy.allow_read {
            pending_clipboard_reads.push((kind as char).to_string());
        }
        return true;
    }

    if !policy.allow_write {
        return true;
    }
    let Some(decoded) = decode_base64_limited(payload, policy.max_decoded_bytes) else {
        return true;
    };
    let Ok(text) = String::from_utf8(decoded) else {
        return true;
    };
    // Last-write-wins: the app layer forwards each queued write as its own
    // pasteboard syscall, and macOS has a single system clipboard (`p`/`s`
    // already converge onto it above), so a flood of writes within one drain
    // batch only needs to keep the final one. Replacing in place instead of
    // pushing keeps the queue at length <= 1 rather than growing unbounded.
    if let Some(last) = pending_clipboard_writes.last_mut() {
        *last = text;
    } else {
        pending_clipboard_writes.push(text);
    }
    true
}

/// Longest OSC 8 URI kept. The registry caps the number of links, but each
/// entry is stored for the life of the terminal, so without a per-URI bound
/// output could pin `HYPERLINK_REGISTRY_CAP` × the longest URI. A longer
/// URI ends any open link, so the text it labels prints as plain text rather
/// than keeping the previous link's target.
pub(crate) const MAX_HYPERLINK_URI_BYTES: usize = 8192;

pub(crate) fn parse_hyperlink_osc(data: &[u8]) -> Option<HyperlinkOsc<'_>> {
    let rest = data.strip_prefix(b"8;")?;
    let Some(separator) = rest.iter().position(|&b| b == b';') else {
        return Some(HyperlinkOsc::Malformed);
    };
    let params = &rest[..separator];
    let uri = &rest[separator + 1..];

    if uri.is_empty() {
        return Some(HyperlinkOsc::End);
    }

    if uri.len() > MAX_HYPERLINK_URI_BYTES {
        return Some(HyperlinkOsc::End);
    }
    let Some(uri) = str_no_controls(uri) else {
        return Some(HyperlinkOsc::Malformed);
    };
    let Some(id) = hyperlink_id(params) else {
        return Some(HyperlinkOsc::Malformed);
    };

    Some(HyperlinkOsc::Start { uri, id })
}

/// A desktop notification requested via OSC 9 or OSC 777. `title` is `None`
/// for OSC 9 (body only); OSC 777's `notify` subcommand carries both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub title: Option<String>,
    pub body: String,
}

/// Explicit, informational agent state. It never authorizes terminal input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    Running,
    Permission,
    Input,
    Finished,
    Error,
}

impl AgentState {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Permission => "approval needed",
            Self::Input => "reply needed",
            Self::Finished => "response ended",
            Self::Error => "error",
        }
    }

    pub const fn needs_attention(self) -> bool {
        matches!(self, Self::Permission | Self::Input | Self::Error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentStatus {
    pub state: AgentState,
    pub detail: String,
    /// What the agent waits on. Set only from an `OSC 7501` blocked report;
    /// `None` for every `OSC 777;noa-agent` (hook) report, so an `Input`
    /// without it is not known to be a question dialog.
    pub blocked: Option<AgentBlock>,
    /// The `app=` of the `OSC 7501` report this came from (`claude-code`,
    /// `codex`, `antigravity`, …); `None` for `OSC 777` reports.
    pub app: Option<String>,
}

/// What an `OSC 7501` blocked report says the agent waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentBlock {
    /// `kind=permission`: an approval prompt.
    Permission,
    /// Any other blocked report except `kind=auth` (`kind=question`, or no
    /// kind): a question that Enter would answer with its first choice.
    Question,
}

impl AgentBlock {
    /// The `Panel.agent.blocked` wire name.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
        }
    }
}

/// Noa extension: `OSC 777;noa-agent;<state>;<detail> ST`.
/// The outer Option distinguishes an invalid report from an explicit clear.
pub(crate) fn parse_agent_status_osc(data: &[u8]) -> Option<Option<AgentStatus>> {
    let rest = std::str::from_utf8(data.strip_prefix(b"777;noa-agent;")?).ok()?;
    let (state, detail) = rest.split_once(';').unwrap_or((rest, ""));
    let state = match state {
        "clear" if detail.is_empty() => return Some(None),
        "running" => AgentState::Running,
        "permission" => AgentState::Permission,
        "input" => AgentState::Input,
        "finished" => AgentState::Finished,
        "error" => AgentState::Error,
        _ => return None,
    };
    let detail = detail
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    Some(Some(AgentStatus {
        state,
        detail,
        blocked: None,
        app: None,
    }))
}

/// One `OSC 7501` (Program Status Protocol) report, as emitted by Claude Code
/// and Codex: `OSC 7501;state=<s>:app=<a>[:id=..][:kind=..][:progress=N]
/// [:title=<b64>][:msg=<b64>] ST`, plus the `OSC 7501;? ST` support probe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProgramStatusOsc {
    Query,
    Working {
        detail: String,
        app: Option<String>,
    },
    Blocked {
        state: AgentState,
        detail: String,
        /// `None` for `kind=auth`, which reads as an error, not a prompt.
        blocked: Option<AgentBlock>,
        app: Option<String>,
    },
    /// The turn ended: `done` (completed) or `error` (failed).
    Ended {
        state: AgentState,
        detail: String,
        app: Option<String>,
    },
    Idle {
        app: Option<String>,
    },
    Clear,
    /// Malformed, an unknown state, or a per-subagent (`id=`) entry: the
    /// session card tracks only the program's own status.
    Ignored,
}

pub(crate) fn parse_program_status_osc(data: &[u8]) -> Option<ProgramStatusOsc> {
    let rest = data.strip_prefix(b"7501;")?;
    if rest.starts_with(b"?") {
        return Some(ProgramStatusOsc::Query);
    }
    let Ok(rest) = std::str::from_utf8(rest) else {
        return Some(ProgramStatusOsc::Ignored);
    };
    let (mut state, mut kind, mut title, mut msg, mut app) = (None, None, None, None, None);
    for field in rest.split(':') {
        let (key, value) = field.split_once('=').unwrap_or((field, ""));
        match key {
            "state" => state = Some(value),
            "app" => app = program_app(value),
            "kind" => kind = Some(value),
            "title" => title = Some(value),
            "msg" => msg = Some(value),
            "id" => return Some(ProgramStatusOsc::Ignored),
            _ => {}
        }
    }
    let detail = || {
        title
            .or(msg)
            .and_then(|b64| decode_base64_limited(b64.as_bytes(), 2048))
            .map(|raw| {
                String::from_utf8_lossy(&raw)
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(160)
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(match state {
        Some("working") => ProgramStatusOsc::Working {
            detail: detail(),
            app,
        },
        Some("blocked") => {
            let (state, blocked) = match kind {
                Some("permission") => (AgentState::Permission, Some(AgentBlock::Permission)),
                Some("auth") => (AgentState::Error, None),
                _ => (AgentState::Input, Some(AgentBlock::Question)),
            };
            ProgramStatusOsc::Blocked {
                state,
                detail: detail(),
                blocked,
                app,
            }
        }
        Some("done") => ProgramStatusOsc::Ended {
            state: AgentState::Finished,
            detail: detail(),
            app,
        },
        Some("error") => ProgramStatusOsc::Ended {
            state: AgentState::Error,
            detail: detail(),
            app,
        },
        Some("idle") => ProgramStatusOsc::Idle { app },
        Some("clear") => ProgramStatusOsc::Clear,
        _ => ProgramStatusOsc::Ignored,
    })
}

/// A usable `app=` value: a short name of letters, digits, `.`, `_` and `-`.
fn program_app(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')))
    .then(|| value.to_string())
}

/// One Program Resume Protocol (rev 0.6) report, parsed but not yet
/// authenticated: the app checks `mac` and `time` against its token.
/// Arrives as `OSC 7577;<body> ST`, or as `OSC 777;noa-resume;<body> ST`
/// from a sender that may only emit OSC 777 (a Claude Code hook's
/// `terminalSequence` allowlist admits OSC 0/1/2/9/99/777 and BEL).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramResumeReport {
    /// The body before `:mac=`, the text the MAC covers.
    pub signed: String,
    /// 64 lowercase hex digits.
    pub mac: String,
    pub pid: u32,
    pub time: u64,
    pub action: ProgramResumeAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramResumeAction {
    Set {
        argv: Vec<String>,
        cwd: Option<String>,
    },
    Clear,
}

const PROGRAM_RESUME_PREFIXES: [&[u8]; 2] = [b"7577;", b"777;noa-resume;"];
const PROGRAM_RESUME_KEYS: [&str; 7] = ["pid", "time", "mac", "argv", "cwd", "clear", "need"];
const PROGRAM_RESUME_MAX_ARGS: usize = 64;
const PROGRAM_RESUME_MAX_DECODED: usize = 2048;

/// Whether `data` is an OSC this terminal reads as a Program Resume report,
/// valid or not, so it is never handled as anything else.
pub(crate) fn is_program_resume_osc(data: &[u8]) -> bool {
    PROGRAM_RESUME_PREFIXES
        .iter()
        .any(|prefix| data.starts_with(prefix))
}

pub(crate) fn parse_program_resume_osc(data: &[u8]) -> Option<ProgramResumeReport> {
    let body = PROGRAM_RESUME_PREFIXES
        .iter()
        .find_map(|prefix| data.strip_prefix(*prefix))?;
    let body = std::str::from_utf8(body).ok()?;
    let (signed, mac) = body.rsplit_once(":mac=")?;
    if mac.len() != 64 || !mac.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for pair in signed.split(':') {
        let (key, value) = pair.split_once('=')?;
        let key_ok = !key.is_empty() && key.bytes().all(|b| b.is_ascii_lowercase());
        let value_ok = value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
        });
        if !key_ok || !value_ok || key == "mac" || fields.iter().any(|(seen, _)| *seen == key) {
            return None;
        }
        fields.push((key, value));
    }
    let field = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| *value)
    };
    if let Some(need) = field("need")
        && !need
            .split(',')
            .all(|key| PROGRAM_RESUME_KEYS.contains(&key))
    {
        return None;
    }
    let decimal = |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    let pid = field("pid")
        .filter(|pid| decimal(pid) && !pid.starts_with('0'))
        .and_then(|pid| pid.parse::<u32>().ok())?;
    let time = field("time")
        .filter(|time| decimal(time))
        .and_then(|time| time.parse::<u64>().ok())?;
    let cwd = match field("cwd") {
        Some(cwd) => Some(decode_resume_text(cwd).filter(|cwd| cwd.starts_with('/'))?),
        None => None,
    };
    let action = match (field("argv"), field("clear")) {
        (Some(argv), None) => ProgramResumeAction::Set {
            argv: parse_resume_argv(argv)?,
            cwd,
        },
        (None, Some("1")) => ProgramResumeAction::Clear,
        _ => return None,
    };
    Some(ProgramResumeReport {
        signed: signed.to_string(),
        mac: mac.to_string(),
        pid,
        time,
        action,
    })
}

/// The program is a bare command name (looked up on `PATH` at resume) or an
/// absolute path; a relative path is refused.
fn parse_resume_argv(value: &str) -> Option<Vec<String>> {
    let argv = value
        .split(',')
        .map(decode_resume_text)
        .collect::<Option<Vec<_>>>()?;
    let program = argv.first()?;
    let program_ok = if program.starts_with('/') {
        true
    } else {
        !program.is_empty() && !program.starts_with('-') && !program.contains('/')
    };
    (program_ok && argv.len() <= PROGRAM_RESUME_MAX_ARGS).then_some(argv)
}

fn decode_resume_text(value: &str) -> Option<String> {
    let raw = decode_base64_limited(value.as_bytes(), PROGRAM_RESUME_MAX_DECODED)?;
    let text = String::from_utf8(raw).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

/// A validated determinate progress percentage reported by `OSC 9;4`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgressValue(u8);

impl ProgressValue {
    pub const fn new(value: u8) -> Option<Self> {
        if value <= 100 {
            Some(Self(value))
        } else {
            None
        }
    }

    pub const fn get(self) -> u8 {
        self.0
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let value = std::str::from_utf8(bytes).ok()?.parse::<u8>().ok()?;
        Self::new(value)
    }
}

/// Current task progress published by a terminal application via `OSC 9;4`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalProgress {
    Normal(ProgressValue),
    Error(Option<ProgressValue>),
    Indeterminate,
    /// ConEmu names wire state 4 "paused"; Microsoft Terminal displays the
    /// same state as "Warning". Keep the origin protocol's semantic name.
    Paused(Option<ProgressValue>),
}

impl TerminalProgress {
    pub const fn value(self) -> Option<ProgressValue> {
        match self {
            Self::Normal(value) => Some(value),
            Self::Error(value) | Self::Paused(value) => value,
            Self::Indeterminate => None,
        }
    }
}

/// A change to task progress. `Clear` distinguishes an explicit removal from
/// the absence of any report since the last drain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressUpdate {
    Clear,
    Set(TerminalProgress),
}

/// The last one-shot visual cue reached while processing task progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressCue {
    Complete,
    Error,
}

fn parse_optional_progress_value(value: Option<&[u8]>) -> Option<Option<ProgressValue>> {
    match value {
        None | Some(b"") => Some(None),
        Some(value) => ProgressValue::parse(value).map(Some),
    }
}

pub(crate) fn parse_progress_osc(data: &[u8]) -> Option<ProgressUpdate> {
    let rest = data.strip_prefix(b"9;4;")?;
    let mut fields = rest.split(|byte| *byte == b';');
    let state = fields.next()?;
    let value = fields.next();
    if fields.next().is_some() {
        return None;
    }

    match state {
        b"0" if value
            .is_none_or(|value| value.is_empty() || ProgressValue::parse(value).is_some()) =>
        {
            Some(ProgressUpdate::Clear)
        }
        b"1" => Some(ProgressUpdate::Set(TerminalProgress::Normal(
            ProgressValue::parse(value?)?,
        ))),
        b"2" => Some(ProgressUpdate::Set(TerminalProgress::Error(
            parse_optional_progress_value(value)?,
        ))),
        b"3" if value
            .is_none_or(|value| value.is_empty() || ProgressValue::parse(value).is_some()) =>
        {
            Some(ProgressUpdate::Set(TerminalProgress::Indeterminate))
        }
        b"4" => Some(ProgressUpdate::Set(TerminalProgress::Paused(
            parse_optional_progress_value(value)?,
        ))),
        _ => None,
    }
}

/// Parse OSC 9 (`9;<body>`) and OSC 777 (`777;notify;<title>;<body>`) desktop
/// notification requests. Returns `None` when `data` is neither, when the body
/// is empty, or when OSC 777's subcommand isn't `notify`. OSC 9's body is taken
/// whole (any `;` it contains is part of the body, iTerm2/kitty compatible);
/// OSC 777 splits only on the first `;` after the title, so its body may too.
pub(crate) fn parse_notification_osc(data: &[u8]) -> Option<Notification> {
    if let Some(body) = data.strip_prefix(b"9;") {
        if body.is_empty() {
            return None;
        }
        // `OSC 9;4;<state>;<pct> ST` is the ConEmu/Windows Terminal progress
        // report, not a desktop notification. The dedicated progress parser
        // handles valid reports; malformed reports are still never surfaced as
        // user-authored notification text.
        // Only the exact `9;4;` form is a progress report; `9;4x…` and a bare
        // `9;4` stay ordinary notifications.
        if body.starts_with(b"4;") {
            return None;
        }
        return Some(Notification {
            title: None,
            body: String::from_utf8_lossy(body).into_owned(),
        });
    }

    let rest = data.strip_prefix(b"777;")?;
    // Only the `notify` subcommand is supported; every other one is ignored.
    let after = rest.strip_prefix(b"notify;")?;
    let sep = after.iter().position(|&b| b == b';')?;
    let title = &after[..sep];
    let body = &after[sep + 1..];
    if body.is_empty() {
        return None;
    }
    Some(Notification {
        title: Some(String::from_utf8_lossy(title).into_owned()),
        body: String::from_utf8_lossy(body).into_owned(),
    })
}

pub(crate) fn parse_cwd_osc(data: &[u8]) -> Option<CwdOsc> {
    let uri = data.strip_prefix(b"7;")?;
    if uri.is_empty() {
        return Some(CwdOsc::Reset);
    }
    let Some(uri) = utf8_no_controls(uri) else {
        return Some(CwdOsc::Malformed);
    };
    // `kitty-shell-cwd://<host>/<path>` (REQ-OSC-3): the host is validated
    // through the same `host_is_local` gate as `file://` below (REQ-OSC-2),
    // but the path is taken raw with no percent-decoding — kitty's own
    // semantics for this scheme, unlike `file://`.
    let Some((host, path)) = parse_kitty_shell_cwd_path(&uri).or_else(|| parse_file_uri_path(&uri))
    else {
        return Some(CwdOsc::Malformed);
    };
    if !host_is_local(host) {
        // Anti-spoofing (REQ-OSC-2): a non-local host (e.g. an SSH remote)
        // is ignored, leaving `Terminal.cwd` at its previous value — same
        // observable effect as `Malformed`, so no dedicated variant.
        return Some(CwdOsc::Malformed);
    }
    Some(CwdOsc::Set(path))
}

/// Case-insensitive OSC 7 hostname check (REQ-OSC-2): accepts a match on
/// either side's full string or first dot-separated label, so `sg-h-0001`,
/// `SG-H-0001.local`, and an FQDN all match a machine named `SG-H-0001`.
/// Pure with respect to `local_hostname` so tests don't depend on the actual
/// machine name; [`host_is_local`] is the thin caller that supplies it.
pub(crate) fn hostname_matches_local(host: &str, local_hostname: &str) -> bool {
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let host_label = host.split('.').next().unwrap_or(host);
    let local_label = local_hostname.split('.').next().unwrap_or(local_hostname);
    // Deliberately loose: accepts any FQDN/short-name mixture of the same
    // machine name; fail-toward-accept protects the shipped sidebar cwd
    // pipeline (spec REQ-OSC-2).
    host_label.eq_ignore_ascii_case(local_label)
}

fn host_is_local(host: &str) -> bool {
    match local_hostnames() {
        Some(locals) => hostname_matches_any_local(host, locals.iter().map(String::as_str)),
        // Fail open (REQ-OSC-2): a false accept only risks showing a stale
        // proxy icon, while a false reject would break the shipped sidebar
        // cwd feature on a machine where hostname resolution is unavailable.
        None => true,
    }
}

/// [`hostname_matches_local`] against every name this machine has gone by
/// during the process lifetime (see [`local_hostnames`]). Pure, for tests.
pub(crate) fn hostname_matches_any_local<'a>(
    host: &str,
    local_hostnames: impl IntoIterator<Item = &'a str>,
) -> bool {
    let mut locals = local_hostnames.into_iter().peekable();
    if locals.peek().is_none() {
        return hostname_matches_local(host, "");
    }
    locals.any(|local| hostname_matches_local(host, local))
}

/// Upper bound on remembered local hostnames (see [`local_hostnames`]).
/// Well above the handful of names a laptop cycles through in one session,
/// and small enough that the per-OSC-7 scan is free.
const OBSERVED_HOSTNAMES_CAP: usize = 8;

/// Every hostname this process has seen `gethostname(2)` return, most
/// recently observed last, bounded by [`OBSERVED_HOSTNAMES_CAP`] (least
/// recently observed evicted).
///
/// The hostname is *not* fixed for the process lifetime: macOS rewrites it on
/// every network change (DHCP/reverse-DNS name while online, `<name>.local`
/// while offline), and a shell's `$HOST` is frozen at *its* startup. So a
/// single cached value rejects every OSC 7 from shells started after a
/// network change (or, if queried fresh each time, from shells started before
/// one), silently breaking new-tab cwd inheritance. Re-querying on each OSC 7
/// is a cheap sysctl, and keeping every name observed accepts both shells that
/// predate and shells that postdate a change — fail-toward-accept, as the
/// REQ-OSC-2 gate intends.
fn local_hostnames() -> Option<Vec<String>> {
    static OBSERVED: std::sync::Mutex<std::collections::VecDeque<String>> =
        std::sync::Mutex::new(std::collections::VecDeque::new());
    let current = query_local_hostname()?;
    let mut observed = OBSERVED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // LRU: a re-observed name moves to the back, so a name the machine keeps
    // returning to is never the one evicted when the cap is hit.
    if let Some(pos) = observed.iter().position(|seen| *seen == current) {
        observed.remove(pos);
    } else if observed.len() == OBSERVED_HOSTNAMES_CAP {
        observed.pop_front();
    }
    observed.push_back(current);
    Some(observed.iter().cloned().collect())
}

fn query_local_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is a valid, correctly-sized buffer for POSIX
    // `gethostname(2)`; the call never writes past `buf.len()`.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0)?;
    std::str::from_utf8(&buf[..end]).ok().map(str::to_owned)
}

/// Parses `kitty-shell-cwd://<host>/<path>` (including the empty-host
/// `kitty-shell-cwd:///path` form). The path is returned raw — kitty
/// semantics, no percent-decoding — unlike [`parse_file_uri_path`].
fn parse_kitty_shell_cwd_path(uri: &str) -> Option<(&str, String)> {
    let rest = uri.strip_prefix("kitty-shell-cwd://")?;
    let path_start = rest.find('/')?;
    let host = &rest[..path_start];
    let path = &rest[path_start..];
    validate_path(path.to_owned()).map(|path| (host, path))
}

pub(crate) fn parse_shell_integration_osc(data: &[u8]) -> Option<ShellIntegrationOsc> {
    let rest = data.strip_prefix(b"133;")?;
    if !rest.iter().all(|b| (0x20..=0x7e).contains(b)) {
        return Some(ShellIntegrationOsc::Malformed);
    }

    let (action, options) = match rest.iter().position(|&b| b == b';') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, &b""[..]),
    };
    let kind = match action {
        b"A" => ShellIntegrationOscKind::PromptStart,
        b"B" => ShellIntegrationOscKind::InputStart,
        b"C" => ShellIntegrationOscKind::CommandStart,
        b"D" => ShellIntegrationOscKind::CommandEnd,
        _ => return Some(ShellIntegrationOsc::Malformed),
    };
    // Options are `;`-separated; unknown or malformed ones are ignored, as
    // the semantic-prompts spec asks (Ghostty's `Option.read`). 133;D's
    // first field is the exit status.
    let exit_status = match kind {
        ShellIntegrationOscKind::CommandEnd => options
            .split(|&b| b == b';')
            .next()
            .and_then(parse_i32_ascii),
        _ => None,
    };
    let click_events = match kind {
        ShellIntegrationOscKind::PromptStart => {
            match shell_integration_option(options, b"click_events") {
                Some(b"1") => Some(PromptClickEvents::Absolute),
                Some(b"2") => Some(PromptClickEvents::Relative),
                _ => None,
            }
        }
        _ => None,
    };
    let continuation = kind == ShellIntegrationOscKind::PromptStart
        && matches!(shell_integration_option(options, b"k"), Some(b"c" | b"s"));

    Some(ShellIntegrationOsc::Mark {
        kind,
        exit_status,
        click_events,
        continuation,
    })
}

/// The value of the first `key=value` option named `key`.
fn shell_integration_option<'a>(options: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    options.split(|&b| b == b';').find_map(|option| {
        let (name, value) = option.split_at(option.iter().position(|&b| b == b'=')?);
        (name == key).then_some(&value[1..])
    })
}

fn hyperlink_id(params: &[u8]) -> Option<Option<&str>> {
    if !params.iter().all(|b| (0x20..=0x7e).contains(b)) {
        return None;
    }
    for param in params.split(|&b| b == b':') {
        let Some(id) = param.strip_prefix(b"id=") else {
            continue;
        };
        if id.is_empty() {
            return None;
        }
        return str_no_controls(id).map(Some);
    }
    Some(None)
}

/// The absolute path of an OSC 8 `file://` hyperlink, when its host is this
/// machine under the same loose match OSC 7 uses; `None` for any other URI.
pub fn local_file_uri_path(uri: &str) -> Option<String> {
    let (host, path) = parse_file_uri_path(uri)?;
    host_is_local(host).then_some(path)
}

pub fn file_uri_path_on(uri: &str, hostname: &str) -> Option<String> {
    let (host, path) = parse_file_uri_path(uri)?;
    hostname_matches_local(host, hostname).then_some(path)
}

fn parse_file_uri_path(uri: &str) -> Option<(&str, String)> {
    let rest = uri.strip_prefix("file://")?;
    let path_start = rest.find('/')?;
    let host = &rest[..path_start];
    // Only the path component: `?query` / `#fragment` (e.g. `#L10`) are not
    // part of the file name; a literal `?` / `#` in one arrives as `%3F` / `%23`.
    let path = rest[path_start..]
        .split(['?', '#'])
        .next()
        .unwrap_or_default();
    let decoded = percent_decode_utf8(path)?;
    validate_path(decoded).map(|path| (host, path))
}

/// Shared tail validation for both `file://` and `kitty-shell-cwd://` paths:
/// must be absolute and free of control characters.
fn validate_path(path: String) -> Option<String> {
    if path.starts_with('/') && !path.chars().any(char::is_control) {
        Some(path)
    } else {
        None
    }
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = percent_hex_value(bytes[i + 1])?;
            let lo = percent_hex_value(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn percent_hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_i32_ascii(bytes: &[u8]) -> Option<i32> {
    let s = std::str::from_utf8(bytes).ok()?;
    s.parse().ok()
}

fn utf8_no_controls(bytes: &[u8]) -> Option<String> {
    str_no_controls(bytes).map(str::to_owned)
}

/// [`utf8_no_controls`] without the copy, for callers that may not keep it.
fn str_no_controls(bytes: &[u8]) -> Option<&str> {
    // Validate and screen the borrowed bytes before anything is copied, so
    // rejected payloads never allocate. `char::is_control` is exactly the Cc
    // category (U+0000-U+001F, U+007F-U+009F): an all-printable-ASCII payload
    // (the common URI/title/path case) is decided bytewise, and anything else
    // falls back to the per-char check.
    let s = std::str::from_utf8(bytes).ok()?;
    let printable_ascii = s.bytes().all(|b| (0x20..0x7f).contains(&b));
    if !printable_ascii && s.chars().any(char::is_control) {
        None
    } else {
        Some(s)
    }
}

/// The selection kind an OSC 52 target list addresses, to echo in a read
/// reply. There is only one system clipboard on macOS, so the primary (`p`)
/// and secondary (`s`) selections map onto it rather than being ignored
/// (matching Ghostty's fallback). An empty target defaults to `c` (xterm's
/// `s0` default collapses to the same clipboard here).
fn osc52_clipboard_kind(target: &[u8]) -> Option<u8> {
    if target.is_empty() {
        return Some(b'c');
    }
    target
        .iter()
        .copied()
        .find(|b| matches!(b, b'c' | b'p' | b's'))
}

/// Build a full `OSC 52` reply (`ESC ] 52 ; <target> ; <base64(raw)> ST`)
/// for an accepted clipboard read, base64-encoding `raw`.
pub(crate) fn osc52_reply_bytes(target: &[u8], raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(16 + raw.len() * 4 / 3 + 4);
    out.extend_from_slice(b"\x1b]52;");
    out.extend_from_slice(target);
    out.push(b';');
    encode_base64(raw, &mut out);
    out.extend_from_slice(b"\x1b\\");
    out
}

const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 (RFC 4648, with `=` padding), appended to `out`.
pub(crate) fn encode_base64(input: &[u8], out: &mut Vec<u8>) {
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied();
        let b2 = chunk.get(2).copied();
        let n = ((b0 as u32) << 16) | ((b1.unwrap_or(0) as u32) << 8) | b2.unwrap_or(0) as u32;
        out.push(BASE64_ALPHABET[(n >> 18) as usize & 0x3f]);
        out.push(BASE64_ALPHABET[(n >> 12) as usize & 0x3f]);
        out.push(if b1.is_some() {
            BASE64_ALPHABET[(n >> 6) as usize & 0x3f]
        } else {
            b'='
        });
        out.push(if b2.is_some() {
            BASE64_ALPHABET[n as usize & 0x3f]
        } else {
            b'='
        });
    }
}

/// Each base64 symbol's value; `0xff` for every other byte.
const BASE64_VALUES: [u8; 256] = {
    let mut values = [0xff; 256];
    let mut i = 0;
    while i < BASE64_ALPHABET.len() {
        values[BASE64_ALPHABET[i] as usize] = i as u8;
        i += 1;
    }
    values
};

pub(crate) fn decode_base64_limited(input: &[u8], max_decoded_bytes: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let mut quartet = [0u8; 4];
    let mut quartet_len = 0;
    let mut saw_padding = false;

    let mut rest = input;
    while let Some((&b, tail)) = rest.split_first() {
        // Whole groups of plain symbols decode in one step; whitespace,
        // padding and a group split across those take the byte path below.
        if quartet_len == 0 && !saw_padding {
            let (groups, _) = rest.as_chunks::<4>();
            let plain = groups
                .iter()
                .take_while(|group| group.iter().all(|&b| BASE64_VALUES[b as usize] < 64))
                .count();
            if plain > 0 {
                let decoded = out.len() + plain * 3;
                if decoded > max_decoded_bytes {
                    return None;
                }
                out.reserve(plain * 3);
                for group in &groups[..plain] {
                    let [a, b, c, d] = group.map(|b| BASE64_VALUES[b as usize]);
                    out.extend_from_slice(&[
                        (a << 2) | (b >> 4),
                        (b << 4) | (c >> 2),
                        (c << 6) | d,
                    ]);
                }
                rest = &rest[plain * 4..];
                continue;
            }
        }
        rest = tail;
        if b.is_ascii_whitespace() {
            continue;
        }
        let value = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                saw_padding = true;
                64
            }
            _ => return None,
        };
        if saw_padding && value != 64 {
            return None;
        }
        quartet[quartet_len] = value;
        quartet_len += 1;
        if quartet_len == 4 {
            push_decoded_quartet(&quartet, &mut out)?;
            if out.len() > max_decoded_bytes {
                return None;
            }
            quartet_len = 0;
        }
    }

    // Accept an unpadded final group (some OSC 52 emitters omit `=` padding)
    // by treating the missing symbols as padding.
    match quartet_len {
        0 => {}
        1 => return None,
        n => {
            quartet[n..].fill(64);
            push_decoded_quartet(&quartet, &mut out)?;
            if out.len() > max_decoded_bytes {
                return None;
            }
        }
    }
    Some(out)
}

fn push_decoded_quartet(q: &[u8; 4], out: &mut Vec<u8>) -> Option<()> {
    if q[0] == 64 || q[1] == 64 {
        return None;
    }
    out.push((q[0] << 2) | (q[1] >> 4));
    match (q[2], q[3]) {
        (64, 64) => {}
        (64, _) => return None,
        (c, 64) => out.push((q[1] << 4) | (c >> 2)),
        (c, d) => {
            out.push((q[1] << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }
    Some(())
}

fn handle_palette(
    params: &[&[u8]],
    colors: &mut TerminalColors,
    answers: Option<&AnswerColors>,
    pending_writes: &mut Vec<u8>,
) {
    let mut i = 0;
    while i + 1 < params.len() {
        let Some(index) = parse_palette_index(params[i]) else {
            i += 2;
            continue;
        };
        let spec = params[i + 1];
        if spec == b"?" {
            push_palette_reply(pending_writes, index, colors.query_palette(index, answers));
        } else if let Some(rgb) = parse_color_spec(spec) {
            colors.set_palette(index, rgb);
        }
        i += 2;
    }
}

fn handle_palette_reset(params: &[&[u8]], colors: &mut TerminalColors) {
    if params.is_empty() || params.iter().all(|p| p.is_empty()) {
        colors.reset_all_palette();
        return;
    }

    for param in params {
        if let Some(index) = parse_palette_index(param) {
            colors.reset_palette(index);
        }
    }
}

/// OSC 10/11/12. Each further parameter applies to the next dynamic colour
/// (xterm ctlseqs: `OSC 10 ; ? ; ? ST` queries the foreground and the
/// background); noa has the foreground, background and cursor colours, so
/// parameters past the cursor colour are ignored.
fn handle_single_color(
    code: &'static [u8],
    params: &[&[u8]],
    colors: &mut TerminalColors,
    answers: Option<&AnswerColors>,
    pending_writes: &mut Vec<u8>,
) {
    const SLOTS: [(&[u8], ColorSlot); 3] = [
        (b"10", ColorSlot::DefaultFg),
        (b"11", ColorSlot::DefaultBg),
        (b"12", ColorSlot::Cursor),
    ];
    let Some(first) = SLOTS.iter().position(|(c, _)| *c == code) else {
        return;
    };
    for (&value, &(code, slot)) in params.iter().zip(&SLOTS[first..]) {
        if value == b"?" {
            let rgb = match slot {
                ColorSlot::DefaultFg => colors.query_default_fg(answers),
                ColorSlot::DefaultBg => colors.query_default_bg(answers),
                ColorSlot::Cursor => colors.query_cursor(answers),
            };
            push_single_color_reply(pending_writes, code, rgb);
            continue;
        }
        let Some(rgb) = parse_color_spec(value) else {
            continue;
        };
        match slot {
            ColorSlot::DefaultFg => colors.set_default_fg(rgb),
            ColorSlot::DefaultBg => colors.set_default_bg(rgb),
            ColorSlot::Cursor => colors.set_cursor(rgb),
        }
    }
}

fn parse_palette_index(bytes: &[u8]) -> Option<u8> {
    if bytes.is_empty() || bytes.len() > 3 {
        return None;
    }
    let mut value: u16 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u16::from(b - b'0');
        if value > u16::from(u8::MAX) {
            return None;
        }
    }
    Some(value as u8)
}

/// A colour spec as `XParseColor` reads it (xterm, Ghostty): `rgb:r/g/b`,
/// `#` with 1-4 hex digits per component, or an X11 colour name.
fn parse_color_spec(bytes: &[u8]) -> Option<Rgb> {
    if let Some(hex) = bytes.strip_prefix(b"#") {
        return parse_hash_color(hex);
    }
    if let Some(rest) = bytes.strip_prefix(b"rgb:") {
        return parse_rgb_color(rest);
    }
    noa_core::x11_color(std::str::from_utf8(bytes).ok()?)
}

/// `#RGB`, `#RRGGBB`, `#RRRGGGBBB` or `#RRRRGGGGBBBB`. Unlike `rgb:`, the
/// digits are the high bits of each component, not a scaled value: `#fff`
/// is `f0f0f0` (`XParseColor`).
fn parse_hash_color(hex: &[u8]) -> Option<Rgb> {
    if !matches!(hex.len(), 3 | 6 | 9 | 12) || !hex.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let width = hex.len() / 3;
    let component = |i: usize| -> Option<u8> {
        let digits = &hex[i * width..(i + 1) * width];
        if width == 1 {
            Some(hex_value(digits[0])? << 4)
        } else {
            parse_hex_byte(&digits[..2])
        }
    };
    Some(Rgb::new(component(0)?, component(1)?, component(2)?))
}

fn parse_rgb_color(rest: &[u8]) -> Option<Rgb> {
    let parts: Vec<&[u8]> = rest.split(|&b| b == b'/').collect();
    let [r, g, b] = parts.as_slice() else {
        return None;
    };
    Some(Rgb::new(
        parse_scaled_hex_component(r)?,
        parse_scaled_hex_component(g)?,
        parse_scaled_hex_component(b)?,
    ))
}

fn parse_hex_byte(bytes: &[u8]) -> Option<u8> {
    let [hi, lo] = bytes else {
        return None;
    };
    Some((hex_value(*hi)? << 4) | hex_value(*lo)?)
}

fn parse_scaled_hex_component(bytes: &[u8]) -> Option<u8> {
    if bytes.is_empty() || bytes.len() > 4 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }

    let mut value: u32 = 0;
    for &b in bytes {
        value = (value << 4) | u32::from(hex_value(b)?);
    }

    let max = (1u32 << (bytes.len() * 4)) - 1;
    Some(((value * 255 + max / 2) / max) as u8)
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn push_single_color_reply(pending_writes: &mut Vec<u8>, code: &[u8], rgb: Rgb) {
    pending_writes.extend_from_slice(b"\x1b]");
    pending_writes.extend_from_slice(code);
    pending_writes.push(b';');
    push_rgb_report(pending_writes, rgb);
    pending_writes.extend_from_slice(b"\x1b\\");
}

fn push_palette_reply(pending_writes: &mut Vec<u8>, index: u8, rgb: Rgb) {
    pending_writes.extend_from_slice(b"\x1b]4;");
    pending_writes.extend_from_slice(index.to_string().as_bytes());
    pending_writes.push(b';');
    push_rgb_report(pending_writes, rgb);
    pending_writes.extend_from_slice(b"\x1b\\");
}

fn push_rgb_report(pending_writes: &mut Vec<u8>, rgb: Rgb) {
    pending_writes.extend_from_slice(
        format!(
            "rgb:{:04x}/{:04x}/{:04x}",
            u16::from(rgb.r) * 0x0101,
            u16::from(rgb.g) * 0x0101,
            u16::from(rgb.b) * 0x0101
        )
        .as_bytes(),
    );
}

#[cfg(test)]
mod tests {
    use super::utf8_no_controls;

    /// The pre-allocation fast path must agree with the plain definition
    /// (valid UTF-8 with no `char::is_control` scalar) on every input class:
    /// printable ASCII, C0, DEL, C1 (U+0080-U+009F), other non-ASCII, and
    /// invalid UTF-8.
    #[test]
    fn utf8_no_controls_matches_reference_definition() {
        fn reference(bytes: &[u8]) -> Option<String> {
            let s = String::from_utf8(bytes.to_vec()).ok()?;
            (!s.chars().any(char::is_control)).then_some(s)
        }
        let cases: &[&[u8]] = &[
            b"",
            b"https://example.com/a?b=c#d",
            b" ~",
            b"tab\there",
            b"nl\n",
            b"esc\x1b",
            b"del\x7f",
            b"nul\x00",
            "c1\u{85}".as_bytes(),
            "c1\u{9f}".as_bytes(),
            "a0\u{a0}".as_bytes(),
            "日本語/パス".as_bytes(),
            "emoji 👍".as_bytes(),
            b"\xff",
            b"ok\xc2",
            b"\xc0\x80",
        ];
        for &case in cases {
            assert_eq!(utf8_no_controls(case), reference(case), "{case:?}");
        }
        for b in 0..=0xffu8 {
            assert_eq!(utf8_no_controls(&[b]), reference(&[b]), "{b:#x}");
        }
    }
}
