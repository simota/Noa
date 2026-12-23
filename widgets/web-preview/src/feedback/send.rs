use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use noa_ipc::{
    Attr, Client, ClientError, Panel, Row, Scope, ScopeSet, SendTextOptions, SpanColor, WireId,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::{HandshakeError, Message, WebSocket};

use crate::error::{Error, ErrorCode, Result};
use crate::paths::identity_of;

const SCOPES: [&str; 3] = ["read", "control", "input"];
const AGENTS: [&str; 3] = ["claude", "codex", "agy"];
const SUBMIT_DELAY: Duration = Duration::from_millis(150);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const TAIL_ROWS: u64 = 80;
const REFUSE_SHELL_SINCE: (u64, u64, u64) = (0, 9, 12);

const PASTE: SendTextOptions = SendTextOptions {
    paste: true,
    require_paste_mode: true,
    refuse_shell: true,
};
const KEYS: SendTextOptions = SendTextOptions {
    paste: false,
    require_paste_mode: false,
    refuse_shell: true,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentPane {
    pub id: u64,
    pub instance: String,
    pub kind: String,
    pub name: String,
    pub cwd: String,
    pub here: bool,
    pub refusal: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CourierEvent {
    Panes(Result<Vec<AgentPane>>),
    Sent { pane: u64, result: Result<()> },
}

enum Order {
    List(PathBuf),
    Send(AgentPane, String),
}

pub struct Courier {
    orders: mpsc::Sender<Order>,
    events: mpsc::Receiver<CourierEvent>,
}

impl Courier {
    pub fn start(wake: Arc<dyn Fn() + Send + Sync>) -> Courier {
        Self::over(connect_to_noa, wake)
    }

    fn over<N: Noa>(
        connect: impl Fn() -> Result<N> + Send + 'static,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Courier {
        let (orders, ordered) = mpsc::channel();
        let (happened, events) = mpsc::channel();
        thread::spawn(move || {
            for order in ordered {
                let event = match order {
                    Order::List(identity) => CourierEvent::Panes(
                        connect().and_then(|mut noa| agent_panes(&mut noa, &identity)),
                    ),
                    Order::Send(pane, text) => CourierEvent::Sent {
                        pane: pane.id,
                        result: connect().and_then(|mut noa| deliver(&mut noa, &pane, &text)),
                    },
                };
                if happened.send(event).is_err() {
                    return;
                }
                wake();
            }
        });
        Courier { orders, events }
    }

    pub fn list(&self, identity: &Path) {
        self.order(Order::List(identity.to_owned()));
    }

    pub fn send(&self, pane: &AgentPane, text: String) {
        self.order(Order::Send(pane.clone(), text));
    }

    fn order(&self, order: Order) {
        self.orders
            .send(order)
            .expect("the courier's thread runs as long as its orders can be sent");
    }

    pub fn poll(&self) -> Vec<CourierEvent> {
        self.events.try_iter().collect()
    }
}

trait Noa {
    fn instance(&self) -> &str;
    fn panes(&mut self) -> std::result::Result<Vec<Panel>, ClientError>;
    fn screen_tail(&mut self, pane: u64) -> std::result::Result<Vec<Row>, String>;
    fn send_text(
        &mut self,
        pane: u64,
        text: &str,
        options: SendTextOptions,
    ) -> std::result::Result<(), ClientError>;
    fn pause(&mut self, time: Duration);
}

fn agent_panes(noa: &mut impl Noa, identity: &Path) -> Result<Vec<AgentPane>> {
    let instance = noa.instance().to_owned();
    let panels = noa.panes().map_err(unreadable_panes)?;
    let mut worktrees: HashMap<String, bool> = HashMap::new();
    let mut panes: Vec<AgentPane> = panels
        .iter()
        .filter_map(|panel| {
            let agent = panel.agent.as_ref()?;
            let here = *worktrees.entry(panel.cwd.clone()).or_insert_with(|| {
                identity_of(Path::new(&panel.cwd)).is_ok_and(|worktree| worktree == identity)
            });
            Some(AgentPane {
                id: panel.pane_id.0,
                instance: instance.clone(),
                kind: agent.kind.clone().unwrap_or_default(),
                name: panel.label.clone().unwrap_or_else(|| panel.name.clone()),
                cwd: panel.cwd.clone(),
                here,
                refusal: supported_agent(panel)
                    .and_then(|_| ready(panel))
                    .err()
                    .map(|error| error.message),
            })
        })
        .collect();
    panes.sort_by_key(|pane| !pane.here);
    Ok(panes)
}

fn unreadable_panes(error: ClientError) -> Error {
    Error::new(
        ErrorCode::Unavailable,
        format!("Noa のペインを読めません: {error}"),
    )
}

fn deliver(noa: &mut impl Noa, pane: &AgentPane, text: &str) -> Result<()> {
    if noa.instance() != pane.instance {
        return Err(Error::new(
            ErrorCode::Conflict,
            "Noa が再起動しています。送信先を選び直してください",
        ));
    }
    let panels = noa.panes().map_err(unreadable_panes)?;
    let panel = find(&panels, pane.id)?;
    let agent = supported_agent(panel)?;
    if agent != pane.kind {
        return Err(another_agent(agent));
    }
    ready(panel)?;
    let rows = noa.screen_tail(pane.id).map_err(|reason| {
        Error::new(
            ErrorCode::Unavailable,
            format!("{UNSEEN_INPUT}（{reason}）"),
        )
    })?;
    match input_line(&rows, agent) {
        InputLine::Empty => {}
        InputLine::Draft => {
            return Err(Error::new(
                ErrorCode::Conflict,
                "入力欄に下書きがあります。何も貼り付けていません",
            ));
        }
        InputLine::TakesCommands => {
            return Err(Error::new(
                ErrorCode::Conflict,
                "Claude Code の vim が INSERT モードではありません。何も貼り付けていません",
            ));
        }
        InputLine::Unseen => return Err(Error::new(ErrorCode::Conflict, UNSEEN_INPUT)),
    }

    noa.send_text(pane.id, text, PASTE).map_err(|error| {
        if may_have_arrived(&error) {
            return Error::new(
                ErrorCode::OutcomeUnknown,
                format!(
                    "プロンプトが入力欄に届いた可能性があります。Enter は送っていません。ペインを確認してください（{error}）"
                ),
            );
        }
        Error::new(
            ErrorCode::Conflict,
            format!("ペインが貼り付けを受け付けませんでした。何も貼り付けていません（{error}）"),
        )
    })?;
    noa.pause(SUBMIT_DELAY);
    recheck(noa, pane, agent).map_err(|error| not_submitted(&error))?;
    noa.send_text(pane.id, "\r", KEYS).map_err(|error| {
        if may_have_arrived(&error) {
            return Error::new(
                ErrorCode::OutcomeUnknown,
                format!(
                    "プロンプトは貼り付けましたが、Enter が届いたか確かめられません。ペインを確認してください（{error}）"
                ),
            );
        }
        not_submitted(&error)
    })
}

const UNSEEN_INPUT: &str = "入力欄が空か確かめられません。何も貼り付けていません";

fn recheck(noa: &mut impl Noa, pane: &AgentPane, pasted_into: &str) -> Result<()> {
    let panels = noa.panes().map_err(unreadable_panes)?;
    let panel = find(&panels, pane.id)?;
    let agent = supported_agent(panel)?;
    if agent != pasted_into {
        return Err(another_agent(agent));
    }
    ready(panel)
}

fn not_submitted(reason: &impl std::fmt::Display) -> Error {
    Error::new(
        ErrorCode::Conflict,
        format!("プロンプトは入力欄にありますが、送信していません（{reason}）"),
    )
}

fn may_have_arrived(error: &ClientError) -> bool {
    match error {
        ClientError::Rpc { code, .. } => *code == noa_ipc::ErrorCode::OutcomeUnknown.code(),
        ClientError::InvalidInput(_) => false,
        _ => true,
    }
}

fn find(panels: &[Panel], pane: u64) -> Result<&Panel> {
    panels
        .iter()
        .find(|panel| panel.pane_id.0 == pane)
        .ok_or_else(|| Error::new(ErrorCode::NotFound, "送信先のペインは閉じられています"))
}

fn supported_agent(panel: &Panel) -> Result<&str> {
    if panel.exit.is_some() {
        return Err(Error::new(
            ErrorCode::NotFound,
            "ペインのプログラムは終了しています",
        ));
    }
    panel
        .agent
        .as_ref()
        .and_then(|agent| agent.kind.as_deref())
        .filter(|kind| AGENTS.contains(kind))
        .ok_or_else(|| {
            Error::new(
                ErrorCode::Conflict,
                "claude、codex、agy のどれも動いていません",
            )
        })
}

fn another_agent(agent: &str) -> Error {
    Error::new(
        ErrorCode::Conflict,
        format!("ペインのエージェントが {agent} に替わっています"),
    )
}

fn ready(panel: &Panel) -> Result<()> {
    let agent = panel.agent.as_ref();
    let state = agent.and_then(|agent| agent.state.as_deref());
    let blocked = agent.and_then(|agent| agent.blocked.as_deref());
    let reason = match (state, blocked) {
        (_, Some("question")) => "エージェントが質問への回答を待っています",
        (_, Some(_)) | (Some("permission"), None) => "エージェントが許可を待っています",
        (Some("input" | "finished"), None) => return Ok(()),
        (Some("running"), None) => "エージェントが作業中です",
        (Some("error"), None) => "エージェントがエラーで止まっています",
        (Some(_), None) => "エージェントの状態がわかりません",
        (None, None) => "エージェントがまだ状態を報告していません",
    };
    Err(Error::new(ErrorCode::Conflict, reason))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputLine {
    Empty,
    Draft,
    TakesCommands,
    Unseen,
}

const SHORTEST_EDGE: usize = 20;
const EMPTY_CELL: char = ' ';
const SEPARATORS: [char; 2] = [EMPTY_CELL, '\u{a0}'];
const PROMPT_SIGNS: [char; 3] = ['❯', '>', '›'];
const CHOICE_SIGNS: [char; 8] = ['❯', '>', '›', '▶', '▸', '►', '➤', '→'];
const ANSWERS: [&str; 2] = ["Yes", "No"];
const DIALOG_KEYS: [&str; 2] = ["esc", "enter"];
const DIALOG_HINTS: [&str; 6] = ["tab to ", "space to ", "any key", "y/n", "↑/↓", "↑↓"];
const PASTED_BLOCKS: [&str; 2] = ["[Pasted", "[Image"];
const SHORTCUTS_HINT: &str = "? for shortcuts";
const MODE_HINT: &str = "(shift+tab to cycle)";
const VIM_INSERT: &str = "INSERT";

type EmptyScreen = &'static [Part];

#[derive(Clone, Copy)]
enum Part {
    Blank,
    Edge,
    Input {
        sign: char,
        may_be_bare: bool,
    },
    StatusLine,
    ClaudeMode,
    Footer {
        text: &'static str,
        more_after: Option<&'static str>,
    },
}

const NAME: &str = "{name}";
const PERCENT: &str = "{percent}";

const CLAUDE: &[EmptyScreen] = &[
    &[
        Part::Blank,
        Part::Edge,
        Part::Input {
            sign: '❯',
            may_be_bare: true,
        },
        Part::Edge,
        Part::StatusLine,
        Part::ClaudeMode,
    ],
    &[
        Part::Blank,
        Part::Edge,
        Part::Input {
            sign: '❯',
            may_be_bare: false,
        },
    ],
];
const CODEX: &[EmptyScreen] = &[&[
    Part::Blank,
    Part::Input {
        sign: '›',
        may_be_bare: false,
    },
    Part::Blank,
    Part::Footer {
        text: "  {name} {name} · {name} · Context {percent} left",
        more_after: Some(" · "),
    },
    Part::Footer {
        text: "  ← for agents · ? for shortcuts",
        more_after: Some("  "),
    },
]];
const AGY: &[EmptyScreen] = &[&[
    Part::Edge,
    Part::Input {
        sign: '>',
        may_be_bare: false,
    },
    Part::Edge,
    Part::Footer {
        text: "♊ Idle {name}",
        more_after: None,
    },
]];

fn empty_screens(agent: &str) -> &'static [EmptyScreen] {
    match agent {
        "claude" => CLAUDE,
        "codex" => CODEX,
        "agy" => AGY,
        _ => &[],
    }
}

fn input_line(rows: &[Row], agent: &str) -> InputLine {
    let lines: Vec<Line> = rows.iter().map(Line::of).collect();
    let end = lines
        .iter()
        .rposition(|line| !line.is_blank())
        .map_or(0, |last| last + 1);
    empty_screens(agent)
        .iter()
        .find_map(|screen| input_in(&lines[..end], screen))
        .unwrap_or(InputLine::Unseen)
}

fn input_in(lines: &[Line], screen: EmptyScreen) -> Option<InputLine> {
    let mut above = lines;
    let mut tail = Vec::new();
    for part in screen.iter().rev() {
        if let Part::StatusLine = part {
            let above_status = above
                .iter()
                .rposition(|line| !part.names(line))
                .map_or(0, |at| at + 1);
            let (rest, status) = above.split_at(above_status);
            if fills_one_row_only(status) {
                return None;
            }
            above = rest;
            continue;
        }
        let (line, rest) = above.split_last()?;
        if !part.names(line) {
            return None;
        }
        tail.push((part, line));
        above = rest;
    }
    tail.reverse();
    if !holds_one_frame(above, &tail) {
        return None;
    }
    if tail.iter().any(|(part, line)| part.takes_commands(line)) {
        return Some(InputLine::TakesCommands);
    }
    let input = tail.iter().find_map(|(part, line)| part.input_of(line))?;
    Some(if input.is_untyped() {
        InputLine::Empty
    } else {
        InputLine::Draft
    })
}

fn fills_one_row_only(rows: &[Line]) -> bool {
    rows.iter().filter_map(Line::fill).any(|fill| {
        rows.iter()
            .any(|row| !row.is_blank() && row.drawn().all(|cell| cell.background != Some(fill)))
    })
}

fn holds_one_frame(above: &[Line], tail: &[(&Part, &Line)]) -> bool {
    let edges: Vec<String> = tail
        .iter()
        .filter(|(_, line)| line.is_edge())
        .map(|(_, line)| line.text())
        .collect();
    let another_starts_above = above
        .windows(2)
        .any(|pair| pair[0].is_edge() && pair[1].starts_with_a_sign())
        || (above.last().is_some_and(Line::is_edge) && tail[0].1.is_edge());
    edges.windows(2).all(|pair| pair[0] == pair[1]) && !another_starts_above
}

impl Part {
    fn names(self, line: &Line) -> bool {
        match self {
            Self::Blank => line.is_blank(),
            Self::Edge => line.is_edge(),
            Self::Input { sign, may_be_bare } => line
                .after_sign(sign)
                .is_some_and(|input| may_be_bare || !input.is_blank()),
            Self::StatusLine => !line.is_edge() && !line.belongs_to_a_dialog(),
            Self::ClaudeMode => line.is_claude_mode(),
            Self::Footer { text, more_after } => line.is_footer(text, more_after),
        }
    }

    fn takes_commands(self, line: &Line) -> bool {
        matches!(self, Self::ClaudeMode)
            && vim_mode(&line.text()).is_some_and(|mode| mode != VIM_INSERT)
    }

    fn input_of(self, line: &Line) -> Option<Line> {
        match self {
            Self::Input { sign, .. } => line.after_sign(sign),
            Self::Blank
            | Self::Edge
            | Self::StatusLine
            | Self::ClaudeMode
            | Self::Footer { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    character: char,
    faint: bool,
    inverse: bool,
    background: Option<SpanColor>,
}

#[derive(Clone, Debug)]
struct Line(Vec<Cell>);

impl Line {
    fn of(row: &Row) -> Self {
        let cells = row.spans.iter().flat_map(|span| {
            let has = |attr| {
                span.attrs
                    .as_ref()
                    .is_some_and(|attrs| attrs.contains(&attr))
            };
            let (faint, inverse) = (has(Attr::Faint), has(Attr::Inverse));
            span.text.chars().map(move |character| Cell {
                character,
                faint,
                inverse,
                background: span.bg,
            })
        });
        Self(cells.collect())
    }

    fn text(&self) -> String {
        let text: String = self.0.iter().map(|cell| cell.character).collect();
        text.trim_end_matches(EMPTY_CELL).to_owned()
    }

    fn is_blank(&self) -> bool {
        self.text().is_empty()
    }

    fn drawn(&self) -> impl Iterator<Item = &Cell> {
        self.0.iter().filter(|cell| cell.character != EMPTY_CELL)
    }

    fn fill(&self) -> Option<SpanColor> {
        let fill = self.drawn().next()?.background?;
        self.drawn()
            .all(|cell| cell.background == Some(fill))
            .then_some(fill)
    }

    fn is_edge(&self) -> bool {
        let text = self.text();
        text.chars().count() >= SHORTEST_EDGE && text.chars().all(|character| character == '─')
    }

    fn is_footer(&self, footer: &str, more_after: Option<&str>) -> bool {
        let text = self.text();
        let expected: Vec<&str> = footer.split(' ').collect();
        let end = text
            .match_indices(' ')
            .nth(expected.len() - 1)
            .map_or(text.len(), |(at, _)| at);
        let (drawn, more) = text.split_at(end);
        let words: Vec<&str> = drawn.split(' ').collect();
        let is_drawn = words.len() == expected.len()
            && words
                .iter()
                .zip(expected)
                .all(|(word, expected)| match expected {
                    NAME => is_name(word),
                    PERCENT => word.strip_suffix('%').is_some_and(is_number),
                    _ => *word == expected,
                });
        is_drawn && (more.is_empty() || more_after.is_some_and(|gap| more.starts_with(gap)))
    }

    fn is_claude_mode(&self) -> bool {
        let text = self.text();
        let Some(mode) = text.strip_prefix("  ") else {
            return false;
        };
        if mode.starts_with("--") {
            return mode.starts_with("-- ") && vim_mode(mode).is_some();
        }
        let is_mode_text = mode.ends_with(MODE_HINT) && !mode.starts_with(EMPTY_CELL);
        mode == SHORTCUTS_HINT || (is_mode_text && !self.belongs_to_a_dialog())
    }

    fn after_sign(&self, sign: char) -> Option<Line> {
        let (first, rest) = self.0.split_first()?;
        let input = match rest.split_first() {
            Some((separator, input)) if SEPARATORS.contains(&separator.character) => input,
            _ => rest,
        };
        (first.character == sign).then(|| Line(input.to_vec()))
    }

    fn starts_with_a_sign(&self) -> bool {
        self.text().trim_start().starts_with(PROMPT_SIGNS)
    }

    fn belongs_to_a_dialog(&self) -> bool {
        let text = self.text().replace(MODE_HINT, "");
        let framed = |character: char| character.is_whitespace() || is_box_drawing(character);
        let text = text.trim_matches(framed);
        self.0.iter().any(|cell| cell.inverse)
            || is_option(text)
            || is_command(text)
            || asks(text)
            || names_a_dialog_key(text)
    }

    fn is_untyped(&self) -> bool {
        let text = self.text();
        self.drawn().all(|cell| cell.faint)
            && !PASTED_BLOCKS.iter().any(|block| text.contains(block))
    }
}

fn is_option(text: &str) -> bool {
    let is_chosen = text
        .strip_prefix(CHOICE_SIGNS)
        .is_some_and(|chosen| !chosen.trim().is_empty());
    let is_numbered = text
        .split_once(['.', ')'])
        .is_some_and(|(number, name)| is_number(number) && name.starts_with(char::is_whitespace));
    let is_answer = ANSWERS.iter().any(|answer| {
        text.strip_prefix(answer)
            .is_some_and(|more| more.is_empty() || more.starts_with(','))
    });
    is_chosen || is_numbered || is_answer
}

fn is_command(text: &str) -> bool {
    text.split_whitespace()
        .next()
        .and_then(|word| word.strip_prefix('/'))
        .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

fn asks(text: &str) -> bool {
    text.match_indices(['?', '？']).any(|(at, mark)| {
        let before = text[..at].chars().next_back();
        let after = text[at + mark.len()..].chars().next();
        before.is_some_and(|before| after.is_none() || !before.is_whitespace())
            && !after.is_some_and(|after| after.is_ascii_alphanumeric())
    })
}

fn names_a_dialog_key(text: &str) -> bool {
    let text = text.to_lowercase();
    text.split(|character: char| !character.is_alphanumeric())
        .any(|word| DIALOG_KEYS.contains(&word))
        || DIALOG_HINTS.iter().any(|hint| text.contains(hint))
}

fn vim_mode(text: &str) -> Option<&str> {
    let (_, named) = text.split_once("-- ")?;
    named.split_once(" --").map(|(name, _)| name)
}

fn is_name(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character))
}

fn is_box_drawing(character: char) -> bool {
    ('\u{2500}'..='\u{257f}').contains(&character)
}

fn is_number(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_digit())
}

struct RunningNoa {
    client: Client,
    url: String,
    token: String,
}

fn connect_to_noa() -> Result<RunningNoa> {
    let unavailable = |reason: String| Error::new(ErrorCode::Unavailable, reason);
    let (url, token) = endpoint().map_err(unavailable)?;
    let client = match Client::connect(&url, &token, ScopeSet::from_strings(SCOPES)) {
        Ok(client) => client,
        Err(ClientError::Rpc { .. }) => return Err(unavailable(NEEDS_SCOPES.into())),
        Err(error) => {
            return Err(unavailable(format!(
                "Noa（{url}）に接続できません: {error}"
            )));
        }
    };
    if !honours_refuse_shell(client.server_version()) {
        return Err(unavailable(
            "この Noa はシェルに戻ったペインへの送信を防げません（Noa 0.9.12 以降が必要）".into(),
        ));
    }
    let granted = client.granted_scopes();
    if !granted.contains(Scope::Control) || !granted.contains(Scope::Input) {
        return Err(unavailable(NEEDS_SCOPES.into()));
    }
    Ok(RunningNoa { client, url, token })
}

const NEEDS_SCOPES: &str =
    "送信にはペインへの入力の許可が必要です（server-scopes = read,control,input）";

fn endpoint() -> std::result::Result<(String, String), String> {
    let (config, _diagnostics) =
        noa_config::load_startup_config(noa_config::ConfigOverrides::default())
            .map_err(|error| format!("Noa の設定を読めません: {error:#}"))?;
    if !config.server_enable {
        return Err("Noa の設定でサーバーが無効です（server-enable = true が必要）".into());
    }
    let configured = config.server_token.filter(|token| !token.trim().is_empty());
    let token = match configured {
        Some(token) => token,
        None => {
            let path =
                noa_config::server_token_path().ok_or("Noa のトークンの場所がわかりません")?;
            std::fs::read_to_string(&path)
                .map(|token| token.trim().to_owned())
                .ok()
                .filter(|token| !token.is_empty())
                .ok_or_else(|| format!("Noa のトークンがありません: {}", path.display()))?
        }
    };
    Ok((control_url(&config.server_bind, config.server_port), token))
}

fn control_url(bind: &str, port: u16) -> String {
    let ip = match bind.parse().unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)) {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    format!("ws://{}/", SocketAddr::new(ip, port))
}

fn honours_refuse_shell(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let numbers: Option<Vec<u64>> = core.split('.').map(|part| part.parse().ok()).collect();
    match numbers.as_deref() {
        Some(&[major, minor, patch]) => (major, minor, patch) >= REFUSE_SHELL_SINCE,
        _ => false,
    }
}

impl Noa for RunningNoa {
    fn instance(&self) -> &str {
        self.client.server_instance_id()
    }

    fn panes(&mut self) -> std::result::Result<Vec<Panel>, ClientError> {
        self.client.list_panels()
    }

    fn screen_tail(&mut self, pane: u64) -> std::result::Result<Vec<Row>, String> {
        let mut reader = GridReader::connect(&self.url, &self.token)?;
        if reader.instance != self.client.server_instance_id() {
            return Err("Noa が再起動しています".into());
        }
        reader.tail(pane)
    }

    fn send_text(
        &mut self,
        pane: u64,
        text: &str,
        options: SendTextOptions,
    ) -> std::result::Result<(), ClientError> {
        self.client.send_text_with(pane, text, options)
    }

    fn pause(&mut self, time: Duration) {
        thread::sleep(time);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hello {
    #[serde(default)]
    server_instance_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Grid {
    coordinate_generation: u64,
    next_row: u64,
    rows: Vec<Row>,
    has_more: bool,
}

struct GridReader {
    socket: WebSocket<TcpStream>,
    instance: String,
    last_id: u64,
}

impl GridReader {
    fn connect(url: &str, token: &str) -> std::result::Result<Self, String> {
        let request = url
            .into_client_request()
            .map_err(|error| error.to_string())?;
        let address: SocketAddr = request
            .uri()
            .authority()
            .and_then(|authority| authority.as_str().parse().ok())
            .ok_or_else(|| format!("Noa のアドレスを読めません: {url}"))?;
        let stream = TcpStream::connect_timeout(&address, READ_TIMEOUT)
            .and_then(|stream| {
                stream.set_nodelay(true)?;
                stream.set_read_timeout(Some(READ_TIMEOUT))?;
                stream.set_write_timeout(Some(READ_TIMEOUT))?;
                Ok(stream)
            })
            .map_err(|error| error.to_string())?;
        let (socket, _) = tungstenite::client(request, stream).map_err(|error| match error {
            HandshakeError::Interrupted(_) => "Noa が応答しません".to_owned(),
            HandshakeError::Failure(error) => error.to_string(),
        })?;
        let mut reader = Self {
            socket,
            instance: String::new(),
            last_id: 0,
        };
        let hello: Hello = reader.ask(
            "noa.hello",
            json!({
                "protocolVersion": noa_ipc::PROTOCOL_VERSION,
                "token": token,
                "scopes": ["read"],
            }),
        )?;
        reader.instance = hello.server_instance_id;
        Ok(reader)
    }

    fn tail(&mut self, pane: u64) -> std::result::Result<Vec<Row>, String> {
        let end = self.grid(pane, 0, 0)?;
        let start = end.next_row.saturating_sub(TAIL_ROWS);
        let tail = self.grid(pane, start, TAIL_ROWS)?;
        let moved = tail.next_row != end.next_row
            || tail.coordinate_generation != end.coordinate_generation;
        if moved || tail.has_more {
            return Err("画面が動いています".into());
        }
        Ok(tail.rows)
    }

    fn grid(&mut self, pane: u64, start: u64, count: u64) -> std::result::Result<Grid, String> {
        self.ask(
            "noa.getGrid",
            json!({ "paneId": WireId(pane), "startRow": start, "rowCount": count }),
        )
    }

    fn ask<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> std::result::Result<T, String> {
        self.last_id += 1;
        let request =
            json!({ "jsonrpc": "2.0", "id": self.last_id, "method": method, "params": params });
        self.socket
            .send(Message::Text(request.to_string()))
            .map_err(|error| error.to_string())?;
        loop {
            let message = self.socket.read().map_err(|error| error.to_string())?;
            let Message::Text(text) = message else {
                continue;
            };
            let mut answer: Value =
                serde_json::from_str(&text).map_err(|error| error.to_string())?;
            if answer["id"] != self.last_id {
                continue;
            }
            if let Some(reason) = answer["error"]["message"].as_str() {
                return Err(reason.to_owned());
            }
            return serde_json::from_value(answer["result"].take())
                .map_err(|error| error.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::net::TcpListener;
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::time::Instant;

    use noa_ipc::{
        Broadcaster, GridResult, IpcBackend, IpcError, PanelAgent, PanelExit, Server, ServerConfig,
        Span, SpanColor, SplitDirection, TextResult, TextSource,
    };

    use super::*;
    use crate::testkit;

    const RULE: &str = "────────────────────────────────";
    const CODEX_MODEL: &str = "  GPT-6.2-Sol medium · Standard · Context 100% left";
    const CODEX_KEYS: &str = "  ← for agents · ? for shortcuts";
    const PROMPT: &str = "ここを直してください\n\n1. 余白";
    const PANE: u64 = 7;
    const SAMPLES: &str = include_str!("../../tests/fixture/pane-samples.json");
    const UNSURE: &str = "入力欄が空か確かめられません。何も貼り付けていません";
    const DRAFT: &str = "入力欄に下書きがあります。何も貼り付けていません";
    const VIM: &str = "Claude Code の vim が INSERT モードではありません。何も貼り付けていません";
    const PASTED_TEXT: &str = "[Pasted text #1 +20 lines]";
    const IMAGE: &str = "[Image #1]";

    fn row(spans: &[(&str, bool)]) -> Row {
        Row {
            row: 0,
            spans: spans
                .iter()
                .map(|(text, faint)| Span {
                    attrs: faint.then(|| vec![Attr::Faint]),
                    text: text.to_string(),
                    ..Span::default()
                })
                .collect(),
        }
    }

    fn plain(lines: &[&str]) -> Vec<Row> {
        lines.iter().map(|line| row(&[(line, false)])).collect()
    }

    fn boxed(input: Vec<Row>) -> Vec<Row> {
        let mut rows = plain(&["● 直しました", "", RULE]);
        rows.extend(input);
        rows.extend(plain(&[RULE, "  ? for shortcuts", "", ""]));
        rows
    }

    fn codex(input: Vec<Row>) -> Vec<Row> {
        let mut rows = plain(&["› 前の依頼", "", "• 直しました", ""]);
        rows.extend(input);
        rows.extend(plain(&["", CODEX_MODEL, CODEX_KEYS, "", ""]));
        rows
    }

    fn agy(input: Vec<Row>) -> Vec<Row> {
        let mut rows = plain(&["直しました", RULE]);
        rows.extend(input);
        rows.extend(plain(&[RULE, "♊ Idle project"]));
        rows
    }

    fn placeholder(sign: &str, text: &str) -> Row {
        row(&[(sign, false), (text, true)])
    }

    #[derive(Deserialize)]
    struct Sample {
        agent: String,
        rows: Vec<Row>,
    }

    fn sample(agent: &str) -> Vec<Row> {
        let samples: Vec<Sample> = serde_json::from_str(SAMPLES).unwrap();
        let mut drawn = samples.into_iter().filter(|sample| sample.agent == agent);
        let sample = drawn.next().unwrap();
        assert!(drawn.next().is_none());
        sample.rows
    }

    struct ClaudeSample {
        above: Vec<Row>,
        edge: Row,
        input: Row,
        status: Vec<Row>,
        mode: Row,
    }

    impl ClaudeSample {
        fn new() -> Self {
            let [blank, edge, input, lower_edge, first, second, mode] =
                <[Row; 7]>::try_from(sample("claude")).unwrap();
            assert_eq!(edge.spans, lower_edge.spans);
            Self {
                above: vec![blank],
                edge,
                input,
                status: vec![first, second],
                mode,
            }
        }

        fn typed(text: &str, faint: bool) -> Self {
            let mut claude = Self::new();
            claude.input.spans[1] = row(&[(text, faint)]).spans.remove(0);
            claude
        }

        fn status(mut self, rows: Vec<Row>) -> Self {
            self.status = rows;
            self
        }

        fn last(mut self, text: &str) -> Self {
            self.mode = row(&[(text, false)]);
            self
        }

        fn rows(self) -> Vec<Row> {
            let input = vec![self.input.clone()];
            self.rows_around(input)
        }

        fn rows_around(self, input: Vec<Row>) -> Vec<Row> {
            let mut rows = self.above;
            rows.push(self.edge.clone());
            rows.extend(input);
            rows.push(self.edge);
            rows.extend(self.status);
            rows.push(self.mode);
            rows
        }
    }

    const CODEX_INPUT: usize = 1;
    const CODEX_MODEL_ROW: usize = 3;
    const CODEX_KEYS_ROW: usize = 4;

    fn codex_sample_typed(text: &str, faint: bool) -> Vec<Row> {
        let mut rows = sample("codex");
        rows[CODEX_INPUT].spans[2] = row(&[(text, faint)]).spans.remove(0);
        rows
    }

    fn panel(state: Option<&str>) -> Panel {
        Panel {
            agent: Some(PanelAgent {
                blocked: None,
                detail: None,
                kind: Some("claude".into()),
                seq: 1,
                state: state.map(str::to_owned),
            }),
            attachable: true,
            attention: false,
            auto_approve: None,
            branch: None,
            busy: false,
            cwd: "/repo".into(),
            exit: None,
            label: None,
            name: "claude".into(),
            pane_id: WireId(PANE),
            parent_pane_id: None,
            preview: Vec::new(),
            process: None,
            spawn: None,
            surface_id: None,
            window_group_id: WireId(1),
            window_id: WireId(1),
        }
    }

    fn agent(panel: &mut Panel) -> &mut PanelAgent {
        panel.agent.as_mut().unwrap()
    }

    fn chosen() -> AgentPane {
        AgentPane {
            id: PANE,
            instance: "first".into(),
            kind: "claude".into(),
            name: "claude".into(),
            cwd: "/repo".into(),
            here: true,
            refusal: None,
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    enum Call {
        Panes,
        Screen(u64),
        Text(u64, String, SendTextOptions),
        Pause(Duration),
    }

    type Listing = std::result::Result<Vec<Panel>, ClientError>;

    struct FakeNoa {
        instance: &'static str,
        listings: VecDeque<Listing>,
        screen: std::result::Result<Vec<Row>, String>,
        answers: VecDeque<std::result::Result<(), ClientError>>,
        calls: Rc<RefCell<Vec<Call>>>,
    }

    impl FakeNoa {
        fn ready() -> Self {
            Self {
                instance: "first",
                listings: [
                    Ok(vec![panel(Some("input"))]),
                    Ok(vec![panel(Some("input"))]),
                ]
                .into(),
                screen: Ok(boxed(plain(&["❯\u{a0}"]))),
                answers: [Ok(()), Ok(())].into(),
                calls: Rc::default(),
            }
        }

        fn listing(mut self, change: impl FnOnce(&mut Panel)) -> Self {
            let mut changed = panel(Some("input"));
            change(&mut changed);
            self.listings[0] = Ok(vec![changed]);
            self
        }

        fn after_the_paste(mut self, listing: Listing) -> Self {
            self.listings[1] = listing;
            self
        }

        fn showing(mut self, rows: Vec<Row>) -> Self {
            self.screen = Ok(rows);
            self
        }

        fn answering(mut self, write: usize, error: ClientError) -> Self {
            self.answers[write] = Err(error);
            self
        }

        fn deliver(mut self) -> (Result<()>, Vec<Call>) {
            let result = deliver(&mut self, &chosen(), PROMPT);
            let calls = self.calls.borrow().clone();
            (result, calls)
        }
    }

    impl Noa for FakeNoa {
        fn instance(&self) -> &str {
            self.instance
        }

        fn panes(&mut self) -> Listing {
            self.calls.borrow_mut().push(Call::Panes);
            self.listings.pop_front().unwrap()
        }

        fn screen_tail(&mut self, pane: u64) -> std::result::Result<Vec<Row>, String> {
            self.calls.borrow_mut().push(Call::Screen(pane));
            self.screen.clone()
        }

        fn send_text(
            &mut self,
            pane: u64,
            text: &str,
            options: SendTextOptions,
        ) -> std::result::Result<(), ClientError> {
            let call = Call::Text(pane, text.to_owned(), options);
            self.calls.borrow_mut().push(call);
            self.answers.pop_front().unwrap()
        }

        fn pause(&mut self, time: Duration) {
            self.calls.borrow_mut().push(Call::Pause(time));
        }
    }

    fn rpc(code: noa_ipc::ErrorCode) -> ClientError {
        ClientError::Rpc {
            code: code.code(),
            message: "refused".into(),
        }
    }

    fn pasted() -> Call {
        let options = SendTextOptions {
            paste: true,
            require_paste_mode: true,
            refuse_shell: true,
        };
        Call::Text(PANE, PROMPT.into(), options)
    }

    fn entered() -> Call {
        let options = SendTextOptions {
            paste: false,
            require_paste_mode: false,
            refuse_shell: true,
        };
        Call::Text(PANE, "\r".into(), options)
    }

    fn texts(calls: &[Call]) -> Vec<Call> {
        calls
            .iter()
            .filter(|call| matches!(call, Call::Text(..)))
            .cloned()
            .collect()
    }

    #[track_caller]
    fn sends_nothing(noa: FakeNoa, reason: &str) -> ErrorCode {
        let (result, calls) = noa.deliver();
        let error = result.unwrap_err();
        assert!(error.message.contains(reason), "{}", error.message);
        assert_eq!(texts(&calls), []);
        error.code
    }

    #[track_caller]
    fn pastes_without_enter(noa: FakeNoa, reason: &str) {
        let (result, calls) = noa.deliver();
        let error = result.unwrap_err();
        assert!(error.message.contains(reason), "{}", error.message);
        assert!(
            error
                .message
                .starts_with("プロンプトは入力欄にありますが、送信していません"),
            "{}",
            error.message
        );
        assert_eq!(texts(&calls), [pasted()]);
    }

    fn deliver_to(kind: &str, screen: Vec<Row>) -> (Result<()>, Vec<Call>) {
        let mut held = panel(Some("input"));
        agent(&mut held).kind = Some(kind.into());
        let mut noa = FakeNoa::ready().showing(screen);
        noa.listings = [Ok(vec![held.clone()]), Ok(vec![held])].into();
        let pane = AgentPane {
            kind: kind.into(),
            ..chosen()
        };
        let result = deliver(&mut noa, &pane, PROMPT);
        let calls = noa.calls.borrow().clone();
        (result, calls)
    }

    #[track_caller]
    fn takes_the_prompt(kind: &str, screen: Vec<Row>) {
        let shown = format!("{screen:#?}");
        let (result, calls) = deliver_to(kind, screen);
        assert_eq!(result, Ok(()), "{shown}");
        assert_eq!(
            calls,
            [
                Call::Panes,
                Call::Screen(PANE),
                pasted(),
                Call::Pause(Duration::from_millis(150)),
                Call::Panes,
                entered(),
            ]
        );
    }

    #[track_caller]
    fn refuses(kind: &str, screen: Vec<Row>, reason: &str) {
        let shown = format!("{screen:#?}");
        let (result, calls) = deliver_to(kind, screen);
        assert_eq!(
            result,
            Err(Error::new(ErrorCode::Conflict, reason)),
            "{shown}"
        );
        assert_eq!(calls, [Call::Panes, Call::Screen(PANE)]);
    }

    #[test]
    fn a_send_looks_pastes_waits_looks_again_and_presses_enter() {
        let (result, calls) = FakeNoa::ready().deliver();
        assert_eq!(result, Ok(()));
        assert_eq!(
            calls,
            [
                Call::Panes,
                Call::Screen(PANE),
                pasted(),
                Call::Pause(Duration::from_millis(150)),
                Call::Panes,
                entered(),
            ]
        );
    }

    #[test]
    fn a_finished_agent_and_each_supported_one_take_a_prompt() {
        assert!(ready(&panel(Some("finished"))).is_ok());
        for kind in AGENTS {
            let mut held = panel(Some("finished"));
            agent(&mut held).kind = Some(kind.into());
            let screen = match kind {
                "claude" => boxed(plain(&["❯ "])),
                "codex" => codex(vec![placeholder("› ", "Ask Codex to do anything")]),
                _ => agy(vec![placeholder("> ", "Auto mode: edits auto-approved")]),
            };
            let mut noa = FakeNoa::ready().showing(screen);
            noa.listings = [Ok(vec![held.clone()]), Ok(vec![held])].into();
            let pane = AgentPane {
                kind: kind.into(),
                ..chosen()
            };
            assert_eq!(deliver(&mut noa, &pane, PROMPT), Ok(()), "{kind}");
        }
    }

    #[test]
    fn another_server_instance_gets_no_request_at_all() {
        let mut noa = FakeNoa::ready();
        noa.instance = "second";
        let (result, calls) = noa.deliver();
        assert!(result.unwrap_err().message.contains("再起動"));
        assert_eq!(calls, []);
    }

    #[test]
    fn a_pane_that_is_gone_or_has_exited_gets_nothing() {
        let mut gone = FakeNoa::ready();
        gone.listings[0] = Ok(Vec::new());
        assert_eq!(sends_nothing(gone, "閉じられています"), ErrorCode::NotFound);
        let exited = FakeNoa::ready().listing(|panel| {
            panel.exit = Some(PanelExit { code: Some(0) });
        });
        assert_eq!(sends_nothing(exited, "終了しています"), ErrorCode::NotFound);
    }

    #[test]
    fn a_pane_list_that_cannot_be_read_before_the_paste_sends_nothing() {
        let mut noa = FakeNoa::ready();
        noa.listings[0] = Err(ClientError::Closed("bye".into()));
        sends_nothing(noa, "ペインを読めません");
    }

    #[test]
    fn a_shell_and_an_unsupported_agent_get_nothing() {
        let shell = FakeNoa::ready().listing(|panel| panel.agent = None);
        sends_nothing(shell, "どれも動いていません");
        for kind in [None, Some("gemini")] {
            let noa = FakeNoa::ready().listing(|panel| agent(panel).kind = kind.map(str::to_owned));
            sends_nothing(noa, "どれも動いていません");
        }
    }

    #[test]
    fn another_agent_than_the_chosen_one_gets_nothing() {
        let noa = FakeNoa::ready().listing(|panel| agent(panel).kind = Some("codex".into()));
        sends_nothing(noa, "codex に替わっています");
    }

    #[test]
    fn an_agent_that_is_not_ready_gets_nothing() {
        for (state, reason) in [
            (Some("running"), "作業中"),
            (Some("permission"), "許可を待っています"),
            (Some("error"), "エラーで止まっています"),
            (None, "まだ状態を報告していません"),
        ] {
            let noa =
                FakeNoa::ready().listing(|panel| agent(panel).state = state.map(str::to_owned));
            assert_eq!(sends_nothing(noa, reason), ErrorCode::Conflict);
        }
    }

    #[test]
    fn a_blocked_agent_gets_nothing() {
        for (blocked, reason) in [("permission", "許可"), ("question", "質問")] {
            let noa = FakeNoa::ready().listing(|panel| agent(panel).blocked = Some(blocked.into()));
            sends_nothing(noa, reason);
        }
    }

    #[test]
    fn a_typed_text_is_never_pasted_over() {
        for input in [
            row(&[("❯ 途中の文", false)]),
            row(&[("❯ ", false), ("打", false), ("った後の候補", true)]),
        ] {
            let screen = boxed(vec![input]);
            sends_nothing(FakeNoa::ready().showing(screen), "下書きがあります");
        }
        for input in [
            plain(&["❯ ", "  二行目だけの下書き"]),
            plain(&["❯ ", "", "  空行の後の下書き"]),
            plain(&["❯ ", RULE, "  罫線の後の下書き"]),
        ] {
            let screen = boxed(input);
            sends_nothing(FakeNoa::ready().showing(screen), "確かめられません");
        }
    }

    #[test]
    fn a_typed_space_that_no_empty_cell_holds_is_a_draft() {
        for input in [
            "❯ \u{3000}",
            "❯\u{a0}\u{3000}",
            "❯ \u{a0}",
            "❯\u{a0}\u{a0}",
            "❯\u{3000}",
            "❯ \u{2003}",
        ] {
            let screen = boxed(plain(&[input]));
            sends_nothing(FakeNoa::ready().showing(screen), "下書きがあります");
        }
    }

    #[test]
    fn a_wide_space_on_any_row_of_a_known_empty_screen_leaves_it_unsure() {
        for (agent, top, empty) in known_empty_screens() {
            for at in top..empty.len() {
                let mut rows = empty.clone();
                rows[at].spans.extend(row(&[("\u{3000}", false)]).spans);
                let read = input_line(&rows, agent);
                assert_ne!(read, InputLine::Empty, "{agent}: row {at}");
            }
        }
    }

    #[test]
    fn a_short_screen_of_claude_needs_its_placeholder() {
        for bare in ["❯", "❯ ", "❯\u{a0}"] {
            let read = input_line(&plain(&["", RULE, bare]), "claude");
            assert_eq!(read, InputLine::Unseen, "{bare:?}");
        }
    }

    #[test]
    fn a_draft_with_a_rule_and_a_quote_sign_of_its_own_is_never_pasted_over() {
        let indented = format!("  {RULE}");
        for draft in [
            ["❯ 途中の文", &indented, "  >"].as_slice(),
            &["❯ 途中の文", &indented, "  > "],
            &["❯ ", &indented, "  ❯ "],
            &["> 途中の文", &indented, "  > "],
            &["❯ 途中の文", RULE, "  > "],
            &["❯ 途中の文", &indented, "  > ", &indented],
            &["> 途中の文", RULE, "> "],
            &["> 途中の文", RULE, "本文", RULE, "> "],
            &["❯ 途中の文", RULE, "", RULE, "本文", RULE, " ❯ "],
            &["> 途中の文", RULE, "> ", RULE, "本文"],
            &["❯ 途中の文", RULE, "❯ "],
            &["❯ 途中の文", "", RULE, "❯ "],
        ] {
            let screen = boxed(plain(draft));
            sends_nothing(FakeNoa::ready().showing(screen), "確かめられません");
        }
    }

    #[test]
    fn an_unfinished_box_below_an_empty_one_leaves_the_input_line_unsure() {
        let screen = plain(&["● 直しました", "", RULE, "❯ ", RULE, "❯ 下書き"]);
        sends_nothing(FakeNoa::ready().showing(screen), "確かめられません");
    }

    #[test]
    fn a_collapsed_paste_below_the_placeholder_of_codex_leaves_the_input_line_unsure() {
        let screen = |below: &[&str]| {
            let mut rows = plain(&["• 直しました", ""]);
            rows.push(placeholder("› ", "Ask Codex to do anything"));
            rows.extend(plain(below));
            rows
        };
        let paste = "  [Pasted text #1 +20 lines]";
        for below in [
            ["", paste].as_slice(),
            &["", paste, CODEX_KEYS],
            &["", CODEX_MODEL, paste],
            &["", CODEX_MODEL, CODEX_KEYS, paste],
        ] {
            assert_eq!(input_line(&screen(below), "codex"), InputLine::Unseen);
        }
        let empty = screen(&["", CODEX_MODEL, CODEX_KEYS]);
        assert_eq!(input_line(&empty, "codex"), InputLine::Empty);
    }

    fn known_empty_screens() -> [(&'static str, usize, Vec<Row>); 4] {
        let mut short = plain(&["  (ctrl+o to expand)", "", RULE]);
        short.push(placeholder("❯ ", "Try \"write a test for <filepath>\""));
        [
            ("claude", 1, boxed(plain(&["❯ "]))),
            ("claude", 1, short),
            (
                "codex",
                3,
                codex(vec![placeholder("› ", "Ask Codex to do anything")]),
            ),
            (
                "agy",
                1,
                agy(vec![placeholder("> ", "Auto mode: edits auto-approved")]),
            ),
        ]
    }

    #[test]
    fn one_more_row_anywhere_in_a_known_empty_screen_leaves_it_unsure() {
        for (agent, top, empty) in known_empty_screens() {
            assert_eq!(input_line(&empty, agent), InputLine::Empty, "{agent}");
            let lines: Vec<Line> = empty.iter().map(Line::of).collect();
            let edges: Vec<usize> = (0..lines.len()).filter(|&at| lines[at].is_edge()).collect();
            let last = lines.iter().rposition(|line| !line.is_blank()).unwrap();
            let status_line = match (agent, edges.as_slice()) {
                ("claude", [_, lower_edge]) => lower_edge + 1..last + 1,
                _ => 0..0,
            };
            for stray in [
                "❯ 下書き",
                "❯ ",
                "› 下書き",
                "› ",
                "> ",
                "  下書き",
                RULE,
                "[Pasted text #1 +20 lines]",
                "  [Image #1]",
            ] {
                for at in (top + 1..=empty.len()).filter(|at| !status_line.contains(at)) {
                    let mut rows = empty.clone();
                    rows.insert(at, plain(&[stray]).remove(0));
                    let read = input_line(&rows, agent);
                    assert_ne!(read, InputLine::Empty, "{agent}: {stray:?} as row {at}");
                }
            }
        }
    }

    #[test]
    fn a_known_empty_screen_without_one_of_its_rows_is_unsure() {
        for (agent, top, empty) in known_empty_screens() {
            let last = empty.iter().rposition(|row| !Line::of(row).is_blank());
            for at in top..=last.unwrap() {
                let mut rows = empty.clone();
                rows.remove(at);
                let read = input_line(&rows, agent);
                assert_ne!(read, InputLine::Empty, "{agent}: no row {at}");
            }
        }
    }

    #[test]
    fn the_empty_screen_of_one_agent_says_nothing_about_another() {
        for (drawn_by, _, empty) in known_empty_screens() {
            for agent in ["claude", "codex", "agy", "gemini"] {
                let expected = if agent == drawn_by {
                    InputLine::Empty
                } else {
                    InputLine::Unseen
                };
                assert_eq!(input_line(&empty, agent), expected, "{drawn_by} as {agent}");
            }
        }
    }

    #[test]
    fn an_edge_of_another_width_leaves_the_input_line_unsure() {
        let mut screen = boxed(plain(&["❯ "]));
        screen[2] = plain(&[&format!("{RULE}──")]).remove(0);
        sends_nothing(FakeNoa::ready().showing(screen), "確かめられません");
    }

    #[test]
    fn a_footer_holds_a_name_and_a_number_only_where_its_agent_draws_them() {
        for (footer, drawn) in [
            (CODEX_MODEL, true),
            ("  gpt-5.1 high · Fast · Context 7% left", true),
            ("  gpt-5.1 [Pasted · Standard · Context 7% left", false),
            ("  gpt-5.1 high · Standard · Context % left", false),
            ("  gpt-5.1 high · Standard · Context 7% left 続き", false),
            ("  gpt-5.1  · Standard · Context 7% left", false),
            ("gpt-5.1 high · Standard · Context 7% left", false),
        ] {
            let mut screen = codex(vec![placeholder("› ", "Ask Codex to do anything")]);
            screen[6] = plain(&[footer]).remove(0);
            let read = input_line(&screen, "codex");
            assert_eq!(read == InputLine::Empty, drawn, "{footer:?}");
        }
    }

    #[test]
    fn the_real_screens_recorded_in_this_repository_are_recognised() {
        let rule = "─".repeat(40);
        let short_rule = "─".repeat(38);
        for (oracle, agent, above, input, below) in [
            (
                "crates/noa-app/src/ctl/ready.rs a_task_is_typed_into_codexs_input_line",
                "codex",
                ["  >_ OpenAI Codex (v0.171.0)", "     /tmp/x", "", "", ""].as_slice(),
                ("› ", "Ask Codex to do anything"),
                ["", CODEX_MODEL, CODEX_KEYS, "", "", ""].as_slice(),
            ),
            (
                "widgets/discussion/src/live/runner.rs input_is_an_input_box_or_codexs_input_line",
                "claude",
                &["  (ctrl+o to expand)", "", &short_rule],
                ("❯ ", "Try \"write a test for <filepath>\""),
                &[""],
            ),
            (
                "widgets/discussion/src/live/runner.rs input_is_an_input_box_or_codexs_input_line",
                "agy",
                &[&rule],
                ("> ", "Auto mode: edits & safe commands auto-approved"),
                &[&rule, "♊ Idle discussions"],
            ),
        ] {
            for (faint, expected) in [(true, InputLine::Empty), (false, InputLine::Draft)] {
                let mut screen = plain(above);
                screen.push(row(&[(input.0, false), (input.1, faint)]));
                screen.extend(plain(below));
                assert_eq!(input_line(&screen, agent), expected, "{oracle}: {faint}");
            }
        }
    }

    #[test]
    fn a_second_box_on_the_screen_leaves_the_input_line_unsure() {
        let mut screen = boxed(plain(&["❯ 前の下書き"]));
        screen.extend(boxed(plain(&["❯ "])));
        sends_nothing(FakeNoa::ready().showing(screen), "確かめられません");
    }

    #[test]
    fn a_rule_in_the_output_above_the_box_does_not_hide_the_empty_one() {
        let mut screen = plain(&["● 結果", RULE, "本文", RULE, ""]);
        screen.extend(boxed(plain(&["❯ "])));
        assert_eq!(input_line(&screen, "claude"), InputLine::Empty);
    }

    #[test]
    fn a_draft_of_codex_that_looks_like_an_empty_line_is_never_pasted_over() {
        let faint_after_a_draft = vec![
            row(&[("› 途中の文", false)]),
            row(&[(" › ", false), ("続き", true)]),
        ];
        for input in [
            plain(&["› "]),
            plain(&["› ", "", "  途中の文"]),
            plain(&["› ", "", "", "  途中の文", ""]),
            plain(&["› 途中の文", " › "]),
            plain(&["› 途中の文", "  二行目", "› "]),
            plain(&["› 途中の文", "", " › "]),
            faint_after_a_draft,
        ] {
            let mut noa = FakeNoa::ready()
                .showing(codex(input))
                .listing(|panel| agent(panel).kind = Some("codex".into()));
            let pane = AgentPane {
                kind: "codex".into(),
                ..chosen()
            };
            let error = deliver(&mut noa, &pane, PROMPT).unwrap_err();
            assert!(error.message.contains("確かめられません"), "{error:?}");
            assert_eq!(texts(&noa.calls.borrow()), []);
        }
    }

    #[test]
    fn a_collapsed_paste_is_a_draft_even_when_it_is_faint() {
        for faint in [false, true] {
            let input = vec![row(&[("❯ ", false), ("[Pasted text #1 +20 lines]", faint)])];
            sends_nothing(FakeNoa::ready().showing(boxed(input)), "下書きがあります");
        }
    }

    #[test]
    fn a_faint_placeholder_counts_as_empty() {
        let placeholder = vec![row(&[("❯ ", false), ("Try \"fix lint errors\"", true)])];
        let (result, calls) = FakeNoa::ready().showing(boxed(placeholder)).deliver();
        assert_eq!(result, Ok(()));
        assert_eq!(texts(&calls), [pasted(), entered()]);
    }

    #[test]
    fn an_input_line_that_is_not_found_gets_nothing() {
        for rows in [
            Vec::new(),
            plain(&["$ "]),
            plain(&["❯ "]),
            plain(&[RULE, "❯ "]),
            boxed(plain(&[" Allow edit?", " ❯ 1. Yes", "   2. No"])),
            boxed(plain(&["❯ 1. Yes", "  2. No"])),
        ] {
            sends_nothing(FakeNoa::ready().showing(rows), "確かめられません");
        }
        let mut far = boxed(plain(&["❯ "]));
        far.extend(plain(&["output"]));
        sends_nothing(FakeNoa::ready().showing(far), "確かめられません");
    }

    #[test]
    fn a_screen_that_cannot_be_read_gets_nothing() {
        let mut noa = FakeNoa::ready();
        noa.screen = Err("画面が動いています".into());
        assert_eq!(
            sends_nothing(noa, "入力欄が空か確かめられません"),
            ErrorCode::Unavailable
        );
    }

    #[test]
    fn the_input_line_of_codex_ends_at_a_blank_line() {
        for (rows, expected) in [
            (codex(plain(&["› 下書き"])), InputLine::Draft),
            (codex(plain(&["› ", "  二行目"])), InputLine::Unseen),
            (codex(plain(&["› ", "", "  三行目"])), InputLine::Unseen),
            (codex(plain(&["› 1. Yes", "  2. No"])), InputLine::Unseen),
            (codex(plain(&["  › 引用"])), InputLine::Unseen),
            (plain(&["› 1. Yes", "  2. No"]), InputLine::Unseen),
            (plain(&["  › 引用", CODEX_MODEL]), InputLine::Unseen),
        ] {
            assert_eq!(input_line(&rows, "codex"), expected, "{rows:?}");
        }
    }

    #[test]
    fn the_sample_of_claude_takes_the_prompt() {
        takes_the_prompt("claude", sample("claude"));
        takes_the_prompt("claude", ClaudeSample::new().rows());
    }

    #[test]
    fn claude_with_any_number_of_status_rows_takes_the_prompt() {
        takes_the_prompt("claude", ClaudeSample::new().status(Vec::new()).rows());
        let mut five = ClaudeSample::new().status;
        five.extend(ClaudeSample::new().status);
        five.extend(sample("claude").drain(..1));
        assert_eq!(five.len(), 5);
        takes_the_prompt("claude", ClaudeSample::new().status(five).rows());
    }

    #[test]
    fn the_text_of_claudes_status_line_is_not_read() {
        for text in ["❯ ", "下書き", PASTED_TEXT, "? for shortcuts"] {
            for faint in [false, true] {
                for at in 0..=2 {
                    let mut status = ClaudeSample::new().status;
                    status.insert(at, row(&[(text, faint)]));
                    takes_the_prompt("claude", ClaudeSample::new().status(status).rows());
                }
                let alone = vec![row(&[(text, faint)])];
                takes_the_prompt("claude", ClaudeSample::new().status(alone).rows());
            }
        }
    }

    #[test]
    fn claude_with_its_shortcuts_hint_as_the_last_row_takes_the_prompt() {
        takes_the_prompt(
            "claude",
            ClaudeSample::new().last("  ? for shortcuts").rows(),
        );
    }

    #[test]
    fn claude_without_a_vim_mode_in_its_mode_row_takes_the_prompt() {
        let mut claude = ClaudeSample::new();
        let vim_mode = claude.mode.spans.remove(1);
        assert_eq!(vim_mode.text, "-- INSERT -- ");
        takes_the_prompt("claude", claude.rows());
    }

    #[test]
    fn claude_with_nothing_after_its_vim_mode_takes_the_prompt() {
        let mut claude = ClaudeSample::new();
        claude.mode.spans.truncate(2);
        takes_the_prompt("claude", claude.rows());
    }

    #[test]
    fn claude_with_a_plain_space_after_its_sign_takes_the_prompt() {
        let mut claude = ClaudeSample::new();
        claude.input.spans[0].text = "❯ ".into();
        takes_the_prompt("claude", claude.rows());
    }

    #[test]
    fn a_text_typed_into_the_sample_of_claude_is_a_draft() {
        refuses(
            "claude",
            ClaudeSample::typed("途中の文", false).rows(),
            DRAFT,
        );
    }

    #[test]
    fn a_pasted_text_in_the_sample_of_claude_is_a_draft() {
        refuses(
            "claude",
            ClaudeSample::typed(PASTED_TEXT, false).rows(),
            DRAFT,
        );
    }

    #[test]
    fn a_faint_pasted_text_in_the_sample_of_claude_is_a_draft() {
        refuses(
            "claude",
            ClaudeSample::typed(PASTED_TEXT, true).rows(),
            DRAFT,
        );
    }

    #[test]
    fn a_pasted_image_in_the_sample_of_claude_is_a_draft() {
        refuses("claude", ClaudeSample::typed(IMAGE, false).rows(), DRAFT);
    }

    #[test]
    fn a_faint_pasted_image_in_the_sample_of_claude_is_a_draft() {
        refuses("claude", ClaudeSample::typed(IMAGE, true).rows(), DRAFT);
    }

    #[test]
    fn a_no_break_space_typed_into_the_sample_of_claude_is_a_draft() {
        refuses("claude", ClaudeSample::typed("\u{a0}", false).rows(), DRAFT);
    }

    #[test]
    fn a_status_line_that_looks_like_an_empty_input_line_hides_no_draft() {
        for text in ["❯ ", "", "  ? for shortcuts"] {
            let claude = ClaudeSample::typed("途中の文", false);
            refuses("claude", claude.status(plain(&[text])).rows(), DRAFT);
        }
    }

    #[test]
    fn a_text_on_two_rows_of_the_sample_of_claude_leaves_it_unsure() {
        for faint in [false, true] {
            let first = ClaudeSample::typed("途中の文", false).input;
            let input = vec![first, row(&[("  二行目", faint)])];
            refuses("claude", ClaudeSample::new().rows_around(input), UNSURE);
        }
    }

    fn permission_question() -> Vec<Row> {
        plain(&[
            " Bash command",
            "   cargo test",
            " Do you want to proceed?",
            " ❯ 1. Yes",
            "   2. No",
        ])
    }

    fn command_menu() -> Vec<Row> {
        plain(&[
            "  /help     Show help",
            "❯ /model    Set the model",
            "  /memory   Edit the memory",
        ])
    }

    #[test]
    fn a_permission_question_in_place_of_claudes_input_leaves_it_unsure() {
        let question = permission_question();
        refuses(
            "claude",
            ClaudeSample::new().rows_around(question.clone()),
            UNSURE,
        );
        let mut without_a_box = ClaudeSample::new().above;
        without_a_box.push(ClaudeSample::new().edge);
        without_a_box.extend(question);
        without_a_box.extend(plain(&["", " Esc to cancel · Tab to amend"]));
        refuses("claude", without_a_box, UNSURE);
    }

    #[test]
    fn a_menu_below_claudes_input_leaves_it_unsure() {
        let menu = command_menu();
        let mut in_place_of_the_mode_row = ClaudeSample::new().rows();
        in_place_of_the_mode_row.pop();
        in_place_of_the_mode_row.extend(menu.clone());
        refuses("claude", in_place_of_the_mode_row, UNSURE);
        let mut below_the_mode_row = ClaudeSample::new().rows();
        below_the_mode_row.extend(menu);
        refuses("claude", below_the_mode_row, UNSURE);
        let chosen_last = ClaudeSample::new().last("  ❯ 2. Yes (shift+tab to cycle)");
        refuses("claude", chosen_last.rows(), UNSURE);
    }

    #[track_caller]
    fn refuses_between_claudes_box_and_its_last_row(drawn: &[Row]) {
        for at in 0..=2 {
            let mut status = ClaudeSample::new().status;
            status.splice(at..at, drawn.iter().cloned());
            refuses("claude", ClaudeSample::new().status(status).rows(), UNSURE);
        }
        let alone = ClaudeSample::new().status(drawn.to_vec());
        refuses("claude", alone.rows(), UNSURE);
        let mut below_the_mode_row = ClaudeSample::new().rows();
        below_the_mode_row.extend(drawn.iter().cloned());
        below_the_mode_row.extend(plain(&["  ? for shortcuts"]));
        refuses("claude", below_the_mode_row, UNSURE);
    }

    #[test]
    fn a_menu_between_claudes_box_and_its_last_row_leaves_it_unsure() {
        refuses_between_claudes_box_and_its_last_row(&command_menu());
    }

    #[test]
    fn a_permission_question_between_claudes_box_and_its_last_row_leaves_it_unsure() {
        refuses_between_claudes_box_and_its_last_row(&permission_question());
    }

    #[test]
    fn one_row_of_a_choice_between_claudes_box_and_its_last_row_leaves_it_unsure() {
        for text in [
            "❯ Yes",
            "❯\u{a0}Yes",
            "❯Yes",
            "> Yes",
            "   › Yes",
            "│ ❯ Yes │",
            "  2. No",
            "  2) No",
            "│   2. No │",
            " Esc to cancel · Tab to amend",
            " Enter to select · ↑/↓ to navigate",
        ] {
            for faint in [false, true] {
                refuses_between_claudes_box_and_its_last_row(&[row(&[(text, faint)])]);
            }
        }
    }

    #[test]
    fn a_question_without_its_options_below_claudes_box_leaves_it_unsure() {
        refuses_between_claudes_box_and_its_last_row(&permission_question()[..3]);
        for text in [
            " Do you want to proceed?",
            " Do you want to proceed? (y/n)",
            "│ Do you want to proceed? │",
            "│ Do you want to proceed?│",
            " Allow `cargo test`?",
            " Proceed ?",
            " 続けますか？",
            " 続けますか？ はい",
        ] {
            refuses_between_claudes_box_and_its_last_row(&plain(&[text]));
        }
    }

    fn inverse(text: &str) -> Row {
        let mut drawn = row(&[(text, false)]);
        drawn.spans[0].attrs = Some(vec![Attr::Inverse]);
        drawn
    }

    fn filled(text: &str, color: u8) -> Row {
        let mut drawn = row(&[(text, false)]);
        drawn.spans[0].bg = Some(SpanColor::Palette(color));
        drawn
    }

    #[test]
    fn a_menu_that_shows_its_choice_in_inverse_leaves_claude_unsure() {
        let mut menu = command_menu();
        menu[1] = inverse("  /model    Set the model");
        refuses_between_claudes_box_and_its_last_row(&menu);
        refuses_between_claudes_box_and_its_last_row(&[
            plain(&["  Default"]).remove(0),
            inverse("  Opus"),
        ]);
        let mut buttons = plain(&["  Allow  "]);
        buttons[0].spans.extend(inverse(" Deny ").spans);
        refuses_between_claudes_box_and_its_last_row(&buttons);
    }

    #[test]
    fn a_menu_that_shows_its_choice_by_its_background_leaves_claude_unsure() {
        for chosen in [
            filled("  Opus", 4),
            Row {
                row: 0,
                spans: [row(&[("  ", false)]).spans, filled("Opus", 4).spans].concat(),
            },
        ] {
            let [first, last] = ["  Default", "  Haiku"].map(|text| plain(&[text]).remove(0));
            refuses_between_claudes_box_and_its_last_row(&[first, chosen, last]);
        }
    }

    #[test]
    fn a_status_line_with_a_background_of_its_own_takes_the_prompt() {
        for status in [
            vec![filled(" project ", 4)],
            vec![filled(" project ", 4), filled(" main ", 4)],
        ] {
            takes_the_prompt("claude", ClaudeSample::new().status(status).rows());
        }
        let mut segments = filled(" project ", 4);
        segments.spans.extend(filled(" main ", 5).spans);
        let status = [vec![segments], ClaudeSample::new().status].concat();
        takes_the_prompt("claude", ClaudeSample::new().status(status).rows());
    }

    #[test]
    fn a_trust_question_below_claudes_box_leaves_it_unsure() {
        let [question, no, yes, keys] = [
            " Trust this folder?",
            "   No, exit",
            "   Yes, I trust this folder",
            " enter to confirm · esc to cancel",
        ];
        let mut drawn = plain(&[question, no, yes, keys]);
        drawn[1] = inverse(no);
        refuses_between_claudes_box_and_its_last_row(&drawn);
        for text in [question, no, yes, keys] {
            refuses_between_claudes_box_and_its_last_row(&plain(&[text]));
        }
    }

    #[test]
    fn a_list_of_commands_below_claudes_box_leaves_it_unsure() {
        for text in ["  /help     Show help", "/model", "│ /plugin:run  Run it │"] {
            refuses_between_claudes_box_and_its_last_row(&plain(&[text]));
        }
    }

    #[test]
    fn the_keys_of_a_dialog_below_claudes_box_leave_it_unsure() {
        for text in [
            "  enter continue · esc back · ⌃c quit",
            "  ENTER TO CONFIRM",
            "  [Esc] cancel",
            "  ↑/↓ Navigate",
            "  Tab to amend",
            "  Space to toggle",
            "  Overwrite [y/N]",
            "  Press any key",
            "  ▸ Opus",
        ] {
            refuses_between_claudes_box_and_its_last_row(&plain(&[text]));
        }
    }

    #[test]
    fn a_status_line_with_a_sign_or_a_number_inside_it_takes_the_prompt() {
        for text in [
            "project ❯ main",
            "➜  project",
            "5.6 high",
            "30% left",
            "->12:00",
            "/repo/widgets main",
            "main ?2 https://example.com/?page=1",
            "center description",
            "Nothing to report",
        ] {
            let claude = ClaudeSample::new().status(plain(&[text]));
            takes_the_prompt("claude", claude.rows());
        }
    }

    #[test]
    fn a_numbered_option_that_names_the_mode_key_is_no_mode_row_of_claude() {
        let option = ClaudeSample::new().last("  2. Yes, allow all edits (shift+tab to cycle)");
        refuses("claude", option.rows(), UNSURE);
    }

    #[test]
    fn the_sample_of_claude_without_an_input_line_is_unsure() {
        refuses(
            "claude",
            ClaudeSample::new().rows_around(Vec::new()),
            UNSURE,
        );
        let mut without_the_box = ClaudeSample::new().rows();
        without_the_box.drain(1..=3);
        refuses("claude", without_the_box, UNSURE);
    }

    #[test]
    fn an_edge_in_claudes_status_line_leaves_the_input_line_unsure() {
        let edge = ClaudeSample::new().edge;
        for own_edge in [edge, plain(&[RULE]).remove(0)] {
            for at in 0..=2 {
                let mut status = ClaudeSample::new().status;
                status.insert(at, own_edge.clone());
                refuses("claude", ClaudeSample::new().status(status).rows(), UNSURE);
            }
        }
    }

    #[test]
    fn a_last_row_of_claude_that_is_no_mode_row_leaves_the_input_line_unsure() {
        for last in [
            "  下書き",
            "  INSERT",
            "-- INSERT --",
            "   -- INSERT --",
            "  --INSERT--",
            "  -- INSERT",
            "  -- INSERT (shift+tab to cycle)",
            "  --NORMAL-- (shift+tab to cycle)",
            "? for shortcuts",
            "  ? for shortcuts 続き",
            "⏵⏵ auto mode on (shift+tab to cycle)",
            "   ⏵⏵ auto mode on (shift+tab to cycle)",
            "  ⏵⏵ auto mode on (shift+tab to cycle) 続き",
            "  ⏵⏵ auto mode on",
        ] {
            refuses("claude", ClaudeSample::new().last(last).rows(), UNSURE);
        }
        let mut without_a_mode_row = ClaudeSample::new().rows();
        without_a_mode_row.pop();
        refuses("claude", without_a_mode_row, UNSURE);
    }

    #[track_caller]
    fn refuses_the_vim_mode(name: &str) {
        let mut claude = ClaudeSample::new();
        claude.mode.spans[1].text = format!("-- {name} -- ");
        refuses("claude", claude.rows(), VIM);
        let alone = ClaudeSample::new().last(&format!("  -- {name} --"));
        refuses("claude", alone.rows(), VIM);
        let later = format!("  ⏵⏵ auto mode on -- {name} -- (shift+tab to cycle)");
        refuses("claude", ClaudeSample::new().last(&later).rows(), VIM);
    }

    #[test]
    fn the_normal_mode_of_vim_gets_nothing() {
        refuses_the_vim_mode("NORMAL");
    }

    #[test]
    fn the_visual_modes_of_vim_get_nothing() {
        refuses_the_vim_mode("VISUAL");
        refuses_the_vim_mode("VISUAL LINE");
    }

    #[test]
    fn the_sample_of_codex_takes_the_prompt() {
        takes_the_prompt("codex", sample("codex"));
    }

    #[test]
    fn codex_without_a_thread_name_or_a_warning_takes_the_prompt() {
        let mut unnamed = sample("codex");
        unnamed[CODEX_MODEL_ROW].spans.truncate(6);
        takes_the_prompt("codex", unnamed.clone());
        unnamed[CODEX_KEYS_ROW].spans.truncate(5);
        takes_the_prompt("codex", unnamed);
    }

    #[test]
    fn a_text_typed_into_the_sample_of_codex_is_a_draft() {
        refuses("codex", codex_sample_typed("途中の文", false), DRAFT);
    }

    #[test]
    fn a_faint_pasted_text_in_the_sample_of_codex_is_a_draft() {
        refuses("codex", codex_sample_typed(PASTED_TEXT, true), DRAFT);
    }

    #[test]
    fn a_model_row_of_codex_that_goes_on_without_its_separator_is_unsure() {
        for separator in ["", " ", "  ", "·", " ·", "· ", " - ", "\u{a0}·\u{a0}"] {
            let mut rows = sample("codex");
            let spans = &mut rows[CODEX_MODEL_ROW].spans;
            assert_eq!(spans[6].text, " · ");
            spans[6].text = separator.into();
            refuses("codex", rows, UNSURE);
        }
        let mut nameless = sample("codex");
        nameless[CODEX_MODEL_ROW].spans.remove(7);
        refuses("codex", nameless, UNSURE);
    }

    #[test]
    fn a_keys_row_of_codex_that_goes_on_without_its_separator_is_unsure() {
        for separator in ["", " ", " · ", "\u{a0}\u{a0}"] {
            let mut rows = sample("codex");
            let spans = &mut rows[CODEX_KEYS_ROW].spans;
            assert_eq!(spans[5].text.trim(), "");
            spans[5].text = separator.into();
            refuses("codex", rows, UNSURE);
        }
    }

    #[test]
    fn a_refused_paste_gets_no_enter() {
        for error in [
            rpc(noa_ipc::ErrorCode::NotReady),
            rpc(noa_ipc::ErrorCode::PaneClosed),
            ClientError::InvalidInput("too long".into()),
        ] {
            let (result, calls) = FakeNoa::ready().answering(0, error).deliver();
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            assert!(error.message.contains("何も貼り付けていません"));
            assert_eq!(texts(&calls), [pasted()]);
        }
    }

    #[test]
    fn an_agent_that_is_no_longer_ready_after_the_paste_gets_no_enter() {
        for (state, reason) in [
            (Some("running"), "作業中"),
            (Some("permission"), "許可を待っています"),
            (Some("error"), "エラー"),
            (None, "まだ状態を報告していません"),
        ] {
            let noa = FakeNoa::ready().after_the_paste(Ok(vec![panel(state)]));
            pastes_without_enter(noa, reason);
        }
    }

    #[test]
    fn an_agent_that_is_blocked_after_the_paste_gets_no_enter() {
        for (blocked, reason) in [("permission", "許可"), ("question", "質問")] {
            let mut asking = panel(Some("input"));
            agent(&mut asking).blocked = Some(blocked.into());
            pastes_without_enter(FakeNoa::ready().after_the_paste(Ok(vec![asking])), reason);
        }
    }

    #[test]
    fn another_agent_after_the_paste_gets_no_enter() {
        let mut other = panel(Some("input"));
        agent(&mut other).kind = Some("codex".into());
        pastes_without_enter(
            FakeNoa::ready().after_the_paste(Ok(vec![other])),
            "codex に替わっています",
        );
    }

    #[test]
    fn a_pane_that_exited_or_closed_after_the_paste_gets_no_enter() {
        let mut exited = panel(Some("input"));
        exited.exit = Some(PanelExit { code: None });
        pastes_without_enter(
            FakeNoa::ready().after_the_paste(Ok(vec![exited])),
            "終了しています",
        );
        pastes_without_enter(
            FakeNoa::ready().after_the_paste(Ok(Vec::new())),
            "閉じられています",
        );
    }

    #[test]
    fn a_pane_list_that_cannot_be_read_after_the_paste_gets_no_enter() {
        let listing = Err(ClientError::Timeout("noa.listPanels".into()));
        pastes_without_enter(
            FakeNoa::ready().after_the_paste(listing),
            "ペインを読めません",
        );
    }

    #[test]
    fn an_enter_that_noa_refuses_leaves_the_prompt_unsubmitted() {
        let noa = FakeNoa::ready().answering(1, rpc(noa_ipc::ErrorCode::NotReady));
        let (result, calls) = noa.deliver();
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert!(error.message.contains("送信していません"));
        assert_eq!(texts(&calls), [pasted(), entered()]);
    }

    fn lost_answers() -> [ClientError; 4] {
        [
            rpc(noa_ipc::ErrorCode::OutcomeUnknown),
            ClientError::Timeout("noa.sendText".into()),
            ClientError::Transport("reset".into()),
            ClientError::Closed("bye".into()),
        ]
    }

    #[test]
    fn a_paste_with_an_unknown_outcome_is_uncertain_and_gets_no_enter() {
        for error in lost_answers() {
            let (result, calls) = FakeNoa::ready().answering(0, error).deliver();
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::OutcomeUnknown);
            assert!(error.message.contains("届いた可能性があります"));
            assert_eq!(calls.last(), Some(&pasted()));
            assert_eq!(texts(&calls).len(), 1);
        }
    }

    #[test]
    fn an_enter_with_an_unknown_outcome_is_uncertain_and_not_repeated() {
        for error in lost_answers() {
            let (result, calls) = FakeNoa::ready().answering(1, error).deliver();
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::OutcomeUnknown);
            assert!(error.message.contains("Enter が届いたか確かめられません"));
            assert_eq!(texts(&calls), [pasted(), entered()]);
        }
    }

    #[test]
    fn panes_of_this_worktree_come_first_and_unusable_ones_say_why() {
        let (here, elsewhere) = (testkit::worktree(), testkit::worktree());
        let inside = here.path().join("src");
        std::fs::create_dir(&inside).unwrap();
        let listed = |id, cwd: &Path, state| {
            let mut panel = panel(Some(state));
            panel.pane_id = WireId(id);
            panel.cwd = cwd.display().to_string();
            panel
        };
        let mut shell = listed(4, here.path(), "input");
        shell.agent = None;
        let mut named = listed(3, &inside, "running");
        named.label = Some("担当".into());
        let mut noa = FakeNoa::ready();
        noa.listings[0] = Ok(vec![
            listed(1, elsewhere.path(), "input"),
            listed(2, here.path(), "finished"),
            named,
            shell,
            listed(5, Path::new("/nonexistent"), "input"),
        ]);
        let panes = agent_panes(&mut noa, &identity_of(here.path()).unwrap()).unwrap();
        let told: Vec<_> = panes
            .iter()
            .map(|pane| {
                (
                    pane.id,
                    pane.here,
                    pane.name.as_str(),
                    pane.refusal.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            told,
            [
                (2, true, "claude", None),
                (3, true, "担当", Some("エージェントが作業中です")),
                (1, false, "claude", None),
                (5, false, "claude", None),
            ]
        );
        assert!(panes.iter().all(|pane| pane.instance == "first"));
    }

    fn wait_for_event(courier: &Courier) -> CourierEvent {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(event) = courier.poll().pop() {
                return event;
            }
            assert!(Instant::now() < until, "the courier did not answer");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_courier_connects_only_when_it_is_asked_and_types_nothing_for_a_list() {
        let connections = Arc::new(Mutex::new(0));
        let woken = Arc::new(Mutex::new(0));
        let (counted, wakes) = (connections.clone(), woken.clone());
        let courier = Courier::over(
            move || -> Result<FakeNoa> {
                *counted.lock().unwrap() += 1;
                let mut noa = FakeNoa::ready();
                noa.answers.clear();
                Ok(noa)
            },
            Arc::new(move || *wakes.lock().unwrap() += 1),
        );
        thread::sleep(Duration::from_millis(20));
        assert_eq!(*connections.lock().unwrap(), 0);

        courier.list(Path::new("/repo"));
        let CourierEvent::Panes(Ok(panes)) = wait_for_event(&courier) else {
            panic!("expected the panes");
        };
        assert_eq!(panes.len(), 1);
        assert_eq!(*connections.lock().unwrap(), 1);
        drop(courier);
        assert!(*woken.lock().unwrap() <= 1);
    }

    #[test]
    fn a_courier_reports_the_pane_with_the_result_of_its_send() {
        let courier = Courier::over(|| Ok(FakeNoa::ready()), Arc::new(|| {}));
        courier.send(&chosen(), PROMPT.into());
        assert_eq!(
            wait_for_event(&courier),
            CourierEvent::Sent {
                pane: PANE,
                result: Ok(())
            }
        );
        let refused = Error::new(ErrorCode::Unavailable, "サーバーが無効です");
        let reason = refused.clone();
        let courier = Courier::over(
            move || -> Result<FakeNoa> { Err(reason.clone()) },
            Arc::new(|| {}),
        );
        courier.send(&chosen(), PROMPT.into());
        assert_eq!(
            wait_for_event(&courier),
            CourierEvent::Sent {
                pane: PANE,
                result: Err(refused)
            }
        );
    }

    #[derive(Default)]
    struct Backend {
        rows: Vec<Row>,
        written: Mutex<Vec<(u64, String, SendTextOptions)>>,
    }

    impl IpcBackend for Backend {
        fn list_panels(&self) -> Arc<Vec<Panel>> {
            Arc::new(vec![panel(Some("input"))])
        }

        fn get_text(
            &self,
            _: u64,
            _: TextSource,
            _: usize,
        ) -> std::result::Result<TextResult, IpcError> {
            Err(IpcError::Unsupported("get_text"))
        }

        fn get_grid(
            &self,
            pane: u64,
            start: u64,
            count: u64,
        ) -> std::result::Result<GridResult, IpcError> {
            if pane != PANE {
                return Err(IpcError::UnknownPane);
            }
            let next_row = self.rows.len() as u64;
            let asked = start..start + count;
            Ok(GridResult {
                cols: 80,
                coordinate_generation: 1,
                oldest_row: 0,
                next_row,
                rows: (0..)
                    .zip(&self.rows)
                    .filter(|(at, _)| asked.contains(at))
                    .map(|(at, row)| Row {
                        row: at,
                        ..row.clone()
                    })
                    .collect(),
                has_more: false,
            })
        }

        fn send_text(
            &self,
            pane: u64,
            text: &str,
            paste: bool,
            require_paste_mode: bool,
            refuse_shell: bool,
        ) -> std::result::Result<(), IpcError> {
            let options = SendTextOptions {
                paste,
                require_paste_mode,
                refuse_shell,
            };
            let mut written = self.written.lock().unwrap();
            written.push((pane, text.to_owned(), options));
            Ok(())
        }

        fn focus_pane(&self, _: u64) -> std::result::Result<(), IpcError> {
            Err(IpcError::Unsupported("focus_pane"))
        }

        fn new_tab(&self, _: Option<u64>) -> std::result::Result<u64, IpcError> {
            Err(IpcError::Unsupported("new_tab"))
        }

        fn split(&self, _: u64, _: SplitDirection) -> std::result::Result<u64, IpcError> {
            Err(IpcError::Unsupported("split"))
        }

        fn close_pane(&self, _: u64) -> std::result::Result<(), IpcError> {
            Err(IpcError::Unsupported("close_pane"))
        }
    }

    fn serve(rows: Vec<Row>) -> (Arc<Backend>, noa_ipc::ServerHandle, RunningNoa) {
        const TOKEN: &str = "a token of this test";
        let backend = Arc::new(Backend {
            rows,
            ..Backend::default()
        });
        let config = ServerConfig {
            port: 0,
            bind_addr: ServerConfig::DEFAULT_BIND_ADDR,
            token: TOKEN.into(),
            allowed_scopes: ScopeSet::from_strings(SCOPES),
            hello_deadline: ServerConfig::DEFAULT_HELLO_DEADLINE,
            handshake_timeout: ServerConfig::DEFAULT_HANDSHAKE_TIMEOUT,
        };
        let server = Server::start(config, backend.clone(), Broadcaster::new()).unwrap();
        let url = control_url("127.0.0.1", server.port());
        let client = Client::connect(&url, TOKEN, ScopeSet::from_strings(SCOPES)).unwrap();
        let noa = RunningNoa {
            client,
            url,
            token: TOKEN.into(),
        };
        (backend, server, noa)
    }

    #[test]
    fn a_prompt_goes_through_the_control_server_of_noa() {
        let mut rows = plain(&["前の出力"; 200]);
        rows.extend(boxed(vec![row(&[("❯ ", false), ("Try this", true)])]));
        let (backend, _server, mut noa) = serve(rows);
        assert_eq!(noa.screen_tail(PANE).unwrap().len() as u64, TAIL_ROWS);
        assert!(noa.screen_tail(PANE + 1).is_err());
        let pane = AgentPane {
            instance: noa.instance().to_owned(),
            ..chosen()
        };
        assert!(!pane.instance.is_empty());
        assert_eq!(deliver(&mut noa, &pane, PROMPT), Ok(()));
        let written: Vec<Call> = backend
            .written
            .lock()
            .unwrap()
            .drain(..)
            .map(|(pane, text, options)| Call::Text(pane, text, options))
            .collect();
        assert_eq!(written, [pasted(), entered()]);
    }

    #[test]
    fn a_draft_read_through_the_control_server_is_left_alone() {
        let (backend, _server, mut noa) = serve(boxed(plain(&["❯ 下書き"])));
        let pane = AgentPane {
            instance: noa.instance().to_owned(),
            ..chosen()
        };
        let error = deliver(&mut noa, &pane, PROMPT).unwrap_err();
        assert!(error.message.contains("下書きがあります"));
        assert!(backend.written.lock().unwrap().is_empty());
    }

    #[test]
    fn a_screen_connection_without_an_answer_sends_nothing_and_frees_the_courier() {
        let (backend, server, noa) = serve(boxed(plain(&["❯ "])));
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let unanswered = control_url("127.0.0.1", silent.local_addr().unwrap().port());
        let pane = AgentPane {
            instance: noa.instance().to_owned(),
            ..chosen()
        };
        let control = control_url("127.0.0.1", server.port());
        let screens = Mutex::new(vec![control.clone(), unanswered]);
        let token = noa.token.clone();
        let courier = Courier::over(
            move || {
                let scopes = ScopeSet::from_strings(SCOPES);
                Ok(RunningNoa {
                    client: Client::connect(&control, &token, scopes).unwrap(),
                    url: screens.lock().unwrap().pop().unwrap(),
                    token: token.clone(),
                })
            },
            Arc::new(|| {}),
        );

        courier.send(&pane, PROMPT.into());
        let CourierEvent::Sent {
            result: Err(error), ..
        } = wait_for_event(&courier)
        else {
            panic!("expected a refusal");
        };
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.message.contains("応答しません"), "{}", error.message);
        assert!(backend.written.lock().unwrap().is_empty());

        courier.send(&pane, PROMPT.into());
        let sent = CourierEvent::Sent {
            pane: PANE,
            result: Ok(()),
        };
        assert_eq!(wait_for_event(&courier), sent);
        assert_eq!(backend.written.lock().unwrap().len(), 2);
    }

    #[test]
    fn only_a_noa_that_refuses_shell_sends_is_written_to() {
        for (version, honours) in [
            ("0.9.12", true),
            ("0.9.45-dev+abc", true),
            ("1.0.0", true),
            ("0.9.11", false),
            ("0.9", false),
            ("v0.9.13", false),
            ("", false),
        ] {
            assert_eq!(honours_refuse_shell(version), honours, "{version}");
        }
    }

    #[test]
    fn an_unspecified_bind_connects_to_loopback() {
        assert_eq!(control_url("0.0.0.0", 7700), "ws://127.0.0.1:7700/");
        assert_eq!(control_url("::", 7700), "ws://[::1]:7700/");
        assert_eq!(control_url("nonsense", 1), "ws://127.0.0.1:1/");
    }
}
