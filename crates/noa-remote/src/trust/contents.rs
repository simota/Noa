use std::cmp::Ordering;

use serde::de::Error;
use serde::{Deserialize, Serialize};

use super::{Access, ApprovedDevice, Listing, PendingDevice, PendingEntry, Role};
use crate::device::{DeviceName, PublicKey};

pub(super) const VERSION: u32 = 1;
const MAX_PENDING: usize = 32;

#[derive(Deserialize)]
pub(super) struct Header {
    pub(super) version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Contents {
    version: u32,
    generation: u64,
    viewers: Vec<ApprovedDevice>,
    hosts: Vec<ApprovedDevice>,
    pending: Vec<PendingEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestLine {
    generation: u64,
    request: PendingEntry,
}

impl Default for Contents {
    fn default() -> Self {
        Self {
            version: VERSION,
            generation: 0,
            viewers: Vec::new(),
            hosts: Vec::new(),
            pending: Vec::new(),
        }
    }
}

impl Contents {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let contents: Self = serde_json::from_slice(bytes)?;
        let names_are_unique = all_distinct(&contents.viewers, |device| &device.name)
            && all_distinct(&contents.hosts, |device| &device.name)
            && all_distinct(&contents.pending, |entry| (entry.role, &entry.name));
        if !names_are_unique {
            return Err(Error::custom("a list names one device twice"));
        }
        if contents.pending.len() > MAX_PENDING {
            return Err(Error::custom("more than 32 devices are pending"));
        }
        Ok(contents)
    }

    pub(super) fn replay(&mut self, lines: Vec<RequestLine>) -> Result<(), serde_json::Error> {
        for line in lines {
            match line.generation.cmp(&self.generation) {
                Ordering::Less => {}
                Ordering::Equal => {
                    self.record(line.request);
                }
                Ordering::Greater => {
                    return Err(Error::custom("a request is newer than trust.json"));
                }
            }
        }
        Ok(())
    }

    pub(super) fn request_line(&self, request: PendingEntry) -> Vec<u8> {
        let line = RequestLine {
            generation: self.generation,
            request,
        };
        let mut json = serde_json::to_vec(&line).expect("a request is plain data");
        json.push(b'\n');
        json
    }

    pub(super) fn into_next_generation(self) -> Self {
        Self {
            generation: self.generation.wrapping_add(1),
            ..self
        }
    }

    pub(super) fn access(&self, role: Role, name: &DeviceName, key: &PublicKey) -> Access {
        match self.approved_key(role, name) {
            Some(approved) if approved == key => Access::Approved,
            Some(_) => Access::KeyChanged,
            None => Access::Pending,
        }
    }

    pub(super) fn record(&mut self, entry: PendingEntry) -> bool {
        if self.access(entry.role, &entry.name, &entry.key) == Access::Approved
            || self
                .pending_key(entry.role, &entry.name)
                .is_some_and(|key| *key == entry.key)
        {
            return false;
        }
        push_pending(&mut self.pending, entry);
        true
    }

    pub(super) fn newest_request_unix_ms(&self) -> Option<u64> {
        self.pending.last().map(|entry| entry.requested_at_unix_ms)
    }

    pub(super) fn pending_key(&self, role: Role, name: &DeviceName) -> Option<&PublicKey> {
        self.pending
            .iter()
            .find(|entry| entry.is_for(role, name))
            .map(|entry| &entry.key)
    }

    pub(super) fn take_pending(&mut self, role: Role, name: &DeviceName) -> Option<PublicKey> {
        let at = self
            .pending
            .iter()
            .position(|entry| entry.is_for(role, name))?;
        Some(self.pending.remove(at).key)
    }

    pub(super) fn approve(&mut self, role: Role, device: ApprovedDevice) {
        self.revoke(role, &device.name);
        self.approved_mut(role).push(device);
    }

    pub(super) fn revoke(&mut self, role: Role, name: &DeviceName) -> bool {
        let approved = self.approved_mut(role);
        let before = approved.len();
        approved.retain(|device| device.name != *name);
        approved.len() < before
    }

    pub(super) fn into_listing(self) -> Listing {
        let pending = self
            .pending
            .iter()
            .map(|entry| PendingDevice {
                role: entry.role,
                name: entry.name.clone(),
                key: entry.key.clone(),
                approved_key: self.approved_key(entry.role, &entry.name).cloned(),
                requested_at_unix_ms: entry.requested_at_unix_ms,
            })
            .collect();
        Listing {
            viewers: self.viewers,
            hosts: self.hosts,
            pending,
        }
    }

    fn approved_key(&self, role: Role, name: &DeviceName) -> Option<&PublicKey> {
        let approved = match role {
            Role::Viewer => &self.viewers,
            Role::Host => &self.hosts,
        };
        approved
            .iter()
            .find(|device| device.name == *name)
            .map(|device| &device.key)
    }

    fn approved_mut(&mut self, role: Role) -> &mut Vec<ApprovedDevice> {
        match role {
            Role::Viewer => &mut self.viewers,
            Role::Host => &mut self.hosts,
        }
    }
}

impl RequestLine {
    pub(super) fn parse_all(bytes: &[u8]) -> Result<Vec<Self>, serde_json::Error> {
        let lines = without_torn_line(bytes)
            .split_inclusive(|byte| *byte == b'\n')
            .map(serde_json::from_slice)
            .collect::<Result<Vec<Self>, _>>()?;
        if !lines.is_sorted_by_key(|line| line.generation) {
            return Err(Error::custom("a request is older than the one before it"));
        }
        Ok(lines)
    }
}

pub(super) fn without_torn_line(bytes: &[u8]) -> &[u8] {
    let newline = bytes.iter().rposition(|byte| *byte == b'\n');
    let last_line = newline.map_or(0, |at| at + 1);
    match serde_json::from_slice::<RequestLine>(&bytes[last_line..]) {
        Err(error) if error.is_eof() => &bytes[..last_line],
        _ => bytes,
    }
}

fn push_pending(pending: &mut Vec<PendingEntry>, entry: PendingEntry) {
    pending.retain(|old| !old.is_for(entry.role, &entry.name));
    let at = pending.partition_point(|old| old.requested_at_unix_ms <= entry.requested_at_unix_ms);
    pending.insert(at, entry);
    let excess = pending.len().saturating_sub(MAX_PENDING);
    pending.drain(..excess);
}

fn all_distinct<'a, T, K: PartialEq>(items: &'a [T], key: impl Fn(&'a T) -> K) -> bool {
    items
        .iter()
        .enumerate()
        .all(|(at, item)| items[..at].iter().all(|earlier| key(earlier) != key(item)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(number: u64) -> PendingEntry {
        PendingEntry {
            role: Role::Viewer,
            name: format!("d{number}").parse().unwrap(),
            key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g"
                .parse()
                .unwrap(),
            requested_at_unix_ms: number,
        }
    }

    #[test]
    fn an_older_request_that_is_written_late_evicts_no_newer_one() {
        let mut contents = Contents::default();
        for number in 1..=32 {
            assert!(contents.record(entry(number)));
        }
        let newest = contents.pending.clone();
        contents.record(entry(0));
        assert_eq!(contents.pending, newest);
    }
}
