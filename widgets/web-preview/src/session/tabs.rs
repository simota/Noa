use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Instant;

use super::board::Board;
use super::devtools::now_ms;
use super::host::{Host, Shots, TabPlace, checked_viewport, ended_error, replaced_meanwhile};
use super::page::{Limits, held_for_annotating, held_with_a_relative, needs_a_running_page, reply};
use super::{Answer, Config, Origin, Session};
use crate::browser::Launcher;
use crate::browser::shared::{Popup, Seat, SharedBrowser, TabKeeper};
use crate::error::{Error, ErrorCode, Result};
use crate::limits::MAX_TABS;
use crate::model::{TabView, Viewport};
use crate::outbox::Outbox;
use crate::policy;
use crate::service::may_change_the_session;
use crate::wire::{Request, UploadTo};

type Answered = Receiver<Result<Answer>>;

struct Desk {
    hosts: BTreeMap<u64, Arc<Host>>,
    leaving: BTreeMap<u64, Arc<Host>>,
    windows: BTreeMap<u64, Arc<Outbox>>,
}

pub struct Tabs {
    config: Config,
    board: Arc<Board>,
    shots: Shots,
    browser: Arc<SharedBrowser>,
    limits: Limits,
    desk: Mutex<Desk>,
}

fn no_tab(tab: u64) -> Error {
    Error::new(ErrorCode::NotFound, format!("タブ {tab} はありません"))
}

fn too_many_tabs() -> Error {
    Error::new(
        ErrorCode::TooLarge,
        format!("タブは {MAX_TABS} 個までです。不要なタブを閉じてください"),
    )
}

fn is_about_the_marks_of_every_tab(request: &Request) -> bool {
    matches!(
        request.inside(),
        Request::FeedbackList
            | Request::FeedbackEdit { .. }
            | Request::FeedbackDelete { .. }
            | Request::FeedbackClear
            | Request::FeedbackPrompt
            | Request::FeedbackAwait
            | Request::FeedbackStart { .. }
            | Request::FeedbackAsk { .. }
            | Request::FeedbackHand { .. }
            | Request::FeedbackReply { .. }
            | Request::FeedbackAccept { .. }
            | Request::FeedbackPutAway { .. }
    )
}

fn acts_on_the_page(request: &Request) -> bool {
    may_change_the_session(request)
        && !matches!(
            request.inside(),
            Request::Close
                | Request::Unfreeze
                | Request::DismissChooser { .. }
                | Request::Upload {
                    to: UploadTo::Chooser(_),
                    ..
                }
                | Request::FeedbackAdd { .. }
                | Request::StepsStop
                | Request::StepsClear
        )
}

fn the_last_tab() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "最後のタブは閉じられません。プレビューを終えるには close を使ってください",
    )
}

impl Tabs {
    pub fn start(config: Config, launcher: Box<dyn Launcher>) -> Result<Arc<Tabs>> {
        Self::start_within(config, launcher, Limits::OF_A_SESSION, now_ms())
    }

    fn start_within(
        config: Config,
        launcher: Box<dyn Launcher>,
        limits: Limits,
        now_ms: u64,
    ) -> Result<Arc<Tabs>> {
        let shots = Shots::open(&config.state, now_ms)?;
        let board = Board::new(now_ms, config.browser.clone());
        let tabs = Arc::new_cyclic(|tabs: &Weak<Tabs>| Tabs {
            browser: SharedBrowser::new(launcher, board.over_flag(), tabs.clone()),
            desk: Mutex::new(Desk {
                hosts: BTreeMap::new(),
                leaving: BTreeMap::new(),
                windows: BTreeMap::new(),
            }),
            config,
            board,
            shots,
            limits,
        });
        tabs.add(&mut tabs.desk(), tabs.place(Viewport::DESKTOP), None)?;
        Ok(tabs)
    }

    fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, desk: &mut Desk, place: TabPlace, popup: Option<Seat>) -> Result<Arc<Host>> {
        let launcher = |tab| self.browser.launcher_of(tab, popup);
        let host = Host::start_in(
            place,
            &self.config,
            self.shots.clone(),
            launcher,
            self.limits,
        )?;
        desk.hosts.insert(host.tab(), host.clone());
        Ok(host)
    }

    fn place(&self, viewport: Viewport) -> TabPlace {
        TabPlace {
            family: None,
            is_a_blank_popup: false,
            board: self.board.clone(),
            opener: None,
            viewport,
        }
    }

    fn view_of(&self, tab: u64) -> Result<TabView> {
        let mut tabs = self.board.tabs().into_iter();
        tabs.find(|view| view.id == tab).ok_or_else(|| no_tab(tab))
    }

    fn check_that_it_may_be_left(&self, origin: Origin) -> Result<()> {
        let is_held = self.view_of(self.board.active())?.is_frozen;
        if is_held && origin == Origin::Cli {
            return Err(held_for_annotating());
        }
        Ok(())
    }

    fn turn_to(&self, desk: &mut Desk, tab: u64) {
        let left = self.board.active();
        if left == tab {
            return;
        }
        self.board.activate(tab);
        if let Some(host) = desk.hosts.get(&tab) {
            host.begin_a_turn();
        }
        for (&window, outbox) in &mut desk.windows {
            *outbox = outbox.for_another_tab();
            if let Some(host) = desk.hosts.get(&left) {
                host.unwatch(window);
            }
            if let Some(host) = desk.hosts.get(&tab) {
                host.watch(window, outbox.clone());
            }
        }
    }

    fn open_a_tab(
        &self,
        url: Option<String>,
        viewport: Option<Viewport>,
        background: bool,
        origin: Origin,
    ) -> Result<Answered> {
        let file_root = self.config.file_root.as_deref();
        if let Some(url) = &url {
            policy::normalize(url, file_root)?;
        }
        let mut desk = self.desk();
        if let Some(reason) = self.board.over() {
            return Err(ended_error(&reason));
        }
        if desk.hosts.len() >= MAX_TABS {
            return Err(too_many_tabs());
        }
        if !background {
            self.check_that_it_may_be_left(origin)?;
        }
        let viewport = match viewport {
            Some(viewport) => checked_viewport(viewport)?,
            None => self.view_of(self.board.active())?.viewport,
        };
        let host = self.add(&mut desk, self.place(viewport), None)?;
        if !background {
            self.turn_to(&mut desk, host.tab());
        }
        let viewport = None;
        let first = url.map_or(Request::Status, |url| Request::Open { url, viewport });
        Ok(host.submit(first, origin))
    }

    fn select(&self, tab: u64, origin: Origin) -> Result<Answered> {
        let mut desk = self.desk();
        let host = desk.hosts.get(&tab).cloned().ok_or_else(|| no_tab(tab))?;
        if tab != self.board.active() {
            self.check_that_it_may_be_left(origin)?;
        }
        self.turn_to(&mut desk, tab);
        Ok(host.submit(Request::Status, origin))
    }

    fn close(&self, desk: &mut Desk, tab: u64) -> Result<Answered> {
        if !desk.hosts.contains_key(&tab) {
            return Err(no_tab(tab));
        }
        let next = self.board.after(tab).ok_or_else(the_last_tab)?;
        if self.board.active() == tab {
            self.turn_to(desk, next);
        }
        self.board.remove(tab);
        let host = desk.hosts.remove(&tab).ok_or_else(|| no_tab(tab))?;
        desk.leaving.retain(|_, host| host.ended().is_none());
        desk.leaving.insert(tab, host.clone());
        Ok(host.leave())
    }

    fn close_from(&self, tab: u64, origin: Origin) -> Result<Answered> {
        if origin == Origin::Cli {
            self.board.used_from_the_shell(Instant::now());
        }
        let mut desk = self.desk();
        if origin == Origin::Cli && self.view_of(tab)?.is_frozen {
            return Err(held_for_annotating());
        }
        self.close(&mut desk, tab)
    }

    fn hand_over(&self, request: Request, origin: Origin) -> Result<Answered> {
        let (tab, request) = match request {
            Request::InTab { tab, request } => (Some(tab), *request),
            request => (None, request),
        };
        match request {
            Request::TabNew {
                url,
                viewport,
                background,
            } => self.open_a_tab(url, viewport, background, origin),
            Request::TabSelect { tab } => self.select(tab, origin),
            Request::TabClose { tab } => self.close_from(tab, origin),
            request => {
                let desk = self.desk();
                let named = tab.filter(|_| !is_about_the_marks_of_every_tab(&request));
                let tab = named.unwrap_or_else(|| self.board.active());
                let host = desk.hosts.get(&tab).or_else(|| {
                    let asks_for_its_recording =
                        matches!(request.inside(), Request::RecordStop { .. });
                    let leaving = desk.leaving.get(&tab);
                    leaving.filter(|_| asks_for_its_recording)
                });
                let host = host.ok_or_else(|| no_tab(tab))?;
                let is_left = origin != Origin::Cli && tab != self.board.active();
                if is_left && acts_on_the_page(&request) {
                    return Err(replaced_meanwhile());
                }
                if self.board.stands_still_with_a_relative(tab) && needs_a_running_page(&request) {
                    return Err(held_with_a_relative());
                }
                if matches!(request.inside(), Request::Freeze) {
                    self.board.ask_for_a_freeze(tab);
                }
                Ok(host.submit(request, origin))
            }
        }
    }
}

