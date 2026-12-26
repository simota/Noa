use crate::error::Result;
use crate::model::{FrameMeta, SessionView};
use crate::wire::{Reply, Request};

#[derive(Clone, Debug, PartialEq)]
pub enum LinkEvent {
    Connected,
    Session(Box<SessionView>),
    Frame(FrameMeta, Vec<u8>),
    Reply { id: u64, result: Result<Reply> },
    Lost { reason: String },
}

pub trait HostLink {
    fn request(&self, request: Request) -> u64;
    fn frame_taken(&self, seq: u64);
    fn poll(&self) -> Vec<LinkEvent>;
    fn reconnect(&self);
}
