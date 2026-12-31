use noa_remote::device::DeviceName;
use noa_remote::trust::Fingerprint;
use noa_remote::viewer::Trust;
use noa_render::{CommandPaletteSnapshot, PaletteRow};

use super::{DeviceList, ListedDevice};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) enum DeviceChoice {
    Open(DeviceName),
    Approve(Approval),
    Address,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Subject<'a> {
    Device(&'a DeviceName),
    Address,
}

struct Row {
    title: String,
    hint: Option<String>,
    device: Option<DeviceName>,
    choice: Option<DeviceChoice>,
}

impl Row {
    fn text(title: String) -> Self {
        Self {
            title,
            hint: None,
            device: None,
            choice: None,
        }
    }

    fn device(listed: &ListedDevice) -> Self {
        let device = &listed.device;
        let name = &device.name;
        let approve = |key_changed| {
            Some(DeviceChoice::Approve(Approval {
                name: name.clone(),
                fingerprint: device.fingerprint.clone(),
                key_changed,
                approves: false,
            }))
        };
        let (missing, choice) = match device.trust {
            Trust::Unknown => (Some("approve this host"), approve(false)),
            Trust::KeyChanged => (Some("new key, approve this host again"), approve(true)),
            Trust::Trusted if !device.online => (None, None),
            Trust::Trusted => (
                listed
                    .waits_there
                    .then_some("waiting for approval on that machine"),
                Some(DeviceChoice::Open(name.clone())),
            ),
        };
        Self {
            title: match missing {
                Some(missing) => format!("{name} — {missing}"),
                None => name.to_string(),
            },
            hint: Some(if device.online { "online" } else { "offline" }.to_owned()),
            device: Some(name.clone()),
            choice,
        }
    }

    fn subject(&self) -> Option<Subject<'_>> {
        match (&self.device, &self.choice) {
            (Some(name), _) => Some(Subject::Device(name)),
            (None, Some(_)) => Some(Subject::Address),
            (None, None) => None,
        }
    }

    fn entry(&self) -> PaletteRow {
        entry(&self.title, self.hint.clone(), self.choice.is_some())
    }
}

fn entry(title: &str, hint: Option<String>, enabled: bool) -> PaletteRow {
    PaletteRow::Entry {
        title: title.to_owned(),
        hint,
        match_positions: Vec::new(),
        enabled,
    }
}

pub(in crate::app) struct DeviceMenu {
    address: Option<String>,
    rows: Vec<Row>,
    selected: usize,
    was_moved: bool,
}

impl DeviceMenu {
    pub(in crate::app) fn new(list: &DeviceList, address: Option<String>) -> Self {
        let mut menu = Self {
            address,
            rows: Vec::new(),
            selected: 0,
            was_moved: false,
        };
        menu.refresh(list);
        menu
    }

    pub(in crate::app) fn refresh(&mut self, list: &DeviceList) {
        let mut rows: Vec<Row> = match &list.0 {
            Ok(devices) if devices.is_empty() => vec![Row::text(
                "No device is listed yet. If this stays, check remote-hub.".to_owned(),
            )],
            Ok(devices) => devices.iter().map(Row::device).collect(),
            Err(error) => vec![Row::text(error.clone())],
        };
        rows.extend(self.address.as_ref().map(|address| Row {
            title: format!("Connect to {address}"),
            hint: Some("client-remote".to_owned()),
            device: None,
            choice: Some(DeviceChoice::Address),
        }));
        let subject = self.rows.get(self.selected).and_then(Row::subject);
        let kept = rows
            .iter()
            .position(|row| self.was_moved && subject.is_some() && row.subject() == subject);
        let first = || rows.iter().position(|row| row.choice.is_some());
        self.selected = kept.or_else(first).unwrap_or(0);
        self.rows = rows;
    }

    pub(in crate::app) fn move_up(&mut self) {
        let above = &self.rows[..self.selected];
        if let Some(index) = above.iter().rposition(|row| row.choice.is_some()) {
            self.select(index);
        }
    }

    pub(in crate::app) fn move_down(&mut self) {
        let below = self.selected + 1;
        let mut rows = self.rows.iter().skip(below);
        if let Some(offset) = rows.position(|row| row.choice.is_some()) {
            self.select(below + offset);
        }
    }

    fn select(&mut self, index: usize) {
        self.selected = index;
        self.was_moved = true;
    }

    pub(in crate::app) fn choice(&self) -> Option<DeviceChoice> {
        self.rows.get(self.selected)?.choice.clone()
    }

    pub(in crate::app) fn snapshot(&self) -> CommandPaletteSnapshot {
        CommandPaletteSnapshot {
            query: "Select a device".to_owned(),
            rows: self.rows.iter().map(Row::entry).collect(),
            selected: self.selected,
            total_entries: self.rows.len(),
            query_caret: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) struct Approval {
    pub(in crate::app) name: DeviceName,
    pub(in crate::app) fingerprint: Fingerprint,
    key_changed: bool,
    approves: bool,
}

impl Approval {
    pub(in crate::app) fn choose(&mut self, approves: bool) {
        self.approves = approves;
    }

    pub(in crate::app) fn approves(&self) -> bool {
        self.approves
    }

    pub(in crate::app) fn snapshot(&self) -> CommandPaletteSnapshot {
        let name = &self.name;
        let mut rows = vec![
            entry(&self.fingerprint.to_string(), None, false),
            entry(
                "Compare it with what Noa +remote devices shows there.",
                None,
                false,
            ),
        ];
        if self.key_changed {
            rows.push(entry(
                &format!("{name} had another key when it was approved."),
                None,
                false,
            ));
        }
        let first_answer = rows.len();
        rows.push(entry("Do not approve", None, true));
        rows.push(entry(&format!("Approve {name}"), None, true));
        CommandPaletteSnapshot {
            query: format!("Operate {name} from this Noa?"),
            selected: first_answer + usize::from(self.approves),
            total_entries: rows.len(),
            rows,
            query_caret: None,
        }
    }
}
