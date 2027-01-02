use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use super::events::{End, Event, Events, ListedDevice, watch_stdin};
use super::run_dir::RunDir;
use super::{Doing, HubError, read_registry};

const POLL_INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn run(run_dir: &RunDir, home: &Path) -> Result<(), HubError> {
    let (end, ended) = mpsc::channel();
    let events = Events::start(end.clone());
    watch_stdin(end);
    let mut shown = None;
    loop {
        let devices = list(run_dir, home)?;
        if shown.as_ref() != Some(&devices) {
            let queued = events.send(Event::Devices {
                devices: devices.clone(),
            });
            shown = queued.then_some(devices);
        }
        match ended.recv_timeout(POLL_INTERVAL) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(End::Failed(error)) => return Err(error),
            Ok(End::StdinClosed | End::Replaced) | Err(RecvTimeoutError::Disconnected) => {
                events.flush();
                return Ok(());
            }
        }
    }
}

pub(super) fn list(run_dir: &RunDir, home: &Path) -> Result<Vec<ListedDevice>, HubError> {
    read_registry(home)?
        .devices()
        .iter()
        .map(|device| {
            Ok(ListedDevice {
                device: device.name.clone(),
                key: device.key.clone(),
                user: device.user.clone(),
                online: run_dir
                    .is_online(&device.name)
                    .doing("cannot check a device's lock")?,
            })
        })
        .collect()
}
