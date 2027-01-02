use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

use crate::browser::{BrowserProcess, CallId, Cdp, CdpEvent, CdpSignal, Launched, Launcher};
use crate::error::{Error, ErrorCode, Result};
use crate::model::{Load, Phase, SessionView, Viewport};
use crate::outbox::Outbox;
use crate::session::{Answer, Origin, Session};
use crate::wire::{Reply, Request};

pub fn scratch() -> TempDir {
    tempfile::tempdir().unwrap()
}

pub fn short_scratch() -> TempDir {
    const LONGEST_BASE_OF_A_SOCKET: usize = 48;
    let directory = scratch();
    let length = directory.path().canonicalize().unwrap().as_os_str().len();
    if length <= LONGEST_BASE_OF_A_SOCKET {
        directory
    } else {
        tempfile::tempdir_in("/tmp").unwrap()
    }
}

pub fn git(directory: &Path, arguments: &[&OsStr]) {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
    let output = command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(directory)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(arguments)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {arguments:?}: {output:?}");
}

pub fn worktree() -> TempDir {
    let directory = scratch();
    git(directory.path(), &["init".as_ref(), "--quiet".as_ref()]);
    git(
        directory.path(),
        &[
            "commit".as_ref(),
            "--quiet".as_ref(),
            "--allow-empty".as_ref(),
            "--message=first".as_ref(),
        ],
    );
    directory
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotAWorktree {
    WithoutGit,
    EmptyGit,
    BareGit,
}

impl NotAWorktree {
    pub fn make(self) -> TempDir {
        let directory = scratch();
        match self {
            NotAWorktree::WithoutGit => {}
            NotAWorktree::EmptyGit => std::fs::create_dir(directory.path().join(".git")).unwrap(),
            NotAWorktree::BareGit => git(
                directory.path(),
                &[
                    "init".as_ref(),
                    "--quiet".as_ref(),
                    "--bare".as_ref(),
                    ".git".as_ref(),
                ],
            ),
        }
        directory
    }
}

pub fn session_view() -> SessionView {
    SessionView {
        appearance: Default::default(),
        now: None,
        load_since: None,
        revision: 1,
        identity: "/repo".into(),
        phase: Phase::Ready,
        browser: Some("Chrome/159.0".into()),
        url: "http://localhost:3000/".into(),
        title: "Fixture".into(),
        load: Load::Loaded,
        can_go_back: false,
        can_go_forward: false,
        viewport: Viewport::DESKTOP,
        frozen: None,
        console_seq: 0,
        network_seq: 0,
        feedback_revision: 0,
        live: 1,
        target: 1,
        file_chooser: None,
        recording: None,
        tab: 0,
        turn: 0,
        tabs: Vec::new(),
        agent_waits: None,
        steps: None,
        trial: None,
        connection: Default::default(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub id: CallId,
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

type Script = Box<dyn FnMut(&Call) -> Result<Value> + Send>;

#[derive(Default)]
struct CdpState {
    calls: Vec<Call>,
    heard: u64,
    once: HashMap<String, VecDeque<Result<Value>>>,
    scripts: HashMap<String, Script>,
    held: HashSet<String>,
    waiting: Vec<Call>,
    signals: VecDeque<CdpSignal>,
    times_heard_out: u64,
    closed: Option<String>,
}

impl CdpState {
    fn answer_to(&mut self, call: &Call) -> Result<Value> {
        self.heard += 1;
        if let Some(result) = self
            .once
            .get_mut(&call.method)
            .and_then(VecDeque::pop_front)
        {
            return result;
        }
        match self.scripts.get_mut(&call.method) {
            Some(script) => script(call),
            None => Ok(serde_json::json!({})),
        }
    }

    fn record(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<Call> {
        if let Some(reason) = &self.closed {
            return Err(Error::new(ErrorCode::BrowserCrashed, reason.clone()));
        }
        let call = Call {
            id: self.calls.len() as CallId + 1,
            session: session.map(str::to_owned),
            method: method.to_owned(),
            params,
        };
        self.calls.push(call.clone());
        Ok(call)
    }
}

#[derive(Clone, Default)]
pub struct FakeCdp(Arc<(Mutex<CdpState>, Condvar)>);

impl FakeCdp {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, CdpState> {
        self.0.0.lock().unwrap()
    }

    fn change<T>(&self, change: impl FnOnce(&mut CdpState) -> T) -> T {
        let result = change(&mut self.state());
        self.0.1.notify_all();
        result
    }

    fn wait_until<T>(
        &self,
        timeout: Duration,
        mut look: impl FnMut(&mut CdpState) -> Option<T>,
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
            state = self.0.1.wait_timeout(state, left).unwrap().0;
        }
    }

    pub fn answer(&self, method: &str, result: Result<Value>) {
        self.answer_with(method, move |_| result.clone());
    }

    pub fn answer_once(&self, method: &str, result: Result<Value>) {
        self.change(|state| {
            state
                .once
                .entry(method.to_owned())
                .or_default()
                .push_back(result);
        });
    }

    pub fn answer_with(
        &self,
        method: &str,
        script: impl FnMut(&Call) -> Result<Value> + Send + 'static,
    ) {
        self.change(|state| {
            state.scripts.insert(method.to_owned(), Box::new(script));
        });
    }

    pub fn hold(&self, method: &str) {
        self.change(|state| {
            state.held.insert(method.to_owned());
        });
    }

    pub fn pass(&self, method: &str) {
        self.change(|state| state.held.remove(method));
    }

    pub fn release(&self, method: &str) {
        self.change(|state| {
            state.held.remove(method);
            let (released, waiting) = std::mem::take(&mut state.waiting)
                .into_iter()
                .partition(|call| call.method == method);
            state.waiting = waiting;
            let released: Vec<Call> = released;
            for call in released {
                let result = state.answer_to(&call);
                state.signals.push_back(CdpSignal::Answer {
                    id: call.id,
                    result,
                });
            }
        });
    }

    pub fn emit(&self, session: Option<&str>, method: &str, params: Value) {
        self.change(|state| {
            state.heard += 1;
            state.signals.push_back(CdpSignal::Event(CdpEvent {
                session: session.map(str::to_owned),
                method: method.to_owned(),
                params,
            }));
        });
    }

    pub fn times_heard_out(&self) -> u64 {
        self.state().times_heard_out
    }

    /// Whether whoever listens has acted on every signal that was there when
    /// `times_heard_out` was read: it asked for one more and there was none.
    pub fn is_heard_out_since(&self, times: u64, timeout: Duration) -> bool {
        let heard_out = |state: &mut CdpState| {
            let nothing_will_come = state.closed.is_some() && state.signals.is_empty();
            (state.times_heard_out > times || nothing_will_come).then_some(())
        };
        self.wait_until(timeout, heard_out).is_some()
    }

    pub fn close(&self, reason: &str) {
        self.change(|state| {
            if state.closed.is_none() {
                state.closed = Some(reason.to_owned());
                state.signals.push_back(CdpSignal::Closed {
                    reason: reason.to_owned(),
                });
            }
        });
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state().calls.clone()
    }

    pub fn calls_of(&self, method: &str) -> Vec<Call> {
        let mut calls = self.calls();
        calls.retain(|call| call.method == method);
        calls
    }

    pub fn wait_for_calls(&self, method: &str, count: usize, timeout: Duration) -> Vec<Call> {
        self.wait_until(timeout, |state| {
            let found: Vec<Call> = state
                .calls
                .iter()
                .filter(|call| call.method == method)
                .cloned()
                .collect();
            (found.len() >= count).then_some(found)
        })
        .unwrap_or_else(|| panic!("no {count} calls of {method}: {:?}", self.calls()))
    }
}

impl Cdp for FakeCdp {
    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
        self.change(|state| {
            let call = state.record(session, method, params)?;
            let id = call.id;
            if state.held.contains(method) {
                state.waiting.push(call);
            } else {
                let result = state.answer_to(&call);
                state.signals.push_back(CdpSignal::Answer { id, result });
            }
            Ok(id)
        })
    }

    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let call = self.change(|state| state.record(session, method, params))?;
        self.wait_until(timeout, |state| {
            if let Some(reason) = &state.closed {
                return Some(Err(Error::new(ErrorCode::BrowserCrashed, reason.clone())));
            }
            (!state.held.contains(method)).then(|| state.answer_to(&call))
        })
        .unwrap_or_else(|| {
            Err(Error::new(
                ErrorCode::Timeout,
                format!("{method} timed out"),
            ))
        })
    }

    fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
        let signal = self.wait_until(wait, |state| state.signals.pop_front());
        signal.or_else(|| {
            self.change(|state| {
                let signal = state.signals.pop_front();
                state.times_heard_out += u64::from(signal.is_none());
                signal
            })
        })
    }

    fn share(&self) -> Box<dyn Cdp> {
        Box::new(self.clone())
    }

    fn heard(&self) -> u64 {
        self.state().heard
    }
}

#[derive(Default)]
struct ProcessState {
    exited: Option<String>,
    stops: usize,
}

#[derive(Clone, Default)]
pub struct FakeProcess(Arc<Mutex<ProcessState>>);

impl FakeProcess {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn exit(&self, reason: &str) {
        self.0.lock().unwrap().exited = Some(reason.to_owned());
    }

    pub fn stops(&self) -> usize {
        self.0.lock().unwrap().stops
    }
}

impl BrowserProcess for FakeProcess {
    fn exited(&mut self) -> Option<String> {
        self.0.lock().unwrap().exited.clone()
    }

    fn stop(&mut self) -> Result<()> {
        let mut state = self.0.lock().unwrap();
        state.stops += 1;
        state.exited.get_or_insert_with(|| "stopped".to_owned());
        Ok(())
    }
}

#[derive(Clone, Default)]
pub struct FakeBrowser {
    pub cdp: FakeCdp,
    pub process: FakeProcess,
}

#[derive(Default)]
struct LauncherState {
    next: VecDeque<Result<FakeBrowser>>,
    asked: Vec<Option<PathBuf>>,
    last: Option<FakeCdp>,
}

#[derive(Clone, Default)]
pub struct FakeLauncher(Arc<Mutex<LauncherState>>);

impl FakeLauncher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&self) -> FakeBrowser {
        let browser = FakeBrowser::default();
        self.0.lock().unwrap().next.push_back(Ok(browser.clone()));
        browser
    }

    pub fn add_failure(&self, error: Error) {
        self.0.lock().unwrap().next.push_back(Err(error));
    }

    pub fn last_launched(&self) -> Option<FakeCdp> {
        self.0.lock().unwrap().last.clone()
    }

    pub fn asked(&self) -> Vec<Option<PathBuf>> {
        self.0.lock().unwrap().asked.clone()
    }
}

