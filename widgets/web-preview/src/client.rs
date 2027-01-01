use std::io::{self, ErrorKind};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::bridge;
use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_CLIENT_JSON, MAX_HOST_JSON, PROTOCOL_VERSION};
use crate::link::{HostLink, LinkEvent};
use crate::paths;
use crate::rules::About;
use crate::service::{self, ReadBefore, unanswered};
use crate::session::Answer;
use crate::wire::{self, ClientMessage, Event, Reply, Request, ServerMessage};

const HOST_PROGRAM: &str = "web-preview-control";
const CONNECT_LIMIT: Duration = Duration::from_secs(2);
const START_LIMIT: Duration = Duration::from_secs(10);
const FAR_LIMIT: Duration = Duration::from_secs(20);
const START_POLL: Duration = Duration::from_millis(50);
const LOST: &str = "プレビューのサービスとの接続が切れました";

fn unavailable(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::Unavailable, message)
}

fn request_message(id: u64, request: &Request) -> ClientMessage {
    ClientMessage::Request {
        id,
        protocol_version: PROTOCOL_VERSION,
        request: request.clone(),
        comes_back_after_a_cut: false,
    }
}

fn send(stream: &UnixStream, message: &ClientMessage) -> Result<()> {
    let json = serde_json::to_vec(message)
        .map_err(|error| Error::new(ErrorCode::InvalidRequest, error.to_string()))?;
    if json.len() > MAX_CLIENT_JSON {
        return Err(Error::new(
            ErrorCode::TooLarge,
            format!(
                "要求が大きすぎます（{} バイト、上限 {MAX_CLIENT_JSON} バイト）",
                json.len()
            ),
        ));
    }
    wire::write_message(&mut &*stream, message, &[]).map_err(|error| {
        let replies_are_still_readable = error.kind() == ErrorKind::BrokenPipe;
        if !replies_are_still_readable {
            let _ = stream.shutdown(Shutdown::Both);
        }
        unavailable(format!("{LOST}: {error}"))
    })
}

pub struct Client {
    stream: UnixStream,
    last_id: u64,
    comes_back_after_a_cut: bool,
}

impl Client {
    pub fn connect(identity: &Path) -> Result<Option<Client>> {
        Self::connect_before(identity, Instant::now() + CONNECT_LIMIT)
    }

    pub(crate) fn connect_before(identity: &Path, deadline: Instant) -> Result<Option<Client>> {
        Self::connect_at(&paths::socket_path(identity)?, deadline)
    }

