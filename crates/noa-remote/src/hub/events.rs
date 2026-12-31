use std::io::{self, Read, Write};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::wire::DialId;
use super::{Doing, HubError};
use crate::device::{DeviceName, PublicKey, UserName};

const QUEUED_EVENTS: usize = 64;
const FLUSH_TIME: Duration = Duration::from_secs(1);

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
pub(crate) enum Event {
    Registered,
    Dial {
        id: DialId,
        from: DeviceName,
        key: PublicKey,
    },
    Replaced,
    Devices {
        devices: Vec<ListedDevice>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ListedDevice {
    pub(crate) device: DeviceName,
    pub(crate) key: PublicKey,
    pub(crate) user: UserName,
    pub(crate) online: bool,
}

pub(super) enum End {
    StdinClosed,
    Replaced,
    Failed(HubError),
}

enum Queued {
    Event(Event),
    Flush(SyncSender<()>),
}

#[derive(Clone)]
pub(super) struct Events(SyncSender<Queued>);

impl Events {
    pub(super) fn start(end: Sender<End>) -> Self {
        let (events, queue) = mpsc::sync_channel(QUEUED_EVENTS);
        thread::spawn(move || {
            if let Err(error) = print(&queue).doing("cannot write to stdout") {
                let _ = end.send(End::Failed(error));
            }
        });
        Self(events)
    }

    #[must_use = "an event is not queued while the reader of stdout stalls"]
    pub(super) fn send(&self, event: Event) -> bool {
        self.0.try_send(Queued::Event(event)).is_ok()
    }

    pub(super) fn flush(&self) {
        let (flushed, wait) = mpsc::sync_channel(1);
        if self.0.try_send(Queued::Flush(flushed)).is_ok() {
            let _ = wait.recv_timeout(FLUSH_TIME);
        }
    }
}

fn print(queue: &Receiver<Queued>) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    for queued in queue {
        match queued {
            Queued::Event(event) => {
                serde_json::to_writer(&mut stdout, &event)?;
                stdout.write_all(b"\n")?;
                stdout.flush()?;
            }
            Queued::Flush(flushed) => {
                let _ = flushed.send(());
            }
        }
    }
    Ok(())
}

pub(super) fn watch_stdin(end: Sender<End>) {
    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut ignored = [0; 1024];
        let closed = loop {
            match stdin.read(&mut ignored) {
                Ok(0) => break End::StdinClosed,
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(source) => {
                    break End::Failed(HubError::Io {
                        doing: "cannot read stdin",
                        source,
                    });
                }
            }
        };
        let _ = end.send(closed);
    });
}