impl Launcher for FakeLauncher {
    fn launch(&mut self, browser: Option<&Path>) -> Result<Launched> {
        let mut state = self.0.lock().unwrap();
        state.asked.push(browser.map(Path::to_owned));
        let FakeBrowser { cdp, process } = state.next.pop_front().unwrap_or_else(|| {
            Err(Error::new(
                ErrorCode::NoBrowser,
                "no browser was added to FakeLauncher",
            ))
        })?;
        state.last = Some(cdp.clone());
        Ok(Launched {
            cdp: Box::new(cdp),
            process: Box::new(process),
            product: "FakeChrome/1.0".into(),
        })
    }
}

type Responder = Box<dyn FnMut(&Request, Origin) -> Result<Answer> + Send>;

struct SessionState {
    respond: Responder,
    requests: Vec<(Request, Origin)>,
    watchers: Vec<(u64, Arc<Outbox>)>,
    attached: u64,
    expected_to_come_back: usize,
    ended: Option<String>,
}

#[derive(Clone)]
pub struct FakeSession(Arc<Mutex<SessionState>>);

impl FakeSession {
    pub fn new(respond: impl FnMut(&Request, Origin) -> Result<Answer> + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(SessionState {
            respond: Box::new(respond),
            requests: Vec::new(),
            watchers: Vec::new(),
            attached: 0,
            expected_to_come_back: 0,
            ended: None,
        })))
    }

    pub fn replying(reply: Reply) -> Self {
        Self::new(move |_, _| {
            Ok(Answer {
                reply: reply.clone(),
                blob: Vec::new(),
            })
        })
    }

    pub fn requests(&self) -> Vec<(Request, Origin)> {
        self.0.lock().unwrap().requests.clone()
    }

    pub fn watchers(&self) -> Vec<Arc<Outbox>> {
        let state = self.0.lock().unwrap();
        state
            .watchers
            .iter()
            .map(|(_, outbox)| outbox.clone())
            .collect()
    }

    pub fn expected_to_come_back(&self) -> usize {
        self.0.lock().unwrap().expected_to_come_back
    }

    pub fn end(&self, reason: &str) {
        let mut state = self.0.lock().unwrap();
        state.ended = Some(reason.to_owned());
        for (_, outbox) in &state.watchers {
            outbox.end(reason);
        }
    }
}

