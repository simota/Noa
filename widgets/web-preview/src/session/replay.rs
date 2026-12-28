use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use super::Answer;
use super::host::State;
use super::steps::{Echo, How};
use crate::error::{Error, ErrorCode, Result};
use crate::keys;
use crate::model::{Load, Moment, Target};
use crate::review::Speaker;
use crate::steps::{ReplayState, Replayed, Step, StepOutcome};
use crate::wire::{HistoryStep, Reply, Request, UploadTo};

const TIME_TO_APPEAR: Duration = Duration::from_secs(5);
const LOOK_AGAIN_AFTER: Duration = Duration::from_millis(100);
const QUIET: Duration = Duration::from_millis(200);
const QUIET_AT_THE_END: Duration = Duration::from_millis(500);
const REQUESTS_TAKE_AT_MOST: Duration = Duration::from_secs(2);
const A_LOAD_TAKES_AT_MOST: Duration = Duration::from_secs(10);

struct Settling {
    begun: Instant,
    quiet_since: Instant,
    seen: Moment,
}

struct Current {
    step: Step,
    how: How,
    orders: VecDeque<Request>,
    answered: Option<Receiver<Result<Answer>>>,
    has_acted: bool,
    since: Moment,
    begun: Instant,
    look_again_at: Instant,
    settling: Option<Settling>,
}

pub(super) struct Course {
    to_do: VecDeque<(Step, How)>,
    current: Option<Current>,
    is_first: bool,
}

fn key(name: &str) -> Request {
    let key = keys::parse(name).expect("a key that is known");
    Request::Press { key }
}

fn orders_for(how: &How, is_first: bool) -> VecDeque<Request> {
    let open = |url: &str| Request::Open {
        url: url.to_owned(),
        viewport: None,
    };
    let history = |step| Request::History { step };
    match how {
        How::Open(url) => [open(url)].into(),
        How::Reload(url) if is_first => [open(url)].into(),
        How::Reload(_) => [history(HistoryStep::Reload)].into(),
        How::Back => [history(HistoryStep::Back)].into(),
        How::Forward => [history(HistoryStep::Forward)].into(),
        How::Click {
            selector,
            spot,
            button,
            count,
            accept_dialog,
        } => {
            let selector = selector.clone();
            let target = match *spot {
                Some((x, y)) => Target::Spot { selector, x, y },
                None => Target::Selector(selector),
            };
            let click = Request::Click {
                target,
                button: *button,
                count: *count,
                accept_dialog: accept_dialog.clone(),
            };
            [click].into()
        }
        How::Enter { selector, text } => [Request::Type {
            text: text.clone(),
            target: Some(Target::Selector(selector.clone())),
            submit: false,
            clear: true,
        }]
        .into(),
        How::Choose {
            selector, choice, ..
        } => {
            let click = Request::Click {
                target: Target::Selector(selector.clone()),
                button: crate::wire::Button::Left,
                count: 1,
                accept_dialog: None,
            };
            let down = std::iter::repeat_with(|| key("ArrowDown")).take(*choice);
            [click, key("Home")]
                .into_iter()
                .chain(down)
                .chain([key("Enter")])
                .collect()
        }
        How::Press { key, times, .. } => {
            let press = || Request::Press { key: key.clone() };
            std::iter::repeat_with(press)
                .take(*times as usize)
                .collect()
        }
        How::Upload { selector, files } => [Request::Upload {
            to: UploadTo::Element(selector.clone()),
            files: files.clone(),
        }]
        .into(),
        How::Never(_) => VecDeque::new(),
    }
}

fn is_nothing_done(error: &Error) -> bool {
    matches!(
        error.code,
        ErrorCode::NotFound | ErrorCode::Conflict | ErrorCode::Covered
    )
}

fn covered(by: &str) -> Error {
    Error::new(
        ErrorCode::Covered,
        format!("別の要素に覆われているため、押せません: {by}"),
    )
}

fn unlike(what: &str) -> Error {
    Error::new(
        ErrorCode::ConditionUnmet,
        format!("{what}。ページが記録したときと違います"),
    )
}

fn what_went_otherwise(how: &How, echoes: &[Echo]) -> Option<Error> {
    let clicked = |echo: &Echo| matches!(echo, Echo::Click(_));
    let pressed = |echo: &Echo| matches!(echo, Echo::Press(_));
    match how {
        How::Click { selector, .. } => {
            let is_other =
                echoes.iter().any(clicked) && !echoes.contains(&Echo::Click(selector.clone()));
            is_other.then(|| unlike("クリックが別の要素に届きました"))
        }
        How::Press { selector, .. } => {
            let is_other =
                echoes.iter().any(pressed) && !echoes.contains(&Echo::Press(selector.clone()));
            is_other.then(|| unlike("キーが別の要素に届きました"))
        }
        How::Choose { option, .. } => {
            let is_chosen = echoes.contains(&Echo::Choice(option.clone()));
            (!is_chosen).then(|| unlike(&format!("選択肢「{option}」を選べませんでした")))
        }
        _ => None,
    }
}

