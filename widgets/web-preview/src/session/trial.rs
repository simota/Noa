use std::collections::VecDeque;

use serde_json::{Value, json};

use super::host::State;
use super::inspect::{self, Inquiry, Turn};
use super::page::{Answers, reply};
use super::page::{
    Finding, Page, Then, WhenLate, picture_in, plain, shows_the_page, shows_the_same,
};
use crate::error::{Error, ErrorCode, Result};
use crate::model::{FrozenFrame, Viewport};
use crate::proposal::{Change, Choice, Proposal, Trial, Tried};
use crate::review::{Speaker, Step};
use crate::wire::{Offered, Reply};

pub(super) struct Offer {
    pub id: u64,
    pub text: String,
    pub proposals: Vec<Proposal>,
    pub frame: FrozenFrame,
}

pub(super) struct Choosing {
    pub id: u64,
    pub changed: u64,
    pub option: usize,
    pub values: Vec<f64>,
    pub words: String,
    pub css: String,
    pub frame: FrozenFrame,
}

pub(super) enum Task {
    Offer(Offer),
    Put {
        trial: Option<Trial>,
        css: String,
        frame: Option<FrozenFrame>,
    },
    Choose(Choosing),
    Compare {
        finding: Box<Finding>,
        choice: Option<Choice>,
    },
}

enum Course {
    Each(Inquiry<Vec<inspect::Tried>>),
    Put(Inquiry<()>),
    Values(Inquiry<Vec<Option<String>>>),
}

enum Ended {
    Each(Vec<inspect::Tried>),
    Put,
    Values(Vec<Option<String>>),
}

impl Course {
    fn go_on(&mut self, answer: Option<Result<Value>>) -> Turn<Ended> {
        fn ended<T>(turn: Turn<T>, end: impl FnOnce(T) -> Ended) -> Turn<Ended> {
            match turn {
                Turn::Asks(command) => Turn::Asks(command),
                Turn::Ends(result) => Turn::Ends(result.map(end)),
            }
        }
        match self {
            Course::Each(inquiry) => ended(inquiry.go_on(answer), Ended::Each),
            Course::Put(inquiry) => ended(inquiry.go_on(answer), |()| Ended::Put),
            Course::Values(inquiry) => ended(inquiry.go_on(answer), Ended::Values),
        }
    }
}

struct Trying {
    job: u64,
    task: Task,
    course: Course,
}

/// The proposals that are put on the page of a tab, one task after the other.
#[derive(Default)]
pub(super) struct Trials {
    sheet: Option<String>,
    waiting: VecDeque<(u64, Task)>,
    trying: Option<Trying>,
    begun: u64,
}

impl Trials {
    /// How many tasks have been on the page so far.
    pub(super) fn begun(&self) -> u64 {
        self.begun
    }
}

fn refused(reason: &str) -> Error {
    Error::new(ErrorCode::InvalidRequest, reason)
}

fn moved() -> Error {
    Error::new(
        ErrorCode::Conflict,
        "ページが移動したため、案を当てられませんでした。読み込みが終わってからもう一度実行してください",
    )
}

/// What keeps a proposal from being judged by looking at the page.
fn fault_of(proposal: &Proposal, tried: &inspect::Tried) -> Option<String> {
    let sets_nothing_else = proposal.css.trim().is_empty();
    if tried.rules == 0 {
        return Some("CSS に、ブラウザが読める宣言がありません".into());
    }
    if tried.matched == 0 && tried.only_in_states == 0 && !sets_nothing_else {
        return Some("CSS のセレクタに一致する要素が、このページにありません".into());
    }
    if let Some(adjustment) = proposal.unused_adjustment(&tried.changes) {
        return Some(format!(
            "{} は css の var() でも、ページの :root でも使われていません",
            adjustment.property
        ));
    }
    let changes_something = tried.changes.iter().any(|change| change.was != change.then);
    let may_change = tried.only_in_states > 0 || tried.left_out > 0 || !proposal.adjust.is_empty();
    (!changes_something && !may_change).then(|| {
        "当てても何も変わりません。値が今と同じか、ページのより強い指定に負けています".into()
    })
}

