use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::{
    ConnectError, Connected, Device, Forwarded, Link, MAX_CONNECTED, Notice, Reason, Settings,
    Trust,
};
use crate::device::{DeviceName, PublicKey, UserName};
use crate::ssh::{DeviceLink, HubLink};
use crate::trust::{Access, ApprovedDevice, FileIdentity, Role, TrustError, TrustStore};

pub(super) struct Board {
    pub(super) settings: Settings,
    pub(super) stopping: Arc<AtomicBool>,
    store: TrustStore,
    state: Mutex<State>,
    changed: Arc<Condvar>,
}

struct State {
    ending: bool,
    wakes: u64,
    last_number: u64,
    hub: Hub,
    devices: Vec<Known>,
    trusted: Result<Vec<ApprovedDevice>, String>,
    trust_last_read: Option<FileIdentity>,
    links: HashMap<DeviceName, Slot>,
    notices: VecDeque<Notice>,
    changed: Arc<Condvar>,
}

enum Hub {
    Down(Reason),
    Up { link: Arc<HubLink>, number: u64 },
}

pub(super) struct Listed {
    pub(super) name: DeviceName,
    pub(super) key: PublicKey,
    pub(super) user: UserName,
    pub(super) online: bool,
}

struct Known {
    listed: Listed,
    arrival: u64,
}

struct Slot {
    ticket: Ticket,
    link: Link,
    way: Option<Arc<DeviceLink>>,
    asked: VecDeque<AskedForward>,
}

