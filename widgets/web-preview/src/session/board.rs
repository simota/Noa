use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::error::Result;
use crate::model::{Annotation, Feedback, TabView};
use crate::review::{self, Step};

const A_WAIT_IS_SHOWN_FOR: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Count {
    Revision,
    Frame,
    Live,
    Target,
    Chooser,
}

struct Tab {
    view: TabView,
    frozen: Option<PathBuf>,
    freezes_asked: usize,
    turn: u64,
    family: u64,
}

struct Entries {
    tabs: Vec<Tab>,
    last_tab: u64,
    active: u64,
    turns: u64,
    counts: [u64; 5],
    windows: BTreeSet<u64>,
    last_window: u64,
    last_cli: Option<Instant>,
    last_wait: Option<Instant>,
    over: Option<String>,
    feedback: Feedback,
    browser: Option<PathBuf>,
    restarts: u64,
    last_change_of_browser: u64,
    restarts_under_way: BTreeSet<u64>,
}

pub(super) struct Restart {
    pub number: u64,
    pub changes_the_browser: bool,
    pub is_under_way: bool,
}

pub(super) struct Board {
    entries: Mutex<Entries>,
    started: Instant,
    is_over: Arc<AtomicBool>,
}

impl Board {
    pub fn new(now_ms: u64, browser: Option<PathBuf>) -> Arc<Self> {
        let before_the_first = now_ms.saturating_sub(1);
        Arc::new(Self {
            entries: Mutex::new(Entries {
                tabs: Vec::new(),
                last_tab: 0,
                active: 0,
                turns: 0,
                counts: [0, 0, before_the_first, before_the_first, now_ms],
                windows: BTreeSet::new(),
                last_window: 0,
                last_cli: None,
                last_wait: None,
                over: None,
                feedback: Feedback::default(),
                browser,
                restarts: 0,
                last_change_of_browser: 0,
                restarts_under_way: BTreeSet::new(),
            }),
            started: Instant::now(),
            is_over: Arc::default(),
        })
    }

    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn add_a_tab(&self, family: Option<u64>, view: TabView) -> u64 {
        let mut entries = self.entries();
        entries.last_tab += 1;
        let id = entries.last_tab;
        let behind = |tab: &Tab| {
            Some(tab.view.id) == view.opener || {
                tab.view.opener.is_some() && tab.view.opener == view.opener
            }
        };
        let place = entries.tabs.iter().rposition(behind);
        let place = place
            .filter(|_| view.opener.is_some())
            .map_or(entries.tabs.len(), |place| place + 1);
        let view = TabView { id, ..view };
        let tab = Tab {
            view,
            frozen: None,
            freezes_asked: 0,
            turn: 0,
            family: family.unwrap_or(id),
        };
        entries.tabs.insert(place, tab);
        if entries.tabs.len() == 1 {
            entries.active = id;
        }
        id
    }

    pub fn remove(&self, tab: u64) {
        self.entries().tabs.retain(|known| known.view.id != tab);
    }

    pub fn has(&self, tab: u64) -> bool {
        self.entries().tabs.iter().any(|known| known.view.id == tab)
    }

    pub fn activate(&self, tab: u64) {
        let mut entries = self.entries();
        entries.active = tab;
        entries.turns += 1;
        let turn = entries.turns;
        if let Some(tab) = entries.tabs.iter_mut().find(|known| known.view.id == tab) {
            tab.turn = turn;
        }
    }

    pub fn turn_of(&self, tab: u64) -> u64 {
        let entries = self.entries();
        let known = entries.tabs.iter().find(|known| known.view.id == tab);
        known.map_or(0, |tab| tab.turn)
    }

    pub fn active(&self) -> u64 {
        self.entries().active
    }

    pub fn after(&self, tab: u64) -> Option<u64> {
        let entries = self.entries();
        let place = entries.tabs.iter().position(|known| known.view.id == tab)?;
        let opener = entries.tabs[place].view.opener;
        let is_the_opener = |known: &&Tab| Some(known.view.id) == opener;
        let next = entries.tabs.iter().find(is_the_opener);
        next.or_else(|| entries.tabs.get(place + 1))
            .or_else(|| entries.tabs.get(place.checked_sub(1)?))
            .map(|next| next.view.id)
    }

    pub fn show(&self, view: TabView, frozen: Option<PathBuf>) {
        let mut entries = self.entries();
        if let Some(tab) = entries.tabs.iter_mut().find(|tab| tab.view.id == view.id) {
            (tab.view, tab.frozen) = (view, frozen);
        }
    }

    pub fn family_of(&self, tab: u64) -> Option<u64> {
        let entries = self.entries();
        let known = entries.tabs.iter().find(|known| known.view.id == tab);
        known.map(|tab| tab.family)
    }

    pub fn leave_the_family(&self, tab: u64) {
        let mut entries = self.entries();
        entries.last_tab += 1;
        let family = entries.last_tab;
        if let Some(tab) = entries.tabs.iter_mut().find(|known| known.view.id == tab) {
            tab.family = family;
        }
    }

    pub fn stands_still_with_a_relative(&self, tab: u64) -> bool {
        let family = self.family_of(tab);
        let entries = self.entries();
        entries.tabs.iter().any(|other| {
            let is_frozen = other.view.is_frozen || other.freezes_asked > 0;
            other.view.id != tab && Some(other.family) == family && is_frozen
        })
    }

