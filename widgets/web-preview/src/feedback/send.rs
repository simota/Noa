use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use noa_ipc::{Attr, Client, ClientError, Panel, Row, Scope, ScopeSet, SendTextOptions, WireId};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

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
    Unseen,
}

const SHORTEST_RULE: usize = 20;
const LINES_BELOW_BOX: usize = 12;
const LINES_BELOW_CODEX_INPUT: usize = 1;
const PASTED_BLOCKS: [&str; 2] = ["[Pasted", "[Image"];

fn input_line(rows: &[Row], agent: &str) -> InputLine {
    let lines: Vec<Line> = rows.iter().map(Line::of).collect();
    let end = lines
        .iter()
        .rposition(|line| !line.is_blank())
        .map_or(0, |last| last + 1);
    let lines = &lines[..end];
    let input = if agent == "codex" {
        codex_input(lines)
    } else {
        boxed_input(lines)
    };
    match input {
        None => InputLine::Unseen,
        Some(input) if input.iter().all(Line::is_untyped) => InputLine::Empty,
        Some(_) => InputLine::Draft,
    }
}

fn boxed_input(lines: &[Line]) -> Option<Vec<Line>> {
    let bottom = lines.iter().rposition(Line::is_box_edge)?;
    let below = lines[bottom + 1..].iter().filter(|line| !line.is_blank());
    if below.count() > LINES_BELOW_BOX {
        return None;
    }
    let mut tops = (0..bottom)
        .filter(|&edge| lines[edge].is_box_edge() && lines[edge + 1].starts_input(&['❯', '>']));
    let top = tops.next()?;
    let may_be_inside_a_draft = tops.next().is_some();
    if may_be_inside_a_draft {
        return None;
    }
    let mut input = vec![lines[top + 1].after_sign(&['❯', '>'])?];
    input.extend_from_slice(&lines[top + 2..bottom]);
    (!input[0].is_choice()).then_some(input)
}

fn codex_input(lines: &[Line]) -> Option<Vec<Line>> {
    let mut starts = (0..lines.len())
        .rev()
        .filter(|&at| lines[at].starts_input(&['›']));
    let start = starts.next()?;
    let previous_start = starts.next();
    let end = lines[start..]
        .iter()
        .position(Line::is_blank)
        .map_or(lines.len(), |length| start + length);
    let below: Vec<&Line> = lines[end..]
        .iter()
        .filter(|line| !line.is_blank())
        .collect();
    if below.len() > LINES_BELOW_CODEX_INPUT {
        return None;
    }
    let mut input = vec![lines[start].after_sign(&['›'])?];
    input.extend_from_slice(&lines[start + 1..end]);
    let shows_no_placeholder = input.iter().all(Line::is_blank);
    let may_be_inside_a_draft = previous_start.is_some_and(|previous| {
        shows_no_placeholder || !lines[previous..start].iter().any(Line::is_blank)
    });
    let may_be_above_a_draft = shows_no_placeholder && !below.iter().all(|line| line.is_untyped());
    if may_be_inside_a_draft || may_be_above_a_draft {
        return None;
    }
    (!input[0].is_choice()).then_some(input)
}

#[derive(Clone, Debug)]
struct Line(Vec<(char, bool)>);

impl Line {
    fn of(row: &Row) -> Self {
        let cells = row.spans.iter().flat_map(|span| {
            let faint = span
                .attrs
                .as_ref()
                .is_some_and(|attrs| attrs.contains(&Attr::Faint));
            span.text.chars().map(move |character| (character, faint))
        });
        Self(cells.collect())
    }

    fn text(&self) -> String {
        self.0.iter().map(|(character, _)| character).collect()
    }

    fn is_blank(&self) -> bool {
        self.0
            .iter()
            .all(|(character, _)| character.is_whitespace())
    }

    fn indent(&self) -> usize {
        self.0
            .iter()
            .take_while(|(character, _)| character.is_whitespace())
            .count()
    }

    fn is_rule(&self) -> bool {
        let text = self.text();
        let text = text.trim();
        let is_line = |character: char| matches!(character, '─' | '━' | '═');
        text.starts_with(is_line) && text.matches(is_line).count() >= SHORTEST_RULE
    }

    fn is_box_edge(&self) -> bool {
        self.indent() == 0 && self.is_rule()
    }

    fn after_sign(&self, signs: &[char]) -> Option<Line> {
        let at = self.indent();
        let (sign, _) = self.0.get(at)?;
        signs
            .contains(sign)
            .then(|| Line(self.0[at + 1..].to_vec()))
    }

    fn starts_input(&self, signs: &[char]) -> bool {
        self.indent() <= 1 && self.after_sign(signs).is_some()
    }

    fn is_choice(&self) -> bool {
        let text = self.text();
        let text = text.trim_start();
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        digits > 0 && text[digits..].starts_with('.')
    }

