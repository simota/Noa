use std::io::{self, Write};
use std::path::Path;

use super::authorized_keys::AuthorizedKeys;
use super::events::Event;
use super::list::list;
use super::run_dir::{RunDir, SessionsLock};
use super::{Doing, HubError};
use crate::device::DeviceName;
use crate::registry::{self, Device, Enrollment, QuotedExecutable};

pub fn enroll(
    device: &Device,
    executable: &Path,
    replace: bool,
    home: &Path,
) -> Result<(), HubError> {
    let executable = QuotedExecutable::new(executable)?;
    let keys = AuthorizedKeys::lock(home)?;
    match registry::enroll(&keys.read()?, device, &executable, replace)? {
        Enrollment::Unchanged => Ok(()),
        Enrollment::UserChanged(text) => keys.write(&text),
        Enrollment::Added(text) | Enrollment::Replaced(text) => {
            let _shut_out = shut_out(&device.name, home)?;
            keys.write(&text)
        }
    }
}

pub fn revoke(name: &DeviceName, home: &Path) -> Result<(), HubError> {
    let keys = AuthorizedKeys::lock(home)?;
    let rest = registry::without_device(&keys.read()?, name);
    if let Some(text) = &rest {
        keys.write(text)?;
    }
    shut_out(name, home)?;
    rest.map(drop)
        .ok_or_else(|| HubError::Unregistered(name.clone()))
}

fn shut_out(name: &DeviceName, home: &Path) -> Result<SessionsLock, HubError> {
    RunDir::open(home)?
        .shut_out_sessions(name)
        .doing("cannot end the device's sessions")
}

pub fn devices(home: &Path) -> Result<(), HubError> {
    let devices = list(&RunDir::open(home)?, home)?;
    let mut line = serde_json::to_vec(&Event::Devices { devices })
        .map_err(io::Error::from)
        .doing("cannot encode the devices")?;
    line.push(b'\n');
    io::stdout()
        .write_all(&line)
        .doing("cannot write to stdout")
}
