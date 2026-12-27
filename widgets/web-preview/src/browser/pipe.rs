use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use super::{CallId, Cdp, CdpEvent, CdpSignal, Order};
use crate::error::{Error, ErrorCode, Result};
use crate::limits::MAX_TEXT_CHARS;
use crate::redact;

const MAX_MESSAGE: usize = 64 * 1024 * 1024;
const MAX_QUEUED: usize = 1024;
const MAX_UNREAD: usize = 2 * MAX_MESSAGE;
const CHUNK: usize = 64 * 1024;

pub struct PipeCdp(Arc<Connection>);

struct SharedPipe(Arc<Connection>);

impl PipeCdp {
    pub fn new(input: OwnedFd, output: OwnedFd) -> Result<PipeCdp> {
        Self::with_unread_limit(input, output, MAX_UNREAD)
    }

    fn with_unread_limit(input: OwnedFd, output: OwnedFd, limit: usize) -> Result<PipeCdp> {
        let failed = |error: io::Error| {
            Error::new(
                ErrorCode::Unavailable,
                format!("ブラウザとの通信を開始できません: {error}"),
            )
        };
        never_block(&input).map_err(failed)?;
        let (interrupted, interrupt) = io::pipe().map_err(failed)?;
        let writer_interrupted = interrupted.try_clone().map_err(failed)?;
        let (outgoing, queued) = sync_channel(MAX_QUEUED);
        let connection = Arc::new(Connection {
            state: Mutex::new(State {
                last_id: 0,
                heard: 0,
                open: Some(Open {
                    outgoing,
                    _interrupt: interrupt,
                }),
                waiting: BTreeMap::new(),
                answers: BTreeMap::new(),
                unread: Unread::new(limit),
                closed: None,
            }),
            changed: Condvar::new(),
        });
        let cdp = PipeCdp(connection.clone());
        let writing = connection.clone();
        thread::Builder::new()
            .name("cdp-writer".into())
            .spawn(move || {
                let input = File::from(input);
                if let Err(error) = write_messages(input, &queued, &writer_interrupted, &writing) {
                    writing.close(&format!("ブラウザへ送信できません: {error}"));
                }
            })
            .map_err(failed)?;
        thread::Builder::new()
            .name("cdp-reader".into())
            .spawn(move || {
                let reason = read_messages(File::from(output), &interrupted, &connection);
                connection.close(&reason);
            })
            .map_err(failed)?;
        Ok(cdp)
    }

    pub(super) fn connection(&self) -> Arc<Connection> {
        self.0.clone()
    }
}

impl Cdp for PipeCdp {
    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
        self.0.send(session, method, params)
    }

    fn send_both(&mut self, first: Order<'_>, second: Order<'_>) -> Result<[CallId; 2]> {
        self.0
            .post_together([first, second], Some(AnswerTo::Signals))
    }

    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.0.call(session, method, params, timeout)
    }

    fn call_all(
        &mut self,
        session: Option<&str>,
        calls: Vec<(&'static str, Value)>,
        timeout: Duration,
    ) -> Result<()> {
        self.0.call_all(session, calls, timeout)
    }

    fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
        self.0.next(wait)
    }

    fn share(&self) -> Box<dyn Cdp> {
        Box::new(SharedPipe(self.0.clone()))
    }

    fn heard(&self) -> u64 {
        self.0.state().heard
    }
}

impl Cdp for SharedPipe {
    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
        self.0.send(session, method, params)
    }

    fn send_both(&mut self, first: Order<'_>, second: Order<'_>) -> Result<[CallId; 2]> {
        self.0
            .post_together([first, second], Some(AnswerTo::Signals))
    }

    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.0.call(session, method, params, timeout)
    }

    fn call_all(
        &mut self,
        session: Option<&str>,
        calls: Vec<(&'static str, Value)>,
        timeout: Duration,
    ) -> Result<()> {
        self.0.call_all(session, calls, timeout)
    }

    fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
        self.0.next(wait)
    }

    fn share(&self) -> Box<dyn Cdp> {
        Box::new(SharedPipe(self.0.clone()))
    }

    fn heard(&self) -> u64 {
        self.0.state().heard
    }
}