    fn is_untyped(&self) -> bool {
        let text = self.text();
        let typed = |(character, faint): &(char, bool)| !faint && !character.is_whitespace();
        !self.0.iter().any(typed) && !PASTED_BLOCKS.iter().any(|block| text.contains(block))
    }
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
    socket: WebSocket<MaybeTlsStream<std::net::TcpStream>>,
    instance: String,
    last_id: u64,
}

impl GridReader {
    fn connect(url: &str, token: &str) -> std::result::Result<Self, String> {
        let (mut socket, _) = tungstenite::connect(url).map_err(|error| error.to_string())?;
        if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
            stream
                .set_read_timeout(Some(READ_TIMEOUT))
                .and_then(|()| stream.set_write_timeout(Some(READ_TIMEOUT)))
                .map_err(|error| error.to_string())?;
        }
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
    use std::rc::Rc;
    use std::sync::Mutex;
    use std::time::Instant;

    use noa_ipc::{
        Broadcaster, GridResult, IpcBackend, IpcError, PanelAgent, PanelExit, Server, ServerConfig,
        Span, SplitDirection, TextResult, TextSource,
    };

    use super::*;
    use crate::testkit;

    const RULE: &str = "────────────────────────────────";
    const PROMPT: &str = "ここを直してください\n\n1. 余白";
    const PANE: u64 = 7;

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
                "codex" => {
                    let mut rows = vec![row(&[("› ", false), ("Ask Codex to do anything", true)])];
                    rows.extend(plain(&["", "  gpt-5 · 100% left"]));
                    rows
                }
                _ => boxed(plain(&["> "])),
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
            plain(&["❯ 途中の文"]),
            plain(&["❯ ", "  二行目だけの下書き"]),
            plain(&["❯ ", "", "  空行の後の下書き"]),
            plain(&["❯ ", RULE, "  罫線の後の下書き"]),
            vec![row(&[("❯ ", false), ("打", false), ("った後の候補", true)])],
        ] {
            sends_nothing(FakeNoa::ready().showing(boxed(input)), "下書きがあります");
        }
    }

    #[test]
    fn a_draft_with_a_rule_and_a_quote_sign_of_its_own_is_never_pasted_over() {
        let indented = format!("  {RULE}");
        for (first, rule, quote) in [
            ("❯ 途中の文", indented.as_str(), "  >"),
            ("❯ 途中の文", indented.as_str(), "  > "),
            ("❯ ", indented.as_str(), "  ❯ "),
            ("> 途中の文", indented.as_str(), "  > "),
            ("❯ 途中の文", RULE, "  > "),
        ] {
            let screen = boxed(plain(&[first, rule, quote]));
            sends_nothing(FakeNoa::ready().showing(screen), "下書きがあります");
        }
        let two_rules = plain(&["❯ 途中の文", &indented, "  > ", &indented]);
        sends_nothing(
            FakeNoa::ready().showing(boxed(two_rules)),
            "下書きがあります",
        );
        for unindented in [
            ["> 途中の文", RULE, "> "].as_slice(),
            &["> 途中の文", RULE, "本文", RULE, "> "],
            &["❯ 途中の文", RULE, "", RULE, "本文", RULE, " ❯ "],
            &["> 途中の文", RULE, "> ", RULE, "本文"],
        ] {
            let screen = boxed(plain(unindented));
            sends_nothing(FakeNoa::ready().showing(screen), "確かめられません");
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
        for rows in [
            plain(&["› ", "", "  途中の文"]),
            plain(&["› ", "", "", "  途中の文", ""]),
            plain(&["› ", "", "  gpt-5 · 100% left"]),
            plain(&["› 途中の文", " › "]),
            plain(&["› 途中の文", "  二行目", "› "]),
            plain(&["› 途中の文", "", " › "]),
            faint_after_a_draft,
        ] {
            let mut noa = FakeNoa::ready()
                .showing(rows)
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
        far.extend(plain(&["output"; LINES_BELOW_BOX]));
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
        let footer = "  gpt-5 · 100% left";
        let placeholder = row(&[("› ", false), ("Ask Codex to do anything", true)]);
        let mut empty = plain(&["› 前の依頼", "", "• 直しました", ""]);
        empty.push(placeholder);
        empty.extend(plain(&["", footer, ""]));
        assert_eq!(input_line(&empty, "codex"), InputLine::Empty);
        let mut faint_footer = plain(&["› ", ""]);
        faint_footer.push(row(&[("  ", false), ("gpt-5 · 100% left", true)]));
        assert_eq!(input_line(&faint_footer, "codex"), InputLine::Empty);
        for (rows, expected) in [
            (plain(&["› 下書き", "", footer]), InputLine::Draft),
            (plain(&["› ", "  二行目", "", footer]), InputLine::Draft),
            (
                plain(&["› ", "", "  三行目", "", footer]),
                InputLine::Unseen,
            ),
            (plain(&["› 1. Yes", "  2. No"]), InputLine::Unseen),
            (plain(&["  › 引用", footer]), InputLine::Unseen),
            (boxed(plain(&["❯ "])), InputLine::Unseen),
        ] {
            assert_eq!(input_line(&rows, "codex"), expected, "{rows:?}");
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