impl Session for Tabs {
    fn submit(&self, request: Request, origin: Origin) -> Answered {
        self.hand_over(request, origin).unwrap_or_else(|error| {
            let (answer, answered) = mpsc::channel();
            reply(answer, Err(error));
            answered
        })
    }

    fn attach(&self, outbox: Arc<Outbox>) -> u64 {
        let mut desk = self.desk();
        let window = self.board.admit_a_window();
        desk.windows.insert(window, outbox.clone());
        if let Some(host) = desk.hosts.get(&self.board.active()) {
            host.watch(window, outbox);
        }
        window
    }

    fn detach(&self, window: u64) {
        let mut desk = self.desk();
        desk.windows.remove(&window);
        self.board.dismiss(window);
        if let Some(host) = desk.hosts.get(&self.board.active()) {
            host.unwatch(window);
        }
    }

    fn ended(&self) -> Option<String> {
        let reason = self.board.over()?;
        let desk = self.desk();
        let mut hosts = desk.hosts.values().chain(desk.leaving.values());
        let have_all_ended = hosts.all(|host| host.ended().is_some());
        have_all_ended.then_some(reason)
    }
}

impl TabKeeper for Tabs {
    fn popup(&self, popup: Popup) -> Option<u64> {
        let Popup {
            opener,
            can_reach_its_opener,
            is_blank,
            seat,
        } = popup;
        let mut desk = self.desk();
        if self.board.over().is_some() || desk.hosts.len() >= MAX_TABS {
            return None;
        }
        let opened_by = self.view_of(opener).ok()?;
        let viewport = opened_by.viewport;
        let family = self
            .board
            .family_of(opener)
            .filter(|_| can_reach_its_opener);
        let place = TabPlace {
            family,
            is_a_blank_popup: is_blank,
            opener: Some(opener),
            ..self.place(viewport)
        };
        let host = self.add(&mut desk, place, Some(seat));
        let tab = host.ok()?.tab();
        if self.board.active() == opener && !opened_by.is_frozen {
            self.turn_to(&mut desk, tab);
        }
        Some(tab)
    }

    fn is_left_by_its_page(&self, tab: u64) -> bool {
        self.close(&mut self.desk(), tab).is_ok()
    }