pub(super) struct AskedForward {
    pub(super) port: NonZeroU16,
    pub(super) answer: Sender<Result<Forwarded, Reason>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Ticket(u64);

#[derive(Clone)]
pub(super) struct Target {
    pub(super) hub: Arc<HubLink>,
    pub(super) user: UserName,
    pub(super) key: PublicKey,
    pub(super) spur: Spur,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Spur {
    hub: u64,
    arrival: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Paused {
    Passed,
    Spurred,
    Ending,
}

impl State {
    fn number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    fn tell(&mut self, notice: Notice) {
        if !self.notices.contains(&notice) {
            self.notices.push_back(notice);
        }
        self.changed.notify_all();
    }

    fn set_link(&mut self, name: &DeviceName, ticket: Ticket, link: Link) {
        if let Some(slot) = self.links.get_mut(name)
            && slot.ticket == ticket
            && slot.link != link
        {
            if let Link::Down(reason) = &link {
                for asked in slot.asked.drain(..) {
                    let _ = asked.answer.send(Err(reason.clone()));
                }
            }
            slot.link = link;
            self.tell(Notice::LinkChanged(name.clone()));
        }
    }

    fn read_trust(&mut self, store: &TrustStore) -> Result<(), TrustError> {
        let (trusted, result) = match store.list_if_changed(&mut self.trust_last_read) {
            Ok(None) => return Ok(()),
            Ok(Some(listing)) => (Ok(listing.hosts), Ok(())),
            Err(error) => (Err(error.to_string()), Err(error)),
        };
        if trusted != self.trusted {
            self.trusted = trusted;
            self.tell(Notice::DevicesChanged);
        }
        result
    }

    fn list(&mut self, devices: Vec<Listed>) {
        self.devices = devices
            .into_iter()
            .map(|listed| {
                let before = self.known(&listed.name).filter(|known| known.listed.online);
                let arrival = match before.map(|known| known.arrival) {
                    Some(arrival) => arrival,
                    None => self.number(),
                };
                Known { listed, arrival }
            })
            .collect();
        self.tell(Notice::DevicesChanged);
    }

    fn known(&self, name: &DeviceName) -> Option<&Known> {
        self.devices.iter().find(|known| known.listed.name == *name)
    }

    fn approved_key(&self, name: &DeviceName) -> Option<&PublicKey> {
        let hosts = self.trusted.as_ref().ok()?;
        let host = hosts.iter().find(|host| host.name == *name)?;
        Some(&host.key)
    }

    fn trust(&self, device: &Listed) -> Trust {
        match self.approved_key(&device.name) {
            Some(approved) if *approved == device.key => Trust::Trusted,
            Some(_) => Trust::KeyChanged,
            None => Trust::Unknown,
        }
    }

    fn target(&self, name: &DeviceName) -> Result<Target, Reason> {
        let (hub, number) = match &self.hub {
            Hub::Up { link, number } => (link, *number),
            Hub::Down(reason) => return Err(reason.clone()),
        };
        if let Err(error) = &self.trusted {
            return Err(Reason::ThisDevice(error.clone()));
        }
        let key = self.approved_key(name).ok_or(Reason::NotTrusted)?;
        let known = self.known(name).ok_or(Reason::Offline)?;
        if known.listed.key != *key {
            return Err(Reason::KeyChanged);
        }
        if !known.listed.online {
            return Err(Reason::Offline);
        }
        Ok(Target {
            hub: Arc::clone(hub),
            user: known.listed.user.clone(),
            key: key.clone(),
            spur: Spur {
                hub: number,
                arrival: known.arrival,
            },
        })
    }

    fn hub_is_down(&mut self, reason: Reason) {
        if matches!(&self.hub, Hub::Down(before) if *before == reason) {
            return;
        }
        self.hub = Hub::Down(reason);
        for known in &mut self.devices {
            known.listed.online = false;
        }
        self.tell(Notice::DevicesChanged);
    }

    fn is_wanted(&self, name: &DeviceName, ticket: Ticket) -> bool {
        !self.ending
            && self
                .links
                .get(name)
                .is_some_and(|slot| slot.ticket == ticket)
    }

    fn still_allows(&self, name: &DeviceName, target: &Target) -> bool {
        matches!(self.hub, Hub::Up { number, .. } if number == target.spur.hub)
            && self.approved_key(name) == Some(&target.key)
            && self
                .known(name)
                .is_none_or(|known| known.listed.key == target.key)
    }
}

impl Board {
    pub(super) fn new(settings: Settings) -> Self {
        let changed = Arc::new(Condvar::new());
        let store = TrustStore::new(&settings.directory);
        Self {
            settings,
            stopping: Arc::default(),
            store,
            state: Mutex::new(State {
                ending: false,
                wakes: 0,
                last_number: 0,
                hub: Hub::Down(Reason::Connecting),
                devices: Vec::new(),
                trusted: Ok(Vec::new()),
                trust_last_read: None,
                links: HashMap::new(),
                notices: VecDeque::new(),
                changed: Arc::clone(&changed),
            }),
            changed,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>, within: Duration) -> MutexGuard<'a, State> {
        let waited = self.changed.wait_timeout(state, within);
        waited.unwrap_or_else(PoisonError::into_inner).0
    }

    pub(super) fn devices(&self) -> Result<Vec<Device>, TrustError> {
        let mut state = self.state();
        state.read_trust(&self.store)?;
        let device = |known: &Known| Device {
            name: known.listed.name.clone(),
            fingerprint: known.listed.key.fingerprint(),
            online: known.listed.online,
            trust: state.trust(&known.listed),
        };
        Ok(state.devices.iter().map(device).collect())
    }

    pub(super) fn connect(&self, name: &DeviceName) -> Result<Option<Ticket>, ConnectError> {
        let listed = self
            .state()
            .known(name)
            .map(|known| known.listed.key.clone());
        if let Some(key) = &listed {
            match self.store.request(Role::Host, name, key)? {
                Access::Approved => {}
                Access::Pending => return Err(ConnectError::NotTrusted(name.clone())),
                Access::KeyChanged => return Err(ConnectError::KeyChanged(name.clone())),
            }
        }
        let mut state = self.state();
        state.read_trust(&self.store)?;
        if state.approved_key(name).is_none() {
            return Err(match listed {
                Some(_) => ConnectError::NotTrusted(name.clone()),
                None => ConnectError::NotListed(name.clone()),
            });
        }
        if state.links.contains_key(name) {
            return Ok(None);
        }
        if state.links.len() >= MAX_CONNECTED {
            return Err(ConnectError::TooMany);
        }
        let ticket = Ticket(state.number());
        let link = Link::Down(Reason::Connecting);
        let asked = VecDeque::new();
        let slot = Slot {
            ticket,
            link,
            way: None,
            asked,
        };
        state.links.insert(name.clone(), slot);
        state.tell(Notice::LinkChanged(name.clone()));
        Ok(Some(ticket))
    }

    pub(super) fn disconnect(&self, name: &DeviceName) {
        let mut state = self.state();
        if state.links.remove(name).is_some() {
            state.tell(Notice::LinkChanged(name.clone()));
        }
    }

    pub(super) fn link(&self, name: &DeviceName) -> Link {
        match self.state().links.get(name) {
            Some(slot) => slot.link.clone(),
            None => Link::Down(Reason::NotConnected),
        }
    }

    pub(super) fn way_to(&self, name: &DeviceName) -> Result<Arc<DeviceLink>, Reason> {
        let state = self.state();
        let slot = state.links.get(name).ok_or(Reason::NotConnected)?;
        match &slot.link {
            Link::Up(_) => slot.way.clone().ok_or(Reason::NotConnected),
            Link::Down(reason) => Err(reason.clone()),
        }
    }

    pub(super) fn ask_for_forward(
        &self,
        name: &DeviceName,
        port: NonZeroU16,
    ) -> Receiver<Result<Forwarded, Reason>> {
        let (answer, answered) = mpsc::channel();
        if let Some(slot) = self.state().links.get_mut(name) {
            match &slot.link {
                Link::Up(_) => slot.asked.push_back(AskedForward { port, answer }),
                Link::Down(reason) => {
                    let _ = answer.send(Err(reason.clone()));
                }
            }
            self.changed.notify_all();
        }
        answered
    }

    pub(super) fn next_asked_forward(
        &self,
        name: &DeviceName,
        ticket: Ticket,
    ) -> Option<AskedForward> {
        let mut state = self.state();
        let slot = state.links.get_mut(name)?;
        (slot.ticket == ticket).then(|| slot.asked.pop_front())?
    }

    pub(super) fn wait_for_change(&self, name: &DeviceName, from: &Link, within: Duration) -> Link {
        let since = Instant::now();
        let not_connected = Link::Down(Reason::NotConnected);
        let mut state = self.state();
        loop {
            let link = state
                .links
                .get(name)
                .map_or(&not_connected, |slot| &slot.link);
            let left = within.saturating_sub(since.elapsed());
            if link != from || left.is_zero() {
                return link.clone();
            }
            state = self.wait(state, left);
        }
    }

    pub(super) fn wake(&self) {
        let mut state = self.state();
        state.wakes += 1;
        state.hub_is_down(Reason::Connecting);
        self.changed.notify_all();
    }

    pub(super) fn wakes(&self) -> u64 {
        self.state().wakes
    }

    pub(super) fn end(&self) {
        let mut state = self.state();
        state.ending = true;
        self.stopping.store(true, Ordering::Relaxed);
        self.changed.notify_all();
    }

    pub(super) fn next_notice(&self) -> Option<Notice> {
        let mut state = self.state();
        loop {
            if state.ending {
                return None;
            } else if let Some(notice) = state.notices.pop_front() {
                return Some(notice);
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(super) fn goes_on(&self, within: Duration, wakes: u64) -> bool {
        let goes_on = |state: &State| !state.ending && state.wakes == wakes;
        let state = self.state();
        goes_on(&state) && goes_on(&self.wait(state, within))
    }

    pub(super) fn pause_hub(&self, within: Duration, wakes: u64) -> Paused {
        let deadline = Instant::now() + within;
        let mut state = self.state();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if state.ending {
                return Paused::Ending;
            } else if state.wakes != wakes {
                return Paused::Spurred;
            } else if left.is_zero() {
                return Paused::Passed;
            }
            state = self.wait(state, left);
        }
    }

    pub(super) fn hub_is_up(&self, wakes: u64, link: Arc<HubLink>, devices: Vec<Listed>) {
        let mut state = self.state();
        if state.wakes == wakes {
            let number = state.number();
            state.hub = Hub::Up { link, number };
            state.list(devices);
        }
    }

    pub(super) fn hub_is_down(&self, wakes: u64, reason: Reason) {
        let mut state = self.state();
        if state.wakes == wakes {
            state.hub_is_down(reason);
        }
    }

    pub(super) fn list(&self, wakes: u64, devices: Vec<Listed>) {
        let mut state = self.state();
        if state.wakes == wakes {
            state.list(devices);
        }
    }

    pub(super) fn read_trust(&self) {
        let _ = self.state().read_trust(&self.store);
    }

    pub(super) fn wait_for_target(&self, name: &DeviceName, ticket: Ticket) -> Option<Target> {
        let mut state = self.state();
        let mut was_closed = false;
        loop {
            if !state.is_wanted(name, ticket) {
                return None;
            }
            if state.target(name).is_ok() {
                let _ = state.read_trust(&self.store);
            }
            match state.target(name) {
                Ok(target) => {
                    if was_closed {
                        state.set_link(name, ticket, Link::Down(Reason::Connecting));
                    }
                    return Some(target);
                }
                Err(reason) => {
                    was_closed = true;
                    state.set_link(name, ticket, Link::Down(reason));
                }
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(super) fn may_dial(
        &self,
        name: &DeviceName,
        ticket: Ticket,
        target: &Target,
    ) -> Result<(), Reason> {
        let mut state = self.state();
        if !state.is_wanted(name, ticket) {
            return Err(Reason::NotConnected);
        }
        let _ = state.read_trust(&self.store);
        let now = state.target(name)?;
        if (now.spur, &now.key) != (target.spur, &target.key) {
            return Err(Reason::Connecting);
        }
        Ok(())
    }

    pub(super) fn stays(
        &self,
        name: &DeviceName,
        ticket: Ticket,
        target: &Target,
        within: Duration,
    ) -> bool {
        let stays =
            |state: &State| state.is_wanted(name, ticket) && state.still_allows(name, target);
        let state = self.state();
        stays(&state) && stays(&self.wait(state, within))
    }

    pub(super) fn pause(
        &self,
        name: &DeviceName,
        ticket: Ticket,
        within: Duration,
        spur: Spur,
    ) -> Paused {
        let deadline = Instant::now() + within;
        let mut state = self.state();
        loop {
            if !state.is_wanted(name, ticket) {
                return Paused::Ending;
            }
            if state.target(name).map_or(true, |now| now.spur != spur) {
                return Paused::Spurred;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Paused::Passed;
            }
            state = self.wait(state, left);
        }
    }

    pub(super) fn has_a_way(&self, name: &DeviceName, ticket: Ticket, way: Arc<DeviceLink>) {
        if let Some(slot) = self.state().links.get_mut(name)
            && slot.ticket == ticket
        {
            slot.way = Some(way);
        }
    }

    pub(super) fn is_up(
        &self,
        name: &DeviceName,
        ticket: Ticket,
        target: &Target,
        connected: Connected,
    ) {
        let mut state = self.state();
        if state.still_allows(name, target) {
            state.set_link(name, ticket, Link::Up(connected));
        }
    }

    pub(super) fn is_down(
        &self,
        name: &DeviceName,
        ticket: Ticket,
        target: &Target,
        reason: Reason,
    ) {
        let mut state = self.state();
        let reason = if state.still_allows(name, target) {
            reason
        } else {
            state.target(name).err().unwrap_or(Reason::Connecting)
        };
        state.set_link(name, ticket, Link::Down(reason));
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::path::Path;
    use std::process::Command;
    use std::thread;

    use super::super::master::Master;
    use super::super::{Forwarding, Token};
    use super::*;
    use crate::ssh::testing::TempDir;
    use crate::ssh::{Client, DeviceKey, PrivateDir, Process};
    use crate::trust::testing::{WAYS_TO_LOSE_AN_APPROVAL, approve, key, put_in_its_place};

    const LONG: Duration = Duration::from_secs(120);

    pub(in super::super) struct Fixture {
        pub(in super::super) temp: TempDir,
        pub(in super::super) board: Board,
        link: Arc<HubLink>,
    }

    impl Fixture {
        pub(in super::super) fn new() -> Self {
            let temp = TempDir::new();
            let key = DeviceKey::load_or_create(&temp.0).unwrap();
            let hub = "hub.test".parse().unwrap();
            let link = HubLink::new(
                &Client::new(&key).unwrap(),
                &hub,
                Path::new("/known_hosts"),
                &PrivateDir::open(&temp.0).unwrap(),
                "c",
            )
            .unwrap();
            let settings = Settings {
                hub,
                known_hosts: "/known_hosts".into(),
                directory: temp.0.clone(),
                runtime_directory: temp.0.join("r"),
            };
            Self {
                board: Board::new(settings),
                temp,
                link: Arc::new(link),
            }
        }

        pub(in super::super) fn approve(&self, name: &str, last: char) {
            let (name, key) = (device(name), key(last));
            let store = TrustStore::new(&self.temp.0);
            approve(&store, Role::Host, &ApprovedDevice { name, key });
        }

        pub(in super::super) fn revoke(&self, name: &str, last: char) {
            let store = TrustStore::new(&self.temp.0);
            let approved = key(last).fingerprint();
            store.revoke(Role::Host, &device(name), &approved).unwrap();
        }

        pub(in super::super) fn hub_is_up(&self, devices: &[(&str, char, bool)]) {
            let link = Arc::clone(&self.link);
            let wakes = self.board.wakes();
            self.board.hub_is_up(wakes, link, listed(devices));
        }

        fn hub_is_down(&self) {
            let wakes = self.board.wakes();
            self.board.hub_is_down(wakes, Reason::HubUnreachable);
        }

        pub(in super::super) fn list(&self, devices: &[(&str, char, bool)]) {
            self.board.list(self.board.wakes(), listed(devices));
        }

        pub(in super::super) fn connect(&self, name: &str) -> Ticket {
            self.board.connect(&device(name)).unwrap().unwrap()
        }

        fn target(&self, name: &str) -> Result<Target, Reason> {
            self.board.state().target(&device(name))
        }

        fn told(&self) -> Vec<Notice> {
            self.board.state().notices.drain(..).collect()
        }

        fn reason(&self, name: &str) -> Reason {
            match self.target(name) {
                Ok(_) => panic!("{name} can be dialled"),
                Err(reason) => reason,
            }
        }
    }

    pub(in super::super) fn device(name: &str) -> DeviceName {
        name.parse().unwrap()
    }

    fn listed(devices: &[(&str, char, bool)]) -> Vec<Listed> {
        devices
            .iter()
            .map(|&(name, last, online)| Listed {
                name: device(name),
                key: key(last),
                user: "me".parse().unwrap(),
                online,
            })
            .collect()
    }

    #[test]
    fn only_an_online_host_with_the_approved_key_is_dialled() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        fixture.approve("other", 'C');
        fixture.connect("home");
        assert_eq!(fixture.reason("home"), Reason::Connecting);
        fixture.hub_is_up(&[
            ("home", 'B', true),
            ("other", 'D', true),
            ("new", 'E', true),
        ]);
        let target = fixture.target("home").unwrap_or_else(|why| panic!("{why}"));
        assert_eq!(
            (target.user.to_string(), target.key),
            ("me".into(), key('B'))
        );
        assert_eq!(fixture.reason("other"), Reason::KeyChanged);
        assert_eq!(fixture.reason("new"), Reason::NotTrusted);
        fixture.list(&[("home", 'B', false)]);
        assert_eq!(fixture.reason("home"), Reason::Offline);
        assert_eq!(fixture.reason("other"), Reason::Offline);
        fixture.hub_is_down();
        assert_eq!(fixture.reason("home"), Reason::HubUnreachable);
    }

    #[test]
    fn a_damaged_trust_store_trusts_nobody() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        fixture.connect("home");
        fixture.hub_is_up(&[("home", 'B', true)]);
        std::fs::write(fixture.temp.0.join("trust.json"), "{").unwrap();
        fixture.board.read_trust();
        let reason = fixture.reason("home").to_string();
        assert!(reason.contains("trust.json"), "{reason}");
        assert!(fixture.board.devices().is_err());
    }

    #[test]
    fn the_look_after_an_unchanged_one_sees_what_became_of_the_approval() {
        for (what, lose) in WAYS_TO_LOSE_AN_APPROVAL {
            let fixture = Fixture::new();
            let (name, key) = (device("home"), key('B'));
            let home = ApprovedDevice { name, key };
            let store = TrustStore::new(&fixture.temp.0);
            let look = || {
                fixture.board.read_trust();
                fixture.board.state().approved_key(&home.name) == Some(&home.key)
            };
            assert!(!look());
            let _ = store.request(Role::Host, &home.name, &home.key);
            for _ in 0..2 {
                assert!(!look());
            }
            approve(&store, Role::Host, &home);
            let good = std::fs::read(fixture.temp.0.join("trust.json")).unwrap();
            for _ in 0..2 {
                assert!(look(), "before {what}");
            }
            lose(&store, Role::Host, &home);
            for _ in 0..2 {
                assert!(!look(), "{what}");
                let is_damaged = what == "a damaged file";
                assert_eq!(fixture.board.devices().is_err(), is_damaged, "{what}");
            }
            put_in_its_place(&store, &good);
            assert!(look(), "after {what}");
        }
    }

    #[test]
    fn an_unchanged_file_leaves_the_answer_of_the_last_read() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        fixture.board.read_trust();
        fixture.told();
        fixture.board.state().trusted = Ok(Vec::new());
        fixture.board.read_trust();
        assert_eq!(fixture.board.state().trusted, Ok(Vec::new()));
        assert_eq!(fixture.told(), []);
    }

    #[test]
    fn connecting_asks_the_trust_store_and_nothing_else() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        fixture.hub_is_up(&[("home", 'C', true), ("new", 'D', true)]);
        let connect = |name: &str| fixture.board.connect(&device(name)).unwrap_err();
        assert!(matches!(connect("home"), ConnectError::KeyChanged(_)));
        assert!(matches!(connect("new"), ConnectError::NotTrusted(_)));
        assert!(matches!(connect("absent"), ConnectError::NotListed(_)));
        let pending = TrustStore::new(&fixture.temp.0).list().unwrap().pending;
        let pending: Vec<_> = pending.iter().map(|it| it.name.to_string()).collect();
        assert_eq!(pending, ["home", "new"]);
    }

    #[test]
    fn sixteen_devices_are_connected_at_once() {
        let fixture = Fixture::new();
        let names: Vec<String> = (0..=16).map(|number| format!("d{number}")).collect();
        for name in &names {
            fixture.approve(name, 'B');
        }
        for name in &names[..16] {
            fixture.connect(name);
        }
        assert!(fixture.board.connect(&device("d3")).unwrap().is_none());
        let last = device("d16");
        let error = fixture.board.connect(&last).unwrap_err();
        assert!(matches!(error, ConnectError::TooMany));
        fixture.board.disconnect(&device("d3"));
        fixture.connect("d16");
    }

    #[test]
    fn a_wait_ends_at_once_when_the_device_or_the_person_comes_back() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        let ticket = fixture.connect("home");
        let home = device("home");
        let online = [("home", 'B', true)];
        let offline = [("home", 'B', false)];
        fixture.hub_is_up(&online);
        let spurs: [&dyn Fn(); 4] = [
            &|| fixture.list(&offline),
            &|| fixture.board.wake(),
            &|| {
                fixture.list(&offline);
                fixture.list(&online);
            },
            &|| {
                fixture.hub_is_down();
                fixture.hub_is_up(&online);
            },
        ];
        for spur in spurs {
            fixture.hub_is_up(&online);
            let before = fixture.target("home").unwrap_or_else(|why| panic!("{why}"));
            let pause = |within| fixture.board.pause(&home, ticket, within, before.spur);
            fixture.list(&online);
            assert_eq!(pause(Duration::ZERO), Paused::Passed);
            spur();
            assert_eq!(pause(LONG), Paused::Spurred);
        }
    }

    #[test]
    fn a_link_ends_when_its_key_or_its_hub_is_no_longer_the_same() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        let home = device("home");
        let online = [("home", 'B', true)];
        fixture.hub_is_up(&online);
        let ticket = fixture.connect("home");
        let stays = |target: &Target| fixture.board.stays(&home, ticket, target, Duration::ZERO);
        let ends: [&dyn Fn(); 5] = [
            &|| fixture.board.wake(),
            &|| fixture.list(&[("home", 'C', true)]),
            &|| fixture.hub_is_up(&online),
            &|| {
                fixture.revoke("home", 'B');
                fixture.board.read_trust();
            },
            &|| fixture.board.disconnect(&home),
        ];
        for end in ends {
            fixture.approve("home", 'B');
            fixture.board.read_trust();
            fixture.hub_is_up(&online);
            let target = fixture.target("home").unwrap_or_else(|why| panic!("{why}"));
            fixture.list(&[("home", 'B', false)]);
            assert!(stays(&target));
            end();
            assert!(!stays(&target));
        }
    }

    #[test]
    fn a_wake_ends_what_the_hub_thread_was_doing() {
        let fixture = Fixture::new();
        let before = fixture.board.wakes();
        assert!(fixture.board.goes_on(Duration::ZERO, before));
        fixture.board.wake();
        assert!(!fixture.board.goes_on(Duration::ZERO, before));
        assert!(fixture.board.goes_on(Duration::ZERO, fixture.board.wakes()));
    }

    #[test]
    fn what_was_begun_before_a_wake_no_longer_counts() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        let home = device("home");
        let ticket = fixture.connect("home");
        fixture.hub_is_up(&[("home", 'B', true)]);
        let target = fixture.target("home").unwrap_or_else(|why| panic!("{why}"));
        let before = fixture.board.wakes();
        fixture.board.wake();
        fixture.told();

        let online = || listed(&[("home", 'B', true)]);
        fixture.board.list(before, online());
        let link = Arc::clone(&fixture.link);
        fixture.board.hub_is_up(before, link, online());
        fixture.board.hub_is_down(before, Reason::HubUnreachable);
        fixture.board.is_down(&home, ticket, &target, Reason::Lost);
        assert_eq!(fixture.reason("home"), Reason::Connecting);
        assert_eq!(fixture.board.link(&home), Link::Down(Reason::Connecting));
        assert!(!fixture.board.devices().unwrap()[0].online);
        assert_eq!(fixture.told(), []);

        fixture.hub_is_down();
        assert_eq!(fixture.reason("home"), Reason::HubUnreachable);
    }

    #[test]
    fn a_forward_is_asked_of_a_link_that_is_up_and_every_question_is_answered() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        let (home, port) = (device("home"), NonZeroU16::new(3000).unwrap());
        let ask = || Forwarding(fixture.board.ask_for_forward(&home, port));
        assert_eq!(ask().wait(), Err(Reason::NotConnected));

        fixture.hub_is_up(&[("home", 'B', true)]);
        let ticket = fixture.connect("home");
        let target = fixture.target("home").unwrap_or_else(|why| panic!("{why}"));
        let next = || fixture.board.next_asked_forward(&home, ticket);
        assert_eq!(ask().wait(), Err(Reason::Connecting));
        assert!(next().is_none());

        let connected = Connected {
            socket: "/s".into(),
            token: Token("t".to_owned()),
        };
        fixture.board.is_up(&home, ticket, &target, connected);
        let sleep = Process::spawn(Command::new("/bin/sleep").arg("600")).unwrap();
        let master = Master::new(sleep);
        let (answered, answered_too_early, left) = (ask(), ask(), ask());
        for _ in 0..2 {
            let asked = next().unwrap();
            assert_eq!(asked.port, port);
            let by = master.watch().clone();
            let local_port = 3001;
            asked.answer.send(Ok(Forwarded { local_port, by })).unwrap();
        }
        assert_eq!(answered.wait(), Ok(3001));
        drop(master);
        assert_eq!(answered_too_early.wait(), Err(Reason::Lost));
        fixture.board.is_down(&home, ticket, &target, Reason::Lost);
        assert_eq!(left.wait(), Err(Reason::Lost));
        assert!(next().is_none());
    }