    pub fn ask_for_a_freeze(&self, tab: u64) {
        self.count_a_freeze(tab, |asked| asked + 1);
    }

    pub fn a_freeze_is_begun_or_refused(&self, tab: u64) {
        self.count_a_freeze(tab, |asked| asked.saturating_sub(1));
    }

    fn count_a_freeze(&self, tab: u64, count: impl Fn(usize) -> usize) {
        let mut entries = self.entries();
        if let Some(tab) = entries.tabs.iter_mut().find(|known| known.view.id == tab) {
            tab.freezes_asked = count(tab.freezes_asked);
        }
    }

    pub fn tabs(&self) -> Vec<TabView> {
        let entries = self.entries();
        let shown = entries.tabs.iter().map(|tab| TabView {
            is_active: tab.view.id == entries.active,
            is_frozen: tab.view.is_frozen || tab.freezes_asked > 0,
            ..tab.view.clone()
        });
        shown.collect()
    }

    pub fn frozen_pictures(&self) -> Vec<PathBuf> {
        let entries = self.entries();
        entries.tabs.iter().flat_map(|t| t.frozen.clone()).collect()
    }

    pub fn count(&self, count: Count) -> u64 {
        let last = &mut self.entries().counts[count as usize];
        *last += 1;
        *last
    }

    pub fn browser(&self) -> Option<PathBuf> {
        self.entries().browser.clone()
    }

    pub fn restart(&self, browser: Option<PathBuf>) -> u64 {
        let mut entries = self.entries();
        entries.restarts += 1;
        if browser.is_some() {
            entries.browser = browser;
            entries.last_change_of_browser = entries.restarts;
        }
        let restart = entries.restarts;
        entries.restarts_under_way.insert(restart);
        restart
    }

    pub fn a_restart_is_over(&self, restart: u64) {
        self.entries().restarts_under_way.remove(&restart);
    }

    pub fn restarts(&self) -> u64 {
        self.entries().restarts
    }

    pub fn restart_after(&self, followed: u64) -> Option<Restart> {
        let entries = self.entries();
        (entries.restarts > followed).then_some(Restart {
            number: entries.restarts,
            changes_the_browser: entries.last_change_of_browser > followed,
            is_under_way: entries
                .restarts_under_way
                .last()
                .is_some_and(|last| *last > followed),
        })
    }

    pub fn admit_a_window(&self) -> u64 {
        let mut entries = self.entries();
        entries.last_window += 1;
        let window = entries.last_window;
        entries.windows.insert(window);
        window
    }

    pub fn dismiss(&self, window: u64) {
        self.entries().windows.remove(&window);
    }

    pub fn has_a_window(&self) -> bool {
        !self.entries().windows.is_empty()
    }

    pub fn used_from_the_shell(&self, now: Instant) {
        self.entries().last_cli = Some(now);
    }

    pub fn was_used_from_the_shell_within(&self, lease: Duration) -> bool {
        let last = self.entries().last_cli;
        last.is_some_and(|used| used.elapsed() < lease)
    }

    pub fn an_agent_waits_at(&self, now: Instant) {
        self.entries().last_wait = Some(now);
    }

    pub fn has_an_agent_waiting_at(&self, now: Instant) -> bool {
        let last = self.entries().last_wait;
        last.is_some_and(|last| now.duration_since(last) < A_WAIT_IS_SHOWN_FOR)
    }

    pub fn is_unused_at(&self, now: Instant, lease: Duration) -> bool {
        let entries = self.entries();
        let used = entries.last_cli.unwrap_or(self.started);
        entries.windows.is_empty() && now.duration_since(used) >= lease
    }

    pub fn end(&self, reason: &str) {
        let mut entries = self.entries();
        entries.over.get_or_insert_with(|| reason.to_owned());
        self.is_over.store(true, Ordering::Release);
    }

    pub fn over(&self) -> Option<String> {
        self.entries().over.clone()
    }

    pub fn over_flag(&self) -> Arc<AtomicBool> {
        self.is_over.clone()
    }

    pub fn feedback(&self) -> Feedback {
        self.entries().feedback.clone()
    }

    pub fn is_tried(&self, annotation: u64) -> bool {
        let entries = self.entries();
        let mut annotations = entries.feedback.annotations.iter();
        !entries.windows.is_empty()
            && annotations.any(|a| a.id == annotation && !a.review.offered().is_empty())
    }

    pub fn feedback_revision(&self) -> u64 {
        self.entries().feedback.revision
    }

    pub fn step(&self, id: u64, step: Step) -> Result<Annotation> {
        review::check(&self.feedback(), id, &step)?;
        self.change_feedback(|feedback| review::take(feedback, id, step))
    }

    pub fn withdraw(&self, id: u64) -> Result<()> {
        review::withdraw(&mut self.feedback(), id)?;
        self.change_feedback(|feedback| review::withdraw(feedback, id))
    }

    pub fn change_feedback<T>(&self, change: impl FnOnce(&mut Feedback) -> T) -> T {
        let mut entries = self.entries();
        let feedback = &mut entries.feedback;
        let changed = change(feedback);
        feedback.revision += 1;
        let Feedback {
            frames,
            annotations,
            ..
        } = feedback;
        frames.retain(|frame| annotations.iter().any(|a| a.frame == frame.id));
        changed
    }
}