    fn browser(&self) -> Option<PathBuf> {
        self.board.browser()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::model::{Phase, SessionView};
    use crate::outbox::Outgoing;
    use crate::testkit::{FakeBrowser, FakeLauncher, scratch};
    use crate::wire::Reply;

    const SOON: Duration = Duration::from_secs(20);

    struct Stage {
        tabs: Arc<Tabs>,
        launcher: FakeLauncher,
        browser: FakeBrowser,
        _files: tempfile::TempDir,
    }

    fn page(target: &str, opener: Option<&str>) -> serde_json::Value {
        json!({"sessionId": format!("of {target}"), "waitingForDebugger": true,
            "targetInfo": {"targetId": target, "type": "page", "url": "", "openerId": opener}})
    }

    fn a_browser(launcher: &FakeLauncher) -> FakeBrowser {
        let browser = launcher.add();
        let cdp = browser.cdp.clone();
        browser.cdp.answer_with("Target.setAutoAttach", {
            let cdp = cdp.clone();
            let mut has_a_page = false;
            move |call| {
                if call.session.is_none() && !std::mem::replace(&mut has_a_page, true) {
                    announce(&cdp, page("first", None));
                }
                Ok(json!({}))
            }
        });
        let mut created = 0;
        browser.cdp.answer_with("Target.createTarget", move |_| {
            created += 1;
            let target = format!("created {created}");
            announce(&cdp, page(&target, None));
            Ok(json!({"targetId": target}))
        });
        browser
    }

    fn announce(cdp: &crate::testkit::FakeCdp, page: serde_json::Value) {
        let cdp = cdp.clone();
        std::thread::spawn(move || cdp.emit(None, "Target.attachedToTarget", page));
    }

    impl Stage {
        fn new() -> Self {
            Self::with_a_lease(SOON)
        }

        fn with_a_lease(lease: Duration) -> Self {
            Self::set(lease, None)
        }

        fn set(lease: Duration, chosen: Option<PathBuf>) -> Self {
            Self::limited(lease, chosen, Limits::OF_A_SESSION)
        }

        fn limited(lease: Duration, chosen: Option<PathBuf>, limits: Limits) -> Self {
            let (launcher, files) = (FakeLauncher::new(), scratch());
            let browser = a_browser(&launcher);
            let config = Config {
                identity: "/repo".into(),
                file_root: None,
                state: files.path().to_owned(),
                browser: chosen,
                lease,
            };
            let handed = Box::new(launcher.clone());
            let tabs = Tabs::start_within(config, handed, limits, now_ms());
            Self {
                tabs: tabs.unwrap(),
                launcher,
                browser,
                _files: files,
            }
        }

        fn ask(&self, request: Request, origin: Origin) -> Result<Reply> {
            let answered = self.tabs.submit(request, origin);
            let answer = answered.recv_timeout(SOON).expect("an answer");
            answer.map(|answer| answer.reply)
        }

        fn view(&self, tab: u64) -> SessionView {
            match self.ask(Request::Status.in_tab(tab), Origin::Widget(1)) {
                Ok(Reply::Session(view)) => *view,
                other => panic!("{other:?}"),
            }
        }

        fn new_tab(&self, background: bool) -> u64 {
            let new = Request::TabNew {
                url: None,
                viewport: None,
                background,
            };
            let Ok(Reply::Session(view)) = self.ask(new, Origin::Widget(1)) else {
                panic!("no tab was opened");
            };
            self.until_ready(view.tab);
            view.tab
        }

        fn until_ready(&self, tab: u64) {
            self.until("a ready tab", || self.view(tab).phase == Phase::Ready);
        }

        fn until(&self, what: &str, holds: impl Fn() -> bool) {
            let until = Instant::now() + SOON;
            while !holds() {
                assert!(Instant::now() < until, "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn film(&self, tab: u64, session: &str) {
            let start = Request::RecordStart.in_tab(tab);
            let started = self.tabs.submit(start, Origin::Cli);
            let cdp = &self.browser.cdp;
            let is_cast = || {
                let casts = cdp.calls_of("Page.startScreencast");
                casts.iter().any(|c| c.session.as_deref() == Some(session))
            };
            self.until("a screencast", is_cast);
            let Viewport { width, height, .. } = self.view(tab).viewport;
            let picture = crate::frame::Rgba {
                width,
                height,
                pixels: vec![200; (width * height * 4) as usize],
            };
            let data = base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                crate::jpeg::encode(&picture),
            );
            let metadata =
                json!({"deviceWidth": width, "deviceHeight": height, "pageScaleFactor": 1.0});
            let frame = json!({"data": data, "sessionId": 1, "metadata": metadata});
            cdp.emit(Some(session), "Page.screencastFrame", frame);
            assert!(started.recv_timeout(SOON).unwrap().is_ok());
        }

        fn ids(&self) -> Vec<u64> {
            self.tabs.board.tabs().iter().map(|tab| tab.id).collect()
        }
    }

    #[test]
    fn tabs_share_one_browser_and_each_drives_its_own_page() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        assert_eq!(stage.launcher.asked().len(), 1);
        let evaluate = |tab| {
            let expression = tab_name(tab);
            let request = Request::Evaluate { expression };
            drop(stage.tabs.submit(request.in_tab(tab), Origin::Cli));
        };
        evaluate(1);
        evaluate(second);
        let cdp = &stage.browser.cdp;
        let is_ours = |text: &str| text == tab_name(1) || text == tab_name(second);
        stage.until("both evaluations", || {
            let calls = cdp.calls_of("Runtime.evaluate");
            let ours = calls
                .iter()
                .filter(|call| call.params["expression"].as_str().is_some_and(is_ours));
            ours.count() == 2
        });
        for call in cdp.calls_of("Runtime.evaluate") {
            let page = match call.params["expression"].as_str() {
                Some(text) if text == tab_name(1) => "of first",
                Some(text) if text == tab_name(second) => "of created 1",
                _ => continue,
            };
            assert_eq!(call.session.as_deref(), Some(page));
        }
        assert_eq!(stage.tabs.board.active(), 1);
    }

    fn tab_name(tab: u64) -> String {
        format!("'tab {tab}'")
    }

    #[test]
    fn a_popup_is_a_tab_beside_its_opener_and_runs_only_once_it_is_guarded() {
        let stage = Stage::new();
        stage.until_ready(1);
        let last = stage.new_tab(true);
        let popup = page("popup", Some("first"));
        announce(&stage.browser.cdp, popup);
        stage.until("the tab of the popup", || stage.ids().len() == 3);
        let popup = stage.tabs.board.active();
        assert_eq!(stage.ids(), [1, popup, last]);
        stage.until_ready(popup);
        let calls = stage.browser.cdp.calls();
        let of_the_popup = calls
            .iter()
            .filter(|call| call.session.as_deref() == Some("of popup"));
        let methods: Vec<&str> = of_the_popup.map(|call| call.method.as_str()).collect();
        let place = |wanted: &str| methods.iter().position(|method| *method == wanted);
        let runs = place("Runtime.runIfWaitingForDebugger").unwrap();
        assert!(place("Fetch.enable").unwrap() < runs);
        assert!(place("Target.setAutoAttach").unwrap() < runs);
    }

    #[test]
    fn a_page_that_closes_itself_takes_its_tab_along_but_not_the_last_one() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(false);
        assert_eq!(stage.tabs.board.active(), second);
        let gone = |page: &str| {
            let session = json!({"sessionId": format!("of {page}")});
            stage
                .browser
                .cdp
                .emit(None, "Target.detachedFromTarget", session);
        };
        gone("created 1");
        stage.until("one tab", || stage.ids() == [1]);
        assert_eq!(stage.tabs.board.active(), 1);
        assert_eq!(stage.view(1).phase, Phase::Ready);
        gone("first");
        stage.until("the end of its page", || {
            matches!(stage.view(1).phase, Phase::Crashed { .. })
        });
        assert_eq!(stage.tabs.ended(), None);
    }

    #[test]
    fn a_window_sees_only_the_tab_that_is_chosen() {
        let stage = Stage::new();
        stage.until_ready(1);
        let outbox = Outbox::new();
        stage.tabs.attach(outbox.clone());
        let second = stage.new_tab(true);
        let select = |tab| stage.ask(Request::TabSelect { tab }, Origin::Widget(1));
        for chosen in [second, 1, second] {
            select(chosen).unwrap();
            let until = Instant::now() + SOON;
            let mut last = 0;
            while last != chosen {
                assert!(Instant::now() < until);
                if let Some(Outgoing::Session(view)) = outbox.next(Duration::from_millis(5)) {
                    last = view.tab;
                }
            }
            while let Some(news) = outbox.next(Duration::from_millis(100)) {
                assert!(!matches!(news, Outgoing::Session(view) if view.tab != chosen));
            }
        }
        assert_eq!(stage.tabs.ended(), None);
    }

