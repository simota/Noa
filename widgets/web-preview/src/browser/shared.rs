use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{
    BLANK, BrowserProcess, CallId, Cdp, CdpEvent, CdpSignal, Launched, Launcher, Order, is_blank,
};
use crate::error::{Error, ErrorCode, Result};

const TIME_FOR_A_PAGE: Duration = Duration::from_secs(10);
const LISTEN: Duration = Duration::from_millis(100);
const MOST_UNREAD: usize = 128 * 1024 * 1024;
const TIME_TO_CLOSE: Duration = Duration::from_secs(6);
const TIME_TO_ANSWER: Duration = Duration::from_secs(3);
const START_AGAIN_AFTER: Duration = Duration::from_millis(50);
const CLOSE_A_KEPT_PAGE_AFTER: Duration = Duration::from_secs(1);
const MOST_GONE_FRAMES: usize = 256;
const CLOSE_AGAIN_AFTER: Duration = Duration::from_millis(50);

pub struct Popup {
    pub opener: u64,
    pub can_reach_its_opener: bool,
    pub is_blank: bool,
    pub seat: Seat,
}

pub trait TabKeeper: Send + Sync {
    fn popup(&self, popup: Popup) -> Option<u64>;
    fn is_left_by_its_page(&self, tab: u64) -> bool;
    fn browser(&self) -> Option<PathBuf>;
}

pub struct Seat {
    running: Arc<Running>,
    target: String,
    session: String,
}

#[derive(Default)]
struct Unread {
    signals: VecDeque<(CdpSignal, usize)>,
    size: usize,
    takes_no_more: bool,
}

#[derive(Default)]
struct Inbox {
    unread: Mutex<Unread>,
    changed: Condvar,
}

fn size_of(value: &Value) -> usize {
    size_of_val(value)
        + match value {
            Value::String(text) => text.len(),
            Value::Array(items) => items.iter().map(size_of).sum(),
            Value::Object(fields) => fields.iter().map(|(k, v)| k.len() + size_of(v)).sum(),
            Value::Null | Value::Bool(_) | Value::Number(_) => 0,
        }
}

