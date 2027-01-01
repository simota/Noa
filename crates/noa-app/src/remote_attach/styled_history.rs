//! The history of the host for a pane of a device: pages of styled rows, put
//! in by row numbers (`docs/specs/remote-control.md` §6.2).

use std::sync::Arc;
use std::time::{Duration, Instant};

use noa_grid::snapshot::MAX_HISTORY_PAGE_BODY_BYTES;
use noa_grid::{MAX_HISTORY_PAGE_ROWS, ScrollbackSnapshot, Terminal};
use noa_ipc::{HistoryAnswer, StyledRows, Waker};
use parking_lot::Mutex;

use super::{
    CALM_BEFORE_HISTORY, ConnectionFactory, ControlTransport, RemoteTarget, ScrollbackFetchFailure,
    connect_to_read, overtaken_refetch_delay,
};

const LONGEST_WAIT_FOR_CALM: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SeedPositions {
    pub(super) at_the_host: noa_ipc::HistoryPosition,
    pub(super) here: noa_grid::HistoryPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fate {
    Inserted,
    Refused,
}

#[derive(Default)]
struct Stage {
    awaited: Option<SeedPositions>,
    fate: Option<Fate>,
}

pub(super) struct StyledHistory {
    stage: Mutex<Option<Stage>>,
    sleeper: Arc<Waker>,
}

impl StyledHistory {
    pub(super) fn new(sleeper: Arc<Waker>) -> Self {
        Self {
            stage: Mutex::default(),
            sleeper,
        }
    }

    #[cfg(test)]
    pub(super) fn unused() -> Arc<Self> {
        let (sleeper, _) = noa_ipc::wake_pair().unwrap();
        Arc::new(Self::new(Arc::new(sleeper)))
    }

    pub(super) fn begin(&self, first: Option<SeedPositions>) {
        *self.stage.lock() = first.map(|seed| Stage {
            awaited: Some(seed),
            fate: None,
        });
    }

    pub(super) fn is_in_use(&self) -> bool {
        self.stage.lock().is_some()
    }

    pub(super) fn follow(&self, seed: Option<SeedPositions>) {
        if let Some(stage) = &mut *self.stage.lock() {
            *stage = Stage {
                awaited: seed,
                fate: None,
            };
        }
    }

    pub(super) fn awaited(&self) -> Option<SeedPositions> {
        self.stage.lock().as_ref()?.awaited
    }

    pub(super) fn settle(&self, fate: Fate) {
        if let Some(stage) = &mut *self.stage.lock() {
            *stage = Stage {
                awaited: None,
                fate: Some(fate),
            };
        }
        self.sleeper.wake();
    }

    pub(super) fn take_fate(&self) -> Option<Fate> {
        self.stage.lock().as_mut()?.fate.take()
    }
}

pub(super) enum Fetched {
    OldestFirst(Vec<ScrollbackSnapshot>),
    Refused,
    Outdated,
}

pub(super) fn fetch<F: ConnectionFactory>(
    factory: &mut F,
    target: &RemoteTarget,
    seed: SeedPositions,
    terminal: &Mutex<Terminal>,
    is_outdated: impl Fn() -> bool,
) -> Result<Fetched, ScrollbackFetchFailure> {
    let (mut control, pane_id) = connect_to_read(factory, target)?;
    let mut before = seed.at_the_host;
    let mut fetched_rows = 0;
    let mut pages = Vec::new();
    loop {
        if is_outdated() {
            return Ok(Fetched::Outdated);
        }
        match rows_with_room(&terminal.lock(), seed.here) {
            None => return Ok(Fetched::Refused),
            Some(room) if fetched_rows >= room => break,
            Some(_) => {}
        }
        let answer = control.get_history(pane_id, before);
        match answer.map_err(|_| ScrollbackFetchFailure::Transient)? {
            HistoryAnswer::NothingOlder => break,
            HistoryAnswer::AnotherSpace => return Ok(Fetched::Refused),
            HistoryAnswer::Page(rows) => {
                let page = decode(&rows, before.end).ok_or(ScrollbackFetchFailure::Transient)?;
                before.end = rows.first;
                fetched_rows += page.rows.len();
                pages.push(page);
            }
        }
    }
    pages.reverse();
    Ok(Fetched::OldestFirst(pages))
}

fn rows_with_room(terminal: &Terminal, here: noa_grid::HistoryPosition) -> Option<usize> {
    let now = terminal.history_position();
    let rows_since = now.live_top().saturating_sub(here.live_top());
    (now.space() == here.space()).then(|| terminal.history_row_limit().saturating_sub(rows_since))
}

pub(super) fn decode(rows: &StyledRows, end: u64) -> Option<ScrollbackSnapshot> {
    let max_body = MAX_HISTORY_PAGE_BODY_BYTES as u64;
    let page = noa_grid::snapshot::decode_within(&rows.encoded, max_body)?;
    let holds_the_rows_asked_for = (1..=MAX_HISTORY_PAGE_ROWS).contains(&page.rows.len())
        && rows.first.checked_add(page.rows.len() as u64) == Some(end);
    let cells = page.rows.iter().flat_map(|row| &row.cells);
    let is_never_printed = |ch: char| ch.is_ascii_control();
    let holds_what_is_never_printed = cells
        .flat_map(|cell| cell.text_chars())
        .any(is_never_printed)
        || page.hyperlinks.iter().any(|link| {
            let id = link.id.as_deref().unwrap_or_default();
            link.uri.chars().chain(id.chars()).any(is_never_printed)
        });
    (holds_the_rows_asked_for && !holds_what_is_never_printed).then_some(page)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct AfterCalm {
    due: Instant,
    at_latest: Option<Instant>,
}

impl AfterCalm {
    pub(super) fn however_long_it_takes(now: Instant) -> Self {
        Self {
            due: now + CALM_BEFORE_HISTORY,
            at_latest: None,
        }
    }

    pub(super) fn soon_after(start: Instant) -> Self {
        Self {
            due: start + CALM_BEFORE_HISTORY,
            at_latest: Some(start + LONGEST_WAIT_FOR_CALM),
        }
    }

    pub(super) fn output_at(&mut self, now: Instant) {
        let calm = self.due.max(now + CALM_BEFORE_HISTORY);
        self.due = self.at_latest.map_or(calm, |latest| calm.min(latest));
    }

    pub(super) fn due_at(self) -> Instant {
        self.due
    }
}

#[derive(Default)]
pub(super) struct RepaintForHistory {
    wanted: Option<AfterCalm>,
    in_a_row: u32,
}

impl RepaintForHistory {
    pub(super) fn want(&mut self, now: Instant) {
        if self.wanted.is_none() {
            let backoff = overtaken_refetch_delay(self.in_a_row).unwrap_or_default();
            self.in_a_row = self.in_a_row.saturating_add(1);
            self.wanted = Some(AfterCalm::soon_after(now + backoff));
        }
    }

    pub(super) fn output_at(&mut self, now: Instant) {
        if let Some(calm) = &mut self.wanted {
            calm.output_at(now);
        }
    }

    pub(super) fn due_at(&self) -> Option<Instant> {
        self.wanted.map(AfterCalm::due_at)
    }

    pub(super) fn is_due(&self, now: Instant) -> bool {
        self.due_at().is_some_and(|due| now >= due)
    }

    pub(super) fn is_on_its_way(&mut self) {
        self.wanted = None;
    }

    pub(super) fn history_arrived(&mut self) {
        self.in_a_row = 0;
    }
}