    #[test]
    fn the_browser_goes_with_the_session_and_not_with_a_tab() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(false);
        let close = |tab| stage.ask(Request::TabClose { tab }, Origin::Cli);
        assert_eq!(close(second), Ok(Reply::Done));
        assert_eq!(stage.browser.process.stops(), 0);
        let closed = stage.browser.cdp.calls_of("Target.closeTarget");
        assert_eq!(closed[0].params["targetId"], "created 1");
        assert_eq!(close(1).unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(close(second).unwrap_err().code, ErrorCode::NotFound);

        stage.new_tab(true);
        assert_eq!(stage.ask(Request::Close, Origin::Cli), Ok(Reply::Done));
        assert_eq!(stage.browser.process.stops(), 1);
        stage.until("the end", || stage.tabs.ended().is_some());
    }

    #[test]
    fn no_tab_outlives_the_lease_and_none_ends_while_a_window_is_there() {
        let stage = Stage::with_a_lease(Duration::from_millis(400));
        let window = stage.tabs.attach(Outbox::new());
        stage.until_ready(1);
        stage.new_tab(false);
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(stage.tabs.ended(), None);
        stage.tabs.detach(window);
        stage.until("the end", || stage.tabs.ended().is_some());
        assert_eq!(stage.browser.process.stops(), 1);
    }

