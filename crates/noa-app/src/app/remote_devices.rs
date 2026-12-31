#[cfg(test)]
mod tests;

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};

use noa_remote::device::{DeviceName, PublicKey};
use noa_remote::ssh::DeviceKey;
use noa_remote::trust::{ApprovedDevice, Fingerprint, Listing, PendingDevice, Role, TrustStore};

use super::remote_host::HostState;
use super::remote_ui::RemoteUiSession;
use super::*;
use crate::events::RemoteDevicesEvent;
use crate::ipc_bridge::EventSink;
use crate::macos_overlay::overlay_scroll_window;
#[cfg(target_os = "macos")]
use crate::macos_overlay::{PaletteCardLayout, PaneRectPt};
use crate::remote_cli::{age, age_seconds, unix_now_ms};

const STORE_POLL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Notice,
    ThisDevice,
    Trouble,
    NoneOf(&'static str),
    Request(Role, DeviceName),
    Approved(Role, DeviceName),
    Question,
    NotNow,
    Agree,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    About,
    State,
    OldKeyLabel,
    OldKey,
    KeyLabel,
    Key,
    Advice,
}

#[derive(Clone, Debug)]
struct Selection {
    entry: Entry,
    part: Part,
    piece: usize,
}

impl Selection {
    fn start_of(entry: Entry) -> Self {
        Self {
            entry,
            part: Part::About,
            piece: 0,
        }
    }

    fn key_of(entry: Entry) -> Self {
        Self {
            entry,
            part: Part::Key,
            piece: usize::MAX,
        }
    }