    #[test]
    fn a_disconnect_answers_a_question_for_a_forward() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        fixture.hub_is_up(&[("home", 'B', true)]);
        let (home, ticket) = (device("home"), fixture.connect("home"));
        let target = fixture.target("home").unwrap_or_else(|why| panic!("{why}"));
        let connected = Connected {
            socket: "/s".into(),
            token: Token("t".to_owned()),
        };
        fixture.board.is_up(&home, ticket, &target, connected);
        let port = NonZeroU16::new(3000).unwrap();
        let left = Forwarding(fixture.board.ask_for_forward(&home, port));
        fixture.board.disconnect(&home);
        assert_eq!(left.wait(), Err(Reason::NotConnected));
    }

    #[test]
    fn nothing_is_told_after_the_end() {
        let fixture = Fixture::new();
        for _ in 0..2 {
            fixture.list(&[]);
            assert_eq!(fixture.board.next_notice(), Some(Notice::DevicesChanged));
        }
        fixture.list(&[]);
        fixture.board.end();
        assert_eq!(fixture.board.next_notice(), None);
    }

    #[test]
    fn a_list_that_nobody_was_told_of_yet_is_told_once() {
        let fixture = Fixture::new();
        for online in [true, false].repeat(50) {
            fixture.list(&[("home", 'B', online)]);
        }
        assert_eq!(fixture.told(), [Notice::DevicesChanged]);
        fixture.list(&[]);
        assert_eq!(fixture.told(), [Notice::DevicesChanged]);
    }

