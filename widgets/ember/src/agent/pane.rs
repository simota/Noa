//! The connection, the read board and the panes on it (D6, D11), shared by
//! the service's lanes behind one mutex.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::Duration;

use super::ipc::{Changes, Connect, ConnectError, Noa, NoaError, PaneSpec, PaneView};
use super::plan::Plan;
use crate::model::{NoaStatus, Readiness, RunKind, Scope};

pub type Millis = u64;

/// Waits between connection attempts: 0.5 s doubling up to 8 s
/// (Discussion's backoff).
const BACKOFF_MIN: Millis = 500;
const BACKOFF_MAX: Millis = 8_000;
/// How long one drain waits for a state change. `next_notification` with a
/// zero timeout does not read the socket at all.
const EVENT_WAIT: Duration = Duration::from_millis(20);
/// Every Ember float's label starts with this.
pub const LABEL_PREFIX: &str = "ember:";

/// A scope's long-lived conversation pane (T0).
#[derive(Clone, Debug)]
pub struct T0Pane {
    pub pane: u64,
    /// Its `NOA_SURFACE_ID`, once seen: a pane with the same number but
    /// another surface is not this one.
    pub surface: Option<String>,
    /// The context generation its session was started at.
    pub generation: u64,
    pub plan: Plan,
}

/// Which board tab is Ember's, kept in the store (`board.json`) so a new
/// service finds it again, even empty, and never takes another tab for it
/// (review #12). It is only valid under the same Noa instance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BoardRecord {
    instance: String,
    pane: u64,
    surface: Option<String>,
}

pub struct Shared<C: Connect> {
    connect: C,
    conn: Option<C::Conn>,
    retry_at: Millis,
    backoff: Millis,
    /// Since when the link has been down; `None` while it is up.
    pub down_since: Option<Millis>,
    /// Why the link is down, for an error message.
    pub link_detail: String,
    board: Option<u64>,
    panes: HashMap<u64, PaneView>,
    /// T0 panes by scope key.
    pub t0: HashMap<String, T0Pane>,
    /// The Noa instance the remembered panes belong to.
    instance: Option<String>,
    /// Advances whenever the instance changes (or cannot be confirmed):
    /// a turn holding a pane from an older epoch has lost it.
    pub epoch: u64,
    board_file: PathBuf,
}

impl<C: Connect> Shared<C> {
    pub fn new(connect: C, board_file: PathBuf) -> Self {
        Self {
            connect,
            conn: None,
            retry_at: 0,
            backoff: BACKOFF_MIN,
            down_since: None,
            link_detail: "未接続".into(),
            board: None,
            panes: HashMap::new(),
            t0: HashMap::new(),
            instance: None,
            epoch: 0,
            board_file,
        }
    }

    pub fn up(&self) -> bool {
        self.conn.is_some()
    }

    /// Brings the link up when it is down and a retry is due, then takes in
    /// the state changes Noa sent. Returns whether the link is up.
    pub fn sync(&mut self, now: Millis, readiness: &Mutex<Readiness>) -> bool {
        if self.conn.is_none() {
            if now < self.retry_at {
                return false;
            }
            match self.connect.connect() {
                Ok(conn) => {
                    // Pane ids restart at 1 in a new Noa process: what was
                    // remembered under another (or an unknown) instance is
                    // not ours any more (review #5).
                    let id = conn.instance();
                    if self.instance.is_some()
                        && (id.is_empty() || self.instance.as_deref() != Some(id.as_str()))
                    {
                        self.epoch += 1;
                        self.board = None;
                        self.t0.clear();
                        self.panes.clear();
                    }
                    self.instance = Some(id);
                    self.conn = Some(conn);
                    self.backoff = BACKOFF_MIN;
                    self.down_since = None;
                    set_noa(readiness, NoaStatus::Ready, None);
                    if let Err(err) = self.relist() {
                        self.lost(now, err.to_string());
                        return false;
                    }
                }
                Err(ConnectError { status, detail }) => {
                    set_noa(readiness, status, Some(detail.clone()));
                    self.link_detail = detail;
                    self.down_since.get_or_insert(now);
                    self.retry_at = now + self.backoff;
                    self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                    return false;
                }
            }
        }
        loop {
            let Some(conn) = self.conn.as_mut() else {
                return false;
            };
            match conn.changes(EVENT_WAIT) {
                Ok(None) => return true,
                Ok(Some(changes)) => {
                    if let Err(err) = self.apply(changes) {
                        self.lost(now, err.to_string());
                        return false;
                    }
                }
                Err(err) => {
                    self.lost(now, err.to_string());
                    return false;
                }
            }
        }
    }

