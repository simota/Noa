use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::error::Result;

pub mod chrome;
pub mod find;
pub mod guard;
pub mod pipe;
pub mod shared;

pub type CallId = u64;

#[derive(Clone, Debug, PartialEq)]
pub struct CdpEvent {
    pub session: Option<String>,
    pub method: String,
    pub params: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CdpSignal {
    Event(CdpEvent),
    Answer { id: CallId, result: Result<Value> },
    Closed { reason: String },
}

pub trait Cdp: Send {
    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId>;
    fn call(
        &mut self,
        session: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value>;
    fn call_all(
        &mut self,
        session: Option<&str>,
        calls: Vec<(&'static str, Value)>,
        timeout: Duration,
    ) -> Result<()> {
        calls
            .into_iter()
            .try_for_each(|(method, params)| self.call(session, method, params, timeout).map(drop))
    }
    fn next(&mut self, wait: Duration) -> Option<CdpSignal>;
    fn heard(&self) -> u64;
    fn share(&self) -> Box<dyn Cdp>;
}

pub trait BrowserProcess: Send {
    fn exited(&mut self) -> Option<String>;
    fn stop(&mut self) -> Result<()>;
}

pub struct Launched {
    pub cdp: Box<dyn Cdp>,
    pub process: Box<dyn BrowserProcess>,
    pub product: String,
}

pub trait Launcher: Send {
    fn launch(&mut self, browser: Option<&Path>) -> Result<Launched>;
}