    #[test]
    fn a_restart_brings_back_every_tab_that_went_down_with_the_browser() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        stage.browser.process.exit("killed");
        stage.until("two crashed tabs", || {
            stage.tabs.board.tabs().iter().all(|tab| tab.is_down)
        });
        a_browser(&stage.launcher);
        let browser = None;
        let restarted = stage.ask(Request::Restart { browser }, Origin::Widget(1));
        assert!(restarted.is_ok(), "{restarted:?}");
        stage.until_ready(1);
        std::thread::sleep(Duration::from_millis(300));
        stage.until_ready(second);
        assert_eq!(stage.launcher.asked().len(), 2);
    }

    #[test]
    fn another_browser_takes_over_every_tab() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        a_browser(&stage.launcher);
        let browser = Some(PathBuf::from("/opt/other"));
        let restarted = stage.ask(Request::Restart { browser }, Origin::Widget(1));
        assert!(restarted.is_ok(), "{restarted:?}");
        stage.until("the end of the first browser", || {
            stage.browser.process.stops() == 1
        });
        stage.until_ready(1);
        stage.until_ready(second);
        let asked = stage.launcher.asked();
        assert_eq!(asked, [None, Some(PathBuf::from("/opt/other"))]);
    }

    #[test]
    fn a_window_acts_on_no_tab_that_it_has_left() {
        let stage = Stage::new();
        stage.until_ready(1);
        let window = Origin::Widget(stage.tabs.attach(Outbox::new()));
        let second = stage.new_tab(true);
        let live = stage.view(1).live;
        stage
            .ask(Request::TabSelect { tab: second }, Origin::Cli)
            .unwrap();
        let text = "late".into();
        let event = crate::wire::InputEvent::Insert { text };
        for late in [Request::Freeze, Request::Input { live, event }] {
            let refused = stage.ask(late.clone().in_tab(1), window).unwrap_err();
            assert_eq!(refused.code, ErrorCode::Conflict, "{late:?}");
        }
        assert_eq!(stage.browser.cdp.calls_of("Input.insertText"), []);
        let listed = stage.ask(Request::FeedbackList.in_tab(1), window);
        assert!(listed.is_ok(), "{listed:?}");
    }

    #[test]
    fn a_refused_restart_changes_no_tab() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        let old = stage.view(1).target - 1;
        let browser = Some(PathBuf::from("/opt/other"));
        let late = Request::Restart { browser }.at(old);
        let refused = stage.ask(late, Origin::Widget(1)).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(stage.browser.process.stops(), 0);
        stage.until_ready(second);
        assert_eq!(stage.launcher.asked().len(), 1);
    }

    #[test]
    fn a_restart_reaches_a_tab_that_has_not_yet_seen_the_end_of_its_browser() {
        for _ in 0..12 {
            let stage = Stage::new();
            stage.until_ready(1);
            let others = [(); 3].map(|()| stage.new_tab(true));
            a_browser(&stage.launcher);
            stage.browser.process.exit("killed");
            while !matches!(stage.view(1).phase, Phase::Crashed { .. }) {}
            let browser = None;
            let restarted = stage.ask(Request::Restart { browser }, Origin::Widget(1));
            assert!(restarted.is_ok(), "{restarted:?}");
            for tab in others {
                stage.until_ready(tab);
            }
        }
    }

    #[test]
    fn a_tab_that_is_starting_follows_to_another_browser() {
        let first = PathBuf::from("/opt/first");
        let stage = Stage::set(SOON, Some(first.clone()));
        stage.until_ready(1);
        stage.browser.cdp.hold("Target.createTarget");
        let new = Request::TabNew {
            url: None,
            viewport: None,
            background: true,
        };
        drop(stage.tabs.submit(new, Origin::Cli));
        stage
            .browser
            .cdp
            .wait_for_calls("Target.createTarget", 1, SOON);
        let other = a_browser(&stage.launcher);
        let chosen = PathBuf::from("/opt/other");
        let browser = Some(chosen.clone());
        let restarted = stage
            .tabs
            .submit(Request::Restart { browser }, Origin::Widget(1));
        std::thread::sleep(Duration::from_millis(100));
        stage.browser.cdp.release("Target.createTarget");
        assert!(restarted.recv_timeout(SOON).unwrap().is_ok());
        stage.until_ready(1);
        stage.until_ready(2);
        assert_eq!(stage.launcher.asked(), [Some(first), Some(chosen)]);
        assert_eq!(other.process.stops(), 0);
    }

    #[test]
    fn the_shell_turns_no_window_away_while_its_page_is_being_frozen() {
        let stage = Stage::new();
        stage.until_ready(1);
        let window = stage.tabs.attach(Outbox::new());
        let second = stage.new_tab(true);
        stage.browser.cdp.hold("Page.getFrameTree");
        stage.browser.cdp.hold("Page.captureScreenshot");
        let evaluating = stage.browser.cdp.clone();
        evaluating.hold("Runtime.evaluate");
        let expression = "1".into();
        drop(
            stage
                .tabs
                .submit(Request::Evaluate { expression }, Origin::Cli),
        );
        evaluating.wait_for_calls("Runtime.evaluate", 1, SOON);
        let freezing = stage.tabs.submit(Request::Freeze, Origin::Widget(window));
        std::thread::sleep(Duration::from_millis(200));
        assert!(freezing.try_recv().is_err());
        let select = Request::TabSelect { tab: second };
        let refused = stage.ask(select, Origin::Cli).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
    }

    #[test]
    fn no_tab_is_opened_once_the_session_has_been_closed() {
        let stage = Stage::new();
        stage.until_ready(1);
        a_browser(&stage.launcher);
        assert_eq!(stage.ask(Request::Close, Origin::Cli), Ok(Reply::Done));
        let new = Request::TabNew {
            url: None,
            viewport: None,
            background: true,
        };
        let refused = stage.ask(new, Origin::Cli).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Unavailable);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(stage.launcher.asked().len(), 1);
    }

    fn a_press() -> crate::wire::InputEvent {
        crate::wire::InputEvent::Press {
            x: 5.0,
            y: 6.0,
            button: crate::wire::Button::Left,
            count: 1,
            held: Vec::new(),
            mods: Default::default(),
        }
    }

    #[test]
    fn two_windows_that_turn_together_both_show_a_picture_that_takes_input() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        stage.film(1, "of first");

        let select = |tab| stage.ask(Request::TabSelect { tab }, Origin::Widget(1));
        select(second).unwrap();
        let windows = [(); 2].map(|()| {
            let window = Outbox::new();
            stage.tabs.attach(window.clone());
            window
        });
        select(1).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        for window in windows {
            let (mut view_live, mut frame_live) = (0, 1);
            while let Some(news) = window.next(Duration::ZERO) {
                match news {
                    Outgoing::Session(view) => view_live = view.live,
                    Outgoing::Frame(meta, _) => {
                        window.frame_taken(meta.seq);
                        frame_live = meta.live;
                    }
                    Outgoing::Ended { reason } => panic!("{reason}"),
                }
            }
            assert_eq!(view_live, frame_live);
        }
    }

    #[test]
    fn the_shell_turns_no_window_away_right_after_it_asked_for_a_freeze() {
        for _ in 0..10 {
            let stage = Stage::new();
            stage.until_ready(1);
            let window = stage.tabs.attach(Outbox::new());
            let second = stage.new_tab(true);
            stage.browser.cdp.hold("Runtime.evaluate");
            let expression = "1".into();
            let evaluate = Request::Evaluate { expression };
            drop(stage.tabs.submit(evaluate, Origin::Cli));
            let cdp = &stage.browser.cdp;
            cdp.wait_for_calls("Runtime.evaluate", 1, SOON);
            let _freezing = stage.tabs.submit(Request::Freeze, Origin::Widget(window));
            let select = Request::TabSelect { tab: second };
            let refused = stage.ask(select, Origin::Cli).unwrap_err();
            assert_eq!(refused.code, ErrorCode::Conflict);
        }
    }

    #[test]
    fn input_that_still_waits_does_not_reach_a_tab_after_it_was_left() {
        let stage = Stage::new();
        stage.until_ready(1);
        let window = Origin::Widget(stage.tabs.attach(Outbox::new()));
        let second = stage.new_tab(true);
        let cdp = &stage.browser.cdp;
        cdp.hold("Input.insertText");
        let typing = Request::Type {
            clear: false,
            text: "first".into(),
            target: None,
            submit: false,
        };
        let typing = stage.tabs.submit(typing, Origin::Cli);
        cdp.wait_for_calls("Input.insertText", 1, SOON);
        let live = stage.view(1).live;
        let event = a_press();
        let late = stage.tabs.submit(Request::Input { live, event }, window);
        stage.view(1);
        stage
            .ask(Request::TabSelect { tab: second }, window)
            .unwrap();
        stage.view(1);
        cdp.release("Input.insertText");
        assert!(typing.recv_timeout(SOON).unwrap().is_ok());
        assert!(late.recv_timeout(SOON).unwrap().is_err());
        assert_eq!(cdp.calls_of("Input.dispatchMouseEvent"), []);
    }

    #[test]
    fn a_button_that_is_held_when_its_tab_is_left_is_released_there() {
        let stage = Stage::new();
        stage.until_ready(1);
        let window = Origin::Widget(stage.tabs.attach(Outbox::new()));
        let second = stage.new_tab(true);
        let live = stage.view(1).live;
        let event = a_press();
        stage.ask(Request::Input { live, event }, window).unwrap();
        let select = |tab| stage.ask(Request::TabSelect { tab }, window);
        select(second).unwrap();
        select(1).unwrap();
        select(second).unwrap();
        stage.view(1);
        let sent = stage.browser.cdp.calls_of("Input.dispatchMouseEvent");
        let last = sent.last().unwrap();
        assert_eq!(last.session.as_deref(), Some("of first"));
        assert_eq!(last.params["type"], "mouseReleased");
        assert_eq!(
            (&last.params["x"], &last.params["y"]),
            (&json!(5.0), &json!(6.0))
        );
        let releases = sent.iter().filter(|c| c.params["type"] == "mouseReleased");
        assert_eq!(releases.count(), 1);
    }

    #[test]
    fn the_marks_of_the_session_are_reached_through_a_tab_that_is_gone() {
        let stage = Stage::new();
        stage.until_ready(1);
        for request in [Request::FeedbackList, Request::FeedbackClear] {
            let answered = stage.ask(request.clone().in_tab(9), Origin::Widget(1));
            assert!(answered.is_ok(), "{request:?}: {answered:?}");
        }
    }

    #[test]
    fn a_new_tab_takes_every_address_that_open_takes() {
        let stage = Stage::new();
        stage.until_ready(1);
        let mut url = "localhost/".to_owned();
        url.push_str(&"a".repeat(crate::limits::MAX_URL_CHARS - url.len()));
        let new = Request::TabNew {
            url: Some(url),
            viewport: None,
            background: true,
        };
        let opened = stage.tabs.submit(new, Origin::Cli);
        let cdp = &stage.browser.cdp;
        let until = Instant::now() + Duration::from_secs(3);
        while cdp.calls_of("Page.navigate").is_empty() {
            assert!(Instant::now() < until, "{:?}", opened.try_recv());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn every_button_that_is_held_when_its_tab_is_left_is_released_there() {
        use crate::wire::{Button, InputEvent};

        let stage = Stage::new();
        stage.until_ready(1);
        let window = Origin::Widget(stage.tabs.attach(Outbox::new()));
        let second = stage.new_tab(true);
        for lets_the_right_one_go in [false, true] {
            let live = stage.view(1).live;
            let held = |pressed: &[Button]| pressed.to_vec();
            let (x, y, count, mods) = (5.0, 6.0, 1, Default::default());
            let press = |button, held| InputEvent::Press {
                x,
                y,
                button,
                count,
                held,
                mods,
            };
            let mut events = vec![
                press(Button::Left, held(&[])),
                press(Button::Right, held(&[Button::Left])),
            ];
            if lets_the_right_one_go {
                events.push(InputEvent::Release {
                    x,
                    y,
                    button: Button::Right,
                    count,
                    held: held(&[Button::Left]),
                    mods,
                });
            }
            for event in events {
                stage.ask(Request::Input { live, event }, window).unwrap();
            }
            let select = |tab| stage.ask(Request::TabSelect { tab }, window).unwrap();
            select(second);
            stage.view(1);
            let mut released: Vec<String> = Vec::new();
            for call in stage.browser.cdp.calls_of("Input.dispatchMouseEvent") {
                match call.params["type"].as_str() {
                    Some("mousePressed") if call.params["button"] == "left" => released.clear(),
                    Some("mouseReleased") => released.push(call.params["button"].to_string()),
                    _ => {}
                }
            }
            released.sort();
            assert_eq!(released, ["\"left\"", "\"right\""]);
            select(1);
        }
    }

    #[test]
    fn the_shell_closes_no_tab_whose_freeze_was_asked_for_meanwhile() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        let desk = stage.tabs.desk();
        let closed = std::thread::scope(|scope| {
            let close = || stage.tabs.close_from(second, Origin::Cli).map(drop);
            let closing = scope.spawn(close);
            std::thread::sleep(Duration::from_millis(100));
            stage.tabs.board.ask_for_a_freeze(second);
            drop(desk);
            closing.join().unwrap()
        });
        assert_eq!(closed.unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(stage.ids(), [1, second]);
    }

    #[test]
    fn chosen_files_go_to_the_tab_whose_page_asked_for_them() {
        let stage = Stage::new();
        stage.until_ready(1);
        let window = Origin::Widget(stage.tabs.attach(Outbox::new()));
        let opened = json!({"frameId": "first", "mode": "selectSingle", "backendNodeId": 42});
        let cdp = &stage.browser.cdp;
        cdp.emit(Some("of first"), "Page.fileChooserOpened", opened);
        stage.until("a chooser", || stage.view(1).file_chooser.is_some());
        let chooser = stage.view(1).file_chooser.unwrap().id;
        let second = stage.new_tab(false);
        assert_eq!(stage.tabs.board.active(), second);
        let file = stage._files.path().join("a.png");
        std::fs::write(&file, "picture").unwrap();
        let to = crate::wire::UploadTo::Chooser(chooser);
        let files = vec![file];
        let _given = stage
            .tabs
            .submit(Request::Upload { to, files }.in_tab(1), window);
        let asked = cdp.wait_for_calls("DOM.describeNode", 1, Duration::from_secs(3));
        assert_eq!(asked[0].session.as_deref(), Some("of first"));
    }

    #[test]
    fn every_tab_comes_back_after_a_browser_that_answered_nothing() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        for method in [
            "Target.closeTarget",
            "Target.getTargets",
            "Target.createTarget",
        ] {
            stage.browser.cdp.hold(method);
        }
        a_browser(&stage.launcher);
        let restart = || {
            let browser = None;
            stage.ask(Request::Restart { browser }, Origin::Widget(1))
        };
        assert!(restart().is_ok());
        stage.until_ready(1);
        assert_eq!(stage.browser.process.stops(), 1);
        stage.until_ready(second);
        assert_eq!(stage.launcher.asked().len(), 2);
    }

    #[test]
    fn a_popup_whose_tab_is_closed_while_it_starts_runs_for_its_opener() {
        let stage = Stage::new();
        stage.until_ready(1);
        let cdp = &stage.browser.cdp;
        cdp.hold("Fetch.enable");
        announce(cdp, page("popup", Some("first")));
        stage.until("the tab of the popup", || stage.ids().len() == 2);
        cdp.wait_for_calls("Fetch.enable", 2, SOON);
        let tab = stage.ids()[1];
        let closed = stage
            .tabs
            .submit(Request::TabClose { tab }, Origin::Widget(1));
        cdp.release("Fetch.enable");
        assert!(closed.recv_timeout(SOON).unwrap().is_ok());
        let calls = cdp.calls();
        let place = |method: &str, is_it: &dyn Fn(&crate::testkit::Call) -> bool| {
            calls.iter().position(|c| c.method == method && is_it(c))
        };
        let runs = place("Runtime.runIfWaitingForDebugger", &|call| {
            call.session.as_deref() == Some("of popup")
        });
        let closes = place("Target.closeTarget", &|call| {
            call.params["targetId"] == "popup"
        });
        assert!(runs.is_some_and(|runs| runs < closes.unwrap()));
    }

    #[test]
    fn a_popup_whose_first_answers_wait_for_its_document_is_ready_all_the_same() {
        let stage = Stage::new();
        stage.until_ready(1);
        let cdp = &stage.browser.cdp;
        cdp.hold("Page.enable");
        announce(cdp, page("popup", Some("first")));
        stage.until("the tab of the popup", || stage.ids().len() == 2);
        let popup = stage.ids()[1];
        stage.until_ready(popup);
        cdp.answer_once("Page.enable", Err(no_tab(popup)));
        cdp.release("Page.enable");
        stage.until("the end of a popup that was not prepared", || {
            matches!(stage.view(popup).phase, Phase::Crashed { .. })
        });
    }

    #[test]
    fn a_tab_that_started_anew_no_longer_stands_still_with_its_opener() {
        let stage = Stage::new();
        stage.until_ready(1);
        announce(&stage.browser.cdp, page("popup", Some("first")));
        stage.until("the tab of the popup", || stage.ids().len() == 2);
        let popup = stage.ids()[1];
        stage.until_ready(popup);
        stage.tabs.board.ask_for_a_freeze(1);
        let board = &stage.tabs.board;
        assert!(board.stands_still_with_a_relative(popup));
        let restart = Request::Restart { browser: None }.in_tab(popup);
        assert!(stage.ask(restart, Origin::Cli).is_ok());
        assert!(!board.stands_still_with_a_relative(popup));
    }

    #[test]
    fn a_request_without_a_tab_goes_to_the_one_that_is_active_once_it_is_taken() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(false);
        let mut desk = stage.tabs.desk();
        let answered = std::thread::scope(|scope| {
            let ask = || stage.tabs.hand_over(Request::Status, Origin::Cli).map(drop);
            let asking = scope.spawn(ask);
            std::thread::sleep(Duration::from_millis(100));
            drop(stage.tabs.close(&mut desk, second).unwrap());
            drop(desk);
            asking.join().unwrap()
        });
        assert_eq!(answered, Ok(()));
    }

    #[test]
    fn a_tab_that_goes_says_what_became_of_each_command_and_not_that_the_session_ended() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        let cdp = &stage.browser.cdp;
        for method in ["Input.insertText", "Page.getLayoutMetrics"] {
            cdp.hold(method);
        }
        let typing = || Request::Type {
            clear: false,
            text: "a".into(),
            target: None,
            submit: false,
        };
        let expected = [
            (typing(), ErrorCode::OutcomeUnknown),
            (Request::PageWidth, ErrorCode::NotFound),
            (typing(), ErrorCode::NotFound),
        ];
        let asked = expected.map(|(request, code)| {
            let answered = stage.tabs.submit(request.in_tab(second), Origin::Cli);
            (answered, code)
        });
        cdp.wait_for_calls("Input.insertText", 1, SOON);
        cdp.wait_for_calls("Page.getLayoutMetrics", 1, SOON);
        stage.view(second);
        let gone = json!({"sessionId": "of created 1"});
        cdp.emit(None, "Target.detachedFromTarget", gone);
        for (answered, code) in asked {
            let error = answered.recv_timeout(SOON).unwrap().unwrap_err();
            assert_eq!(error.code, code, "{error}");
            assert!(!error.message.contains("プレビューは終了"), "{error}");
        }
        assert_eq!(stage.tabs.ended(), None);
    }

    #[test]
    fn a_stop_that_comes_while_its_tab_goes_is_answered_once_the_recording_is_there() {
        for _ in 0..5 {
            let stage = Stage::new();
            stage.until_ready(1);
            let second = stage.new_tab(true);
            stage.film(second, "of created 1");
            drop(stage.tabs.close(&mut stage.tabs.desk(), second).unwrap());
            let (stills, annotated) = (0, false);
            let stop = Request::RecordStop { stills, annotated };
            let error = stage.ask(stop.in_tab(second), Origin::Cli).unwrap_err();
            assert_eq!(error.code, ErrorCode::NotFound, "{error}");
            let kept = crate::recordings::newest_of(stage._files.path(), second).unwrap();
            assert!(kept.is_some());
        }
    }

    #[test]
    fn a_blank_popup_is_marked_under_the_address_that_it_shows() {
        let stage = Stage::new();
        stage.until_ready(1);
        let cdp = &stage.browser.cdp;
        let data = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            crate::session::host::stage::png(2560, 1600),
        );
        cdp.answer("Page.captureScreenshot", Ok(json!({"data": data})));
        cdp.emit(
            Some("of first"),
            "Page.windowOpen",
            json!({"url": "about:blank"}),
        );
        announce(cdp, page("popup", Some("first")));
        stage.until("the tab of the popup", || stage.ids().len() == 2);
        let popup = stage.ids()[1];
        stage.until_ready(popup);
        assert_eq!(stage.view(popup).url, "about:blank");
        let frozen = stage.ask(Request::Freeze.in_tab(popup), Origin::Widget(1));
        let Ok(Reply::Session(view)) = frozen else {
            panic!("{frozen:?}");
        };
        assert_eq!(view.frozen.unwrap().url, "about:blank");
    }

    #[test]
    fn a_tab_that_crashes_long_after_a_restart_stays_down() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        let restart = Request::Restart { browser: None };
        assert!(stage.ask(restart, Origin::Widget(1)).is_ok());
        stage.until_ready(1);
        std::thread::sleep(Duration::from_millis(200));
        let crashed = json!({"targetId": "created 1"});
        let cdp = &stage.browser.cdp;
        cdp.emit(Some("of created 1"), "Inspector.targetCrashed", crashed);
        let is_down = || matches!(stage.view(second).phase, Phase::Crashed { .. });
        stage.until("a crash", is_down);
        std::thread::sleep(Duration::from_millis(200));
        assert!(is_down());
    }

    #[test]
    fn the_session_has_ended_only_once_a_tab_that_goes_has_too() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        for method in ["Target.closeTarget", "Target.getTargets"] {
            stage.browser.cdp.hold(method);
        }
        drop(stage.tabs.close(&mut stage.tabs.desk(), second).unwrap());
        stage
            .browser
            .cdp
            .wait_for_calls("Target.closeTarget", 1, SOON);
        stage.ask(Request::Close, Origin::Cli).unwrap();
        stage.until("the end", || stage.tabs.ended().is_some());
        let desk = stage.tabs.desk();
        assert!(desk.leaving.values().all(|host| host.ended().is_some()));
    }

    #[test]
    fn a_popup_whose_files_could_not_be_guarded_is_closed_and_never_runs() {
        for guard in ["Fetch.enable", "Target.setAutoAttach"] {
            let stage = Stage::new();
            stage.until_ready(1);
            let cdp = &stage.browser.cdp;
            cdp.answer_once(guard, Err(no_tab(2)));
            announce(cdp, page("popup", Some("first")));
            cdp.wait_for_calls("Target.closeTarget", 1, SOON);
            let runs = cdp.calls_of("Runtime.runIfWaitingForDebugger");
            let of_it = |call: &crate::testkit::Call| call.session.as_deref() == Some("of popup");
            assert!(!runs.iter().any(of_it), "{guard}");
        }
    }

    #[test]
    fn a_tab_that_goes_knows_what_it_has_only_asked_about_from_what_it_has_done() {
        use crate::model::Target;
        use crate::wire::{HistoryStep, InputEvent};

        let click = Request::Click {
            accept_dialog: None,
            target: Target::Point { x: 1.0, y: 2.0 },
            button: crate::wire::Button::Left,
            count: 1,
        };
        let (url, viewport) = ("http://localhost:3000/pay".into(), None);
        let copy = InputEvent::Key {
            key: "c".into(),
            code: "KeyC".into(),
            key_code: 67,
            text: None,
            command: Some("copy".into()),
            mods: Default::default(),
        };
        let step = HistoryStep::Back;
        let expected = [
            (click, "Page.getLayoutMetrics", ErrorCode::NotFound),
            (
                Request::History { step },
                "Page.getNavigationHistory",
                ErrorCode::NotFound,
            ),
            (
                Request::Input {
                    live: 0,
                    event: copy,
                },
                "Runtime.evaluate",
                ErrorCode::NotFound,
            ),
            (
                Request::Open { url, viewport },
                "Page.navigate",
                ErrorCode::OutcomeUnknown,
            ),
        ];
        let answers = expected.map(|(request, asks, code)| {
            let stage = Stage::new();
            stage.until_ready(1);
            let second = stage.new_tab(true);
            let cdp = &stage.browser.cdp;
            let request = match request {
                Request::Input { event, .. } => Request::Input {
                    live: stage.view(second).live,
                    event,
                },
                request => request,
            };
            cdp.hold(asks);
            let before = cdp.calls_of(asks).len();
            let answered = stage.tabs.submit(request.in_tab(second), Origin::Cli);
            cdp.wait_for_calls(asks, before + 1, SOON);
            drop(stage.tabs.close(&mut stage.tabs.desk(), second).unwrap());
            let error = answered.recv_timeout(SOON).unwrap().unwrap_err();
            (asks, error.code, code)
        });
        let wrong = answers
            .iter()
            .filter(|(_, code, expected)| code != expected);
        assert_eq!(wrong.collect::<Vec<_>>(), Vec::<&(&str, _, _)>::new());
    }

    #[test]
    fn a_recording_that_waits_for_its_first_picture_is_not_found_once_its_tab_is_gone() {
        let stage = Stage::new();
        stage.until_ready(1);
        let second = stage.new_tab(true);
        let start = Request::RecordStart.in_tab(second);
        let started = stage.tabs.submit(start, Origin::Cli);
        let cdp = &stage.browser.cdp;
        cdp.wait_for_calls("Page.startScreencast", 1, SOON);
        drop(stage.tabs.close(&mut stage.tabs.desk(), second).unwrap());
        let error = started.recv_timeout(SOON).unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound, "{error}");
    }

    #[test]
    fn an_address_for_a_tab_that_was_closed_before_its_page_failed_to_open_is_not_found() {
        let stage = Stage::new();
        stage.until_ready(1);
        let cdp = &stage.browser.cdp;
        cdp.hold("Target.createTarget");
        let new = Request::TabNew {
            url: Some("http://localhost:3000/".into()),
            viewport: None,
            background: true,
        };
        let opened = stage.tabs.submit(new, Origin::Cli);
        cdp.wait_for_calls("Target.createTarget", 1, SOON);
        let second = stage.ids()[1];
        drop(stage.tabs.close(&mut stage.tabs.desk(), second).unwrap());
        let failed = Error::new(ErrorCode::Unavailable, "no page");
        cdp.answer("Target.createTarget", Err(failed));
        cdp.release("Target.createTarget");
        let error = opened.recv_timeout(SOON).unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound, "{error}");
    }

    #[test]
    fn a_popup_that_started_anew_has_no_opener() {
        let stage = Stage::new();
        stage.until_ready(1);
        stage.new_tab(true);
        announce(&stage.browser.cdp, page("popup", Some("first")));
        stage.until("the tab of the popup", || stage.ids().len() == 3);
        let popup = stage.ids()[1];
        stage.until_ready(popup);
        let opener = || stage.tabs.view_of(popup).unwrap().opener;
        assert_eq!(opener(), Some(1));
        let restart = Request::Restart { browser: None }.in_tab(popup);
        assert!(stage.ask(restart, Origin::Cli).is_ok());
        assert_eq!(opener(), None);
    }

    #[test]
    fn a_popup_of_a_blank_address_with_a_mark_is_blank_too() {
        for url in ["about:blank#pay", "about:blank?pay"] {
            let stage = Stage::new();
            stage.until_ready(1);
            let cdp = &stage.browser.cdp;
            cdp.emit(Some("of first"), "Page.windowOpen", json!({"url": url}));
            announce(cdp, page("popup", Some("first")));
            stage.until("the tab of the popup", || stage.ids().len() == 2);
            let popup = stage.ids()[1];
            stage.until_ready(popup);
            assert_eq!(stage.view(popup).url, "about:blank", "{url}");
        }
    }

    #[test]
    fn every_tab_comes_back_when_a_page_that_cannot_be_left_starts_the_browser_anew() {
        let limits = Limits {
            commit: Duration::from_millis(400),
            ..Limits::OF_A_SESSION
        };
        let stage = Stage::limited(SOON * 3, None, limits);
        stage.until_ready(1);
        let second = stage.new_tab(true);
        for method in [
            "Page.navigate",
            "Runtime.getHeapUsage",
            "Target.closeTarget",
            "Target.getTargets",
            "Target.createTarget",
        ] {
            stage.browser.cdp.hold(method);
        }
        a_browser(&stage.launcher);
        let (url, viewport) = ("http://localhost:3000/".into(), None);
        let open = Request::Open { url, viewport }.in_tab(1);
        drop(stage.tabs.submit(open, Origin::Cli));
        stage.until("the end of the browser", || {
            stage.browser.process.stops() == 1
        });
        stage.until_ready(1);
        std::thread::sleep(Duration::from_millis(300));
        stage.until_ready(second);
        assert_eq!(stage.launcher.asked().len(), 2);
    }

    #[test]
    fn what_was_asked_before_a_relative_was_frozen_does_not_act_on_the_page_that_stands_still() {
        use crate::model::Target;

        let click = || Request::Click {
            accept_dialog: None,
            target: Target::Point { x: 1.0, y: 2.0 },
            button: crate::wire::Button::Left,
            count: 1,
        };
        let typing = || Request::Type {
            clear: false,
            text: "a".into(),
            target: None,
            submit: false,
        };
        for (first, held) in [
            (None, "Page.getLayoutMetrics"),
            (Some(typing()), "Input.insertText"),
        ] {
            let stage = Stage::new();
            stage.until_ready(1);
            let cdp = &stage.browser.cdp;
            let shown = json!({"clientWidth": 1280, "clientHeight": 800, "pageX": 0, "pageY": 0});
            let metrics = json!({"cssLayoutViewport": shown, "cssVisualViewport": shown});
            cdp.answer("Page.getLayoutMetrics", Ok(metrics));
            announce(cdp, page("popup", Some("first")));
            stage.until("the tab of the popup", || stage.ids().len() == 2);
            let popup = stage.ids()[1];
            stage.until_ready(popup);
            cdp.hold(held);
            let _first = first.map(|first| stage.tabs.submit(first.in_tab(popup), Origin::Cli));
            let clicked = stage.tabs.submit(click().in_tab(popup), Origin::Cli);
            cdp.wait_for_calls(held, 1, SOON);
            stage.view(popup);
            stage.tabs.board.ask_for_a_freeze(1);
            cdp.release(held);
            let answer = clicked.recv_timeout(SOON).unwrap();
            assert_eq!(cdp.calls_of("Input.dispatchMouseEvent"), [], "{held}");
            assert_eq!(answer.unwrap_err().code, ErrorCode::Conflict, "{held}");
        }
    }

    #[test]
    fn a_blank_popup_has_the_title_that_its_opener_gave_it() {
        let stage = Stage::new();
        stage.until_ready(1);
        let cdp = &stage.browser.cdp;
        cdp.emit(
            Some("of first"),
            "Page.windowOpen",
            json!({"url": "about:blank"}),
        );
        announce(cdp, page("popup", Some("first")));
        stage.until("the tab of the popup", || stage.ids().len() == 2);
        let popup = stage.ids()[1];
        stage.until_ready(popup);
        let history = json!({"currentIndex": 0, "entries":
            [{"id": 1, "url": "about:blank", "title": "Pay"}]});
        cdp.answer("Page.getNavigationHistory", Ok(history));
        stage.until("the title", || stage.view(popup).title == "Pay");
    }

    #[test]
    fn every_tab_comes_back_when_a_page_without_a_picture_starts_the_browser_anew() {
        let limits = Limits {
            picture: Duration::from_millis(200),
            ..Limits::OF_A_SESSION
        };
        let stage = Stage::limited(SOON * 3, None, limits);
        stage.until_ready(1);
        let second = stage.new_tab(true);
        for method in [
            "Page.startScreencast",
            "Target.closeTarget",
            "Target.getTargets",
            "Target.createTarget",
        ] {
            stage.browser.cdp.hold(method);
        }
        stage.tabs.attach(Outbox::new());
        std::thread::sleep(Duration::from_millis(600));
        a_browser(&stage.launcher);
        let (url, viewport) = ("http://localhost:3000/".into(), None);
        let open = Request::Open { url, viewport }.in_tab(1);
        drop(stage.tabs.submit(open, Origin::Cli));
        stage.until("the end of the browser", || {
            stage.browser.process.stops() == 1
        });
        stage.until_ready(1);
        std::thread::sleep(Duration::from_millis(300));
        stage.until_ready(second);
        assert_eq!(stage.launcher.asked().len(), 2);
    }
}