    fn apply(&mut self, changes: Changes) -> Result<(), NoaError> {
        if changes.dropped {
            return self.relist();
        }
        for pane in changes.panes {
            self.panes.insert(pane.pane_id, pane);
        }
        for id in changes.removed {
            self.forget(id);
        }
        Ok(())
    }

    /// Lists every pane again: after (re)connecting, or after lost
    /// notifications. The board recorded in the store is taken back when it
    /// is still the same pane of the same Noa (D11).
    fn relist(&mut self) -> Result<(), NoaError> {
        let conn = self.conn.as_mut().ok_or(NoaError::Link("未接続".into()))?;
        let listed = conn.panes()?;
        self.panes = listed.into_iter().map(|p| (p.pane_id, p)).collect();
        if self.board.is_some_and(|b| !self.panes.contains_key(&b)) {
            self.board = None;
        }
        if self.board.is_none() {
            self.board = self.recorded_board();
        }
        let panes = &self.panes;
        self.t0.retain(|_, t0| {
            panes
                .get(&t0.pane)
                .is_some_and(|view| same_surface(t0.surface.as_deref(), view))
        });
        Ok(())
    }

    fn recorded_board(&self) -> Option<u64> {
        let instance = self.instance.as_deref().filter(|i| !i.is_empty())?;
        let bytes = crate::store::read(&self.board_file, 4096).ok()??;
        let record: BoardRecord = serde_json::from_slice(&bytes).ok()?;
        let view = self.panes.get(&record.pane)?;
        (record.instance == instance
            && view.parent_pane_id.is_none()
            && view.label.as_deref() == Some(format!("board:{}", record.pane).as_str())
            && same_surface(record.surface.as_deref(), view))
        .then_some(record.pane)
    }

    fn record_board(&mut self, board: u64) {
        let Some(instance) = self.instance.clone().filter(|i| !i.is_empty()) else {
            return;
        };
        // Its surface, so a later Noa that reuses the number is not taken
        // for it.
        let surface = self
            .conn
            .as_mut()
            .and_then(|c| c.panes().ok())
            .and_then(|panes| panes.into_iter().find(|p| p.pane_id == board))
            .and_then(|p| p.surface_id);
        let record = BoardRecord {
            instance,
            pane: board,
            surface,
        };
        if let Ok(bytes) = serde_json::to_vec(&record) {
            let _ = crate::store::atomic_write(&self.board_file, &bytes);
        }
    }

    fn forget(&mut self, id: u64) {
        self.panes.remove(&id);
        if self.board == Some(id) {
            self.board = None;
        }
        self.t0.retain(|_, t0| t0.pane != id);
    }

    fn lost(&mut self, now: Millis, why: String) {
        self.conn = None;
        self.down_since.get_or_insert(now);
        self.link_detail = why;
        self.retry_at = now + self.backoff;
        self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
    }

    /// Runs one request on the connection; a lost link is recorded.
    pub fn call<T>(
        &mut self,
        now: Millis,
        f: impl FnOnce(&mut C::Conn) -> Result<T, NoaError>,
    ) -> Result<T, NoaError> {
        let conn = self
            .conn
            .as_mut()
            .ok_or_else(|| NoaError::Link(self.link_detail.clone()))?;
        let result = f(conn);
        if let Err(NoaError::Link(why)) = &result {
            self.lost(now, why.clone());
        }
        result
    }