impl Course {
    pub fn begin(
        state: &mut State,
        by: Speaker,
        from: Option<u64>,
        to: Option<u64>,
    ) -> Result<Self> {
        let to_do = state.steps.begin_a_replay(by, from, to)?;
        Ok(Self {
            to_do: to_do.into(),
            current: None,
            is_first: true,
        })
    }

    pub fn awaits(&mut self, answered: Receiver<Result<Answer>>) {
        if let Some(current) = &mut self.current {
            current.answered = Some(answered);
        }
    }

    pub fn stop(&self, state: &mut State, reason: Error) {
        let current = self.current.as_ref().map(|current| current.step.seq);
        let next = self.to_do.front().map(|(step, _)| step.seq);
        if let Some(at) = current.or(next) {
            state.steps.end_the_replay(ReplayState::Stopped {
                at,
                go_on_from: Some(at),
                reason,
            });
        }
    }

    pub fn go_on(&mut self, state: &mut State, now: Instant) -> Option<Request> {
        if self.current.is_none() {
            self.begin_the_next(state, now);
        }
        let current = self.current.as_mut()?;
        if let Some(answered) = &current.answered {
            let answer = match answered.try_recv() {
                Ok(answer) => answer,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => Err(Error::new(
                    ErrorCode::OutcomeUnknown,
                    "操作の結果を確認できませんでした",
                )),
            };
            current.answered = None;
            let answer = answer.and_then(|answer| match answer.reply {
                Reply::Covered(cover) => Err(covered(&cover.selector)),
                _ => Ok(()),
            });
            match answer {
                Ok(()) => {
                    let done = current.orders.pop_front();
                    current.has_acted |= !matches!(done, Some(Request::SetViewport { .. }));
                }
                Err(error)
                    if !current.has_acted
                        && is_nothing_done(&error)
                        && now.duration_since(current.begun) < TIME_TO_APPEAR =>
                {
                    current.look_again_at = now + LOOK_AGAIN_AFTER;
                }
                Err(error) => {
                    self.report(state);
                    self.stop(state, error);
                    return None;
                }
            }
        }
        let current = self.current.as_mut()?;
        if let Some(order) = current.orders.front() {
            return (now >= current.look_again_at).then(|| order.clone());
        }
        self.settle(state, now);
        None
    }

    fn begin_the_next(&mut self, state: &mut State, now: Instant) {
        let Some((step, how)) = self.to_do.pop_front() else {
            return state.steps.end_the_replay(ReplayState::Done);
        };
        if let How::Never(obstacle) = how {
            let next = self.to_do.front().map(|(step, _)| step.seq);
            return state.steps.end_the_replay(ReplayState::Stopped {
                at: step.seq,
                go_on_from: next,
                reason: Error::new(ErrorCode::ConditionUnmet, obstacle.told()),
            });
        }
        let mut orders = orders_for(&how, std::mem::take(&mut self.is_first));
        if state.viewport != step.viewport {
            let viewport = step.viewport;
            orders.push_front(Request::SetViewport { viewport });
        }
        state.steps.take_the_echoes();
        self.current = Some(Current {
            step,
            how,
            orders,
            answered: None,
            has_acted: false,
            since: state.moment(),
            begun: now,
            look_again_at: now,
            settling: None,
        });
    }

    fn settle(&mut self, state: &mut State, now: Instant) {
        let is_the_last = self.to_do.is_empty();
        let Some(current) = &mut self.current else {
            return;
        };
        let seen = state.moment();
        let settling = current.settling.get_or_insert(Settling {
            begun: now,
            quiet_since: now,
            seen,
        });
        if settling.seen != seen {
            (settling.seen, settling.quiet_since) = (seen, now);
        }
        let waited = now.duration_since(settling.begun);
        let quiet = if is_the_last { QUIET_AT_THE_END } else { QUIET };
        let is_quiet = state.recorder.unfinished() == 0
            && now.duration_since(settling.quiet_since) >= quiet
            || waited >= REQUESTS_TAKE_AT_MOST;
        let is_loading = state.shown_load() == Load::Loading && waited < A_LOAD_TAKES_AT_MOST;
        if !is_quiet || is_loading {
            return;
        }
        self.report(state);
        let echoes = state.steps.take_the_echoes();
        let how = self.current.as_ref().map(|current| &current.how);
        match how.and_then(|how| what_went_otherwise(how, &echoes)) {
            Some(error) => self.stop(state, error),
            None => self.current = None,
        }
    }

    fn report(&self, state: &mut State) {
        let Some(current) = &self.current else {
            return;
        };
        let (errors, failed_requests) = state.recorder.failures_since(current.since);
        let shown = state.shown_address();
        let now = StepOutcome {
            errors,
            failed_requests,
            led_to: (shown != current.step.url).then_some(shown),
        };
        let replayed = Replayed {
            seq: current.step.seq,
            before: current.step.outcome.clone(),
            now,
        };
        state
            .steps
            .change_the_replay(|replay| replay.steps.push(replayed));
    }
}