fn changed(changes: Vec<Change>) -> Vec<Change> {
    let is_changed = |change: &Change| change.was != change.then;
    changes.into_iter().filter(is_changed).collect()
}

fn offer(state: &mut State, offer: Offer, tried: Vec<inspect::Tried>) -> Result<Reply> {
    let Offer {
        id,
        text,
        proposals,
        ..
    } = offer;
    for ((number, proposal), tried) in (1..).zip(&proposals).zip(&tried) {
        if let Some(fault) = fault_of(proposal, tried) {
            let message = format!("案 {number}「{}」: {fault}。尋ねていません", proposal.name);
            return Err(refused(&message));
        }
    }
    let mut kept = Vec::new();
    for one in tried {
        let shot = state.shots.next_id()?;
        let picture = state.store_shot(shot, "option", &picture_in(&one.picture)?.png)?;
        kept.push(Tried {
            picture,
            changes: changed(one.changes),
            only_in_states: one.only_in_states,
            left_out: one.left_out,
        });
    }
    let annotation = state.take_a_step(id, Step::Offer(text, proposals))?;
    let tried = kept;
    Ok(Reply::Offered(Box::new(Offered { annotation, tried })))
}

fn choose(state: &mut State, choosing: Choosing, tried: inspect::Tried) -> Result<Reply> {
    let picture = picture_in(&tried.picture)?;
    let shot = state.shots.next_id()?;
    let path = state.store_shot(shot, "chosen", &picture.png)?;
    let scale = f64::from(Viewport::SCALE);
    let frame = FrozenFrame {
        id: shot,
        url: state.shown_address(),
        title: state.title.clone(),
        viewport: state.viewport,
        appearance: state.appearance,
        css_width: f64::from(picture.width) / scale,
        css_height: f64::from(picture.height) / scale,
        path,
        scroll: Some(tried.scroll),
        trail: None,
    };
    let choice = Choice {
        option: Some(choosing.option),
        values: choosing.values,
        css: choosing.css,
        changes: changed(tried.changes),
        left_out: tried.left_out,
        frame: Some(frame),
    };
    let step = Step::Choose {
        changed: choosing.changed,
        choice: Box::new(choice),
        words: choosing.words,
    };
    let annotation = state.take_a_step(choosing.id, step)?;
    Ok(Reply::Annotation(Box::new(annotation)))
}

impl Page {
    pub(super) fn try_on(&mut self, state: &mut State, task: Task, answer: Answers) {
        let place = match self.reserve() {
            Ok([place]) => place,
            Err(error) => return reply(answer, Err(error)),
        };
        let job = self.begin(place, Some(answer), true, WhenLate::Timeout);
        self.trials.waiting.push_back((job, task));
        self.start_trying(state);
    }

    pub(super) fn start_trying(&mut self, state: &mut State) {
        while self.trials.trying.is_none()
            && let Some((job, task)) = self.trials.waiting.pop_front()
        {
            if self.is_wanted(job) {
                self.start_the_trial(state, job, task);
            }
            self.settle(job);
        }
    }

    fn start_the_trial(&mut self, state: &mut State, job: u64, task: Task) {
        let is_there = match &task {
            Task::Offer(offer) => {
                shows_the_same(state, &offer.frame, Speaker::Agent, "尋ねていません")
            }
            Task::Choose(choosing) => shows_the_same(
                state,
                &choosing.frame,
                Speaker::Person,
                "まだ選んでいません",
            ),
            Task::Compare { finding, .. } => super::page::may_report(state, &finding.frame),
            Task::Put {
                frame: Some(frame), ..
            } => shows_the_page(state, frame, Speaker::Person, "案を当てていません"),
            Task::Put { frame: None, .. } => Ok(()),
        };
        if let Err(error) = is_there {
            return self.finish(job, Err(error));
        }
        self.trials.begun += 1;
        let (frame, sheet) = (self.main_frame.clone(), self.trials.sheet.clone());
        let course = match &task {
            Task::Offer(offer) => {
                let sheets = offer.proposals.iter().map(|p| p.sheet(&p.values()));
                match sheets.collect::<Result<Vec<_>>>() {
                    Ok(sheets) => {
                        let scroll = offer.frame.scroll.unwrap_or_default();
                        Course::Each(inspect::try_each(frame, sheet, sheets, scroll))
                    }
                    Err(error) => return self.finish(job, Err(error)),
                }
            }
            Task::Choose(choosing) => {
                let scroll = choosing.frame.scroll.unwrap_or_default();
                let sheets = vec![choosing.css.clone()];
                Course::Each(inspect::try_each(frame, sheet, sheets, scroll))
            }
            Task::Put { css, .. } => Course::Put(inspect::put_on(frame, sheet, css.clone())),
            Task::Compare { choice, .. } => {
                let changes = choice.as_ref().map(|choice| choice.changes.clone());
                let changes = changes.unwrap_or_default();
                Course::Values(inspect::values_now(frame, sheet, changes))
            }
        };
        self.go_on_trying(state, Trying { job, task, course }, None);
    }