    #[test]
    fn a_change_is_waited_for_and_told_once() {
        let fixture = Fixture::new();
        fixture.approve("home", 'B');
        let home = device("home");
        let ticket = fixture.connect("home");
        let before = fixture.board.link(&home);
        assert_eq!(before, Link::Down(Reason::Connecting));
        fixture.hub_is_up(&[("home", 'B', true)]);
        let target = fixture.target("home").unwrap_or_else(|why| panic!("{why}"));
        let unchanged = fixture
            .board
            .wait_for_change(&home, &before, Duration::ZERO);
        assert_eq!(unchanged, before);
        fixture.told();
        let after = thread::scope(|scope| {
            let waiting = scope.spawn(|| fixture.board.wait_for_change(&home, &before, LONG));
            for _ in 0..2 {
                fixture.board.is_down(&home, ticket, &target, Reason::Lost);
            }
            waiting.join().unwrap()
        });
        assert_eq!(after, Link::Down(Reason::Lost));
        let changed_before = fixture.board.wait_for_change(&home, &before, Duration::MAX);
        assert_eq!(changed_before, after);
        let told = fixture.told();
        assert_eq!(told, [Notice::LinkChanged(home.clone())]);

        fixture.board.disconnect(&home);
        fixture.board.is_down(&home, ticket, &target, Reason::Lost);
        assert_eq!(fixture.board.link(&home), Link::Down(Reason::NotConnected));
    }
}