impl Session for FakeSession {
    fn submit(&self, request: Request, origin: Origin) -> mpsc::Receiver<Result<Answer>> {
        let mut state = self.0.lock().unwrap();
        let (answer, answered) = mpsc::channel();
        let result = (state.respond)(&request, origin);
        state.requests.push((request, origin));
        answer.send(result).unwrap();
        answered
    }

    fn attach(&self, outbox: Arc<Outbox>) -> u64 {
        let mut state = self.0.lock().unwrap();
        state.attached += 1;
        let watcher = state.attached;
        state.watchers.push((watcher, outbox));
        watcher
    }

    fn detach(&self, watcher: u64) {
        let mut state = self.0.lock().unwrap();
        state.watchers.retain(|(id, _)| *id != watcher);
    }

    fn expect_a_window_to_come_back(&self) {
        self.0.lock().unwrap().expected_to_come_back += 1;
    }

    fn ended(&self) -> Option<String> {
        self.0.lock().unwrap().ended.clone()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::outbox::Outgoing;

    const SOON: Duration = Duration::from_millis(5);
    const LONG: Duration = Duration::from_secs(30);

    #[test]
    fn a_fake_cdp_answers_from_its_script_and_logs_every_call() {
        let peer = FakeCdp::new();
        let mut cdp = peer.clone();
        peer.answer("Page.navigate", Ok(json!({"frameId": "1"})));
        let failure = Error::new(ErrorCode::LoadFailed, "net::ERR_FAILED");
        peer.answer_once("Page.navigate", Err(failure.clone()));
        peer.answer_with("Echo", |call| Ok(call.params.clone()));

        let navigate = |cdp: &mut FakeCdp| cdp.call(Some("s"), "Page.navigate", json!({}), SOON);
        assert_eq!(navigate(&mut cdp), Err(failure));
        assert_eq!(navigate(&mut cdp), Ok(json!({"frameId": "1"})));
        assert_eq!(cdp.call(None, "Echo", json!([1]), SOON), Ok(json!([1])));
        assert_eq!(
            cdp.call(None, "Page.enable", json!({}), SOON),
            Ok(json!({}))
        );
        assert_eq!(peer.calls().len(), 4);
        assert_eq!(
            peer.calls_of("Page.navigate")[1].session.as_deref(),
            Some("s")
        );
    }

    #[test]
    fn a_call_leaves_other_signals_queued() {
        let peer = FakeCdp::new();
        let mut cdp = peer.clone();
        peer.emit(Some("s"), "Page.loadEventFired", json!({}));
        let sent = cdp.send(None, "Runtime.evaluate", json!({})).unwrap();
        cdp.call(None, "Page.enable", json!({}), SOON).unwrap();
        assert!(matches!(
            cdp.next(SOON),
            Some(CdpSignal::Event(event)) if event.method == "Page.loadEventFired"
        ));
        assert_eq!(
            cdp.next(SOON),
            Some(CdpSignal::Answer {
                id: sent,
                result: Ok(json!({}))
            })
        );
        assert_eq!(cdp.next(SOON), None);
    }

    #[test]
    fn a_held_answer_arrives_after_its_release() {
        let peer = FakeCdp::new();
        let mut cdp = peer.clone();
        peer.hold("Runtime.evaluate");
        let sent = cdp.send(None, "Runtime.evaluate", json!({})).unwrap();
        assert_eq!(cdp.next(SOON), None);
        assert_eq!(
            cdp.call(None, "Runtime.evaluate", json!({}), SOON)
                .unwrap_err()
                .code,
            ErrorCode::Timeout
        );
        peer.release("Runtime.evaluate");
        assert!(matches!(
            cdp.next(SOON),
            Some(CdpSignal::Answer { id, .. }) if id == sent
        ));
    }

    #[test]
    fn a_closed_fake_cdp_says_so_once_and_refuses_calls() {
        let peer = FakeCdp::new();
        let mut cdp = peer.clone();
        peer.close("exit status 1");
        peer.close("again");
        assert_eq!(
            cdp.next(SOON),
            Some(CdpSignal::Closed {
                reason: "exit status 1".into()
            })
        );
        assert_eq!(cdp.next(SOON), None);
        assert_eq!(
            cdp.send(None, "Page.enable", json!({})).unwrap_err().code,
            ErrorCode::BrowserCrashed
        );
        assert_eq!(peer.calls(), []);
    }

    #[test]
    fn a_test_can_wait_for_a_call_made_on_another_thread() {
        let peer = FakeCdp::new();
        let mut cdp = peer.clone();
        let host = std::thread::spawn(move || cdp.send(None, "Page.enable", json!({})));
        assert_eq!(peer.wait_for_calls("Page.enable", 1, LONG).len(), 1);
        host.join().unwrap().unwrap();
    }

    #[test]
    fn a_fake_launcher_hands_out_its_browsers_in_order() {
        let launcher = FakeLauncher::new();
        let first = launcher.add();
        launcher.add_failure(Error::new(ErrorCode::BrowserCrashed, "exit status 1"));
        let mut handed: Box<dyn Launcher> = Box::new(launcher.clone());

        let mut launched = handed.launch(None).unwrap();
        launched.cdp.send(None, "Page.enable", json!({})).unwrap();
        assert_eq!(first.cdp.calls().len(), 1);
        assert_eq!(launched.process.exited(), None);
        first.process.exit("signal 9");
        assert_eq!(launched.process.exited().as_deref(), Some("signal 9"));
        launched.process.stop().unwrap();
        assert_eq!(first.process.stops(), 1);

        let code = |result: Result<Launched>| result.err().map(|error| error.code);
        assert_eq!(
            code(handed.launch(Some(Path::new("/chrome")))),
            Some(ErrorCode::BrowserCrashed)
        );
        assert_eq!(code(handed.launch(None)), Some(ErrorCode::NoBrowser));
        assert_eq!(
            launcher.asked(),
            [None, Some(PathBuf::from("/chrome")), None]
        );
    }

    #[test]
    fn a_fake_session_replies_and_tells_its_watchers_when_it_ends() {
        let fake = FakeSession::replying(Reply::Done);
        let session: Arc<dyn Session> = Arc::new(fake.clone());
        let answer = session.submit(Request::Status, Origin::Cli).recv().unwrap();
        assert_eq!(answer.unwrap().reply, Reply::Done);
        assert_eq!(fake.requests(), [(Request::Status, Origin::Cli)]);

        let outbox = Outbox::new();
        let gone = session.attach(Outbox::new());
        session.attach(outbox.clone());
        session.detach(gone);
        assert_eq!(fake.watchers().len(), 1);
        assert_eq!(session.ended(), None);
        fake.end("closed");
        assert_eq!(session.ended().as_deref(), Some("closed"));
        assert_eq!(
            outbox.next(Duration::ZERO),
            Some(Outgoing::Ended {
                reason: "closed".into()
            })
        );
    }
}
