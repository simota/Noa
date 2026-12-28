use std::collections::VecDeque;
use std::path::PathBuf;

use serde::Deserialize;

use super::devtools::{short, shown_title};
use crate::error::Result;
use crate::keys;
use crate::limits::{MAX_HANDED_STEPS, MAX_NAME_CHARS, MAX_STEPS, MAX_TEXT_CHARS};
use crate::model::{Moment, Viewport};
use crate::review::Speaker;
use crate::steps::{
    Deed, Obstacle, Progress, Replay, ReplayState, Span, Step, StepElement, StepOutcome, Steps,
    StepsGlance, Trail, chosen, run_of,
};
use crate::wire::{Button, KeyPress};

const MOST_CLICKS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Click,
    Enter,
    Choose,
    Press,
    Upload,
    Drag,
    Drop,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Heard {
    deed: Kind,
    element: Option<StepElement>,
    obstacle: Option<Obstacle>,
    #[serde(default)]
    button: u8,
    #[serde(default)]
    count: u32,
    #[serde(default)]
    spot: Option<(f64, f64)>,
    #[serde(default)]
    text: String,
    #[serde(default)]
    breaks_line: bool,
    #[serde(default)]
    key: String,
    #[serde(default)]
    option: String,
    #[serde(default)]
    choice: usize,
    #[serde(default)]
    is_unchanged: bool,
    #[serde(default)]
    files: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Hands {
    pub by: Option<Speaker>,
    pub accept_dialog: Option<String>,
    pub files: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum How {
    Open(String),
    Reload(String),
    Back,
    Forward,
    Click {
        selector: String,
        spot: Option<(f64, f64)>,
        button: Button,
        count: u32,
        accept_dialog: Option<String>,
    },
    Enter {
        selector: String,
        text: String,
    },
    Choose {
        selector: String,
        choice: usize,
        option: String,
    },
    Press {
        selector: Option<String>,
        key: KeyPress,
        times: u32,
    },
    Upload {
        selector: String,
        files: Vec<PathBuf>,
    },
    Never(Obstacle),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Echo {
    Click(String),
    Press(Option<String>),
    Choice(String),
}

pub(super) struct Place {
    pub url: String,
    pub shown_url: String,
    pub viewport: Viewport,
    pub now: Moment,
}

struct Kept {
    step: Step,
    how: How,
    since: Moment,
    is_open: bool,
}

#[derive(Default)]
pub(super) struct StepBook {
    kept: VecDeque<Kept>,
    newest: u64,
    revision: u64,
    is_cut_off: bool,
    pub replay: Option<Replay>,
    replays: u64,
    echoes: Option<Vec<Echo>>,
}

fn cleaned(element: StepElement) -> StepElement {
    StepElement {
        role: short(&element.role, MAX_NAME_CHARS),
        name: short(&shown_title(&element.name), MAX_NAME_CHARS),
        tag: short(&element.tag, MAX_NAME_CHARS),
        selector: element.selector,
    }
}

fn understood(heard: Heard, hands: &Hands) -> (Deed, How) {
    let Heard {
        deed,
        element,
        obstacle,
        button,
        count,
        spot,
        text,
        key,
        option,
        choice,
        files,
        ..
    } = heard;
    let selector = element.map(|element| element.selector);
    let is_reachable = |selector: &Option<String>| {
        selector
            .as_ref()
            .is_none_or(|selector| selector.chars().count() <= MAX_TEXT_CHARS)
    };
    let obstacle = obstacle.or((!is_reachable(&selector)).then_some(Obstacle::TooLong));
    let place = selector.clone().unwrap_or_default();
    let (deed, how) = match deed {
        Kind::Click => {
            let button = match button {
                1 => Button::Middle,
                2 => Button::Right,
                _ => Button::Left,
            };
            let count = count.clamp(1, MOST_CLICKS);
            let how = How::Click {
                selector: place,
                spot,
                button,
                count,
                accept_dialog: hands.accept_dialog.clone(),
            };
            (Deed::Click { button, count }, how)
        }
        Kind::Enter => {
            let how = How::Enter {
                selector: place,
                text,
            };
            (Deed::Enter, how)
        }
        Kind::Choose => {
            let option = short(&shown_title(&option), MAX_NAME_CHARS);
            let how = How::Choose {
                selector: place,
                choice,
                option: option.clone(),
            };
            (Deed::Choose { option }, how)
        }
        Kind::Press => {
            let how = match keys::parse(&key) {
                Some(key) => How::Press {
                    selector,
                    key,
                    times: 1,
                },
                None => How::Never(Obstacle::Key),
            };
            let key = short(&key, MAX_NAME_CHARS);
            (Deed::Press { key, times: 1 }, how)
        }
        Kind::Upload => {
            let how = if hands.files.len() == files {
                How::Upload {
                    selector: place,
                    files: hands.files.clone(),
                }
            } else {
                How::Never(Obstacle::Files)
            };
            (Deed::Upload { files }, how)
        }
        Kind::Drag => (Deed::Drag, How::Never(Obstacle::Gesture)),
        Kind::Drop => (Deed::Drop, How::Never(Obstacle::Gesture)),
    };
    (deed, obstacle.map_or(how, How::Never))
}

impl Heard {
    fn echo(&self) -> Option<Echo> {
        let selector = self
            .element
            .as_ref()
            .map(|element| element.selector.clone());
        match self.deed {
            Kind::Click => selector.map(Echo::Click),
            Kind::Press => Some(Echo::Press(selector)),
            Kind::Choose => {
                let option = short(&shown_title(&self.option), MAX_NAME_CHARS);
                Some(Echo::Choice(option))
            }
            Kind::Enter | Kind::Upload | Kind::Drag | Kind::Drop => None,
        }
    }
}

impl StepBook {
    pub fn hear(&mut self, heard: Heard, hands: &Hands, place: Place) {
        if let Some(echoes) = &mut self.echoes {
            echoes.extend(heard.echo());
            return;
        }
        if heard.is_unchanged {
            return;
        }
        let by = hands.by.unwrap_or(Speaker::Person);
        let element = heard.element.clone().map(cleaned);
        let breaks_line = heard.breaks_line;
        let (deed, how) = understood(heard, hands);
        if breaks_line {
            self.take_back_the_enter_that_broke_a_line(&element);
        }
        if self.goes_on_with_the_last(by, &deed, &element, &how) {
            return;
        }
        if self.kept.is_empty() || std::mem::take(&mut self.is_cut_off) {
            let how = How::Open(place.url.clone());
            self.keep(by, Deed::Open, None, how, &place);
        }
        self.keep(by, deed, element, how, &place);
    }

    pub fn add(&mut self, by: Speaker, deed: Deed, how: How, place: Place) {
        if self.echoes.is_none() {
            self.is_cut_off = false;
            self.keep(by, deed, None, how, &place);
        }
    }

    fn keep(
        &mut self,
        by: Speaker,
        deed: Deed,
        element: Option<StepElement>,
        how: How,
        place: &Place,
    ) {
        self.close_the_last();
        self.newest += 1;
        self.revision += 1;
        if self.kept.len() == MAX_STEPS {
            self.kept.pop_front();
        }
        let obstacle = match how {
            How::Never(obstacle) => Some(obstacle),
            _ => None,
        };
        self.kept.push_back(Kept {
            step: Step {
                seq: self.newest,
                by,
                deed,
                element,
                url: place.shown_url.clone(),
                viewport: place.viewport,
                outcome: StepOutcome::default(),
                obstacle,
            },
            how,
            since: place.now,
            is_open: true,
        });
    }

    fn open_step(&mut self) -> Option<&mut Kept> {
        self.kept.back_mut().filter(|kept| kept.is_open)
    }

    fn take_back_the_enter_that_broke_a_line(&mut self, element: &Option<StepElement>) {
        let is_it = self.open_step().is_some_and(|last| {
            let is_enter =
                matches!(&last.step.deed, Deed::Press { key, times: 1 } if key.ends_with("Enter"));
            is_enter && last.step.element == *element
        });
        if is_it {
            self.kept.pop_back();
            self.newest -= 1;
            self.revision += 1;
            if let Some(before) = self.kept.back_mut() {
                before.is_open = true;
            }
        }
    }

    fn goes_on_with_the_last(
        &mut self,
        by: Speaker,
        deed: &Deed,
        element: &Option<StepElement>,
        how: &How,
    ) -> bool {
        let Some(last) = self.open_step() else {
            return false;
        };
        let selector = |element: &Option<StepElement>| element.as_ref().map(|e| e.selector.clone());
        if last.step.by != by || selector(&last.step.element) != selector(element) {
            return false;
        }
        match (&mut last.step.deed, deed) {
            (Deed::Enter, Deed::Enter) => {
                if last.how == *how {
                    return true;
                }
                last.how = how.clone();
                last.step.obstacle = match how {
                    How::Never(obstacle) => Some(*obstacle),
                    _ => None,
                };
            }
            (
                Deed::Click { button, count },
                Deed::Click {
                    button: next,
                    count: grown,
                },
            ) if button == next && *grown == *count + 1 => {
                *count = *grown;
                if let How::Click { count, .. } = &mut last.how {
                    *count = *grown;
                }
            }
            (Deed::Press { key, times }, Deed::Press { key: next, .. }) if key == next => {
                *times += 1;
                if let How::Press { times, .. } = &mut last.how {
                    *times += 1;
                }
            }
            _ => return false,
        }
        self.revision += 1;
        true
    }

    pub fn moment_of_the_open_step(&self) -> Option<Moment> {
        let last = self.kept.back().filter(|kept| kept.is_open)?;
        Some(last.since)
    }

    pub fn see(&mut self, errors: usize, failed_requests: usize, shown_url: &str) {
        let Some(last) = self.open_step() else {
            return;
        };
        let is_elsewhere = last.step.url != shown_url;
        let outcome = StepOutcome {
            errors,
            failed_requests,
            led_to: is_elsewhere.then(|| shown_url.to_owned()),
        };
        if last.step.outcome != outcome {
            last.step.outcome = outcome;
            self.revision += 1;
        }
    }

    fn close_the_last(&mut self) {
        if let Some(last) = self.kept.back_mut() {
            last.is_open = false;
        }
    }

    pub fn clear(&mut self) {
        self.kept.clear();
        self.replay = None;
        self.revision += 1;
    }

    fn steps(&self) -> Vec<Step> {
        self.kept.iter().map(|kept| kept.step.clone()).collect()
    }

    pub fn listed(&self) -> Steps {
        let steps = self.steps();
        Steps {
            run: run_of(&steps),
            steps,
            replay: self.replay.clone(),
        }
    }

    pub fn glance(&self) -> StepsGlance {
        let replaying = self.replay.as_ref().filter(|_| self.is_replaying());
        StepsGlance {
            revision: self.revision,
            replaying: replaying.map(|replay| Progress {
                done: replay.steps.len(),
                of: self.within(replay.span).count(),
            }),
        }
    }

    pub fn trail(&self, tab: u64) -> Option<Trail> {
        let steps = self.steps();
        let span = run_of(&steps)?;
        let is_in_it = |step: &Step| (span.from..=span.to).contains(&step.seq);
        let steps: Vec<Step> = steps.into_iter().filter(is_in_it).collect();
        let first = steps.len().saturating_sub(MAX_HANDED_STEPS);
        Some(Trail {
            tab,
            span,
            steps: steps[first..].to_vec(),
        })
    }

    fn within(&self, span: Span) -> impl Iterator<Item = &Kept> {
        self.kept
            .iter()
            .filter(move |kept| (span.from..=span.to).contains(&kept.step.seq))
    }

    pub fn is_replaying(&self) -> bool {
        self.echoes.is_some()
    }

    pub fn begin_a_replay(
        &mut self,
        by: Speaker,
        from: Option<u64>,
        to: Option<u64>,
    ) -> Result<Vec<(Step, How)>> {
        let span = chosen(&self.steps(), from, to)?;
        self.close_the_last();
        self.echoes = Some(Vec::new());
        self.replays += 1;
        self.revision += 1;
        self.replay = Some(Replay {
            number: self.replays,
            by,
            span,
            state: ReplayState::Running,
            steps: Vec::new(),
        });
        let to_do = self.within(span);
        Ok(to_do.map(|k| (k.step.clone(), k.how.clone())).collect())
    }

    pub fn take_the_echoes(&mut self) -> Vec<Echo> {
        self.echoes.as_mut().map(std::mem::take).unwrap_or_default()
    }

    pub fn change_the_replay(&mut self, change: impl FnOnce(&mut Replay)) {
        if let Some(replay) = &mut self.replay {
            change(replay);
            self.revision += 1;
        }
    }

    pub fn end_the_replay(&mut self, state: ReplayState) {
        let is_whole = state == ReplayState::Done;
        let reached = self.replay.as_ref().map(|replay| replay.span.to);
        self.is_cut_off = !(is_whole && reached == Some(self.newest));
        self.echoes = None;
        self.change_the_replay(|replay| replay.state = state);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const URL: &str = "http://localhost:3000/";

    fn place() -> Place {
        Place {
            url: URL.into(),
            shown_url: URL.into(),
            viewport: Viewport::DESKTOP,
            now: Moment {
                console: 0,
                network: 0,
                documents: 0,
            },
        }
    }

    fn hands(by: Speaker) -> Hands {
        Hands {
            by: Some(by),
            ..Hands::default()
        }
    }

    fn hear(book: &mut StepBook, by: Speaker, deed: &str, selector: &str, more: Value) {
        let mut heard = json!({
            "deed": deed,
            "element": {"role": "textbox", "name": "n", "tag": "input", "selector": selector},
            "obstacle": null,
        });
        for (name, value) in more.as_object().unwrap() {
            heard[name] = value.clone();
        }
        book.hear(serde_json::from_value(heard).unwrap(), &hands(by), place());
    }

    fn kinds(book: &StepBook) -> Vec<String> {
        let steps = book.steps();
        steps.iter().map(|step| step.deed.told()).collect()
    }

    #[test]
    fn typing_in_one_field_is_one_step_with_the_last_text() {
        let mut book = StepBook::default();
        for text in ["n", "no", "noa"] {
            hear(
                &mut book,
                Speaker::Person,
                "enter",
                "#a",
                json!({"text": text}),
            );
        }
        hear(
            &mut book,
            Speaker::Agent,
            "enter",
            "#a",
            json!({"text": "x"}),
        );
        hear(
            &mut book,
            Speaker::Agent,
            "enter",
            "#b",
            json!({"text": "y"}),
        );
        assert_eq!(kinds(&book), ["開く", "入力", "入力", "入力"]);
        let How::Enter { text, .. } = &book.kept[1].how else {
            panic!("{:?}", book.kept[1].how)
        };
        assert_eq!(text, "noa");
        let listed = serde_json::to_string(&book.listed()).unwrap();
        assert!(!listed.contains("noa"), "{listed}");
    }

    #[test]
    fn a_double_click_and_a_repeated_key_are_one_step_each() {
        let mut book = StepBook::default();
        for count in [1, 2, 1] {
            hear(
                &mut book,
                Speaker::Person,
                "click",
                "#a",
                json!({"count": count}),
            );
        }
        for _ in 0..3 {
            hear(
                &mut book,
                Speaker::Person,
                "press",
                "#a",
                json!({"key": "Tab"}),
            );
        }
        let told = ["開く", "ダブルクリック", "クリック", "Tab キー ×3"];
        assert_eq!(kinds(&book), told);
    }

    #[test]
    fn a_secret_stays_a_secret_although_the_field_shows_it_later() {
        let mut book = StepBook::default();
        let secret = json!({"obstacle": "secret"});
        hear(&mut book, Speaker::Person, "enter", "#a", secret);
        assert_eq!(book.kept[1].how, How::Never(Obstacle::Secret));
        assert_eq!(book.steps()[1].obstacle, Some(Obstacle::Secret));
    }

    #[test]
    fn only_the_newest_steps_are_kept_and_their_numbers_go_on() {
        let mut book = StepBook::default();
        for number in 0..MAX_STEPS + 5 {
            let selector = format!("#field{number}");
            hear(&mut book, Speaker::Person, "click", &selector, json!({}));
        }
        let steps = book.steps();
        assert_eq!(steps.len(), MAX_STEPS);
        assert_eq!(steps.last().unwrap().seq, MAX_STEPS as u64 + 6);
        assert_eq!(book.listed().run, None);
        assert!(book.trail(1).is_none());
        let refused = book.begin_a_replay(Speaker::Agent, None, None);
        assert!(refused.is_err() && !book.is_replaying());
    }

    #[test]
    fn a_run_goes_from_the_last_open_that_something_follows() {
        let mut book = StepBook::default();
        let open = |book: &mut StepBook| {
            book.add(Speaker::Agent, Deed::Open, How::Open(URL.into()), place());
        };
        open(&mut book);
        hear(&mut book, Speaker::Person, "click", "#a", json!({}));
        open(&mut book);
        assert_eq!(book.listed().run, Some(Span { from: 1, to: 2 }));
        hear(&mut book, Speaker::Person, "click", "#b", json!({}));
        assert_eq!(book.listed().run, Some(Span { from: 3, to: 4 }));
    }

    #[test]
    fn what_a_replay_does_is_no_new_step() {
        let mut book = StepBook::default();
        hear(&mut book, Speaker::Person, "click", "#a", json!({}));
        let to_do = book.begin_a_replay(Speaker::Agent, None, None).unwrap();
        assert_eq!(to_do.len(), 2);
        hear(&mut book, Speaker::Agent, "click", "#a", json!({}));
        assert_eq!(book.steps().len(), 2);
        assert_eq!(book.take_the_echoes(), [Echo::Click("#a".into())]);
        book.end_the_replay(ReplayState::Done);
        hear(&mut book, Speaker::Person, "click", "#b", json!({}));
        assert_eq!(kinds(&book), ["開く", "クリック", "クリック"]);
    }

    #[test]
    fn a_step_after_a_replay_that_stopped_begins_a_run_of_its_own() {
        let mut book = StepBook::default();
        hear(&mut book, Speaker::Person, "click", "#a", json!({}));
        book.begin_a_replay(Speaker::Agent, None, None).unwrap();
        book.end_the_replay(ReplayState::Stopped {
            at: 2,
            go_on_from: Some(2),
            reason: crate::error::Error::new(crate::error::ErrorCode::NotFound, "理由"),
        });
        hear(&mut book, Speaker::Person, "click", "#b", json!({}));
        assert_eq!(kinds(&book), ["開く", "クリック", "開く", "クリック"]);
    }

    #[test]
    fn an_outcome_belongs_to_the_last_step_until_the_next() {
        let mut book = StepBook::default();
        hear(&mut book, Speaker::Person, "click", "#a", json!({}));
        let before = book.glance().revision;
        book.see(1, 2, "http://localhost:3000/next");
        assert!(book.glance().revision > before);
        hear(&mut book, Speaker::Person, "click", "#b", json!({}));
        book.see(0, 0, URL);
        let outcomes: Vec<_> = book.steps().into_iter().map(|step| step.outcome).collect();
        assert_eq!((outcomes[1].errors, outcomes[1].failed_requests), (1, 2));
        let led_to = outcomes[1].led_to.as_deref();
        assert_eq!(led_to, Some("http://localhost:3000/next"));
        assert_eq!(outcomes[2], StepOutcome::default());
    }
}