    fn go_on_trying(
        &mut self,
        state: &mut State,
        mut trying: Trying,
        answer: Option<Result<Value>>,
    ) {
        if let Some(Ok(answer)) = &answer
            && let Some(sheet) = answer["styleSheetId"].as_str()
        {
            self.trials.sheet = Some(sheet.to_owned());
        }
        match trying.course.go_on(answer) {
            Turn::Asks(command) => {
                let job = trying.job;
                self.trials.trying = Some(trying);
                self.gets_more_time(job);
                self.inquire(command, Some(job), Then::Try);
            }
            Turn::Ends(Ok(ended)) => self.has_tried(state, trying.job, trying.task, ended),
            Turn::Ends(Err(error)) => {
                self.take_the_trial_off(state);
                self.finish(trying.job, Err(error));
            }
        }
    }

    pub(super) fn on_trial(&mut self, state: &mut State, job: u64, answer: Result<Value>) {
        if let Some(trying) = self.trials.trying.take_if(|trying| trying.job == job)
            && self.is_wanted(job)
        {
            self.go_on_trying(state, trying, Some(answer));
        }
        self.start_trying(state);
    }

    fn has_tried(&mut self, state: &mut State, job: u64, task: Task, ended: Ended) {
        let result = match (task, ended) {
            (Task::Put { trial, .. }, Ended::Put) => {
                state.trial = trial;
                Ok(Reply::Session(Box::new(state.view())))
            }
            (Task::Offer(asked), Ended::Each(tried)) => {
                state.trial = None;
                offer(state, asked, tried)
            }
            (Task::Choose(choosing), Ended::Each(tried)) => {
                state.trial = None;
                match tried.into_iter().next() {
                    Some(tried) => choose(state, choosing, tried),
                    None => Err(moved()),
                }
            }
            (
                Task::Compare {
                    mut finding,
                    choice,
                },
                Ended::Values(now),
            ) => {
                state.trial = None;
                finding.comparison = choice
                    .filter(|choice| !choice.changes.is_empty())
                    .map(|choice| choice.compare(now));
                return self.photograph_what_was_found(job, *finding);
            }
            _ => Err(moved()),
        };
        self.finish(job, result.map(plain));
    }

    pub(super) fn take_the_trial_off(&mut self, state: &mut State) {
        if let Some(sheet) = self.trials.sheet.clone() {
            let session = self.session.clone();
            let nothing = json!({"styleSheetId": sheet, "text": ""});
            self.tell(Some(&session), "CSS.setStyleSheetText", nothing);
        }
        state.trial = None;
    }

    pub(super) fn drop_a_late_trial(&mut self, state: &mut State) {
        let job = self.trials.trying.as_ref().map(|trying| trying.job);
        if job.is_some_and(|job| !self.is_wanted(job)) {
            self.trials.trying = None;
            self.take_the_trial_off(state);
        }
        self.start_trying(state);
    }

    pub(super) fn trials_end_with_their_document(&mut self, state: &mut State) {
        self.trials.sheet = None;
        state.trial = None;
        if let Some(trying) = self.trials.trying.take() {
            self.finish(trying.job, Err(moved()));
            self.forget(trying.job);
        }
    }
}