impl Inbox {
    fn unread(&self) -> MutexGuard<'_, Unread> {
        lock(&self.unread)
    }

    fn put(&self, signal: CdpSignal) {
        let size = match &signal {
            CdpSignal::Event(event) => size_of(&event.params),
            CdpSignal::Answer { result, .. } => result.as_ref().map_or(0, size_of),
            CdpSignal::Closed { .. } => 0,
        };
        let mut unread = self.unread();
        if unread.takes_no_more {
            return;
        }
        if unread.size + size > MOST_UNREAD {
            let reason = "ページからの未処理の通知が上限を超えました".to_owned();
            unread.takes_no_more = true;
            unread.signals.clear();
            unread.signals.push_back((CdpSignal::Closed { reason }, 0));
        } else {
            unread.size += size;
            unread.signals.push_back((signal, size));
        }
        self.changed.notify_all();
    }

    fn leave(&self) {
        let mut unread = self.unread();
        unread.takes_no_more = true;
        unread.signals.clear();
    }

    fn next(&self, wait: Duration) -> Option<CdpSignal> {
        let deadline = Instant::now() + wait;
        let mut unread = self.unread();
        loop {
            if let Some((signal, size)) = unread.signals.pop_front() {
                unread.size = unread.size.saturating_sub(size);
                return Some(signal);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            unread = self
                .changed
                .wait_timeout(unread, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

struct Page {
    session: String,
    tab: Option<u64>,
    inbox: Arc<Inbox>,
    popups_to_close: Vec<String>,
    was_expected: bool,
    still_to_run: Option<String>,
    opens: Option<String>,
}

#[derive(Default)]
struct Routes {
    pages: BTreeMap<String, Page>,
    pages_by_session: HashMap<String, String>,
    pages_by_call: HashMap<CallId, String>,
    before_the_first_page: Vec<CdpEvent>,
    frames: HashMap<String, String>,
    gone_frames: VecDeque<String>,
    expected: usize,
    is_stopping: bool,
    is_closing: bool,
    is_closed: bool,
}

impl Routes {
    fn seat(&mut self, target: &str, session: &str) {
        let inbox = Arc::new(Inbox::default());
        for event in self.before_the_first_page.drain(..) {
            inbox.put(CdpSignal::Event(event));
        }
        let page = Page {
            session: session.to_owned(),
            tab: None,
            inbox,
            popups_to_close: Vec::new(),
            was_expected: false,
            still_to_run: None,
            opens: None,
        };
        self.pages.insert(target.to_owned(), page);
        self.pages_by_session
            .insert(session.to_owned(), target.to_owned());
    }

    fn follow_the_frames(&mut self, page: &str, method: &str, params: &Value) {
        if method == "Page.windowOpen" {
            if let Some(page) = self.pages.get_mut(page) {
                page.opens = Some(text_of(params, "url").to_owned());
            }
            return;
        }
        let info = &params["targetInfo"];
        let frame = match method {
            "Page.frameAttached" | "Page.frameDetached" => text_of(params, "frameId"),
            "Target.attachedToTarget" if info["type"] == "iframe" => text_of(info, "targetId"),
            _ => return,
        };
        if method != "Page.frameDetached" {
            self.gone_frames.retain(|gone| gone != frame);
            self.frames.insert(frame.to_owned(), page.to_owned());
        } else if params["reason"] != "swap" {
            self.gone_frames.push_back(frame.to_owned());
            if self.gone_frames.len() > MOST_GONE_FRAMES
                && let Some(oldest) = self.gone_frames.pop_front()
            {
                self.frames.remove(&oldest);
            }
        }
    }

    fn unseat(&mut self, target: &str) -> Vec<String> {
        let mut left = Vec::new();
        if let Some(page) = self.pages.remove(target) {
            page.inbox.leave();
            left = page.popups_to_close;
        }
        self.pages_by_session.retain(|_, of| of != target);
        self.pages_by_call.retain(|_, of| of != target);
        self.frames.retain(|_, of| of != target);
        self.close_without_a_page();
        left
    }

    fn close_without_a_page(&mut self) {
        self.is_closing |= self.pages.is_empty() && self.expected == 0;
    }

    fn unclaimed(&self, target: Option<&str>) -> Option<String> {
        let mut pages = self.pages.iter();
        let is_it = |(id, page): &(&String, &Page)| {
            page.tab.is_none() && target.is_none_or(|target| target == *id)
        };
        pages.find(is_it).map(|(id, _)| id.clone())
    }
}

struct Running {
    product: String,
    cdp: Mutex<Box<dyn Cdp>>,
    process: Mutex<Option<Box<dyn BrowserProcess>>>,
    stopped: Mutex<Option<Result<()>>>,
    routes: Mutex<Routes>,
    changed: Condvar,
    asked: Option<PathBuf>,
    session_is_over: Arc<AtomicBool>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text_of<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or_default()
}

enum Destination {
    Page(Arc<Inbox>),
    EveryPage(Vec<Arc<Inbox>>),
    Popup { opener: u64, target: String },
    Orphan { target: String },
    LeftByItsPage { tab: u64, inbox: Arc<Inbox> },
    Nowhere,
}

impl Running {
    fn start(
        launched: Launched,
        asked: Option<PathBuf>,
        over: Arc<AtomicBool>,
        keeper: Weak<dyn TabKeeper>,
    ) -> Arc<Self> {
        let Launched {
            cdp,
            process,
            product,
        } = launched;
        let running = Arc::new(Running {
            product,
            cdp: Mutex::new(cdp.share()),
            process: Mutex::new(Some(process)),
            stopped: Mutex::new(None),
            routes: Mutex::new(Routes {
                expected: 1,
                ..Routes::default()
            }),
            changed: Condvar::new(),
            asked,
            session_is_over: over,
        });
        let listening = running.clone();
        thread::spawn(move || listening.listen(cdp, &keeper));
        running
    }

    fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_within(TIME_FOR_A_PAGE, method, params)
    }

    fn call_within(&self, limit: Duration, method: &str, params: Value) -> Result<Value> {
        let mut cdp = lock(&self.cdp).share();
        cdp.call(None, method, params, limit)
    }

    fn attach_to_every_page(&self) -> Result<()> {
        let every = json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true});
        self.call("Target.setAutoAttach", every)?;
        self.call("Target.setDiscoverTargets", json!({"discover": true}))
            .map(drop)
    }

    fn listen(self: Arc<Self>, mut cdp: Box<dyn Cdp>, keeper: &Weak<dyn TabKeeper>) {
        loop {
            match cdp.next(LISTEN) {
                Some(CdpSignal::Closed { reason }) => return self.close(&reason),
                Some(signal) => self.pass_on(signal, keeper),
                None if lock(&self.stopped).is_some() => {
                    return self.close("ブラウザを終了しました");
                }
                None => {}
            }
        }
    }

    fn close(&self, reason: &str) {
        let mut routes = lock(&self.routes);
        routes.is_closed = true;
        for page in routes.pages.values() {
            page.inbox.put(CdpSignal::Closed {
                reason: reason.to_owned(),
            });
        }
        self.changed.notify_all();
    }

    fn pass_on(self: &Arc<Self>, signal: CdpSignal, keeper: &Weak<dyn TabKeeper>) {
        let event = match signal {
            CdpSignal::Event(event) => event,
            CdpSignal::Answer { id, result } => {
                let mut routes = lock(&self.routes);
                let asked_by = routes.pages_by_call.remove(&id);
                if let Some(page) = asked_by.and_then(|target| routes.pages.get(&target)) {
                    page.inbox.put(CdpSignal::Answer { id, result });
                }
                return;
            }
            CdpSignal::Closed { reason } => return self.close(&reason),
        };
        match self.destination(&event) {
            Destination::Page(inbox) => {
                inbox.put(CdpSignal::Event(event));
            }
            Destination::EveryPage(inboxes) => {
                for inbox in inboxes {
                    inbox.put(CdpSignal::Event(event.clone()));
                }
            }
            Destination::LeftByItsPage { tab, inbox } => {
                let keeper = keeper.upgrade();
                if !keeper.is_some_and(|keeper| keeper.is_left_by_its_page(tab)) {
                    inbox.put(CdpSignal::Event(event));
                }
            }
            Destination::Popup { opener, target } => self.offer(opener, &target, event, keeper),
            Destination::Orphan { target } => self.close_an_orphan(target),
            Destination::Nowhere => {}
        }
    }

    fn close_an_orphan(self: &Arc<Self>, target: String) {
        let running = self.clone();
        thread::spawn(move || running.close_page(&target, None));
    }

    fn offer(
        self: &Arc<Self>,
        opener: u64,
        target: &str,
        event: CdpEvent,
        keeper: &Weak<dyn TabKeeper>,
    ) {
        let seat = Seat {
            running: self.clone(),
            target: target.to_owned(),
            session: text_of(&event.params, "sessionId").to_owned(),
        };
        let opens = {
            let mut routes = lock(&self.routes);
            let mut pages = routes.pages.values_mut();
            let page = pages.find(|page| page.tab == Some(opener));
            page.and_then(|page| page.opens.take())
        };
        let is_blank = opens.is_some_and(|url| url.is_empty() || is_blank(&url));
        let keeper = keeper.upgrade();
        let taken = keeper.and_then(|keeper| {
            keeper.popup(Popup {
                opener,
                is_blank,
                can_reach_its_opener: event.params["targetInfo"]["canAccessOpener"] != false,
                seat,
            })
        });
        if let Some(tab) = taken {
            if let Some(page) = lock(&self.routes).pages.get_mut(target) {
                page.tab = Some(tab);
            }
            return;
        }
        let mut routes = lock(&self.routes);
        routes.unseat(target);
        let of_the_opener = routes
            .pages
            .iter_mut()
            .find(|(_, page)| page.tab == Some(opener))
            .map(|(id, page)| {
                page.popups_to_close.push(target.to_owned());
                (id.clone(), page.inbox.clone())
            });
        if let Some((id, inbox)) = of_the_opener {
            let session = text_of(&event.params, "sessionId").to_owned();
            routes.pages_by_session.insert(session, id);
            inbox.put(CdpSignal::Event(event));
        } else if routes.is_closing {
            drop(routes);
            let _ = self.stop();
        } else {
            drop(routes);
            self.close_an_orphan(target.to_owned());
        }
    }

    fn destination(&self, event: &CdpEvent) -> Destination {
        let mut routes = lock(&self.routes);
        let params = &event.params;
        let method = event.method.as_str();
        let owner = match &event.session {
            Some(session) => match routes.pages_by_session.get(session) {
                Some(target) => Some(target.clone()),
                None => return Destination::Nowhere,
            },
            None => None,
        };
        let session = text_of(params, "sessionId");
        if owner.is_none() && method == "Target.attachedToTarget" {
            return self.of_an_attached_target(&mut routes, event);
        }
        if let Some(owner) = &owner {
            routes.follow_the_frames(owner, method, params);
        }
        let owner = match method {
            "Target.attachedToTarget" => {
                if let Some(owner) = &owner {
                    routes
                        .pages_by_session
                        .insert(session.to_owned(), owner.clone());
                }
                owner
            }
            "Target.detachedFromTarget" => {
                let Some(target) = routes.pages_by_session.remove(session) else {
                    return Destination::Nowhere;
                };
                let is_stopping = routes.is_stopping;
                let page = routes.pages.get(&target).filter(|_| !is_stopping);
                if let Some(page) = page.filter(|page| page.session == session)
                    && let Some(tab) = page.tab
                {
                    let inbox = page.inbox.clone();
                    return Destination::LeftByItsPage { tab, inbox };
                }
                Some(target)
            }
            "Target.targetDestroyed" => {
                let gone = text_of(params, "targetId");
                for page in routes.pages.values_mut() {
                    page.popups_to_close.retain(|popup| popup != gone);
                }
                owner
            }
            "Browser.downloadWillBegin" => {
                let frame = text_of(params, "frameId");
                let is_a_page = routes.pages.contains_key(frame);
                let page = routes.frames.get(frame).cloned();
                let Some(page) = page.or_else(|| is_a_page.then(|| frame.to_owned())) else {
                    return Destination::Nowhere;
                };
                Some(page)
            }
            _ => owner,
        };
        match owner {
            Some(target) => match routes.pages.get(&target) {
                Some(page) => Destination::Page(page.inbox.clone()),
                None => Destination::Nowhere,
            },
            None => {
                Destination::EveryPage(routes.pages.values().map(|p| p.inbox.clone()).collect())
            }
        }
    }

    fn of_an_attached_target(&self, routes: &mut Routes, event: &CdpEvent) -> Destination {
        let info = &event.params["targetInfo"];
        let session = text_of(&event.params, "sessionId");
        let target = text_of(info, "targetId");
        let is_a_page = info["type"] == "page" && info["subtype"].is_null();
        let opener = routes.pages.get(text_of(info, "openerId"));
        let opener = opener.map(|page| (page.tab, page.inbox.clone()));
        if is_a_page && !routes.pages.contains_key(target) {
            match opener {
                Some((Some(opener), _)) => {
                    routes.seat(target, session);
                    let target = target.to_owned();
                    return Destination::Popup { opener, target };
                }
                None if routes.expected > 0 && info["openerId"].is_null() => {
                    routes.seat(target, session);
                    if let Some(page) = routes.pages.get_mut(target) {
                        page.was_expected = true;
                    }
                    self.changed.notify_all();
                    return Destination::Nowhere;
                }
                None if !info["openerId"].is_null() => {
                    let target = target.to_owned();
                    return Destination::Orphan { target };
                }
                _ => {}
            }
        }
        let one_of_them = routes.pages.iter().next();
        let Some((id, inbox)) = one_of_them.map(|(id, page)| (id.clone(), page.inbox.clone()))
        else {
            routes.before_the_first_page.push(event.clone());
            return Destination::Nowhere;
        };
        routes.pages_by_session.insert(session.to_owned(), id);
        Destination::Page(inbox)
    }

    fn is_usable(&self, browser: Option<&Path>) -> bool {
        let is_open = {
            let routes = lock(&self.routes);
            !routes.is_closed && !routes.is_closing
        };
        let is_the_one = browser.is_none() || browser == self.asked.as_deref();
        is_open && is_the_one && self.exited().is_none()
    }

    fn expect_a_page(&self) -> bool {
        let mut routes = lock(&self.routes);
        let is_possible = !routes.is_closing && !routes.is_closed;
        routes.expected += usize::from(is_possible);
        is_possible
    }

    fn awaited_page(&self, target: Option<&str>) -> Result<(String, String)> {
        let until = Instant::now() + TIME_FOR_A_PAGE;
        let mut routes = lock(&self.routes);
        loop {
            if let Some(target) = routes.unclaimed(target) {
                let session = routes.pages[&target].session.clone();
                return Ok((target, session));
            }
            let left = until.saturating_duration_since(Instant::now());
            if routes.is_closed || left.is_zero() {
                return Err(Error::new(
                    ErrorCode::Timeout,
                    "ブラウザがページを開きませんでした",
                ));
            }
            routes = self
                .changed
                .wait_timeout(routes, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn seat_when_it_arrives(self: &Arc<Self>, target: Result<Option<String>>) -> Result<Seat> {
        let arrived = target.and_then(|target| self.awaited_page(target.as_deref()));
        let (is_closing, unwanted) = {
            let mut routes = lock(&self.routes);
            routes.expected -= 1;
            if let Ok((target, _)) = &arrived
                && let Some(page) = routes.pages.get_mut(target)
            {
                page.was_expected = false;
            }
            let unwanted: Vec<String> = routes
                .pages
                .iter()
                .filter(|(_, page)| arrived.is_err() && page.was_expected && page.tab.is_none())
                .map(|(target, _)| target.clone())
                .collect();
            for target in &unwanted {
                routes.unseat(target);
            }
            routes.close_without_a_page();
            (routes.is_closing, unwanted)
        };
        if is_closing {
            self.stop()?;
        } else {
            for target in unwanted {
                self.close_page(&target, None)?;
            }
        }
        arrived.map(|(target, session)| Seat {
            running: self.clone(),
            target,
            session,
        })
    }

    fn first_page(self: &Arc<Self>) -> Result<Seat> {
        self.seat_when_it_arrives(self.attach_to_every_page().map(|()| None))
    }

    fn another_page(self: &Arc<Self>) -> Result<Seat> {
        let created = self.call("Target.createTarget", json!({"url": BLANK}));
        self.seat_when_it_arrives(
            created.map(|created| Some(text_of(&created, "targetId").to_owned())),
        )
    }

    fn leave(self: &Arc<Self>, target: &str) -> Result<()> {
        let (still_to_run, popups, is_closing) = {
            let mut routes = lock(&self.routes);
            let page = routes.pages.get_mut(target);
            let still_to_run = page.and_then(|page| page.still_to_run.take());
            let popups = routes.unseat(target);
            (still_to_run, popups, routes.is_closing)
        };
        if is_closing || self.session_is_over.load(Ordering::Acquire) {
            return self.stop();
        }
        let popups = popups.iter().map(|popup| (popup.as_str(), None));
        let mut pages = popups.chain([(target, still_to_run)]);
        pages.try_for_each(|(page, still_to_run)| self.close_page(page, still_to_run))
    }

    fn close_once_it_runs(&self, target: &str, still_to_run: &mut Option<String>) -> Result<()> {
        if let Some(session) = still_to_run {
            let goes_on = "Runtime.runIfWaitingForDebugger";
            lock(&self.cdp).send(Some(session), goes_on, json!({}))?;
            *still_to_run = None;
        }
        let close = json!({"targetId": target});
        self.call_within(TIME_TO_ANSWER, "Target.closeTarget", close)
            .map(drop)
    }

    fn close_a_kept_page(&self, target: &str, mut still_to_run: Option<String>) {
        while !lock(&self.routes).is_closed && self.has(target) != Ok(false) {
            thread::sleep(CLOSE_A_KEPT_PAGE_AFTER);
            if self.close_once_it_runs(target, &mut still_to_run).is_ok() {
                return;
            }
        }
    }

    fn close_page(self: &Arc<Self>, target: &str, mut still_to_run: Option<String>) -> Result<()> {
        let until = Instant::now() + TIME_TO_CLOSE;
        let heard = || lock(&self.cdp).heard();
        let heard_before = heard();
        loop {
            let Err(error) = self.close_once_it_runs(target, &mut still_to_run) else {
                return Ok(());
            };
            if lock(&self.routes).is_closed {
                return Ok(());
            }
            if self.has(target) == Ok(false) {
                return Ok(());
            }
            if Instant::now() >= until {
                if heard() == heard_before {
                    return self.stop();
                }
                let (running, target) = (self.clone(), target.to_owned());
                thread::spawn(move || running.close_a_kept_page(&target, still_to_run));
                return Err(error);
            }
            thread::sleep(CLOSE_AGAIN_AFTER);
        }
    }

    fn has(&self, target: &str) -> Result<bool> {
        let listed = self.call_within(TIME_TO_ANSWER, "Target.getTargets", json!({}))?;
        let mut pages = listed["targetInfos"].as_array().into_iter().flatten();
        Ok(pages.any(|page| page["targetId"] == target))
    }

    fn exited(&self) -> Option<String> {
        match lock(&self.process).as_mut() {
            Some(process) => process.exited(),
            None => Some("ブラウザを終了しました".into()),
        }
    }

    fn stop(&self) -> Result<()> {
        let mut stopped = lock(&self.stopped);
        if let Some(result) = &*stopped {
            return result.clone();
        }
        lock(&self.routes).is_stopping = true;
        let process = lock(&self.process).take();
        let result = process.map_or(Ok(()), |mut process| process.stop());
        *stopped = Some(result.clone());
        result
    }
}

struct Shelf {
    launcher: Box<dyn Launcher>,
    running: Option<Arc<Running>>,
}

pub struct SharedBrowser {
    shelf: Mutex<Shelf>,
    session_is_over: Arc<AtomicBool>,
    keeper: Weak<dyn TabKeeper>,
}

impl SharedBrowser {
    pub fn new(
        launcher: Box<dyn Launcher>,
        session_is_over: Arc<AtomicBool>,
        keeper: Weak<dyn TabKeeper>,
    ) -> Arc<Self> {
        Arc::new(Self {
            shelf: Mutex::new(Shelf {
                launcher,
                running: None,
            }),
            session_is_over,
            keeper,
        })
    }

    pub fn launcher_of(self: &Arc<Self>, tab: u64, popup: Option<Seat>) -> Box<dyn Launcher> {
        Box::new(TabLauncher {
            browser: self.clone(),
            tab,
            popup,
        })
    }

    fn page(&self) -> Result<Seat> {
        let mut shelf = lock(&self.shelf);
        let keeper = self.keeper.upgrade();
        let Some(keeper) = keeper.filter(|_| !self.session_is_over.load(Ordering::Acquire)) else {
            return Err(Error::new(
                ErrorCode::Unavailable,
                "プレビューは終了しました",
            ));
        };
        let browser = keeper.browser();
        let browser = browser.as_deref();
        if let Some(running) = &shelf.running
            && running.is_usable(browser)
            && running.expect_a_page()
        {
            return running.another_page();
        }
        if let Some(gone) = shelf.running.take() {
            drop(gone.stop());
        }
        let launched = shelf.launcher.launch(browser)?;
        let running = Running::start(
            launched,
            browser.map(Path::to_owned),
            self.session_is_over.clone(),
            self.keeper.clone(),
        );
        shelf.running = Some(running.clone());
        running.first_page()
    }
}

struct TabLauncher {
    browser: Arc<SharedBrowser>,
    tab: u64,
    popup: Option<Seat>,
}

impl Launcher for TabLauncher {
    fn launch(&mut self, _browser: Option<&Path>) -> Result<Launched> {
        let is_a_popup = self.popup.is_some();
        let Seat {
            running,
            target,
            session,
        } = match self.popup.take() {
            Some(popup) => popup,
            None => self.browser.page()?,
        };
        let inbox = {
            let mut routes = lock(&running.routes);
            let others: Vec<String> = routes
                .pages
                .keys()
                .filter(|other| **other != target)
                .cloned()
                .collect();
            let page = routes.pages.get_mut(&target).ok_or_else(|| {
                Error::new(ErrorCode::Unavailable, "ページはすでに閉じられました")
            })?;
            page.tab = Some(self.tab);
            for other in others {
                page.inbox.put(CdpSignal::Event(CdpEvent {
                    session: None,
                    method: "Target.targetCreated".into(),
                    params: json!({"targetInfo": {"targetId": other, "type": "page"}}),
                }));
            }
            page.inbox.clone()
        };
        let cdp = lock(&running.cdp).share();
        Ok(Launched {
            product: running.product.clone(),
            cdp: Box::new(TabCdp {
                running: running.clone(),
                cdp,
                target: target.clone(),
                session,
                inbox,
                start: if is_a_popup {
                    Start::Unprepared
                } else {
                    Start::Due(Instant::now())
                },
                is_a_popup,
                unsent: VecDeque::new(),
                unanswered: HashSet::new(),
            }),
            process: Box::new(TabProcess { running, target }),
        })
    }
}

#[derive(Clone, Copy)]
enum Start {
    Unprepared,
    Due(Instant),
    Asked(CallId),
    Done,
}

struct TabCdp {
    running: Arc<Running>,
    cdp: Box<dyn Cdp>,
    target: String,
    session: String,
    inbox: Arc<Inbox>,
    start: Start,
    is_a_popup: bool,
    unsent: VecDeque<(Option<String>, &'static str, Value)>,
    unanswered: HashSet<CallId>,
}

impl TabCdp {
    fn send_what_prepares_the_page(&mut self) {
        while let Some((session, method, params)) = self.unsent.front() {
            let mut routes = lock(&self.running.routes);
            let sent = self.cdp.send(session.as_deref(), method, params.clone());
            let Ok(id) = sent else {
                return;
            };
            routes.pages_by_call.insert(id, self.target.clone());
            self.unanswered.insert(id);
            self.unsent.pop_front();
        }
    }

    fn start_the_prepared_page(&mut self) {
        self.send_what_prepares_the_page();
        if !self.unsent.is_empty() {
            return;
        }
        if matches!(self.start, Start::Due(at) if Instant::now() >= at) {
            let goes_on = "Runtime.runIfWaitingForDebugger";
            let mut routes = lock(&self.running.routes);
            if let Ok(id) = self.cdp.send(Some(&self.session), goes_on, json!({})) {
                routes.pages_by_call.insert(id, self.target.clone());
                self.start = Start::Asked(id);
            }
        }
    }

    fn start_before_the_end(&mut self) {
        let until = Instant::now() + TIME_TO_ANSWER;
        while self.is_a_popup
            && matches!(self.start, Start::Due(_))
            && Instant::now() < until
            && !lock(&self.running.routes).is_closed
        {
            self.start_the_prepared_page();
            thread::sleep(CLOSE_AGAIN_AFTER / 10);
        }
        if self.is_a_popup
            && matches!(self.start, Start::Due(_))
            && let Some(page) = lock(&self.running.routes).pages.get_mut(&self.target)
        {
            page.still_to_run = Some(self.session.clone());
        }
    }

    fn is_the_answer_to_the_start(&mut self, signal: &CdpSignal) -> bool {
        let (CdpSignal::Answer { id, result }, Start::Asked(asked)) = (signal, self.start) else {
            return false;
        };
        if *id != asked {
            return false;
        }
        self.start = match result {
            Ok(_) => Start::Done,
            Err(_) => Start::Due(Instant::now() + START_AGAIN_AFTER),
        };
        true
    }
}

impl Cdp for TabCdp {
    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
        if (session, method) == (None, "Browser.close") {
            self.start_before_the_end();
            return Err(Error::new(
                ErrorCode::InvalidRequest,
                "a tab leaves the browser through its process",
            ));
        }
        self.start_the_prepared_page();
        let mut routes = lock(&self.running.routes);
        let id = self.cdp.send(session, method, params)?;
        routes.pages_by_call.insert(id, self.target.clone());
        Ok(id)
    }

    fn send_both(&mut self, first: Order<'_>, second: Order<'_>) -> Result<[CallId; 2]> {
        self.start_the_prepared_page();
        let mut routes = lock(&self.running.routes);
        let ids = self.cdp.send_both(first, second)?;
        for id in ids {
            routes.pages_by_call.insert(id, self.target.clone());
        }
        Ok(ids)
    }

    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        match (session, method) {
            (None, "Target.getTargets") => Ok(json!({
                "targetInfos": [{"type": "page", "targetId": self.target}],
            })),
            (None, "Target.attachToTarget") => Ok(json!({"sessionId": self.session})),
            (None, "Target.setAutoAttach" | "Target.setDiscoverTargets") => Ok(json!({})),
            _ => self.cdp.call(session, method, params, timeout),
        }
    }

    fn call_all(
        &mut self,
        session: Option<&str>,
        mut calls: Vec<(&'static str, Value)>,
        timeout: Duration,
    ) -> Result<()> {
        if self.is_a_popup {
            let session = session.map(str::to_owned);
            let calls = calls.into_iter();
            self.start = Start::Due(Instant::now());
            self.unsent
                .extend(calls.map(|(method, params)| (session.clone(), method, params)));
            self.start_the_prepared_page();
            return Ok(());
        }
        calls.push(("Runtime.runIfWaitingForDebugger", json!({})));
        self.cdp.call_all(session, calls, timeout)?;
        self.start = Start::Done;
        Ok(())
    }

    fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
        self.start_the_prepared_page();
        let signal = self.inbox.next(wait)?;
        if self.is_the_answer_to_the_start(&signal) {
            return None;
        }
        match signal {
            CdpSignal::Answer { id, result } if self.unanswered.remove(&id) => {
                let reason = result.err()?.message;
                Some(CdpSignal::Closed { reason })
            }
            signal => Some(signal),
        }
    }

    fn share(&self) -> Box<dyn Cdp> {
        Box::new(TabCdp {
            running: self.running.clone(),
            cdp: self.cdp.share(),
            target: self.target.clone(),
            session: self.session.clone(),
            inbox: self.inbox.clone(),
            start: self.start,
            is_a_popup: self.is_a_popup,
            unsent: VecDeque::new(),
            unanswered: HashSet::new(),
        })
    }

    fn heard(&self) -> u64 {
        self.cdp.heard()
    }
}

struct TabProcess {
    running: Arc<Running>,
    target: String,
}

impl BrowserProcess for TabProcess {
    fn exited(&mut self) -> Option<String> {
        self.running.exited()
    }

    fn stop(&mut self) -> Result<()> {
        self.running.leave(&self.target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{FakeCdp, FakeProcess};

    const SOON: Duration = Duration::from_secs(20);
    const RUN: &str = "Runtime.runIfWaitingForDebugger";
    const CLOSE: &str = "Target.closeTarget";

    #[derive(Clone)]
    struct Crowded {
        cdp: FakeCdp,
        turned_away: Arc<Mutex<Vec<&'static str>>>,
        slow: Arc<Mutex<Option<(&'static str, Error)>>>,
        process: FakeProcess,
    }

    impl Crowded {
        fn takes(&self, method: &str) -> Result<()> {
            let mut turned_away = lock(&self.turned_away);
            match turned_away.iter().position(|refused| *refused == method) {
                Some(place) => {
                    turned_away.remove(place);
                    Err(Error::new(ErrorCode::Unavailable, "crowded"))
                }
                None => Ok(()),
            }
        }
    }

    impl Cdp for Crowded {
        fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId> {
            self.takes(method)?;
            self.cdp.send(session, method, params)
        }

        fn call(
            &mut self,
            session: Option<&str>,
            method: &str,
            params: Value,
            timeout: Duration,
        ) -> Result<Value> {
            self.takes(method)?;
            let answer = self.cdp.call(session, method, params, timeout);
            let is_slow = |slow: &mut (&str, Error)| slow.0 == method;
            match lock(&self.slow).take_if(is_slow) {
                Some((_, error)) => {
                    thread::sleep(Duration::from_millis(100));
                    Err(error)
                }
                None => answer,
            }
        }

        fn next(&mut self, wait: Duration) -> Option<CdpSignal> {
            self.cdp.next(wait)
        }

        fn share(&self) -> Box<dyn Cdp> {
            Box::new(self.clone())
        }

        fn heard(&self) -> u64 {
            self.cdp.heard()
        }
    }

    impl Launcher for Crowded {
        fn launch(&mut self, _browser: Option<&Path>) -> Result<Launched> {
            Ok(Launched {
                cdp: self.share(),
                process: Box::new(self.process.clone()),
                product: "FakeChrome/1.0".into(),
            })
        }
    }

    #[derive(Default)]
    struct TakesNoPopup {
        leaves_with_it: Mutex<Option<Launched>>,
        left: Mutex<Vec<u64>>,
        takes: Mutex<Option<u64>>,
        taken: Mutex<Vec<Popup>>,
    }

    impl TabKeeper for TakesNoPopup {
        fn popup(&self, popup: Popup) -> Option<u64> {
            if let Some(tab) = lock(&self.takes).take() {
                lock(&self.taken).push(popup);
                return Some(tab);
            }
            if let Some(mut opener) = lock(&self.leaves_with_it).take() {
                opener.process.stop().unwrap();
            }
            None
        }

        fn is_left_by_its_page(&self, tab: u64) -> bool {
            lock(&self.left).push(tab);
            false
        }

        fn browser(&self) -> Option<PathBuf> {
            None
        }
    }

    struct Bench {
        browser: Arc<SharedBrowser>,
        crowded: Crowded,
        keeper: Arc<TakesNoPopup>,
    }

    fn attached(target: &str, opener: Option<&str>) -> Value {
        json!({"sessionId": format!("of {target}"), "waitingForDebugger": true,
            "targetInfo": {"targetId": target, "type": "page", "openerId": opener}})
    }

    impl Bench {
        fn new() -> Self {
            let crowded = Crowded {
                cdp: FakeCdp::new(),
                turned_away: Arc::default(),
                slow: Arc::default(),
                process: FakeProcess::new(),
            };
            let keeper = Arc::new(TakesNoPopup::default());
            let weak: Weak<TakesNoPopup> = Arc::downgrade(&keeper);
            let launcher = Box::new(crowded.clone());
            let browser = SharedBrowser::new(launcher, Arc::default(), weak);
            Self {
                browser,
                crowded,
                keeper,
            }
        }

        fn tab(&self, tab: u64) -> Launched {
            let target = format!("page {tab}");
            let cdp = self.crowded.cdp.clone();
            cdp.answer("Target.createTarget", Ok(json!({"targetId": target})));
            let announced = attached(&target, None);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(20));
                cdp.emit(None, "Target.attachedToTarget", announced);
            });
            self.browser.launcher_of(tab, None).launch(None).unwrap()
        }

        fn popup(&self) -> Launched {
            let announced = attached("popup", Some("page 1"));
            *lock(&self.keeper.takes) = Some(2);
            let cdp = &self.crowded.cdp;
            cdp.emit(None, "Target.attachedToTarget", announced);
            let until = Instant::now() + SOON;
            let seat = loop {
                if let Some(popup) = lock(&self.keeper.taken).pop() {
                    break popup.seat;
                }
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(5));
            };
            let mut launcher = self.browser.launcher_of(2, Some(seat));
            launcher.launch(None).unwrap()
        }

        fn closed(&self, target: &str) {
            let until = Instant::now() + SOON;
            let is_it = |call: &crate::testkit::Call| call.params["targetId"] == *target;
            while !self.crowded.cdp.calls_of(CLOSE).iter().any(is_it) {
                assert!(Instant::now() < until, "{target} is still open");
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn a_page_runs_although_the_first_order_to_run_was_not_taken() {
        let bench = Bench::new();
        let mut tab = bench.tab(1);
        lock(&bench.crowded.turned_away).push(RUN);
        for _ in 0..3 {
            tab.cdp.next(Duration::ZERO);
        }
        assert_eq!(bench.crowded.cdp.calls_of(RUN).len(), 1);
    }

    #[test]
    fn a_page_is_closed_although_the_first_order_was_not_taken_or_refused() {
        let bench = Bench::new();
        let [_stays, mut crowded, mut refused, mut gone] = [1, 2, 3, 4].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        let there = json!({"targetInfos": [{"targetId": "page 2"}, {"targetId": "page 3"}]});
        cdp.answer("Target.getTargets", Ok(there));
        lock(&bench.crowded.turned_away).push(CLOSE);
        assert_eq!(crowded.process.stop(), Ok(()));
        bench.closed("page 2");

        let no = || Err(Error::new(ErrorCode::Unavailable, "no"));
        cdp.answer_once(CLOSE, no());
        assert_eq!(refused.process.stop(), Ok(()));
        let asked = || {
            let calls = cdp.calls_of(CLOSE);
            let of_it = calls.iter().filter(|c| c.params["targetId"] == "page 3");
            of_it.count()
        };
        assert_eq!(asked(), 2);

        cdp.answer_once(CLOSE, no());
        assert_eq!(gone.process.stop(), Ok(()));
    }

    #[test]
    fn a_tab_that_does_not_listen_holds_up_no_other() {
        let bench = Bench::new();
        let [mut busy, mut other] = [1, 2].map(|tab| bench.tab(tab));
        busy.cdp.next(Duration::ZERO);
        let cdp = &bench.crowded.cdp;
        for _ in 0..3_000 {
            cdp.emit(Some("of page 1"), "Network.dataReceived", json!({}));
        }
        cdp.emit(Some("of page 2"), "Page.loadEventFired", json!({}));
        let until = Instant::now() + Duration::from_secs(3);
        let is_the_load = |signal: Option<CdpSignal>| matches!(signal, Some(CdpSignal::Event(event)) if event.method == "Page.loadEventFired");
        while !is_the_load(other.cdp.next(Duration::from_millis(50))) {
            assert!(Instant::now() < until);
        }
    }

    #[test]
    fn a_popup_whose_opener_is_gone_is_closed() {
        let bench = Bench::new();
        let [opener, _stays] = [1, 2].map(|tab| bench.tab(tab));
        *lock(&bench.keeper.leaves_with_it) = Some(opener);
        let popup = attached("popup", Some("page 1"));
        let cdp = &bench.crowded.cdp;
        cdp.emit(None, "Target.attachedToTarget", popup);
        bench.closed("popup");
    }

    #[test]
    fn a_popup_that_was_left_to_an_opener_that_goes_is_closed_with_it() {
        let bench = Bench::new();
        let [mut opener, _stays] = [1, 2].map(|tab| bench.tab(tab));
        let popup = attached("popup", Some("page 1"));
        let cdp = &bench.crowded.cdp;
        cdp.emit(None, "Target.attachedToTarget", popup);
        thread::sleep(Duration::from_millis(200));
        opener.process.stop().unwrap();
        bench.closed("popup");
    }

    #[test]
    fn a_page_that_the_browser_did_not_let_run_is_told_so_again() {
        let bench = Bench::new();
        let mut tab = bench.tab(1);
        let refused = Err(Error::new(ErrorCode::Unavailable, "refused"));
        bench.crowded.cdp.answer_once(RUN, refused);
        let until = Instant::now() + Duration::from_secs(3);
        while bench.crowded.cdp.calls_of(RUN).len() < 2 {
            assert!(Instant::now() < until);
            tab.cdp.next(Duration::from_millis(5));
        }
        for _ in 0..20 {
            assert_eq!(tab.cdp.next(Duration::from_millis(5)), None);
        }
        assert_eq!(bench.crowded.cdp.calls_of(RUN).len(), 2);
    }

    #[test]
    fn a_page_whose_creation_was_not_confirmed_is_closed() {
        let bench = Bench::new();
        let _first = bench.tab(1);
        let cdp = bench.crowded.cdp.clone();
        let later = cdp.clone();
        cdp.answer_with("Target.createTarget", move |_| {
            let cdp = later.clone();
            thread::spawn(move || {
                cdp.emit(None, "Target.attachedToTarget", attached("late", None));
            });
            Ok(json!({}))
        });
        let slow = Error::new(ErrorCode::Timeout, "slow");
        lock(&bench.crowded.slow).replace(("Target.createTarget", slow));
        assert!(bench.browser.launcher_of(2, None).launch(None).is_err());
        bench.closed("late");
    }

    #[test]
    fn a_browser_that_answers_nothing_any_more_is_stopped_with_the_tab_that_is_left() {
        let bench = Bench::new();
        let [mut left, _stays] = [1, 2].map(|tab| bench.tab(tab));
        for method in [CLOSE, "Target.getTargets"] {
            bench.crowded.cdp.hold(method);
        }
        assert_eq!(left.process.stop(), Ok(()));
        assert_eq!(bench.crowded.process.stops(), 1);
        bench.crowded.cdp.close("stopped");
    }

    #[test]
    fn a_tab_with_too_much_unread_ends_alone() {
        let bench = Bench::new();
        let [mut busy, mut other] = [1, 2].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        let part = "a".repeat(MOST_UNREAD / 4);
        for _ in 0..5 {
            cdp.emit(
                Some("of page 1"),
                "Network.dataReceived",
                json!({"part": part}),
            );
        }
        cdp.emit(Some("of page 2"), "Page.loadEventFired", json!({}));
        let until = Instant::now() + SOON;
        while other.cdp.next(Duration::from_millis(5)).is_none() {
            assert!(Instant::now() < until);
        }
        let first = busy.cdp.next(Duration::ZERO);
        assert!(matches!(first, Some(CdpSignal::Closed { .. })), "{first:?}");
        assert_eq!(busy.cdp.next(Duration::ZERO), None);
        assert_eq!(other.process.exited(), None);
    }

    struct TellsOfItsPages {
        cdp: FakeCdp,
        inner: FakeProcess,
    }

    impl BrowserProcess for TellsOfItsPages {
        fn exited(&mut self) -> Option<String> {
            self.inner.exited()
        }

        fn stop(&mut self) -> Result<()> {
            for page in ["of page 1", "of page 2"] {
                let gone = json!({"sessionId": page});
                self.cdp.emit(None, "Target.detachedFromTarget", gone);
            }
            thread::sleep(Duration::from_millis(200));
            self.inner.stop()
        }
    }

    #[test]
    fn a_page_that_goes_with_its_browser_has_not_left_its_tab() {
        let bench = Bench::new();
        let [_one, mut other] = [1, 2].map(|tab| bench.tab(tab));
        let running = lock(&bench.browser.shelf).running.clone().unwrap();
        *lock(&running.process) = Some(Box::new(TellsOfItsPages {
            cdp: bench.crowded.cdp.clone(),
            inner: bench.crowded.process.clone(),
        }));
        running.stop().unwrap();
        assert!(lock(&bench.keeper.left).is_empty());
        let is_the_end = |signal: CdpSignal| matches!(signal, CdpSignal::Event(event) if event.method.contains("detached"));
        while !is_the_end(other.cdp.next(SOON).expect("the end of the page")) {}
    }

    #[test]
    fn a_download_of_a_frame_is_told_to_its_own_tab_alone() {
        let bench = Bench::new();
        let [mut one, mut other] = [1, 2].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        let frame = json!({"frameId": "frame", "parentFrameId": "page 1"});
        cdp.emit(Some("of page 1"), "Page.frameAttached", frame);
        let of_another_site = json!({"sessionId": "s", "targetInfo":
            {"targetId": "of another site", "type": "iframe"}});
        cdp.emit(
            Some("of page 1"),
            "Target.attachedToTarget",
            of_another_site,
        );
        for frame in ["frame", "of another site"] {
            let begun = json!({"frameId": frame});
            cdp.emit(None, "Browser.downloadWillBegin", begun);
        }
        cdp.emit(Some("of page 2"), "Page.loadEventFired", json!({}));
        let methods = |tab: &mut Launched, last: &str| {
            let (mut heard, until) = (Vec::new(), Instant::now() + SOON);
            while heard.iter().filter(|method| *method == last).count()
                < 1 + usize::from(last.contains("Will"))
            {
                assert!(Instant::now() < until, "{heard:?}");
                if let Some(CdpSignal::Event(event)) = tab.cdp.next(Duration::from_millis(5)) {
                    heard.push(event.method);
                }
            }
            heard.retain(|method| method.contains("download"));
            heard.len()
        };
        assert_eq!(methods(&mut one, "Browser.downloadWillBegin"), 2);
        assert_eq!(methods(&mut other, "Page.loadEventFired"), 0);
    }

    #[test]
    fn a_page_that_the_browser_keeps_for_long_is_closed_in_the_end() {
        let bench = Bench::new();
        let [_stays, mut kept] = [1, 2].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        let there = json!({"targetInfos": [{"targetId": "page 2"}]});
        cdp.answer("Target.getTargets", Ok(there));
        let no = Error::new(ErrorCode::Unavailable, "no");
        cdp.answer(CLOSE, Err(no));
        assert!(kept.process.stop().is_err());
        let refused = cdp.calls_of(CLOSE).len();
        cdp.wait_for_calls(CLOSE, refused + 1, Duration::from_secs(5));
        cdp.answer(CLOSE, Ok(json!({})));
        thread::sleep(Duration::from_millis(1_500));
        let closed = cdp.calls_of(CLOSE).len();
        thread::sleep(Duration::from_millis(1_500));
        assert_eq!(cdp.calls_of(CLOSE).len(), closed);
    }

    #[test]
    fn a_failed_start_takes_no_page_of_another_tab_along() {
        let bench = Bench::new();
        let _first = bench.tab(1);
        let cdp = bench.crowded.cdp.clone();
        cdp.answer("Target.createTarget", Ok(json!({"targetId": "page 2"})));
        cdp.emit(None, "Target.attachedToTarget", attached("early", None));
        let announcing = cdp.clone();
        let announced = thread::spawn(move || {
            announcing.wait_for_calls("Target.createTarget", 1, SOON);
            announcing.emit(None, "Target.attachedToTarget", attached("page 2", None));
        });
        let seat = bench.browser.page().unwrap();
        announced.join().unwrap();
        cdp.answer(
            "Target.createTarget",
            Err(Error::new(ErrorCode::Unavailable, "no")),
        );
        assert!(bench.browser.page().is_err());
        assert!(lock(&seat.running.routes).pages.contains_key("page 2"));
    }

    #[test]
    fn a_download_of_a_frame_that_is_gone_is_told_to_its_own_tab_alone() {
        let bench = Bench::new();
        let [mut one, mut other] = [1, 2].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        let frame = json!({"frameId": "frame", "parentFrameId": "page 1", "reason": "remove"});
        for method in ["Page.frameAttached", "Page.frameDetached"] {
            cdp.emit(Some("of page 1"), method, frame.clone());
        }
        let begun = json!({"frameId": "frame"});
        cdp.emit(None, "Browser.downloadWillBegin", begun);
        cdp.emit(Some("of page 2"), "Page.loadEventFired", json!({}));
        let until_it_hears = |tab: &mut Launched, last: &str| {
            let mut heard = Vec::new();
            while heard.last().is_none_or(|method| method != last) {
                if let CdpSignal::Event(event) = tab.cdp.next(SOON).expect("an event") {
                    heard.push(event.method);
                }
            }
            heard
        };
        until_it_hears(&mut one, "Browser.downloadWillBegin");
        let heard = until_it_hears(&mut other, "Page.loadEventFired");
        assert!(!heard.iter().any(|method| method.contains("download")));
    }

    #[test]
    fn a_popup_whose_preparation_was_not_taken_at_once_is_prepared_and_runs() {
        let bench = Bench::new();
        let _opener = bench.tab(1);
        let cdp = &bench.crowded.cdp;
        let mut popup = bench.popup();
        lock(&bench.crowded.turned_away).push("Page.enable");
        let calls = vec![("Page.enable", json!({})), ("Log.enable", json!({}))];
        assert_eq!(popup.cdp.call_all(Some("of popup"), calls, SOON), Ok(()));
        for _ in 0..5 {
            let news = popup.cdp.next(Duration::from_millis(5));
            assert!(!matches!(news, Some(CdpSignal::Closed { .. })), "{news:?}");
        }
        let calls = cdp.calls();
        let of_it = calls
            .iter()
            .filter(|c| c.session.as_deref() == Some("of popup"));
        let methods: Vec<&str> = of_it.map(|call| call.method.as_str()).collect();
        assert_eq!(methods, ["Page.enable", "Log.enable", RUN]);
    }

    #[test]
    fn a_browser_that_answered_meanwhile_is_not_stopped_for_one_missing_answer() {
        let bench = Bench::new();
        let [_stays, mut kept] = [1, 2].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        let there = json!({"targetInfos": [{"targetId": "page 2"}]});
        cdp.answer("Target.getTargets", Ok(there));
        let no = || Error::new(ErrorCode::Unavailable, "no");
        cdp.answer(CLOSE, Err(no()));
        let later = cdp.clone();
        thread::spawn(move || {
            thread::sleep(TIME_TO_CLOSE - Duration::from_millis(500));
            later.answer("Target.getTargets", Err(no()));
        });
        assert!(kept.process.stop().is_err());
        assert_eq!(bench.crowded.process.stops(), 0);
        cdp.answer(CLOSE, Ok(json!({})));
    }

    #[test]
    fn a_browser_that_refuses_to_close_a_page_goes_on_for_the_others() {
        let bench = Bench::new();
        let [_stays, mut kept] = [1, 2].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        cdp.answer(CLOSE, Err(Error::new(ErrorCode::Unavailable, "no")));
        cdp.hold("Target.getTargets");
        assert!(kept.process.stop().is_err());
        assert_eq!(bench.crowded.process.stops(), 0);
        cdp.answer(CLOSE, Ok(json!({})));
    }

    #[test]
    fn a_browser_that_still_answers_another_tab_is_not_stopped() {
        let bench = Bench::new();
        let [mut other, mut kept] = [1, 2].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        for method in [CLOSE, "Target.getTargets"] {
            cdp.hold(method);
        }
        let is_over = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                while !is_over.load(Ordering::Acquire) {
                    let page = Some("of page 1");
                    drop(other.cdp.send(page, "Runtime.evaluate", json!({})));
                    other.cdp.next(Duration::from_millis(200));
                }
            });
            let stopped = kept.process.stop();
            is_over.store(true, Ordering::Release);
            assert!(stopped.is_err());
        });
        assert_eq!(bench.crowded.process.stops(), 0);
        cdp.close("the end");
    }

    #[test]
    fn a_download_of_an_unknown_frame_is_told_to_no_tab() {
        let bench = Bench::new();
        let mut tabs = [1, 2].map(|tab| bench.tab(tab));
        let cdp = &bench.crowded.cdp;
        let begun = json!({"frameId": "of a page that is gone"});
        cdp.emit(None, "Browser.downloadWillBegin", begun);
        for (tab, session) in tabs.iter_mut().zip(["of page 1", "of page 2"]) {
            cdp.emit(Some(session), "Page.loadEventFired", json!({}));
            loop {
                if let Some(CdpSignal::Event(event)) = tab.cdp.next(SOON) {
                    assert_ne!(event.method, "Browser.downloadWillBegin");
                    if event.method == "Page.loadEventFired" {
                        break;
                    }
                }
            }
        }
    }

    #[test]
    fn a_popup_that_is_closed_before_its_preparation_was_taken_runs_first() {
        let bench = Bench::new();
        let _opener = bench.tab(1);
        let cdp = &bench.crowded.cdp;
        let mut popup = bench.popup();
        lock(&bench.crowded.turned_away).extend(["Page.enable"; 3]);
        let calls = vec![("Page.enable", json!({}))];
        assert_eq!(popup.cdp.call_all(Some("of popup"), calls, SOON), Ok(()));
        assert!(popup.cdp.send(None, "Browser.close", json!({})).is_err());
        drop(popup.cdp);
        popup.process.stop().unwrap();
        let calls = cdp.calls();
        let place = |wanted: &dyn Fn(&crate::testkit::Call) -> bool| calls.iter().position(wanted);
        let runs = place(&|call| call.method == RUN && call.session.as_deref() == Some("of popup"));
        let closes = place(&|call| call.method == CLOSE).unwrap();
        assert!(runs.is_some_and(|runs| runs < closes), "{calls:?}");
    }

    #[test]
    fn a_popup_whose_opener_has_left_is_told_to_no_other_tab() {
        let bench = Bench::new();
        let [mut opener, mut other] = [1, 2].map(|tab| bench.tab(tab));
        opener.process.stop().unwrap();
        let cdp = &bench.crowded.cdp;
        let popup = attached("popup", Some("page 1"));
        cdp.emit(None, "Target.attachedToTarget", popup);
        cdp.emit(Some("of popup"), "Log.entryAdded", json!({}));
        cdp.emit(Some("of page 2"), "Page.loadEventFired", json!({}));
        let mut heard = Vec::new();
        while heard
            .last()
            .is_none_or(|last| last != "Page.loadEventFired")
        {
            if let Some(CdpSignal::Event(event)) = other.cdp.next(SOON) {
                heard.push(event.method);
            }
        }
        assert!(!heard.iter().any(|method| method.contains("attached")));
        assert!(!heard.iter().any(|method| method.contains("Log")));
        bench.closed("popup");
    }

    #[test]
    fn a_popup_that_could_not_run_for_long_runs_before_it_is_closed_all_the_same() {
        let bench = Bench::new();
        let _opener = bench.tab(1);
        let mut popup = bench.popup();
        let there = json!({"targetInfos": [{"targetId": "popup"}]});
        bench.crowded.cdp.answer("Target.getTargets", Ok(there));
        lock(&bench.crowded.turned_away).extend(vec![RUN; 100_000]);
        let calls = vec![("Page.enable", json!({}))];
        assert_eq!(popup.cdp.call_all(Some("of popup"), calls, SOON), Ok(()));
        assert!(popup.cdp.send(None, "Browser.close", json!({})).is_err());
        drop(popup.cdp);
        let turned_away = bench.crowded.turned_away.clone();
        let has_room_again = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            lock(&turned_away).clear();
        });
        popup.process.stop().unwrap();
        has_room_again.join().unwrap();
        let calls = bench.crowded.cdp.calls();
        let place = |wanted: &dyn Fn(&crate::testkit::Call) -> bool| calls.iter().position(wanted);
        let runs = place(&|call| call.method == RUN && call.session.as_deref() == Some("of popup"));
        let closes = place(&|call| call.method == CLOSE).unwrap();
        assert!(runs.is_some_and(|runs| runs < closes));
    }
}
