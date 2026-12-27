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

pub const BLANK: &str = "about:blank";

pub fn is_blank(url: &str) -> bool {
    url.strip_prefix(BLANK)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['#', '?']))
}

pub struct Order<'a> {
    pub session: Option<&'a str>,
    pub method: &'a str,
    pub params: Value,
}

pub trait Cdp: Send {
    fn send(&mut self, session: Option<&str>, method: &str, params: Value) -> Result<CallId>;
    fn send_both(&mut self, first: Order<'_>, second: Order<'_>) -> Result<[CallId; 2]> {
        let mut send = |order: Order<'_>| self.send(order.session, order.method, order.params);
        Ok([send(first)?, send(second)?])
    }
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
