use std::os::fd::OwnedFd;
use std::time::Duration;

use serde_json::Value;

use super::{CallId, Cdp, CdpSignal};
use crate::error::{Error, ErrorCode, Result};

pub struct PipeCdp;

fn unavailable() -> Error {
    Error::new(ErrorCode::Unavailable, "ブラウザとの通信は利用できません")
}

impl PipeCdp {
    pub fn new(_input: OwnedFd, _output: OwnedFd) -> Result<PipeCdp> {
        Err(unavailable())
    }
}

impl Cdp for PipeCdp {
    fn send(&mut self, _session: Option<&str>, _method: &str, _params: Value) -> Result<CallId> {
        Err(unavailable())
    }

    fn call(
        &mut self,
        _session: Option<&str>,
        _method: &str,
        _params: Value,
        _timeout: Duration,
    ) -> Result<Value> {
        Err(unavailable())
    }

    fn next(&mut self, _wait: Duration) -> Option<CdpSignal> {
        None
    }
}
