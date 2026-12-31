use std::io;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::Reason;
use super::board::{Board, Listed, Paused};
use super::directory::SessionDir;
use super::master::{CONTROL, wait_until_up};
use super::stream::Lines;
use crate::device::{DeviceName, PublicKey};
use crate::hub::Command;
use crate::reconnect::Backoff;
use crate::ssh::{Client, DeviceKey, HubLink, SshError};

const LOGIN_TIME: Duration = Duration::from_secs(30);
const FIRST_LIST_TIME: Duration = Duration::from_secs(15);
const START_POLL: Duration = Duration::from_millis(20);
const POLL: Duration = Duration::from_millis(250);
const TRUST_POLL: Duration = Duration::from_secs(1);
const LONGEST_LINE: usize = 256 * 1024;
const MOST_DEVICES: usize = 256;
const LINES_AT_ONCE: usize = 16;

pub(super) fn run(board: &Board) {
    let mut backoff = Backoff::new();
    loop {
        let wakes = board.wakes();
        let mut up_since = None;
        let reason = match serve(board, wakes, &mut up_since) {
            Ok(()) => Reason::HubUnreachable,
            Err(error) => Reason::ThisDevice(error.to_string()),
        };
        board.hub_is_down(wakes, reason);
        let up = up_since.map_or(Duration::ZERO, |since: Instant| since.elapsed());
        match board.pause_hub(backoff.wait_after(up), wakes) {
            Paused::Passed => {}
            Paused::Spurred => backoff = Backoff::new(),
            Paused::Ending => return,
        }
    }
}

fn serve(board: &Board, wakes: u64, up_since: &mut Option<Instant>) -> Result<(), SshError> {
    let settings = &board.settings;
    let key = DeviceKey::load_or_create(&settings.directory)?;
    let client = Client::new(&key)?.asking_until(Arc::clone(&board.stopping));
    let link_in = |directory: &SessionDir| {
        let known_hosts = &settings.known_hosts;
        HubLink::new(
            &client,
            &settings.hub,
            known_hosts,
            directory.private(),
            CONTROL,
        )
    };
    for left in SessionDir::left_by_dead_processes(&settings.runtime_directory)? {
        if left.path().join(CONTROL).exists() {
            let _ = link_in(&left).and_then(|link| link.stop());
        }
    }

    let directory = SessionDir::create(&settings.runtime_directory)?;
    let link = Arc::new(link_in(&directory)?);
    let mut master = link.start(Stdio::null())?;
    let up = wait_until_up(
        directory.path(),
        &mut master,
        || link.is_up(),
        || board.goes_on(START_POLL, wakes),
        Instant::now() + LOGIN_TIME,
    );
    if up.is_err() {
        return Ok(());
    }

    let (mut list, stream) = link.open(&Command::List, Stdio::null())?;
    let mut lines = Lines::new(stream, LONGEST_LINE).map_err(no_socket)?;
    let first_list_until = Instant::now() + FIRST_LIST_TIME;
    let mut next_trust = Instant::now();
    loop {
        if Instant::now() >= next_trust {
            board.read_trust();
            next_trust = Instant::now() + TRUST_POLL;
        }
        let read = read_lists(
            || lines.next(),
            key.public(),
            |devices| {
                if up_since.is_some() {
                    board.list(wakes, devices);
                } else {
                    board.hub_is_up(wakes, Arc::clone(&link), devices);
                    *up_since = Some(Instant::now());
                }
            },
        );
        if read.is_err() {
            return Ok(());
        }
        let is_late = up_since.is_none() && Instant::now() >= first_list_until;
        let has_ended = master.has_ended()? || list.has_ended()?;
        if is_late || has_ended || !board.goes_on(POLL, wakes) {
            return Ok(());
        }
    }
}

fn no_socket(source: io::Error) -> SshError {
    SshError::Io {
        doing: "cannot use a socket pair".to_owned(),
        source,
    }
}

#[derive(Deserialize)]
struct Event {
    event: String,
    #[serde(default)]
    devices: Vec<ListedDevice>,
}