impl Drop for PipeCdp {
    fn drop(&mut self) {
        self.0.close("ブラウザとの通信を閉じました");
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnswerTo {
    Signals,
    Caller,
}

struct Waiting {
    method: String,
    to: AnswerTo,
}

struct Open {
    outgoing: SyncSender<Vec<u8>>,
    _interrupt: PipeWriter,
}

struct Closed {
    reason: String,
    at: Instant,
}

struct Unread {
    signals: VecDeque<(CdpSignal, usize)>,
    size: usize,
    limit: usize,
}

impl Unread {
    fn new(limit: usize) -> Self {
        Self {
            signals: VecDeque::new(),
            size: 0,
            limit,
        }
    }

    fn has_room_for(&self, size: usize) -> bool {
        self.signals.is_empty() || self.size + size <= self.limit
    }

    fn push(&mut self, signal: CdpSignal, size: usize) {
        self.size += size;
        self.signals.push_back((signal, size));
    }

    fn pop(&mut self) -> Option<CdpSignal> {
        let (signal, size) = self.signals.pop_front()?;
        self.size -= size;
        Some(signal)
    }
}

struct State {
    last_id: CallId,
    heard: u64,
    open: Option<Open>,
    waiting: BTreeMap<CallId, Waiting>,
    answers: BTreeMap<CallId, Result<Value>>,
    unread: Unread,
    closed: Option<Closed>,
}

impl State {
    fn answer(&mut self, id: CallId, size: usize, result: impl FnOnce(&str) -> Result<Value>) {
        if let Some(waiting) = self.waiting.remove(&id) {
            let result = result(&waiting.method);
            match waiting.to {
                AnswerTo::Signals => self.unread.push(CdpSignal::Answer { id, result }, size),
                AnswerTo::Caller => {
                    self.answers.insert(id, result);
                }
            }
        }
    }

    fn becomes_unread(&self, id: Option<CallId>) -> bool {
        id.is_none_or(|id| {
            self.waiting
                .get(&id)
                .is_some_and(|waiting| waiting.to == AnswerTo::Signals)
        })
    }
}

pub(super) struct Connection {
    state: Mutex<State>,
    changed: Condvar,
}

impl Connection {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait_until<T>(
        &self,
        timeout: Duration,
        mut look: impl FnMut(&mut State) -> Option<T>,
    ) -> Option<T> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state();
        loop {
            if let Some(found) = look(&mut state) {
                return Some(found);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn post(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        answer: Option<AnswerTo>,
    ) -> Result<CallId> {
        let order = Order {
            session,
            method,
            params,
        };
        let [id] = self.post_together([order], answer)?;
        Ok(id)
    }

    fn post_together<const ORDERS: usize>(
        &self,
        orders: [Order<'_>; ORDERS],
        answer: Option<AnswerTo>,
    ) -> Result<[CallId; ORDERS]> {
        let mut state = self.state();
        if let Some(closed) = &state.closed {
            return Err(Error::new(ErrorCode::BrowserCrashed, &closed.reason));
        }
        let mut last_id = state.last_id;
        let mut bytes = Vec::new();
        let posted = orders.map(|order| {
            last_id += 1;
            let Order {
                session,
                method,
                params,
            } = order;
            let mut message = json!({ "id": last_id, "method": method, "params": params });
            if let Some(session) = session {
                message["sessionId"] = session.into();
            }
            bytes.extend(message.to_string().into_bytes());
            bytes.push(0);
            (last_id, method)
        });
        let queued = state
            .open
            .as_ref()
            .is_some_and(|open| open.outgoing.try_send(bytes).is_ok());
        if !queued {
            return Err(Error::new(
                ErrorCode::Unavailable,
                format!(
                    "{}: ブラウザが要求を受け取りません",
                    posted.map(|(_, method)| method).join("、")
                ),
            ));
        }
        state.last_id = last_id;
        if let Some(to) = answer {
            for (id, method) in posted {
                let method = method.to_owned();
                state.waiting.insert(id, Waiting { method, to });
            }
        }
        Ok(posted.map(|(id, _)| id))
    }

    fn send(&self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
        self.post(session, method, params, Some(AnswerTo::Signals))
    }

    fn call(
        &self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.post(session, method, params, Some(AnswerTo::Caller))?;
        self.answer_to(id, method, timeout)
    }

    fn call_all(
        &self,
        session: Option<&str>,
        calls: Vec<(&'static str, Value)>,
        timeout: Duration,
    ) -> Result<()> {
        let until = Instant::now() + timeout;
        let asked: Vec<(&str, Result<CallId>)> = calls
            .into_iter()
            .map(|(method, params)| {
                let caller = Some(AnswerTo::Caller);
                (method, self.post(session, method, params, caller))
            })
            .collect();
        let answers = asked.into_iter().map(|(method, asked)| {
            let left = until.saturating_duration_since(Instant::now());
            self.answer_to(asked?, method, left).map(drop)
        });
        answers.fold(Ok(()), Result::and)
    }

    fn answer_to(&self, id: CallId, method: &str, timeout: Duration) -> Result<Value> {
        self.wait_until(timeout, |state| state.answers.remove(&id))
            .unwrap_or_else(|| {
                let mut state = self.state();
                state.waiting.remove(&id);
                state.answers.remove(&id).unwrap_or_else(|| {
                    Err(Error::new(
                        ErrorCode::Timeout,
                        format!("{method}: ブラウザが {timeout:?} 以内に応答しませんでした"),
                    ))
                })
            })
    }

    fn next(&self, wait: Duration) -> Option<CdpSignal> {
        self.wait_until(wait, |state| state.unread.pop())
    }

    pub(super) fn ask_to_quit(&self) -> Result<()> {
        self.post(None, "Browser.close", json!({}), None).map(drop)
    }

    pub(super) fn closed_at(&self) -> Option<Instant> {
        self.state().closed.as_ref().map(|closed| closed.at)
    }

    pub(super) fn close(&self, reason: &str) {
        let mut state = self.state();
        if state.closed.is_some() {
            return;
        }
        state.closed = Some(Closed {
            reason: reason.to_owned(),
            at: Instant::now(),
        });
        state.open = None;
        let waiting: Vec<CallId> = state.waiting.keys().copied().collect();
        for id in waiting {
            state.answer(id, 0, |_| {
                Err(Error::new(ErrorCode::BrowserCrashed, reason))
            });
        }
        let reason = reason.to_owned();
        state.unread.push(CdpSignal::Closed { reason }, 0);
        self.changed.notify_all();
    }

    fn while_open<T>(&self, act: impl FnOnce() -> T) -> Option<T> {
        let state = self.state();
        state.closed.is_none().then(act)
    }

    fn deliver(&self, bytes: &[u8]) -> std::result::Result<(), String> {
        let incoming = Incoming::parse(bytes)
            .map_err(|error| format!("ブラウザの応答を読み取れません: {error}"))?;
        let size = bytes.len() + incoming.overhead();
        let mut state = self.state();
        if state.closed.is_some() {
            return Ok(());
        }
        state.heard += 1;
        if state.becomes_unread(incoming.id) && !state.unread.has_room_for(size) {
            return Err(format!(
                "ブラウザからの未処理の通知が上限の {} MiB を超えました",
                state.unread.limit / 1024 / 1024
            ));
        }
        match (incoming.id, incoming.method) {
            (Some(id), _) => state.answer(id, size, |method| {
                incoming.answer.map_err(|refusal| {
                    let (text, _) = redact::clip(&refusal.message, MAX_TEXT_CHARS);
                    Error::new(refusal.code, format!("{method}: {text}"))
                })
            }),
            (None, Some(method)) => {
                let event = CdpEvent {
                    session: incoming.session,
                    method,
                    params: incoming.params,
                };
                state.unread.push(CdpSignal::Event(event), size);
            }
            (None, None) => {}
        }
        self.changed.notify_all();
        Ok(())
    }
}

fn never_block(pipe: &OwnedFd) -> io::Result<()> {
    // SAFETY: both calls access no memory of this process, and `pipe` keeps the descriptor open.
    unsafe {
        let flags = libc::fcntl(pipe.as_raw_fd(), libc::F_GETFL);
        if flags == -1
            || libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) == -1
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn write_messages(
    mut input: File,
    queued: &Receiver<Vec<u8>>,
    interrupted: &PipeReader,
    connection: &Connection,
) -> io::Result<()> {
    for message in queued {
        let mut rest = message.as_slice();
        while !rest.is_empty() {
            if !ready(&input, libc::POLLOUT, interrupted)? {
                return Ok(());
            }
            let part = &rest[..rest.len().min(CHUNK)];
            match connection.while_open(|| input.write(part)) {
                None => return Ok(()),
                Some(Ok(written)) => rest = &rest[written..],
                Some(Err(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Some(Err(error)) => return Err(error),
            }
        }
    }
    Ok(())
}

fn read_messages(mut output: File, interrupted: &PipeReader, connection: &Connection) -> String {
    let mut messages = Messages::new(MAX_MESSAGE);
    let mut chunk = vec![0; CHUNK];
    loop {
        match ready(&output, libc::POLLIN, interrupted) {
            Ok(true) => {}
            Ok(false) => return "ブラウザとの通信を閉じました".into(),
            Err(error) => return format!("ブラウザから受信できません: {error}"),
        }
        let read = match output.read(&mut chunk) {
            Ok(0) => return "ブラウザとの接続が切れました".into(),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return format!("ブラウザから受信できません: {error}"),
        };
        let mut rest = &chunk[..read];
        loop {
            match messages.take(&mut rest) {
                Ok(None) => break,
                Ok(Some(message)) => {
                    if let Err(reason) = connection.deliver(&message) {
                        return reason;
                    }
                }
                Err(TooLong) => {
                    return format!(
                        "ブラウザの応答が上限の {} MiB を超えました",
                        MAX_MESSAGE / 1024 / 1024
                    );
                }
            }
        }
    }
}

fn ready(pipe: &File, events: libc::c_short, interrupted: &PipeReader) -> io::Result<bool> {
    let watch = |fd, events| libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    let mut watched = [
        watch(pipe.as_raw_fd(), events),
        watch(interrupted.as_raw_fd(), libc::POLLIN),
    ];
    loop {
        // SAFETY: `watched` holds two valid entries whose descriptors the arguments keep open.
        if unsafe { libc::poll(watched.as_mut_ptr(), 2, -1) } >= 0 {
            return Ok(watched[1].revents == 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct TooLong;

struct Messages {
    pending: Vec<u8>,
    limit: usize,
}

impl Messages {
    fn new(limit: usize) -> Self {
        Self {
            pending: Vec::new(),
            limit,
        }
    }

    fn take(&mut self, input: &mut &[u8]) -> std::result::Result<Option<Vec<u8>>, TooLong> {
        let end = input.iter().position(|byte| *byte == 0);
        let part = &input[..end.unwrap_or(input.len())];
        if self.pending.len() + part.len() > self.limit {
            return Err(TooLong);
        }
        self.pending.extend_from_slice(part);
        *input = &input[end.map_or(input.len(), |end| end + 1)..];
        Ok(end.map(|_| std::mem::take(&mut self.pending)))
    }
}

struct Refusal {
    code: ErrorCode,
    message: String,
}

struct Incoming {
    id: Option<CallId>,
    session: Option<String>,
    method: Option<String>,
    params: Value,
    answer: std::result::Result<Value, Refusal>,
}

impl Incoming {
    fn overhead(&self) -> usize {
        let values = values_in(&self.params) + self.answer.as_ref().map_or(0, values_in);
        size_of::<CdpSignal>() + values * size_of::<(String, Value)>()
    }

    fn parse(bytes: &[u8]) -> std::result::Result<Incoming, serde_json::Error> {
        #[derive(Deserialize)]
        struct Head {
            id: Option<CallId>,
            #[serde(rename = "sessionId")]
            session: Option<String>,
            method: Option<String>,
        }
        #[derive(Deserialize)]
        struct Failure {
            message: String,
        }
        #[derive(Deserialize)]
        struct Body {
            #[serde(default)]
            params: Value,
            #[serde(default)]
            result: Value,
            error: Option<Failure>,
        }
        let head: Head = serde_json::from_slice(bytes)?;
        let body = serde_json::from_slice::<Body>(bytes)
            .or_else(|_| serde_json::from_slice(&replace_lone_surrogates(bytes)));
        let (params, answer) = match body {
            Ok(Body {
                error: Some(failure),
                ..
            }) => (
                Value::Null,
                Err(Refusal {
                    code: ErrorCode::Unavailable,
                    message: failure.message,
                }),
            ),
            Ok(body) => (body.params, Ok(body.result)),
            Err(error) => (
                Value::Null,
                Err(Refusal {
                    code: ErrorCode::TooLarge,
                    message: format!("応答を読み取れません: {error}"),
                }),
            ),
        };
        Ok(Incoming {
            id: head.id,
            session: head.session,
            method: head.method,
            params,
            answer,
        })
    }
}

fn values_in(value: &Value) -> usize {
    1 + match value {
        Value::Array(items) => items.iter().map(values_in).sum(),
        Value::Object(fields) => fields.values().map(values_in).sum(),
        _ => 0,
    }
}

fn replace_lone_surrogates(json: &[u8]) -> Vec<u8> {
    let mut json = json.to_vec();
    let mut at = 0;
    while at < json.len() {
        if json[at] != b'\\' {
            at += 1;
            continue;
        }
        at += match escaped_unit(&json, at) {
            None => 2,
            Some(0xD800..=0xDBFF)
                if matches!(escaped_unit(&json, at + 6), Some(0xDC00..=0xDFFF)) =>
            {
                12
            }
            Some(0xD800..=0xDFFF) => {
                json[at + 2..at + 6].copy_from_slice(b"fffd");
                6
            }
            Some(_) => 6,
        };
    }
    json
}

fn escaped_unit(json: &[u8], at: usize) -> Option<u16> {
    let digits = json.get(at..at + 6)?.strip_prefix(b"\\u")?;
    u16::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};

    use super::*;

    const LONG: Duration = Duration::from_secs(30);
    const SOON: Duration = Duration::from_millis(20);

    struct Browser {
        input: BufReader<PipeReader>,
        output: PipeWriter,
    }

    impl Browser {
        fn connect() -> (PipeCdp, Browser) {
            Browser::connect_with_unread_limit(MAX_UNREAD)
        }

        fn connect_with_unread_limit(limit: usize) -> (PipeCdp, Browser) {
            let (input, to_browser) = io::pipe().unwrap();
            let (from_browser, output) = io::pipe().unwrap();
            let cdp =
                PipeCdp::with_unread_limit(to_browser.into(), from_browser.into(), limit).unwrap();
            let input = BufReader::new(input);
            (cdp, Browser { input, output })
        }

        fn asked(&mut self) -> Value {
            let mut message = Vec::new();
            self.input.read_until(0, &mut message).unwrap();
            assert_eq!(message.pop(), Some(0));
            serde_json::from_slice(&message).unwrap()
        }

        fn say(&mut self, bytes: &[u8]) {
            self.output.write_all(bytes).unwrap();
        }
    }

    fn event(method: &str) -> CdpSignal {
        CdpSignal::Event(CdpEvent {
            session: None,
            method: method.into(),
            params: Value::Null,
        })
    }

    fn code<T>(result: Result<T>) -> Option<ErrorCode> {
        result.err().map(|error| error.code)
    }

    fn eventually(mut happens: impl FnMut() -> bool) {
        let deadline = Instant::now() + LONG;
        while !happens() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn bytes_waiting_in(pipe: &PipeReader) -> usize {
        let mut waiting: libc::c_int = 0;
        // SAFETY: FIONREAD writes one int to `waiting`, and `pipe` keeps the descriptor open.
        let asked = unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut waiting) };
        assert_eq!(asked, 0);
        waiting.try_into().unwrap()
    }

    fn send_more_than_the_pipe_holds(cdp: &mut PipeCdp, browser: &Browser) {
        let expression = " ".repeat(60_000);
        for _ in 0..12 {
            cdp.send(None, "Runtime.evaluate", json!({"expression": expression}))
                .unwrap();
        }
        cdp.send(None, "Input.insertText", json!({"text": "queued"}))
            .unwrap();
        eventually(|| bytes_waiting_in(browser.input.get_ref()) > 0);
    }

    #[test]
    fn a_request_is_one_message_with_its_session() {
        let (mut cdp, mut browser) = Browser::connect();
        let first = cdp.send(None, "Target.getTargets", json!({})).unwrap();
        let second = cdp.send(Some("s"), "Page.enable", json!({"a": 1})).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            browser.asked(),
            json!({"id": first, "method": "Target.getTargets", "params": {}})
        );
        assert_eq!(
            browser.asked(),
            json!({"id": second, "method": "Page.enable", "params": {"a": 1}, "sessionId": "s"})
        );
    }

    #[test]
    fn two_orders_are_taken_together_or_not_at_all() {
        let order = |session, method| Order {
            session,
            method,
            params: json!({}),
        };
        let close = || order(None, "Target.closeTarget");
        let run = || order(Some("s"), "Runtime.runIfWaitingForDebugger");
        let (mut cdp, mut browser) = Browser::connect();
        let [closed, ran] = cdp.send_both(close(), run()).unwrap();
        assert_eq!(browser.asked()["id"], closed);
        let asked = browser.asked();
        assert_eq!(
            (&asked["id"], &asked["sessionId"]),
            (&json!(ran), &json!("s"))
        );

        while cdp.send(None, "Page.enable", json!({})).is_ok() {}
        let last_id = cdp.0.state().last_id;
        assert_eq!(
            code(cdp.send_both(close(), run())),
            Some(ErrorCode::Unavailable)
        );
        assert_eq!(cdp.0.state().last_id, last_id);
    }

    #[test]
    fn calls_that_belong_together_are_all_sent_before_the_first_answer() {
        let (mut cdp, mut browser) = Browser::connect();
        let calling = thread::spawn(move || {
            let calls = vec![("Page.enable", json!({})), ("Runtime.enable", json!({}))];
            cdp.call_all(Some("s"), calls, Duration::from_secs(20))
        });
        let asked = [browser.asked(), browser.asked()];
        let methods = asked.each_ref().map(|call| call["method"].clone());
        assert_eq!(methods, ["Page.enable", "Runtime.enable"]);
        for call in asked {
            let answer = json!({"id": call["id"], "result": {}});
            browser.say(format!("{answer}\0").as_bytes());
        }
        assert_eq!(calling.join().unwrap(), Ok(()));
    }

    #[test]
    fn split_and_joined_messages_arrive_one_by_one() {
        let (mut cdp, mut browser) = Browser::connect();
        browser.say(b"{\"method\":\"A\"}\0{\"method\":\"B\"}\0{\"met");
        assert_eq!(cdp.next(LONG), Some(event("A")));
        assert_eq!(cdp.next(LONG), Some(event("B")));
        assert_eq!(cdp.next(SOON), None);
        browser.say(b"hod\":\"C\"}");
        assert_eq!(cdp.next(SOON), None);
        browser.say(b"\0");
        assert_eq!(cdp.next(LONG), Some(event("C")));
    }

    #[test]
    fn a_message_over_the_limit_is_refused_before_its_end() {
        let mut messages = Messages::new(4);
        let mut input: &[u8] = b"1234\x0012";
        assert_eq!(messages.take(&mut input), Ok(Some(b"1234".to_vec())));
        assert_eq!(messages.take(&mut input), Ok(None));
        assert_eq!(messages.take(&mut b"345".as_slice()), Err(TooLong));
    }

    #[test]
    fn an_answer_that_arrives_during_another_call_stays_queued() {
        let (mut cdp, mut browser) = Browser::connect();
        let sent = cdp.send(None, "Runtime.evaluate", json!({})).unwrap();
        let peer = thread::spawn(move || {
            browser.asked();
            let called = browser.asked()["id"].clone();
            browser.say(format!("{{\"id\":{sent},\"result\":{{\"late\":1}}}}\0").as_bytes());
            browser.say(b"{\"method\":\"A\"}\0");
            browser.say(format!("{{\"id\":{called},\"result\":{{\"mine\":1}}}}\0").as_bytes());
            browser
        });
        assert_eq!(
            cdp.call(None, "Page.enable", json!({}), LONG),
            Ok(json!({"mine": 1}))
        );
        assert_eq!(
            cdp.next(LONG),
            Some(CdpSignal::Answer {
                id: sent,
                result: Ok(json!({"late": 1}))
            })
        );
        assert_eq!(cdp.next(LONG), Some(event("A")));
        assert_eq!(cdp.next(SOON), None);
        peer.join().unwrap();
    }

    #[test]
    fn eof_ends_every_waiting_call() {
        let (mut cdp, mut browser) = Browser::connect();
        let first = cdp.send(None, "A", json!({})).unwrap();
        let second = cdp.send(None, "B", json!({})).unwrap();
        let peer = thread::spawn(move || {
            for _ in 0..3 {
                browser.asked();
            }
        });
        assert_eq!(
            code(cdp.call(None, "C", json!({}), LONG)),
            Some(ErrorCode::BrowserCrashed)
        );
        peer.join().unwrap();
        for expected in [first, second] {
            assert!(matches!(
                cdp.next(LONG),
                Some(CdpSignal::Answer { id, result: Err(error) })
                    if id == expected && error.code == ErrorCode::BrowserCrashed
            ));
        }
        assert!(matches!(cdp.next(LONG), Some(CdpSignal::Closed { .. })));
        assert_eq!(cdp.next(SOON), None);
        assert_eq!(
            code(cdp.send(None, "D", json!({}))),
            Some(ErrorCode::BrowserCrashed)
        );
    }

    fn long_event() -> Vec<u8> {
        let text = "x".repeat(100 * 1024);
        format!("{{\"method\":\"A\",\"params\":\"{text}\"}}\0").into_bytes()
    }

    #[test]
    fn a_flood_of_events_ends_the_waiting_call_with_its_cause() {
        let (mut cdp, mut browser) = Browser::connect_with_unread_limit(1024 * 1024);
        let peer = thread::spawn(move || {
            browser.asked();
            while browser.output.write_all(&long_event()).is_ok() {}
        });
        let error = cdp.call(None, "Page.enable", json!({}), LONG).unwrap_err();
        assert_eq!(error.code, ErrorCode::BrowserCrashed);
        assert!(error.message.contains("上限の 1 MiB"), "{error}");
        peer.join().unwrap();
        let mut events = 0;
        let reason = loop {
            match cdp.next(LONG).unwrap() {
                CdpSignal::Closed { reason } => break reason,
                _ => events += 1,
            }
        };
        assert_eq!((events, reason), (10, error.message));
    }

    #[test]
    fn events_that_are_read_make_room_for_more() {
        let (mut cdp, mut browser) = Browser::connect_with_unread_limit(1024 * 1024);
        for _ in 0..5 {
            for _ in 0..8 {
                browser.say(&long_event());
            }
            for _ in 0..8 {
                assert!(matches!(cdp.next(LONG), Some(CdpSignal::Event(_))));
            }
        }
        assert_eq!(cdp.0.state().unread.size, 0);
    }

    #[test]
    fn a_full_queue_still_lets_the_awaited_answer_through() {
        let (mut cdp, mut browser) = Browser::connect_with_unread_limit(1);
        let peer = thread::spawn(move || {
            let id = browser.asked()["id"].clone();
            browser.say(&long_event());
            browser.say(format!("{{\"id\":{id},\"result\":7}}\0").as_bytes());
            browser
        });
        assert_eq!(cdp.call(None, "Page.enable", json!({}), LONG), Ok(json!(7)));
        assert!(matches!(cdp.next(LONG), Some(CdpSignal::Event(_))));
        assert_eq!(cdp.next(SOON), None);
        peer.join().unwrap();
    }

    #[test]
    fn many_small_values_count_with_what_they_take_in_memory() {
        let zeros = format!("{{\"method\":\"A\",\"params\":[0{}]}}", ",0".repeat(999));
        let incoming = Incoming::parse(zeros.as_bytes()).unwrap();
        assert!(incoming.overhead() >= 1000 * size_of::<Value>());
    }

    #[test]
    fn a_browser_that_stops_reading_closes_the_connection() {
        let (mut cdp, browser) = Browser::connect();
        drop(browser.input);
        let deadline = Instant::now() + LONG;
        let mut sent = Vec::new();
        while let Ok(id) = cdp.send(None, "Page.enable", json!({})) {
            assert!(Instant::now() < deadline);
            sent.push(id);
            thread::sleep(Duration::from_millis(5));
        }
        for expected in sent {
            assert!(matches!(
                cdp.next(LONG),
                Some(CdpSignal::Answer { id, result: Err(_) }) if id == expected
            ));
        }
        assert!(matches!(cdp.next(LONG), Some(CdpSignal::Closed { .. })));
    }

    #[test]
    fn an_answer_after_the_time_limit_is_dropped() {
        let (mut cdp, mut browser) = Browser::connect();
        assert_eq!(
            code(cdp.call(None, "Page.enable", json!({}), SOON)),
            Some(ErrorCode::Timeout)
        );
        let id = browser.asked()["id"].clone();
        browser.say(format!("{{\"id\":{id},\"result\":{{}}}}\0{{\"method\":\"A\"}}\0").as_bytes());
        assert_eq!(cdp.next(LONG), Some(event("A")));
    }

    #[test]
    fn a_refused_call_names_the_method_and_the_reason() {
        let (mut cdp, mut browser) = Browser::connect();
        let id = cdp.send(None, "DOM.getBoxModel", json!({})).unwrap();
        browser.say(
            format!("{{\"id\":{id},\"error\":{{\"code\":-32000,\"message\":\"No box\"}}}}\0")
                .as_bytes(),
        );
        assert_eq!(
            cdp.next(LONG),
            Some(CdpSignal::Answer {
                id,
                result: Err(Error::new(
                    ErrorCode::Unavailable,
                    "DOM.getBoxModel: No box"
                ))
            })
        );
    }

    #[test]
    fn page_text_with_a_lone_surrogate_keeps_the_connection() {
        let (mut cdp, mut browser) = Browser::connect();
        browser.say(br#"{"method":"A","params":["a\ud800b","\ud83d\ude00","\\ud800"]}"#);
        browser.say(b"\0");
        assert_eq!(
            cdp.next(LONG),
            Some(CdpSignal::Event(CdpEvent {
                session: None,
                method: "A".into(),
                params: json!(["a\u{fffd}b", "😀", "\\ud800"]),
            }))
        );
    }

    #[test]
    fn an_answer_nested_too_deeply_fails_only_its_own_call() {
        let (mut cdp, mut browser) = Browser::connect();
        let id = cdp.send(None, "Runtime.evaluate", json!({})).unwrap();
        let nested = "[".repeat(200) + &"]".repeat(200);
        browser.say(format!("{{\"id\":{id},\"result\":{nested}}}\0").as_bytes());
        assert!(matches!(
            cdp.next(LONG),
            Some(CdpSignal::Answer { id: answered, result: Err(error) })
                if answered == id && error.code == ErrorCode::TooLarge
        ));
        browser.say(b"{\"method\":\"A\"}\0");
        assert_eq!(cdp.next(LONG), Some(event("A")));
    }

    #[test]
    fn bytes_that_are_no_message_close_the_connection() {
        let (mut cdp, mut browser) = Browser::connect();
        browser.say(b"not json\0");
        assert!(matches!(cdp.next(LONG), Some(CdpSignal::Closed { .. })));
    }

    #[test]
    fn nothing_is_written_once_the_connection_is_reported_closed() {
        let (mut cdp, browser) = Browser::connect();
        send_more_than_the_pipe_holds(&mut cdp, &browser);
        let Browser { mut input, output } = browser;
        drop(output);
        while !matches!(cdp.next(LONG).unwrap(), CdpSignal::Closed { .. }) {}
        let written = bytes_waiting_in(input.get_ref());
        let mut received = Vec::new();
        input.read_to_end(&mut received).unwrap();
        assert_eq!(received.len(), written);
        let text = String::from_utf8(received).unwrap();
        assert!(!text.contains("Input.insertText"));
    }

    #[test]
    fn a_browser_that_reads_nothing_holds_up_neither_thread() {
        let (mut cdp, browser) = Browser::connect();
        send_more_than_the_pipe_holds(&mut cdp, &browser);
        let held_by_threads = Arc::downgrade(&cdp.0);
        drop(cdp);
        eventually(|| held_by_threads.strong_count() == 0);
        assert!(bytes_waiting_in(browser.input.get_ref()) > 0);
    }

    #[test]
    fn a_dropped_connection_closes_both_pipes() {
        let (cdp, mut browser) = Browser::connect();
        drop(cdp);
        let mut rest = Vec::new();
        browser.input.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"");
        let deadline = Instant::now() + LONG;
        while browser.output.write_all(b"x").is_ok() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    }
}
