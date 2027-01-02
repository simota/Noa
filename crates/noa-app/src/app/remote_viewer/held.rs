use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use noa_remote::device::DeviceName;
use noa_remote::viewer::Reason;

use super::{LinkNow, SharedLink};

struct Held {
    users: usize,
    unused_until: Option<Instant>,
    link: Arc<SharedLink>,
    is_connected: bool,
}

#[derive(Default)]
pub(super) struct HeldLinks(HashMap<DeviceName, Held>);

impl HeldLinks {
    pub(super) fn hold(&mut self, name: DeviceName, link: Arc<SharedLink>) {
        let held = self.0.entry(name).or_insert_with(|| Held {
            users: 0,
            unused_until: None,
            link: Arc::clone(&link),
            is_connected: false,
        });
        held.users += 1;
        held.unused_until = None;
        let now = held.link.0.lock().now.clone();
        link.set(now);
        held.link = link;
    }

    pub(super) fn release(&mut self, name: &DeviceName, unused_until: Instant) {
        if let Some(held) = self.0.get_mut(name) {
            held.users -= 1;
            if held.users == 0 {
                held.unused_until = Some(unused_until);
            }
        }
    }

    pub(super) fn next_end(&self) -> Option<Instant> {
        self.0.values().filter_map(|held| held.unused_until).min()
    }

    pub(super) fn take_ended(&mut self, now: Instant) -> Vec<DeviceName> {
        let has_ended = |held: &mut Held| held.unused_until.is_some_and(|until| until <= now);
        self.0
            .extract_if(|_, held| has_ended(held))
            .map(|(name, _)| name)
            .collect()
    }

    pub(super) fn connect(
        &mut self,
        mut connect: impl FnMut(&DeviceName) -> Result<LinkNow, Reason>,
    ) {
        for (name, held) in &mut self.0 {
            if held.users > 0 && !held.is_connected {
                let link = connect(name);
                held.is_connected = link.is_ok();
                held.link.set(link.unwrap_or_else(LinkNow::Down));
            }
        }
    }

    pub(super) fn set_connected(&mut self, name: &DeviceName, link: impl FnOnce() -> LinkNow) {
        if let Some(held) = self.0.get(name).filter(|held| held.is_connected) {
            held.link.set(link());
        }
    }

    pub(super) fn set_all(&mut self, link: &LinkNow) {
        for held in self.0.values_mut() {
            held.is_connected = false;
            held.link.set(link.clone());
        }
    }
}