    /// Whether `pane` is still listed. Only meaningful while the link is up.
    pub fn alive(&self, pane: u64) -> bool {
        self.panes.contains_key(&pane)
    }

    pub fn view(&self, pane: u64) -> Option<PaneView> {
        self.panes.get(&pane).cloned()
    }

    /// Records that `pane` turned out to be gone.
    pub fn gone(&mut self, pane: u64) {
        self.forget(pane);
    }

    /// Starts a float on the read board, opening the board first when there
    /// is none (or it closed).
    pub fn spawn(
        &mut self,
        now: Millis,
        board_cwd: &Path,
        spec: &PaneSpec,
    ) -> Result<u64, NoaError> {
        let mut opened_here = false;
        loop {
            let board = match self.board {
                Some(board) => board,
                None => {
                    let board = self.call(now, |c| c.open_board(board_cwd))?;
                    self.board = Some(board);
                    self.record_board(board);
                    opened_here = true;
                    board
                }
            };
            match self.call(now, |c| c.spawn_float(board, spec)) {
                Ok(id) => {
                    // Listed at once: the state change that adds it may come
                    // later, and the pane must not look gone meanwhile.
                    self.panes
                        .insert(id, PaneView::placeholder(id, board, &spec.label));
                    return Ok(id);
                }
                // The board closed: forget it and open a new one, once.
                Err(NoaError::PaneGone) => {
                    self.board = None;
                    if opened_here {
                        return Err(NoaError::PaneGone);
                    }
                }
                Err(other) => return Err(other),
            }
        }
    }

    /// Closes `pane`; one that is already gone counts as closed.
    pub fn close(&mut self, now: Millis, pane: u64) -> Result<(), NoaError> {
        match self.call(now, |c| c.close_pane(pane)) {
            Ok(()) | Err(NoaError::PaneGone) => {
                self.forget(pane);
                Ok(())
            }
            Err(other) => Err(other),
        }
    }

    /// Closes every T0 pane (the service stops).
    pub fn close_t0(&mut self, now: Millis) {
        let panes: Vec<u64> = self.t0.values().map(|t| t.pane).collect();
        for pane in panes {
            let _ = self.close(now, pane);
        }
        self.t0.clear();
    }
}

/// Whether `view` is still the pane whose surface was `remembered` (an
/// unknown surface on either side cannot tell them apart).
pub fn same_surface(remembered: Option<&str>, view: &PaneView) -> bool {
    match (remembered, view.surface_id.as_deref()) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

fn set_noa(readiness: &Mutex<Readiness>, status: NoaStatus, detail: Option<String>) {
    let mut r = readiness.lock().unwrap_or_else(|e| e.into_inner());
    r.noa = status;
    r.detail = detail;
}

/// The key a scope's T0 pane is kept under.
pub fn scope_key(scope: &Scope) -> String {
    serde_json::to_string(scope).unwrap_or_default()
}

/// `ember:<scope-short>:<kind>` (D6), bounded and plain.
pub fn label(scope: &Scope, kind: RunKind) -> String {
    let short: String = match scope {
        Scope::Global => "personal".into(),
        Scope::Project { root } => Path::new(root)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project")
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .take(40)
            .collect(),
    };
    let kind = match kind {
        RunKind::Conversation => "conversation",
        RunKind::Research => "research",
        RunKind::Document => "document",
        RunKind::Change => "change",
    };
    format!("{LABEL_PREFIX}{short}:{kind}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_name_the_scope_and_kind_plainly() {
        assert_eq!(
            label(&Scope::Global, RunKind::Conversation),
            "ember:personal:conversation"
        );
        assert_eq!(
            label(
                &Scope::Project {
                    root: "/w/My Repo (2)".into()
                },
                RunKind::Document
            ),
            "ember:My_Repo__2_:document"
        );
        let long = label(
            &Scope::Project {
                root: format!("/w/{}", "日".repeat(200)),
            },
            RunKind::Research,
        );
        assert!(long.len() <= noa_ipc::protocol::MAX_SPAWN_LABEL_BYTES);
    }
}
