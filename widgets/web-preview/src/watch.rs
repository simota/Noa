use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::cli::{
    Output, Place, ask, ask_before, console_brief, network_brief, time_left, unexpected,
};
use crate::error::{Error, ErrorCode, Result};
use crate::model::{Moment, Observed, Sight, Sought};
use crate::wire::{Reply, Request};

const LOOK_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Wanted {
    Present,
    Visible,
    Gone,
}

impl Wanted {
    fn is_met_by(self, sight: Sight) -> bool {
        match self {
            Wanted::Present => matches!(sight, Sight::Hidden | Sight::Visible),
            Wanted::Visible => sight == Sight::Visible,
            Wanted::Gone => matches!(sight, Sight::Absent | Sight::Hidden),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Until {
    pub sought: Sought,
    pub wanted: Wanted,
    pub limit: Duration,
}

pub(crate) enum End {
    Met,
    TimedOut,
    Interrupted(Error),
}

pub(crate) struct Waited {
    pub end: End,
    elapsed: Duration,
}

impl Until {
    pub(crate) fn is_met(&self, place: &Place, deadline: Instant) -> Result<bool> {
        let sought = self.sought.clone();
        match ask_before(place, &Request::Probe { sought }, deadline)? {
            Reply::Sight(sight) => Ok(self.wanted.is_met_by(sight)),
            _ => Err(unexpected()),
        }
    }

    pub(crate) fn wait(&self, place: &Place) -> Waited {
        let started = Instant::now();
        let deadline = started + self.limit;
        let end = loop {
            let looked = self.is_met(place, deadline);
            let is_over = Instant::now() >= deadline;
            match looked {
                Ok(true) => break End::Met,
                _ if is_over => break End::TimedOut,
                Err(error) if error.code != ErrorCode::Timeout => break End::Interrupted(error),
                _ => thread::sleep(LOOK_INTERVAL.min(time_left(deadline))),
            }
        };
        Waited {
            end,
            elapsed: started.elapsed(),
        }
    }
}

impl Waited {
    pub(crate) fn json(&self) -> Value {
        let mut waited = json!({
            "state": match self.end {
                End::Met => "matched",
                End::TimedOut => "timed_out",
                End::Interrupted(_) => "interrupted",
            },
            "elapsed_ms": self.elapsed.as_millis() as u64,
        });
        if let End::Interrupted(error) = &self.end {
            waited["reason"] = json!(error.code);
        }
        waited
    }

    pub(crate) fn observed_until(&self) -> &'static str {
        match self.end {
            End::Met => "condition_met",
            End::TimedOut => "timed_out",
            End::Interrupted(_) => "interrupted",
        }
    }
}

pub(crate) fn dropped_before(place: &Place, of: impl Fn(&Observed) -> u64) -> Option<u64> {
    let since = Moment::default();
    let observe = Request::Observe {
        since,
        with_entries: false,
    };
    match ask(place, &observe) {
        Ok(Reply::Observed(observed)) => Some(of(&observed)),
        _ => None,
    }
}

pub(crate) fn add_what_happened(
    output: &mut Output,
    place: &Place,
    since: Moment,
    until: &str,
    is_reported: bool,
) {
    let observe = Request::Observe {
        since,
        with_entries: is_reported,
    };
    let Ok(Reply::Observed(observed)) = ask(place, &observe) else {
        output.result["observed"] = Value::Null;
        return;
    };
    output.result["observed"] = json!({
        "until": until,
        "errors_so_far": observed.errors,
        "failed_requests_so_far": observed.failed_requests,
        "aborted_requests": observed.aborted_requests,
        "pending_requests": observed.pending_requests,
        "history_gap": observed.history_gap,
    });
    if !observed.dialogs.is_empty() {
        output.page["dialogs"] = json!(observed.dialogs);
    }
    if is_reported {
        output.page["console"] = console_brief(&observed.console);
        output.page["network"] = network_brief(&observed.network);
    }
}