    fn connect_at(socket: &Path, deadline: Instant) -> Result<Option<Client>> {
        let deadline = deadline.min(Instant::now() + CONNECT_LIMIT);
        let stream = match service::connect_before(socket, deadline) {
            Ok(stream) => stream,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(None);
            }
            Err(error) => {
                return Err(unavailable(format!(
                    "プレビューのサービスに接続できません: {error}"
                )));
            }
        };
        if !service::same_user(&stream) {
            return Err(unavailable(
                "プレビューのサービスが別のユーザーのものです。接続しません",
            ));
        }
        Ok(Some(Client {
            stream,
            last_id: 0,
            comes_back_after_a_cut: false,
        }))
    }

    pub fn connect_or_start(identity: &Path) -> Result<Client> {
        Self::connect_or_start_before(identity, Instant::now() + START_LIMIT)
    }

    pub(crate) fn connect_or_start_before(identity: &Path, deadline: Instant) -> Result<Client> {
        let socket = paths::socket_path(identity)?;
        let program = std::env::current_exe()
            .and_then(|program| program.canonicalize())
            .map_err(|error| unavailable(format!("実行ファイルの場所が分かりません: {error}")))?
            .with_file_name(HOST_PROGRAM);
        let deadline = deadline.min(Instant::now() + START_LIMIT);
        Self::connect_or_start_at(&socket, identity, &program, deadline)
    }

    fn connect_far(socket: &Path, deadline: Instant) -> Result<Client> {
        let mut client = Self::connect_at(socket, deadline)?
            .ok_or_else(|| unavailable(format!("接続口が開いていません: {}", socket.display())))?;
        bridge::read_greeting(&mut ReadBefore {
            stream: &client.stream,
            deadline: Some(deadline),
        })?;
        client.comes_back_after_a_cut = true;
        Ok(client)
    }

    pub(crate) fn into_stream(self) -> UnixStream {
        self.stream
    }

    fn connect_or_start_at(
        socket: &Path,
        identity: &Path,
        program: &Path,
        deadline: Instant,
    ) -> Result<Client> {
        if let Some(client) = Self::connect_at(socket, deadline)? {
            return Ok(client);
        }
        let mut host = start_host(program, identity)?;
        loop {
            if Instant::now() >= deadline {
                reap(host);
                return Err(unavailable(
                    "プレビューのサービスが時間内に始まりませんでした",
                ));
            }
            if let Some(client) = Self::connect_at(socket, deadline)? {
                reap(host);
                return Ok(client);
            }
            thread::sleep(START_POLL);
            match host.try_wait() {
                Ok(None) => {}
                Ok(Some(status)) if status.success() => host = start_host(program, identity)?,
                Ok(Some(status)) => {
                    return Err(unavailable(format!(
                        "プレビューのサービスを開始できませんでした（{status}）。{HOST_PROGRAM} serve を実行すると理由が分かります"
                    )));
                }
                Err(error) => return Err(unavailable(error.to_string())),
            }
        }
    }

    pub fn request(&mut self, request: &Request, timeout: Duration) -> Result<Answer> {
        let deadline = Instant::now() + timeout;
        self.last_id += 1;
        let id = self.last_id;
        send(&self.stream, &request_message(id, request))?;
        let may_have_changed = request.rules().may_change_the_session();
        match self.read_until(deadline, |message, blob| match message {
            ServerMessage::Reply {
                id: answered,
                result,
            } if answered == id => Some(result.map(|reply| Answer { reply, blob })),
            _ => None,
        }) {
            Ok(Some(result)) => result,
            Err(error) if error.kind() == ErrorKind::TimedOut && !may_have_changed => {
                Err(Error::new(
                    ErrorCode::Timeout,
                    format!("{} 秒以内に応答がありませんでした", timeout.as_secs()),
                ))
            }
            Ok(None) | Err(_) => Err(unanswered(may_have_changed)),
        }
    }

    pub(crate) fn wait_until_closed(&mut self, timeout: Duration) -> Result<()> {
        let nothing = |_, _| None::<()>;
        match self.read_until(Instant::now() + timeout, nothing) {
            Ok(_) => Ok(()),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof
                ) =>
            {
                Ok(())
            }
            Err(error) if error.kind() == ErrorKind::TimedOut => Err(Error::new(
                ErrorCode::Timeout,
                format!(
                    "{} 秒以内にセッションが終わりませんでした",
                    timeout.as_secs()
                ),
            )),
            Err(error) => Err(unavailable(error.to_string())),
        }
    }

    fn read_until<T>(
        &mut self,
        deadline: Instant,
        mut look: impl FnMut(ServerMessage, Vec<u8>) -> Option<T>,
    ) -> io::Result<Option<T>> {
        let mut input = ReadBefore {
            stream: &self.stream,
            deadline: Some(deadline),
        };
        while let Some((message, blob)) = wire::read_message(&mut input, MAX_HOST_JSON)? {
            if let Some(found) = look(message, blob) {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
}

fn start_host(program: &Path, identity: &Path) -> Result<Child> {
    let mut repo = std::ffi::OsString::from("--repo=");
    repo.push(identity);
    Command::new(program)
        .arg("serve")
        .arg(repo)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| {
            unavailable(format!(
                "プレビューのサービスを開始できません: {}: {error}",
                program.display()
            ))
        })
}

fn reap(mut host: Child) {
    thread::spawn(move || host.wait());
}

struct Events {
    waiting: Mutex<Vec<LinkEvent>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Events {
    fn waiting(&self) -> std::sync::MutexGuard<'_, Vec<LinkEvent>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&self, event: LinkEvent) {
        self.waiting().push(event);
        (self.wake)();
    }
}

enum Order {
    Request { id: u64, request: Request },
    FrameTaken { seq: u64 },
    Reconnect,
    Ended { connection: u64, ending: Ending },
    Finish,
}

enum Ending {
    Dropped,
    Final { reason: String },
}

type Connect = Box<dyn FnMut() -> Result<Client> + Send>;

pub struct Link {
    orders: Sender<Order>,
    events: Arc<Events>,
    last_id: Arc<AtomicU64>,
    shown_tab: AtomicU64,
    shown_order: Mutex<Option<(u64, u64)>>,
}

impl Link {
    pub fn open(identity: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Link {
        Self::over(Box::new(move || Client::connect_or_start(&identity)), wake)
    }

    pub fn far(socket: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) -> Link {
        let connect = move || Client::connect_far(&socket, Instant::now() + FAR_LIMIT);
        Self::over(Box::new(connect), wake)
    }

    fn over(connect: Connect, wake: Arc<dyn Fn() + Send + Sync>) -> Link {
        let (orders, taken) = mpsc::channel();
        let events = Arc::new(Events {
            waiting: Mutex::default(),
            wake,
        });
        let last_id = Arc::new(AtomicU64::new(0));
        let worker = Worker {
            connect,
            events: events.clone(),
            orders: orders.clone(),
            last_id: last_id.clone(),
            stream: None,
            connections: 0,
            may_reconnect_by_itself: true,
        };
        thread::spawn(move || worker.run(taken));
        Link {
            orders,
            events,
            last_id,
            shown_tab: AtomicU64::new(0),
            shown_order: Mutex::default(),
        }
    }

    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
    }
}

impl HostLink for Link {
    fn request(&self, request: Request) -> u64 {
        let id = next_id(&self.last_id);
        let request = match self.shown_tab.load(Ordering::Relaxed) {
            0 => request,
            _ if request.rules().about == About::TheTabs => request,
            _ if matches!(request, Request::InTab { .. }) => request,
            tab => request.in_tab(tab),
        };
        self.order(Order::Request { id, request });
        id
    }

    fn frame_taken(&self, seq: u64) {
        self.order(Order::FrameTaken { seq });
    }

    fn poll(&self) -> Vec<LinkEvent> {
        let events = std::mem::take(&mut *self.events.waiting());
        for event in &events {
            let (tab, order) = match event {
                LinkEvent::Session(view) => (view.tab, Some(view.order())),
                LinkEvent::Connected | LinkEvent::Lost { .. } => (0, None),
                LinkEvent::Frame(..) | LinkEvent::Reply { .. } => continue,
            };
            let mut shown = self
                .shown_order
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if order.is_none() || order > *shown {
                *shown = order;
                self.shown_tab.store(tab, Ordering::Relaxed);
            }
        }
        events
    }

    fn reconnect(&self) {
        self.order(Order::Reconnect);
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.order(Order::Finish);
    }
}

fn next_id(last: &AtomicU64) -> u64 {
    last.fetch_add(1, Ordering::Relaxed) + 1
}

struct Worker {
    connect: Connect,
    events: Arc<Events>,
    orders: Sender<Order>,
    last_id: Arc<AtomicU64>,
    stream: Option<Arc<UnixStream>>,
    connections: u64,
    may_reconnect_by_itself: bool,
}

impl Worker {
    fn run(mut self, orders: Receiver<Order>) {
        self.establish();
        for order in orders {
            match order {
                Order::Request { id, request } => self.request(id, &request),
                Order::FrameTaken { seq } => {
                    if let Some(stream) = &self.stream {
                        let _ = send(stream, &ClientMessage::FrameTaken { seq });
                    }
                }
                Order::Reconnect => {
                    if self.stream.is_none() {
                        self.may_reconnect_by_itself = true;
                        self.establish();
                    }
                }
                Order::Ended { connection, ending } => {
                    if connection == self.connections {
                        self.on_ended(ending);
                    }
                }
                Order::Finish => break,
            }
        }
        self.disconnect();
    }

    fn disconnect(&mut self) {
        if let Some(stream) = self.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn establish(&mut self) {
        while let Err(error) = self.attach() {
            self.events.put(LinkEvent::Lost {
                reason: error.message,
            });
            if !std::mem::take(&mut self.may_reconnect_by_itself) {
                break;
            }
        }
    }

    fn attach(&mut self) -> Result<()> {
        let client = (self.connect)()?;
        let stream = Arc::new(client.stream);
        let attach = next_id(&self.last_id);
        let message = ClientMessage::Request {
            id: attach,
            protocol_version: PROTOCOL_VERSION,
            request: Request::Attach,
            comes_back_after_a_cut: client.comes_back_after_a_cut,
        };
        send(&stream, &message)?;
        self.connections += 1;
        self.stream = Some(stream.clone());
        self.events.put(LinkEvent::Connected);
        let reader = Reader {
            stream,
            attach,
            events: self.events.clone(),
        };
        let (connection, orders) = (self.connections, self.orders.clone());
        thread::spawn(move || {
            let ending = reader.run();
            let _ = orders.send(Order::Ended { connection, ending });
        });
        Ok(())
    }

    fn on_ended(&mut self, ending: Ending) {
        self.disconnect();
        match ending {
            Ending::Final { reason } => self.events.put(LinkEvent::Lost { reason }),
            Ending::Dropped => {
                self.events.put(LinkEvent::Lost {
                    reason: LOST.into(),
                });
                if std::mem::take(&mut self.may_reconnect_by_itself) {
                    self.establish();
                }
            }
        }
    }

    fn request(&self, id: u64, request: &Request) {
        let sent = match &self.stream {
            Some(stream) => send(stream, &request_message(id, request)),
            None => Err(unavailable("プレビューのサービスに接続していません")),
        };
        if let Err(error) = sent {
            self.events.put(LinkEvent::Reply {
                id,
                result: Err(error),
            });
        }
    }
}

struct Reader {
    stream: Arc<UnixStream>,
    attach: u64,
    events: Arc<Events>,
}

impl Reader {
    fn run(self) -> Ending {
        while let Ok(Some((message, blob))) = wire::read_message(&mut &*self.stream, MAX_HOST_JSON)
        {
            let event = match message {
                ServerMessage::Reply { id, result } if id == self.attach => match result {
                    Ok(Reply::Session(view)) => LinkEvent::Session(view),
                    Ok(_) => continue,
                    Err(error) => {
                        return Ending::Final {
                            reason: error.message,
                        };
                    }
                },
                ServerMessage::Reply { id, result } => LinkEvent::Reply { id, result },
                ServerMessage::Event(Event::Session(view)) => LinkEvent::Session(view),
                ServerMessage::Event(Event::Frame(meta)) => LinkEvent::Frame(meta, blob),
                ServerMessage::Event(Event::Ended { reason }) => return Ending::Final { reason },
            };
            self.events.put(event);
        }
        Ending::Dropped
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    use tempfile::TempDir;

    use super::*;
    use crate::model::{FrameMeta, ImageFormat};
    use crate::service::Server;
    use crate::testkit::{FakeSession, session_view, short_scratch};

    const LONG: Duration = Duration::from_secs(30);
    const SOON: Duration = Duration::from_millis(50);

    struct Place {
        directory: TempDir,
        socket: PathBuf,
    }

    impl Place {
        fn new() -> Self {
            let directory = short_scratch();
            let socket = directory.path().canonicalize().unwrap().join("run/s.sock");
            paths::private_dir(socket.parent().unwrap()).unwrap();
            Self { directory, socket }
        }

        fn serve(&self, session: &FakeSession) -> Server {
            Server::start(Arc::new(session.clone()), &self.socket).unwrap()
        }

        fn look(&self) -> Result<Option<Client>> {
            Client::connect_at(&self.socket, Instant::now() + LONG)
        }

        fn client(&self) -> Client {
            self.look().unwrap().unwrap()
        }

        fn connect(&self) -> Connect {
            let socket = self.socket.clone();
            Box::new(move || {
                Client::connect_at(&socket, Instant::now() + LONG)?
                    .ok_or_else(|| unavailable("no host is running"))
            })
        }

        fn program(&self, script: &str) -> PathBuf {
            let program = self.directory.path().join("host.sh");
            fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
            program
        }

        fn log(&self) -> PathBuf {
            self.directory.path().join("log")
        }

        fn starts(&self) -> Vec<String> {
            let log = fs::read_to_string(self.log()).unwrap_or_default();
            log.lines().map(str::to_owned).collect()
        }

        fn start(&self, script: &str, limit: Duration) -> Result<Client> {
            let program = self.program(script);
            let deadline = Instant::now() + limit;
            Client::connect_or_start_at(&self.socket, Path::new("/a repo"), &program, deadline)
        }
    }

    fn eventually(holds: impl Fn() -> bool) {
        let deadline = Instant::now() + LONG;
        while !holds() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn attached() -> FakeSession {
        FakeSession::new(|request, _| {
            Ok(Answer {
                reply: match request {
                    Request::Attach => Reply::Session(Box::new(session_view())),
                    _ => Reply::Done,
                },
                blob: Vec::new(),
            })
        })
    }

    #[test]
    fn without_a_live_host_there_is_no_client() {
        let place = Place::new();
        assert!(place.look().unwrap().is_none());
        drop(UnixListener::bind(&place.socket).unwrap());
        eventually(|| place.look().unwrap().is_none());
        assert!(place.socket.exists());
    }

    #[test]
    fn a_window_names_the_tab_it_shows_except_for_what_is_about_the_tabs() {
        let place = Place::new();
        let mut shown = session_view();
        shown.tab = 7;
        let session = FakeSession::replying(Reply::Session(Box::new(shown)));
        let _server = place.serve(&session);
        let link = Link::over(place.connect(), Arc::new(|| {}));
        let deadline = Instant::now() + LONG;
        while !link
            .poll()
            .iter()
            .any(|event| matches!(event, LinkEvent::Session(_)))
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        link.request(Request::Freeze);
        link.request(Request::TabSelect { tab: 2 });
        while session.requests().len() < 3 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let asked = session.requests().into_iter().map(|(request, _)| request);
        let expected = [
            Request::Attach,
            Request::Freeze.in_tab(7),
            Request::TabSelect { tab: 2 },
        ];
        assert_eq!(asked.collect::<Vec<_>>(), expected);
    }

    #[test]
    fn a_request_gets_its_answer_with_the_blob_or_the_error() {
        let place = Place::new();
        let refused = Error::new(ErrorCode::Conflict, "注釈中です");
        let answer = Answer {
            reply: Reply::Done,
            blob: vec![1, 2],
        };
        let session = FakeSession::new({
            let (refused, answer) = (refused.clone(), answer.clone());
            move |request, _| match request {
                Request::Status => Ok(answer.clone()),
                _ => Err(refused.clone()),
            }
        });
        let _server = place.serve(&session);
        let mut client = place.client();
        assert_eq!(client.request(&Request::Status, LONG), Ok(answer));
        assert_eq!(client.request(&Request::Unfreeze, LONG), Err(refused));
    }

    #[test]
    fn a_missing_answer_is_unknown_only_where_something_may_have_changed() {
        let place = Place::new();
        let silent = UnixListener::bind(&place.socket).unwrap();
        let code = |request| place.client().request(&request, SOON).unwrap_err().code;
        assert_eq!(code(Request::Status), ErrorCode::Timeout);
        assert_eq!(code(Request::Close), ErrorCode::OutcomeUnknown);

        let hangs_up = thread::spawn(move || {
            for stream in silent.incoming().skip(2).take(2) {
                let mut stream = stream.unwrap();
                wire::read_message::<ClientMessage>(&mut stream, MAX_CLIENT_JSON).unwrap();
            }
        });
        let code = |request| place.client().request(&request, LONG).unwrap_err().code;
        assert_eq!(code(Request::Status), ErrorCode::Unavailable);
        assert_eq!(code(Request::Close), ErrorCode::OutcomeUnknown);
        hangs_up.join().unwrap();
    }

    #[test]
    fn a_request_over_the_limit_is_not_sent() {
        let place = Place::new();
        let session = attached();
        let _server = place.serve(&session);
        let mut client = place.client();
        let expression = "a".repeat(MAX_CLIENT_JSON);
        let error = client
            .request(&Request::Evaluate { expression }, LONG)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::TooLarge);
        assert!(client.request(&Request::Status, LONG).is_ok());
        assert_eq!(session.requests().len(), 1);
    }

    #[test]
    fn a_missing_host_is_started_for_the_worktree_in_its_own_process_group() {
        let place = Place::new();
        let session = attached();
        let log = place.log();
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                eventually(|| !place.starts().is_empty());
                place.serve(&session)
            });
            let script = format!(
                "echo \"$# $1 $2 $(($(ps -o pgid= -p $$) == $$))\" >> '{log}'
                while [ -e '{log}' ]; do sleep 0.1; done",
                log = log.display()
            );
            let mut client = place.start(&script, LONG).unwrap();
            assert!(client.request(&Request::Status, LONG).is_ok());
            assert!(place.start(&script, LONG).is_ok());
            drop(server.join().unwrap());
        });
        assert_eq!(place.starts(), ["2 serve --repo=/a repo 1"]);
    }

    #[test]
    fn a_host_that_cannot_start_says_so_at_once() {
        let place = Place::new();
        let asked = Instant::now();
        let error = place.start("exit 9", LONG).err().unwrap();
        assert_eq!(error.code, ErrorCode::Unavailable);
        assert!(error.message.contains('9'), "{error}");
        let absent = place.directory.path().join("absent");
        let deadline = asked + LONG;
        let missing = Client::connect_or_start_at(&place.socket, Path::new("/"), &absent, deadline);
        assert_eq!(missing.err().unwrap().code, ErrorCode::Unavailable);
        assert!(asked.elapsed() < LONG);
        let never = place.start("sleep 1", SOON).err().unwrap();
        assert_eq!(never.code, ErrorCode::Unavailable);
    }

    #[test]
    fn a_host_that_yielded_to_an_ending_one_is_started_again() {
        let place = Place::new();
        let session = attached();
        let log = place.log();
        thread::scope(|scope| {
            let server = scope.spawn(|| {
                eventually(|| place.starts().len() >= 2);
                place.serve(&session)
            });
            let script = format!("echo started >> '{}'", log.display());
            assert!(place.start(&script, LONG).is_ok());
            drop(server.join().unwrap());
        });
    }

    struct Watched {
        link: Link,
        woken: Receiver<()>,
        waiting: Vec<LinkEvent>,
    }

    impl Watched {
        fn over(connect: Connect) -> Self {
            let (wake, woken) = mpsc::channel();
            let wake = Mutex::new(wake);
            let link = Link::over(
                connect,
                Arc::new(move || {
                    let _ = wake.lock().unwrap().send(());
                }),
            );
            Self {
                link,
                woken,
                waiting: Vec::new(),
            }
        }

        fn next(&mut self) -> LinkEvent {
            while self.waiting.is_empty() {
                self.woken.recv_timeout(LONG).unwrap();
                self.waiting = self.link.poll();
            }
            self.waiting.remove(0)
        }

        fn expect_a_session(&mut self) {
            assert_eq!(self.next(), LinkEvent::Connected);
            let view = LinkEvent::Session(Box::new(session_view()));
            assert_eq!(self.next(), view);
        }

        fn expect_a_loss(&mut self) -> String {
            match self.next() {
                LinkEvent::Lost { reason } => reason,
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_link_attaches_first_and_wakes_for_replies_and_frames() {
        let place = Place::new();
        let session = attached();
        let _server = place.serve(&session);
        let mut watched = Watched::over(place.connect());
        watched.expect_a_session();
        assert_eq!(session.requests()[0].0, Request::Attach);

        let id = watched.link.request(Request::Unfreeze);
        let reply = LinkEvent::Reply {
            id,
            result: Ok(Reply::Done),
        };
        assert_eq!(watched.next(), reply);

        let outbox = session.watchers().remove(0);
        for seq in [1, 2] {
            let meta = FrameMeta {
                seq,
                format: ImageFormat::Jpeg,
                css_width: 390.0,
                css_height: 844.0,
                frozen: None,
                live: 1,
            };
            outbox.put_frame(meta.clone(), Arc::new(vec![seq as u8]));
            assert_eq!(watched.next(), LinkEvent::Frame(meta, vec![seq as u8]));
            watched.link.frame_taken(seq);
        }
    }

    #[test]
    fn an_answer_reaches_the_link_before_the_end_of_the_session() {
        const ROUNDS: usize = 20;
        for _ in 0..ROUNDS {
            let place = Place::new();
            let session = attached();
            let _server = place.serve(&session);
            let mut watched = Watched::over(place.connect());
            watched.expect_a_session();
            let id = watched.link.request(Request::FeedbackClear);
            eventually(|| session.requests().len() == 2);
            session.end("closed");
            let reply = LinkEvent::Reply {
                id,
                result: Ok(Reply::Done),
            };
            assert_eq!(watched.next(), reply);
            assert_eq!(watched.expect_a_loss(), "closed");
        }
    }

    fn hosts() -> (Connect, Receiver<UnixStream>) {
        let (hosts, connected) = mpsc::channel();
        let connect = Box::new(move || {
            let (stream, host) = UnixStream::pair().unwrap();
            hosts.send(host).unwrap();
            Ok(Client {
                stream,
                last_id: 0,
                comes_back_after_a_cut: false,
            })
        });
        (connect, connected)
    }

    fn answer_attach(mut host: &UnixStream, result: Result<Reply>) {
        let attach = wire::read_message(&mut host, MAX_CLIENT_JSON).unwrap();
        let Some((ClientMessage::Request { id, request, .. }, _)) = attach else {
            panic!("{attach:?}");
        };
        assert_eq!(request, Request::Attach);
        wire::write_message(&mut host, &ServerMessage::Reply { id, result }, &[]).unwrap();
    }

    fn take_a_session(watched: &mut Watched, hosts: &Receiver<UnixStream>) -> UnixStream {
        let host = hosts.recv_timeout(LONG).unwrap();
        answer_attach(&host, Ok(Reply::Session(Box::new(session_view()))));
        watched.expect_a_session();
        host
    }

    fn nobody_connects(hosts: &Receiver<UnixStream>) {
        assert!(hosts.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn a_broken_connection_is_made_again_once_and_then_only_when_asked() {
        let (connect, hosts) = hosts();
        let mut watched = Watched::over(connect);
        for _ in 0..2 {
            drop(take_a_session(&mut watched, &hosts));
            assert_eq!(watched.expect_a_loss(), LOST);
            drop(take_a_session(&mut watched, &hosts));
            assert_eq!(watched.expect_a_loss(), LOST);
            nobody_connects(&hosts);
            watched.link.reconnect();
        }
    }

    #[test]
    fn a_first_connection_that_fails_is_made_again_once() {
        let refused = || Err(unavailable("no host is running"));
        let hangs_up_before_the_attach = || {
            let (stream, _) = UnixStream::pair().unwrap();
            Ok(Client {
                stream,
                last_id: 0,
                comes_back_after_a_cut: false,
            })
        };
        for fail in [
            refused as fn() -> Result<Client>,
            hangs_up_before_the_attach,
        ] {
            let (mut connect, hosts) = hosts();
            let mut has_failed = false;
            let mut watched = Watched::over(Box::new(move || {
                if std::mem::replace(&mut has_failed, true) {
                    connect()
                } else {
                    fail()
                }
            }));
            watched.expect_a_loss();
            drop(take_a_session(&mut watched, &hosts));
            assert_eq!(watched.expect_a_loss(), LOST);
            nobody_connects(&hosts);
        }
    }

    #[test]
    fn a_session_that_ended_is_not_started_again() {
        let (connect, hosts) = hosts();
        let mut watched = Watched::over(connect);
        let mut host = take_a_session(&mut watched, &hosts);
        let ended = ServerMessage::Event(Event::Ended {
            reason: "closed".into(),
        });
        wire::write_message(&mut host, &ended, &[]).unwrap();
        assert_eq!(watched.expect_a_loss(), "closed");
        nobody_connects(&hosts);

        watched.link.reconnect();
        let host = hosts.recv_timeout(LONG).unwrap();
        let refused = Error::new(ErrorCode::InvalidRequest, "Noa を再起動してください");
        answer_attach(&host, Err(refused));
        assert_eq!(watched.next(), LinkEvent::Connected);
        assert_eq!(watched.expect_a_loss(), "Noa を再起動してください");
        nobody_connects(&hosts);
    }

    #[test]
    fn without_a_connection_a_request_is_refused() {
        let mut watched = Watched::over(Box::new(|| Err(unavailable("no host is running"))));
        for _ in ["the first attempt", "the one made by itself"] {
            assert_eq!(watched.expect_a_loss(), "no host is running");
        }
        let id = watched.link.request(Request::Status);
        match watched.next() {
            LinkEvent::Reply {
                id: answered,
                result: Err(error),
            } => assert_eq!((answered, error.code), (id, ErrorCode::Unavailable)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_dropped_link_hangs_up() {
        let (connect, hosts) = hosts();
        let mut watched = Watched::over(connect);
        let mut host = take_a_session(&mut watched, &hosts);
        host.set_read_timeout(Some(LONG)).unwrap();
        drop(watched);
        let next = wire::read_message::<ClientMessage>(&mut host, MAX_CLIENT_JSON);
        assert_eq!(next.unwrap(), None);
    }

    #[test]
    fn a_new_connection_forgets_the_tab_of_the_one_before() {
        let place = Place::new();
        let mut shown = session_view();
        shown.tab = 7;
        let session = FakeSession::replying(Reply::Session(Box::new(shown)));
        let _server = place.serve(&session);
        let link = Link::over(place.connect(), Arc::new(|| {}));
        link.shown_tab.store(7, Ordering::Relaxed);
        link.events.waiting().clear();
        link.events.put(LinkEvent::Connected);
        link.poll();
        assert_eq!(link.shown_tab.load(Ordering::Relaxed), 0);
        let reason = LOST.to_owned();
        link.shown_tab.store(7, Ordering::Relaxed);
        link.events.waiting().clear();
        link.events.put(LinkEvent::Lost { reason });
        link.poll();
        assert_eq!(link.shown_tab.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn an_older_view_does_not_change_the_tab_that_is_named() {
        let place = Place::new();
        let session = FakeSession::replying(Reply::Session(Box::new(session_view())));
        let _server = place.serve(&session);
        let link = Link::over(place.connect(), Arc::new(|| {}));
        let deadline = Instant::now() + LONG;
        let mut heard = 0;
        while heard < 2 {
            heard += link.poll().len();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        let shown = |revision, tab| {
            let mut view = session_view();
            (view.revision, view.tab) = (revision, tab);
            link.events.put(LinkEvent::Session(Box::new(view)));
            link.poll();
            link.shown_tab.load(Ordering::Relaxed)
        };
        assert_eq!(shown(9, 2), 2);
        assert_eq!(shown(8, 1), 2);
        assert_eq!(shown(10, 1), 1);
        link.events.put(LinkEvent::Connected);
        assert_eq!(shown(1, 3), 3);
    }

    struct Relay {
        socket: PathBuf,
        lines: Arc<Mutex<Vec<UnixStream>>>,
    }

    impl Relay {
        fn to(place: &Place) -> Self {
            let (service, client) = (place.socket.clone(), place.connect());
            let client = Mutex::new(client);
            Self::answering(place, move |stream: UnixStream| {
                let connected = (client.lock().unwrap())();
                let identity = service.parent().unwrap().to_owned();
                let ends = [(); 2].map(|()| OwnedFd::from(stream.try_clone().unwrap()).into());
                let [input, output] = ends;
                let connected = connected.map(|client| (identity, client.into_stream()));
                thread::spawn(move || {
                    bridge::join(connected, input, output);
                    let _ = stream.shutdown(Shutdown::Both);
                });
            })
        }

        fn answering(place: &Place, answer: impl Fn(UnixStream) + Send + 'static) -> Self {
            let socket = place.socket.with_file_name("far.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let lines: Arc<Mutex<Vec<UnixStream>>> = Arc::default();
            let accepted = lines.clone();
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let stream = stream.unwrap();
                    accepted.lock().unwrap().push(stream.try_clone().unwrap());
                    answer(stream);
                }
            });
            Self { socket, lines }
        }

        fn watch(&self) -> Watched {
            let socket = self.socket.clone();
            Watched::over(Box::new(move || {
                Client::connect_far(&socket, Instant::now() + LONG)
            }))
        }

        fn cut(&self) {
            for line in self.lines.lock().unwrap().drain(..) {
                let _ = line.shutdown(Shutdown::Both);
            }
        }
    }

    #[test]
    fn a_far_link_speaks_the_protocol_and_is_made_again_once_after_a_cut() {
        let place = Place::new();
        let session = attached();
        let _server = place.serve(&session);
        let relay = Relay::to(&place);
        let mut watched = relay.watch();
        for _ in 0..2 {
            watched.expect_a_session();
            let id = watched.link.request(Request::Unfreeze);
            let reply = LinkEvent::Reply {
                id,
                result: Ok(Reply::Done),
            };
            assert_eq!(watched.next(), reply);
            relay.cut();
            assert_eq!(watched.expect_a_loss(), LOST);
        }
        watched.link.reconnect();
        watched.expect_a_session();
    }

    #[test]
    fn only_a_far_window_is_expected_to_come_back() {
        let place = Place::new();
        let session = attached();
        let _server = place.serve(&session);
        for (is_far, expected) in [(false, 0), (true, 1)] {
            let mut watched = match is_far {
                true => Relay::to(&place).watch(),
                false => Watched::over(place.connect()),
            };
            watched.expect_a_session();
            drop(watched);
            eventually(|| session.watchers().is_empty());
            assert_eq!(session.expected_to_come_back(), expected);
        }
    }

    #[test]
    fn a_service_from_before_the_mark_still_gets_the_attach_first() {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "snake_case")]
        enum Before {
            Request { id: u64, request: Request },
        }
        let place = Place::new();
        let service = UnixListener::bind(&place.socket).unwrap();
        let mut watched = Relay::to(&place).watch();
        let (mut stream, _) = service.accept().unwrap();
        let first = wire::read_message(&mut stream, MAX_CLIENT_JSON);
        let Ok(Some((Before::Request { id, request }, _))) = first else {
            panic!("the first message is none of an older version");
        };
        assert_eq!(request, Request::Attach);
        let result = Ok(Reply::Session(Box::new(session_view())));
        wire::write_message(&mut stream, &ServerMessage::Reply { id, result }, &[]).unwrap();
        watched.expect_a_session();
    }

    fn seqs_that_arrive_while_none_is_taken(
        watched: &mut Watched,
        session: &FakeSession,
    ) -> Vec<u64> {
        const MADE: u64 = 40;
        watched.expect_a_session();
        eventually(|| session.watchers().len() == 1);
        let outbox = session.watchers().remove(0);
        let mut arrived = Vec::new();
        for round in 0..3 {
            for seq in round * MADE + 1..=(round + 1) * MADE {
                let meta = FrameMeta {
                    seq,
                    format: ImageFormat::Jpeg,
                    css_width: 390.0,
                    css_height: 844.0,
                    frozen: None,
                    live: 1,
                };
                outbox.put_frame(meta, Arc::new(vec![seq as u8; 300_000]));
                if seq == round * MADE + 1 && round == 0 {
                    let LinkEvent::Frame(meta, _) = watched.next() else {
                        panic!("no frame");
                    };
                    arrived.push(meta.seq);
                }
            }
            let id = watched.link.request(Request::Status);
            match watched.next() {
                LinkEvent::Reply { id: answered, .. } => assert_eq!(answered, id),
                other => panic!("another frame came before the last was taken: {other:?}"),
            }
            watched.link.frame_taken(*arrived.last().unwrap());
            match watched.next() {
                LinkEvent::Frame(meta, bytes) => {
                    assert!(bytes == vec![meta.seq as u8; 300_000]);
                    arrived.push(meta.seq);
                }
                other => panic!("{other:?}"),
            }
        }
        arrived
    }

    #[test]
    fn no_more_frames_are_under_way_over_the_bridge_than_locally() {
        let arrive = |is_far: bool| {
            let place = Place::new();
            let session = attached();
            let _server = place.serve(&session);
            let mut watched = match is_far {
                true => Relay::to(&place).watch(),
                false => Watched::over(place.connect()),
            };
            seqs_that_arrive_while_none_is_taken(&mut watched, &session)
        };
        let newest_of_each_round = [1, 40, 80, 120];
        assert_eq!(arrive(false), newest_of_each_round);
        assert_eq!(arrive(true), newest_of_each_round);
    }

    #[test]
    fn what_keeps_the_other_mac_from_connecting_is_told_as_it_is_and_can_be_tried_again() {
        let place = Place::new();
        let relay = Relay::to(&place);
        let mut watched = relay.watch();
        for _ in ["the first attempt", "the one made by itself"] {
            assert_eq!(watched.expect_a_loss(), "no host is running");
        }
        let session = attached();
        let _server = place.serve(&session);
        watched.link.reconnect();
        watched.expect_a_session();
    }

    #[test]
    fn a_service_that_cannot_start_is_told_over_the_bridge() {
        let place = Place::new();
        let sentence = place.start("exit 9", LONG).err().unwrap().message;
        let program = place.program("exit 9");
        let service = place.socket.clone();
        let relay = Relay::answering(&place, move |stream| {
            let deadline = Instant::now() + LONG;
            let started =
                Client::connect_or_start_at(&service, Path::new("/a repo"), &program, deadline);
            let started = started.map(|client| ("/a repo".into(), client.into_stream()));
            let ends = [(); 2].map(|()| OwnedFd::from(stream.try_clone().unwrap()).into());
            let [input, output] = ends;
            bridge::join(started, input, output);
        });
        assert_eq!(relay.watch().expect_a_loss(), sentence);
    }

    #[test]
    fn a_far_window_does_not_wait_for_a_silent_other_mac_and_gives_it_up_in_time() {
        let place = Place::new();
        let relay = Relay::answering(&place, |_| {});
        let silent = Client::connect_far(&relay.socket, Instant::now() + SOON);
        assert_eq!(silent.err().unwrap().code, ErrorCode::Unavailable);
        let link = Link::far(relay.socket.clone(), Arc::new(|| {}));
        link.request(Request::Status);
        assert!(link.poll().is_empty());
    }

    #[test]
    fn a_far_link_without_its_socket_starts_nothing() {
        let place = Place::new();
        let absent = place.socket.with_file_name("absent.sock");
        let error = Client::connect_far(&absent, Instant::now() + LONG);
        assert_eq!(error.err().unwrap().code, ErrorCode::Unavailable);
        assert!(!absent.exists() && !place.socket.exists());
    }
}