    fn holds(&self, row: &Row) -> bool {
        row.entry.as_ref() == Some(&self.entry) && row.part == self.part
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Question {
    Approve(PendingDevice),
    Revoke(Role, ApprovedDevice),
}

impl Question {
    fn device(&self) -> (Role, &DeviceName) {
        match self {
            Self::Approve(request) => (request.role, &request.name),
            Self::Revoke(role, device) => (*role, &device.name),
        }
    }

    fn entry(&self) -> Entry {
        let (role, name) = self.device();
        match self {
            Self::Approve(_) => Entry::Request(role, name.clone()),
            Self::Revoke(..) => Entry::Approved(role, name.clone()),
        }
    }

    fn fingerprint(&self) -> Fingerprint {
        match self {
            Self::Approve(request) => request.key.fingerprint(),
            Self::Revoke(_, device) => device.key.fingerprint(),
        }
    }

    fn answer(&self) -> String {
        let (role, name) = self.device();
        match self {
            Self::Approve(_) => format!("Approve the {role} {name}"),
            Self::Revoke(..) => format!("Revoke the {role} {name}"),
        }
    }

    fn holds_in(&self, listing: &Listing) -> bool {
        match self {
            Self::Approve(request) => listing.pending.contains(request),
            Self::Revoke(role, device) => approved(listing, *role).contains(device),
        }
    }

    fn describe(&self, rows: &mut Rows, now_ms: u64) {
        let (role, name) = self.device();
        let entry = Entry::Question;
        let fingerprint = self.fingerprint();
        let shown = Some(&fingerprint);
        match self {
            Self::Approve(request) => {
                let age = age(age_seconds(request, now_ms));
                let effect = match role {
                    Role::Viewer => "A viewer operates this Noa.",
                    Role::Host => "This Noa operates a host.",
                };
                let asked = format!("The {role} {name} asked {age}. {effect}");
                rows.part(&entry, Part::About, shown, &asked);
                rows.keys_of(&entry, request);
                let compare = format!("Approve only when {name} shows the same fingerprint.");
                rows.part(&entry, Part::Advice, shown, &compare);
            }
            Self::Revoke(..) => {
                let label = format!("The {role} {name} is approved with this key:");
                rows.part(&entry, Part::KeyLabel, shown, &label);
                rows.part(&entry, Part::Key, shown, &fingerprint.to_string());
            }
        }
    }
}

fn approved(listing: &Listing, role: Role) -> &[ApprovedDevice] {
    match role {
        Role::Viewer => &listing.viewers,
        Role::Host => &listing.hosts,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Standing {
    approved: Option<PublicKey>,
    pending: Option<PublicKey>,
}

impl Standing {
    fn after(question: &Question, listing: &Listing) -> Self {
        let (role, name) = question.device();
        match question {
            Question::Approve(request) => Self {
                approved: Some(request.key.clone()),
                pending: None,
            },
            Question::Revoke(..) => Self {
                approved: None,
                ..Self::of(role, name, listing)
            },
        }
    }

    fn of(role: Role, name: &DeviceName, listing: &Listing) -> Self {
        Self {
            approved: approved(listing, role)
                .iter()
                .find(|device| device.name == *name)
                .map(|device| device.key.clone()),
            pending: listing
                .pending
                .iter()
                .find(|request| request.role == role && request.name == *name)
                .map(|request| request.key.clone()),
        }
    }
}

struct Notice {
    text: String,
    holds_while: Option<(Role, DeviceName, Option<Standing>)>,
    is_pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ThisDevice {
    name: Option<DeviceName>,
    state: String,
}

impl ThisDevice {
    fn new(config: &AppConfig, state: &HostState) -> Self {
        Self {
            name: config
                .remote_name
                .as_ref()
                .and_then(|name| name.as_str().parse().ok()),
            state: state_text(config, state),
        }
    }
}

fn state_text(config: &AppConfig, state: &HostState) -> String {
    let missing: Vec<&str> = [
        (config.remote_host, "remote-host = true"),
        (config.remote_hub.is_some(), "a valid remote-hub"),
        (config.remote_name.is_some(), "a valid remote-name"),
    ]
    .into_iter()
    .filter_map(|(is_set, setting)| (!is_set).then_some(setting))
    .collect();
    if !missing.is_empty() {
        return format!("Off: the config needs {}", missing.join(", "));
    }
    match state {
        HostState::Off => "Off".to_owned(),
        HostState::Connecting => "Connecting to the hub".to_owned(),
        HostState::Online => "Online".to_owned(),
        HostState::Waiting { reason } => format!("Waiting: {reason}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    entry: Option<Entry>,
    part: Part,
    fingerprint: Option<Fingerprint>,
    text: String,
}

struct Rows {
    columns: usize,
    rows: Vec<Row>,
}

impl Rows {
    fn header(&mut self, title: &str) {
        self.rows.push(Row {
            entry: None,
            part: Part::About,
            fingerprint: None,
            text: title.to_owned(),
        });
    }

    fn part(&mut self, entry: &Entry, part: Part, fingerprint: Option<&Fingerprint>, text: &str) {
        let pieces = wrapped(text, self.columns).into_iter();
        self.rows.extend(pieces.map(|text| Row {
            entry: Some(entry.clone()),
            part,
            fingerprint: fingerprint.cloned(),
            text,
        }));
    }

    fn keys_of(&mut self, entry: &Entry, request: &PendingDevice) {
        if let Some(old) = &request.previously_approved {
            let warning = "Warning: its key changed. Approved before:";
            self.part(entry, Part::OldKeyLabel, Some(old), warning);
            self.part(entry, Part::OldKey, Some(old), &old.to_string());
        }
        let asks_with = request.key.fingerprint();
        let shown = Some(&asks_with);
        if request.previously_approved.is_some() {
            let label = "It asks now with another key:";
            self.part(entry, Part::KeyLabel, shown, label);
        }
        self.part(entry, Part::Key, shown, &asks_with.to_string());
    }
}

fn wrapped(text: &str, columns: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    for word in text.split_whitespace() {
        let word: Vec<char> = word.chars().filter(|c| !c.is_control()).collect();
        for (number, piece) in word.chunks(columns.max(1)).enumerate() {
            let goes_on = number == 0 && used > 0 && used + 1 + piece.len() <= columns;
            if goes_on {
                lines.last_mut().expect("there is a line").push(' ');
                used += 1;
            } else if used > 0 {
                lines.push(String::new());
                used = 0;
            }
            lines.last_mut().expect("there is a line").extend(piece);
            used += piece.len();
        }
    }
    lines
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pressed {
    Close,
    Stay,
}

pub(super) struct RemoteDevices {
    store: Option<TrustStore>,
    this: ThisDevice,
    key: Option<Result<Fingerprint, String>>,
    trust: Result<Listing, String>,
    question: Option<Question>,
    notice: Option<Notice>,
    selection: Selection,
    _watch: Option<mpsc::Sender<Infallible>>,
}

impl RemoteDevices {
    fn open(this: ThisDevice, directory: Option<PathBuf>, events: EventSink) -> Self {
        let mut devices = Self {
            store: directory.clone().map(TrustStore::new),
            this,
            key: None,
            trust: Err("no data directory".to_owned()),
            question: None,
            notice: None,
            selection: Selection::start_of(Entry::ThisDevice),
            _watch: directory.map(|directory| watch(directory, events)),
        };
        devices.reload();
        devices
    }

    fn reload(&mut self) {
        if let Some(store) = &self.store {
            self.trust = store.list().map_err(|error| error.to_string());
        }
        self.withdraw_a_stale_notice();
        let still_holds = |question: &Question| {
            self.trust
                .as_ref()
                .is_ok_and(|listing| question.holds_in(listing))
        };
        if let Some(question) = self.question.take_if(|question| !still_holds(question)) {
            let (role, name) = question.device();
            let nothing = match question {
                Question::Approve(_) => "approved",
                Question::Revoke(..) => "revoked",
            };
            let text = format!(
                "Nothing is {nothing}: the {role} {name} changed meanwhile. Compare again."
            );
            self.go_back_unanswered(&question, text);
        }
        self.keep_the_selection_on_an_entry();
    }

    fn go_back_unanswered(&mut self, question: &Question, why: String) {
        self.back_to(question);
        if let Some(Question::Revoke(_, now)) = self.selected_device()
            && now.key.fingerprint() != question.fingerprint()
        {
            self.ask_about_the_selection();
        }
        self.notice = Some(self.notice_about(question, why));
    }

    fn standing(&self, role: Role, name: &DeviceName) -> Option<Standing> {
        let listing = self.trust.as_ref().ok()?;
        Some(Standing::of(role, name, listing))
    }

    fn notice_about(&self, question: &Question, text: String) -> Notice {
        let (role, name) = question.device();
        Notice {
            text,
            holds_while: Some((role, name.clone(), self.standing(role, name))),
            is_pinned: true,
        }
    }

    fn withdraw_a_stale_notice(&mut self) {
        let is_stale = self.notice.as_ref().is_some_and(|notice| {
            notice
                .holds_while
                .as_ref()
                .is_some_and(|(role, name, standing)| self.standing(*role, name) != *standing)
        });
        if is_stale {
            self.notice = None;
        }
    }

    fn keep_the_selection_on_an_entry(&mut self) {
        let rows = self.rows(usize::MAX, 0);
        let selected = &self.selection.entry;
        if !rows.iter().any(|row| row.entry.as_ref() == Some(selected)) {
            let entry = match self.question {
                Some(_) => Entry::NotNow,
                None => Entry::ThisDevice,
            };
            self.selection = Selection::start_of(entry);
        }
    }

    fn rows(&self, columns: usize, now_ms: u64) -> Vec<Row> {
        let mut rows = Rows {
            columns,
            rows: Vec::new(),
        };
        if let Some(notice) = &self.notice {
            rows.part(&Entry::Notice, Part::About, None, &notice.text);
        }
        match &self.question {
            Some(question) => {
                let fingerprint = question.fingerprint();
                question.describe(&mut rows, now_ms);
                let shown = Some(&fingerprint);
                rows.part(&Entry::NotNow, Part::About, shown, "Not now");
                rows.part(&Entry::Agree, Part::About, shown, &question.answer());
            }
            None => self.list(&mut rows, now_ms),
        }
        rows.rows
    }

    fn list(&self, rows: &mut Rows, now_ms: u64) {
        rows.header("This device");
        let name = match &self.this.name {
            Some(name) => name.to_string(),
            None => "No name is set (remote-name)".to_owned(),
        };
        let fingerprint = self.key.as_ref().and_then(|key| key.as_ref().ok());
        let key = match &self.key {
            Some(Ok(fingerprint)) => fingerprint.to_string(),
            Some(Err(error)) => format!("No fingerprint: {error}"),
            None => "Reading the fingerprint\u{2026}".to_owned(),
        };
        let this = &Entry::ThisDevice;
        rows.part(this, Part::About, fingerprint, &name);
        rows.part(this, Part::State, fingerprint, &self.this.state);
        rows.part(this, Part::Key, fingerprint, &key);
        let listing = match &self.trust {
            Ok(listing) => listing,
            Err(error) => {
                rows.header("Approvals");
                let nothing = "Nothing is approved: the approvals cannot be read.";
                rows.part(&Entry::Trouble, Part::About, None, nothing);
                return rows.part(&Entry::Trouble, Part::State, None, error);
            }
        };
        rows.header("Waiting for approval");
        if listing.pending.is_empty() {
            rows.part(&Entry::NoneOf("pending"), Part::About, None, "None");
        }
        for request in &listing.pending {
            let PendingDevice { role, name, .. } = request;
            let age = age(age_seconds(request, now_ms));
            let entry = Entry::Request(*role, name.clone());
            let asked = format!("{name} \u{b7} {role} \u{b7} asked {age}");
            let fingerprint = request.key.fingerprint();
            rows.part(&entry, Part::About, Some(&fingerprint), &asked);
            rows.keys_of(&entry, request);
        }
        for (title, role) in [
            ("Approved viewers", Role::Viewer),
            ("Approved hosts", Role::Host),
        ] {
            rows.header(title);
            let devices = approved(listing, role);
            if devices.is_empty() {
                rows.part(&Entry::NoneOf(title), Part::About, None, "None");
            }
            for ApprovedDevice { name, key } in devices {
                let entry = Entry::Approved(role, name.clone());
                let fingerprint = key.fingerprint();
                let shown = Some(&fingerprint);
                rows.part(&entry, Part::About, shown, &name.to_string());
                rows.part(&entry, Part::Key, shown, &fingerprint.to_string());
            }
        }
    }

    fn selected(&self, rows: &[Row]) -> usize {
        let first = rows.iter().position(|row| self.selection.holds(row));
        let last = rows.iter().rposition(|row| self.selection.holds(row));
        if let Some((first, last)) = first.zip(last) {
            return first.saturating_add(self.selection.piece).min(last);
        }
        let entry = Some(&self.selection.entry);
        rows.iter()
            .rposition(|row| row.entry.as_ref() == entry)
            .unwrap_or(0)
    }

    fn select(&mut self, rows: &[Row], at: usize) {
        if let Some(entry) = &rows[at].entry {
            self.selection = Selection {
                entry: entry.clone(),
                part: rows[at].part,
                piece: 0,
            };
            self.selection.piece = at - self.selected(rows);
        }
    }

    fn unpin_the_notice(&mut self) {
        if let Some(notice) = &mut self.notice {
            notice.is_pinned = false;
        }
    }

    fn press(&mut self, key: &Key, is_repeat: bool, columns: usize, now_ms: u64) -> Pressed {
        match key {
            Key::Named(NamedKey::Escape) => match self.question.take() {
                Some(question) => self.back_to(&question),
                None => return Pressed::Close,
            },
            Key::Named(NamedKey::ArrowUp) => {
                self.unpin_the_notice();
                let rows = self.rows(columns, now_ms);
                let before = &rows[..self.selected(&rows)];
                if let Some(at) = before.iter().rposition(|row| row.entry.is_some()) {
                    self.select(&rows, at);
                }
            }
            Key::Named(NamedKey::ArrowDown) => {
                self.unpin_the_notice();
                let rows = self.rows(columns, now_ms);
                let next = self.selected(&rows) + 1;
                let after = &rows[next.min(rows.len())..];
                if let Some(offset) = after.iter().position(|row| row.entry.is_some()) {
                    self.select(&rows, next + offset);
                }
            }
            Key::Named(NamedKey::Enter) if !is_repeat => self.choose(),
            _ => {}
        }
        Pressed::Stay
    }

    fn back_to(&mut self, question: &Question) {
        self.selection = Selection::key_of(question.entry());
        self.keep_the_selection_on_an_entry();
    }

    fn choose(&mut self) {
        match self.selection.entry {
            Entry::NotNow => {
                if let Some(question) = self.question.take() {
                    self.back_to(&question);
                }
            }
            Entry::Agree => {
                if let Some(question) = self.question.take() {
                    self.carry_out(&question);
                }
            }
            _ => self.ask_about_the_selection(),
        }
    }

    fn ask_about_the_selection(&mut self) {
        if let Some(question) = self.selected_device() {
            self.question = Some(question);
            self.notice = None;
            self.selection = Selection::start_of(Entry::NotNow);
        }
    }

    fn selected_device(&self) -> Option<Question> {
        let listing = self.trust.as_ref().ok()?;
        match &self.selection.entry {
            Entry::Request(role, name) => listing
                .pending
                .iter()
                .find(|request| request.role == *role && request.name == *name)
                .map(|request| Question::Approve(request.clone())),
            Entry::Approved(role, name) => approved(listing, *role)
                .iter()
                .find(|device| device.name == *name)
                .map(|device| Question::Revoke(*role, device.clone())),
            _ => None,
        }
    }

    fn carry_out(&mut self, question: &Question) {
        let Some(store) = &self.store else {
            return;
        };
        let (role, name) = question.device();
        let (result, done) = match question {
            Question::Approve(_) => (
                store.approve(role, name, &question.fingerprint()),
                "approved",
            ),
            Question::Revoke(..) => (store.revoke(role, name, &question.fingerprint()), "revoked"),
        };
        match result {
            Ok(()) => {
                let after = self
                    .trust
                    .as_ref()
                    .ok()
                    .map(|listing| Standing::after(question, listing));
                self.notice = Some(Notice {
                    text: format!("The {role} {name} is {done}."),
                    holds_while: Some((role, name.clone(), after)),
                    is_pinned: true,
                });
                self.selection = Selection::key_of(Entry::Approved(role, name.clone()));
                self.reload();
            }
            Err(error) => {
                self.reload();
                self.go_back_unanswered(question, format!("Nothing is {done}: {error}"));
            }
        }
    }

    fn fingerprint_to_copy(&self, columns: usize, now_ms: u64) -> Option<Fingerprint> {
        let mut rows = self.rows(columns, now_ms);
        let selected = self.selected(&rows);
        rows.swap_remove(selected).fingerprint
    }

    fn keep_the_notice_in_sight(
        &self,
        columns: usize,
        lines: usize,
        shown: &mut CommandPaletteSnapshot,
    ) {
        let Some(notice) = self.notice.as_ref().filter(|notice| notice.is_pinned) else {
            return;
        };
        let notice = wrapped(&notice.text, columns).len();
        if shown.rows.len() <= lines || shown.selected < notice {
            return;
        }
        let list = shown.rows.len() - notice;
        let selected = shown.selected - notice;
        let pinned = notice.min(lines - lines.div_ceil(4).min(list));
        let (offset, below) = overlay_scroll_window(list, selected, lines - pinned);
        let first = notice + offset;
        shown.rows.truncate(first + below);
        shown.rows.drain(pinned..first);
        shown.selected = pinned + selected - offset;
    }

    fn snapshot(
        &self,
        columns: usize,
        now_ms: u64,
        copy_key: Option<&str>,
    ) -> CommandPaletteSnapshot {
        let rows = self.rows(columns, now_ms);
        let query = match (&self.question, copy_key) {
            (Some(question), _) => format!("{}?", question.answer()),
            (None, Some(key)) => format!("Remote Devices \u{b7} {key} copies a fingerprint"),
            (None, None) => "Remote Devices".to_owned(),
        };
        CommandPaletteSnapshot {
            query,
            selected: self.selected(&rows),
            rows: rows
                .into_iter()
                .map(|row| match row.entry {
                    None => PaletteRow::Header { label: row.text },
                    Some(entry) => PaletteRow::Entry {
                        title: row.text,
                        hint: None,
                        match_positions: Vec::new(),
                        enabled: matches!(
                            entry,
                            Entry::Request(..) | Entry::Approved(..) | Entry::NotNow | Entry::Agree
                        ),
                    },
                })
                .collect(),
            total_entries: 0,
            query_caret: None,
        }
    }
}

fn watch(directory: PathBuf, events: EventSink) -> mpsc::Sender<Infallible> {
    let (watched, closed) = mpsc::channel();
    std::thread::spawn(move || {
        let key = DeviceKey::load_or_create(&directory)
            .map(|key| key.public().fingerprint())
            .map_err(|error| error.to_string());
        events(UserEvent::RemoteDevices(RemoteDevicesEvent::KeyRead(key)));
        let store = TrustStore::new(directory);
        let mut seen = None;
        loop {
            let found = Some(store.revision().map_err(|error| error.to_string()));
            if found != seen {
                seen = found;
                events(UserEvent::RemoteDevices(RemoteDevicesEvent::StoreChanged));
            }
            if closed.recv_timeout(STORE_POLL) != Err(RecvTimeoutError::Timeout) {
                break;
            }
        }
    });
    watched
}

#[derive(Debug, PartialEq, Eq)]
enum Opening {
    Opens,
    KeyboardIsTaken,
    AttachRemoteRuns,
}

impl Opening {
    fn over(
        window_id: WindowId,
        overlay: ActiveOverlay,
        title_prompt: Option<&TabTitlePromptSession>,
        remote_ui: Option<&RemoteUiSession>,
    ) -> Self {
        if overlay != ActiveOverlay::None
            || title_prompt.is_some_and(|prompt| prompt.window_id == window_id)
        {
            Self::KeyboardIsTaken
        } else if remote_ui.is_some_and(RemoteUiSession::is_loading) {
            Self::AttachRemoteRuns
        } else {
            Self::Opens
        }
    }
}

impl App {
    pub(super) fn open_remote_devices(&mut self) {
        let Some(window_id) = self.focused else {
            return;
        };
        if self.confirm_dialog.is_some() {
            return;
        }
        match Opening::over(
            window_id,
            self.active_overlay(window_id),
            self.tab_title_prompt.as_ref(),
            self.remote_ui.as_ref(),
        ) {
            Opening::Opens => {}
            Opening::KeyboardIsTaken => return,
            Opening::AttachRemoteRuns => {
                return self.show_error_toast(
                    "Attach Remote is still running in another tab. Open Remote Devices when it ends."
                        .to_owned(),
                );
            }
        }
        let this = ThisDevice::new(&self.config, self.remote_host.state());
        let devices = RemoteDevices::open(this, noa_config::remote_dir(), Arc::clone(&self.events));
        self.remote_ui = Some(RemoteUiSession::devices(window_id, devices));
        self.request_window_redraw(window_id);
    }

    fn remote_devices(&mut self) -> Option<(WindowId, &mut RemoteDevices)> {
        let session = self.remote_ui.as_mut()?;
        Some((session.window_id, session.devices_mut()?))
    }

    pub(super) fn refresh_remote_devices(&mut self) {
        let this = ThisDevice::new(&self.config, self.remote_host.state());
        if let Some((window_id, devices)) = self.remote_devices() {
            devices.this = this;
            devices.reload();
            self.request_window_redraw(window_id);
        }
    }

    pub(super) fn on_remote_devices_event(&mut self, event: RemoteDevicesEvent) {
        if let RemoteDevicesEvent::KeyRead(key) = event
            && let Some((_, devices)) = self.remote_devices()
        {
            devices.key = Some(key);
        }
        self.refresh_remote_devices();
    }

    pub(super) fn handle_remote_devices_key(
        &mut self,
        window_id: WindowId,
        event: &KeyEvent,
    ) -> bool {
        let columns = self.remote_devices_columns(window_id);
        let copies =
            self.keybinds.resolve(&event.logical_key, self.modifiers) == Some(AppCommand::Copy);
        let Some((_, devices)) = self.remote_devices() else {
            return false;
        };
        if copies {
            self.copy_remote_device_fingerprint();
        } else if devices.press(&event.logical_key, event.repeat, columns, unix_now_ms())
            == Pressed::Close
        {
            self.remote_ui = None;
        }
        self.request_window_redraw(window_id);
        true
    }

    pub(super) fn copy_remote_device_fingerprint(&mut self) -> bool {
        let Some(focused) = self.focused else {
            return false;
        };
        let columns = self.remote_devices_columns(focused);
        let Some((window_id, devices)) = self
            .remote_devices()
            .filter(|(window_id, _)| *window_id == focused)
        else {
            return false;
        };
        let Some(fingerprint) = devices.fingerprint_to_copy(columns, unix_now_ms()) else {
            return true;
        };
        let text = match self.clipboard.set_text(&fingerprint.to_string()) {
            Ok(()) => "The fingerprint is on the clipboard.".to_owned(),
            Err(error) => format!("The fingerprint is not copied: {error}"),
        };
        if let Some((_, devices)) = self.remote_devices() {
            devices.notice = Some(Notice {
                text,
                holds_while: None,
                is_pinned: true,
            });
        }
        self.request_window_redraw(window_id);
        true
    }

    #[cfg(target_os = "macos")]
    fn remote_devices_columns(&self, window_id: WindowId) -> usize {
        let pane_width = self.windows.get(&window_id).and_then(|state| {
            let pane = state.focused_surface()?.rect;
            Some(f64::from(pane.w) / state.window.scale_factor())
        });
        crate::macos_overlay::palette_columns(pane_width.unwrap_or_default())
    }

    #[cfg(not(target_os = "macos"))]
    fn remote_devices_columns(&self, window_id: WindowId) -> usize {
        self.windows
            .get(&window_id)
            .and_then(|state| state.focused_surface())
            .map_or(1, |pane| {
                pane.grid_size.cols.saturating_sub(2).clamp(1, 56).into()
            })
    }

    #[cfg(target_os = "macos")]
    fn remote_devices_lines(&self, window_id: WindowId, shown: &CommandPaletteSnapshot) -> usize {
        self.windows
            .get(&window_id)
            .and_then(|state| {
                let pane = state.focused_surface()?.rect;
                let scale = state.window.scale_factor();
                Some(PaneRectPt::from_px(pane.x, pane.y, pane.w, pane.h, scale))
            })
            .map_or(shown.rows.len(), |pane| {
                PaletteCardLayout::new(pane, shown).shown
            })
    }

    #[cfg(not(target_os = "macos"))]
    fn remote_devices_lines(&self, window_id: WindowId, shown: &CommandPaletteSnapshot) -> usize {
        self.windows
            .get(&window_id)
            .and_then(|state| {
                let grid = state.focused_surface()?.grid_size;
                noa_render::command_palette_layout(shown, grid.cols, grid.rows)
            })
            .map_or(shown.rows.len(), |layout| layout.shown)
    }

    pub(super) fn remote_devices_snapshot(
        &self,
        window_id: WindowId,
        devices: &RemoteDevices,
    ) -> CommandPaletteSnapshot {
        let copy_key = command_palette::command_palette_keybind(&self.keybinds, AppCommand::Copy)
            .map(|chord| command_palette::keybind_symbols(&chord));
        let columns = self.remote_devices_columns(window_id);
        let mut shown = devices.snapshot(columns, unix_now_ms(), copy_key.as_deref());
        let lines = self.remote_devices_lines(window_id, &shown);
        devices.keep_the_notice_in_sight(columns, lines, &mut shown);
        shown
    }
}