#[derive(Deserialize)]
struct ListedDevice {
    device: DeviceName,
    key: PublicKey,
    user: String,
    online: bool,
}

#[derive(Debug)]
struct NotAList;

fn read_lists(
    mut next_line: impl FnMut() -> io::Result<Option<Vec<u8>>>,
    own_key: &PublicKey,
    mut take: impl FnMut(Vec<Listed>),
) -> Result<(), NotAList> {
    for _ in 0..LINES_AT_ONCE {
        let Some(line) = next_line().map_err(|_| NotAList)? else {
            break;
        };
        if let Some(devices) = parse(&line, own_key)? {
            take(devices);
        }
    }
    Ok(())
}

fn parse(line: &[u8], own_key: &PublicKey) -> Result<Option<Vec<Listed>>, NotAList> {
    let event: Event = serde_json::from_slice(line).map_err(|_| NotAList)?;
    if event.event != "devices" {
        return Ok(None);
    }
    if event.devices.len() > MOST_DEVICES {
        return Err(NotAList);
    }
    let mut listed: Vec<Listed> = Vec::new();
    for device in event.devices {
        if listed.iter().any(|known| known.name == device.device) {
            return Err(NotAList);
        }
        listed.push(Listed {
            name: device.device,
            key: device.key,
            user: device.user.parse().map_err(|_| NotAList)?,
            online: device.online,
        });
    }
    listed.retain(|device| device.key != *own_key);
    Ok(Some(listed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(last: char) -> String {
        format!(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{}{last}",
            "A".repeat(42)
        )
    }

    fn device(name: &str, last: char) -> String {
        let key = key(last);
        format!(r#"{{"device":"{name}","key":"{key}","user":"me","online":true}}"#)
    }

    fn names(line: &str) -> Option<Option<Vec<String>>> {
        let own_key = key('B').parse().unwrap();
        let listed = parse(line.as_bytes(), &own_key).ok()?;
        Some(listed.map(|devices| devices.iter().map(|it| it.name.to_string()).collect()))
    }

    fn list(devices: &[String]) -> String {
        format!(r#"{{"event":"devices","devices":[{}]}}"#, devices.join(","))
    }

    #[test]
    fn a_list_leaves_out_the_device_that_has_our_own_key() {
        let line = list(&[device("office", 'B'), device("home", 'C')]);
        assert_eq!(names(&line), Some(Some(vec!["home".to_owned()])));
        assert_eq!(names(&list(&[])), Some(Some(Vec::new())));
        assert_eq!(names(r#"{"event":"later","more":1}"#), Some(None));
    }

    #[test]
    fn a_hub_that_never_stops_listing_is_read_a_part_at_a_time() {
        let own_key = key('B').parse().unwrap();
        let line = list(&[device("home", 'C')]);
        let mut lines = 0;
        let endless = || {
            lines += 1;
            assert!(lines < 10_000, "the reader does not return");
            Ok(Some(line.clone().into_bytes()))
        };
        let mut taken = 0;
        read_lists(endless, &own_key, |_| taken += 1).unwrap();
        assert_eq!(taken, LINES_AT_ONCE);
    }

    #[test]
    fn a_list_that_is_not_well_formed_is_no_list() {
        let good = device("home", 'C');
        let many: Vec<String> = (0..=MOST_DEVICES)
            .map(|number| device(&format!("d{number}"), 'C'))
            .collect();
        assert!(names(&list(&many[1..])).is_some());
        for bad in [
            "",
            "[]",
            &list(&many),
            &list(&[good.clone(), device("home", 'D')]),
            &list(&[good.replace("home", "../home")]),
            &list(&[good.replace("\"me\"", "\"-oProxyCommand=id\"")]),
            &list(&[good.replace("ssh-ed25519", "ssh-rsa")]),
            &list(&[good.replace("true", "1")]),
        ] {
            assert_eq!(names(bad), None, "{bad}");
        }
    }
}
