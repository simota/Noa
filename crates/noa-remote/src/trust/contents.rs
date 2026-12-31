use serde::de::Error;
use serde::{Deserialize, Serialize};

use super::{Access, ApprovedDevice, Listing, PendingDevice, Role};
use crate::device::{DeviceName, PublicKey};

pub(super) const VERSION: u32 = 1;
const MAX_PENDING: usize = 32;

#[derive(Deserialize)]
pub(super) struct Header {
    pub(super) version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Contents {
    version: u32,
    viewers: Vec<ApprovedDevice>,
    hosts: Vec<ApprovedDevice>,
    pending: Vec<PendingDevice>,
}

impl Default for Contents {
    fn default() -> Self {
        Self {
            version: VERSION,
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
            && all_distinct(&contents.pending, |request| (request.role, &request.name));
        if !names_are_unique {
            return Err(Error::custom("a list names one device twice"));
        }
        if contents.pending.len() > MAX_PENDING {
            return Err(Error::custom("more than 32 devices are pending"));
        }
        Ok(contents)
    }

    pub(super) fn access(&self, role: Role, name: &DeviceName, key: &PublicKey) -> Access {
        match self.approved_key(role, name) {
            Some(approved) if approved == key => Access::Approved,
            Some(_) => Access::KeyChanged,
            None => Access::Pending,
        }
    }

    pub(super) fn record_request(
        &mut self,
        role: Role,
        name: &DeviceName,
        key: &PublicKey,
        requested_at_unix_ms: u64,
    ) -> bool {
        let earlier = self.pending_at(role, name);
        if earlier.is_some_and(|at| self.pending[at].key == *key) {
            return false;
        }
        let earlier = earlier.map(|at| self.pending.remove(at));
        self.pending.push(PendingDevice {
            role,
            name: name.clone(),
            key: key.clone(),
            previously_approved: self
                .approved_key(role, name)
                .map(PublicKey::fingerprint)
                .or_else(|| earlier?.previously_approved),
            requested_at_unix_ms,
        });
        if self.pending.len() > MAX_PENDING {
            self.pending.remove(0);
        }
        true
    }

    pub(super) fn take_pending(&mut self, role: Role, name: &DeviceName) -> Option<PublicKey> {
        let at = self.pending_at(role, name)?;
        Some(self.pending.remove(at).key)
    }

    pub(super) fn approve(&mut self, role: Role, device: ApprovedDevice) {
        self.take_approved(role, &device.name);
        self.approved_mut(role).push(device);
    }

    pub(super) fn take_approved(&mut self, role: Role, name: &DeviceName) -> Option<PublicKey> {
        let approved = self.approved_mut(role);
        let at = approved.iter().position(|device| device.name == *name)?;
        Some(approved.remove(at).key)
    }

    pub(super) fn into_listing(self) -> Listing {
        Listing {
            viewers: self.viewers,
            hosts: self.hosts,
            pending: self.pending,
        }
    }

    fn pending_at(&self, role: Role, name: &DeviceName) -> Option<usize> {
        self.pending
            .iter()
            .position(|request| request.role == role && request.name == *name)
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

fn all_distinct<'a, T, K: PartialEq>(items: &'a [T], key: impl Fn(&'a T) -> K) -> bool {
    items
        .iter()
        .enumerate()
        .all(|(at, item)| items[..at].iter().all(|earlier| key(earlier) != key(item)))
}
