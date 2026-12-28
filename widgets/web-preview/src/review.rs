use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_COMMENT_CHARS, MAX_TALK};
use crate::model::{Annotation, Feedback, FrozenFrame};
use crate::proposal::{self, Choice, Comparison, Proposal};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Progress {
    #[default]
    Written,
    Handed,
    Working,
    Asked,
    Reported,
    Accepted,
}

impl Progress {
    pub fn waits_for_the_agent(self) -> bool {
        matches!(
            self,
            Progress::Written | Progress::Handed | Progress::Working
        )
    }

    pub fn waits_for_the_person(self) -> bool {
        matches!(self, Progress::Asked | Progress::Reported)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    #[default]
    Person,
    Agent,
}

/// What the person makes of an annotation that an agent has put on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Fix,
    Keep,
}

impl Decision {
    fn told(self) -> &'static str {
        match self {
            Decision::Fix => "直してください",
            Decision::Keep => "このままでよいです",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Said {
    pub by: Speaker,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct After {
    pub frame: FrozenFrame,
    pub errors: usize,
    pub failed_requests: usize,
    #[serde(default)]
    pub comparison: Option<Comparison>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub progress: Progress,
    pub talk: Vec<Said>,
    pub earlier: usize,
    pub after: Option<After>,
    pub changed: u64,
    #[serde(default)]
    pub proposals: Vec<Proposal>,
    #[serde(default)]
    pub choice: Option<Choice>,
    #[serde(default)]
    pub raised_by: Speaker,
    #[serde(default)]
    pub decision: Option<Decision>,
}

impl Review {
    /// Of an annotation of an agent. It stands as a question until the person decides on it, so that
    /// nothing an agent has written becomes work by itself.
    pub fn raised() -> Self {
        Self {
            progress: Progress::Asked,
            raised_by: Speaker::Agent,
            ..Self::default()
        }
    }

    pub fn is_raised_by_the_agent(&self) -> bool {
        self.raised_by == Speaker::Agent
    }

    pub fn awaits_a_decision(&self) -> bool {
        self.is_raised_by_the_agent()
            && self.progress == Progress::Asked
            && self.proposals.is_empty()
    }

    fn was_answered(&self) -> bool {
        self.decision.is_some()
            || self.progress == Progress::Accepted
            || self.earlier > 0
            || self.talk.iter().any(|said| said.by == Speaker::Person)
    }

    pub fn offered(&self) -> &[Proposal] {
        match self.progress {
            Progress::Asked => &self.proposals,
            _ => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub id: u64,
    pub changed: u64,
}

impl Annotation {
    pub fn seen(&self) -> Seen {
        Seen {
            id: self.id,
            changed: self.review.changed,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Start,
    Ask(String),
    Offer(String, Vec<Proposal>),
    Choose {
        changed: u64,
        choice: Box<Choice>,
        words: String,
    },
    Report(String, Option<Box<After>>),
    Reply(String),
    Accept {
        changed: u64,
    },
    Decide {
        changed: u64,
        decision: Decision,
        words: String,
    },
    Rewrite(String),
}

fn conflict(message: &str) -> Error {
    Error::new(ErrorCode::Conflict, message)
}

fn is_the_agents_turn(progress: Progress) -> Result<()> {
    match progress {
        Progress::Written | Progress::Handed => Err(conflict(
            "この注釈はまだ引き受けていないか、人が新しい言葉を伝えています。feedback start で引き受け、返ってきた内容を読んでから伝えてください",
        )),
        Progress::Accepted => Err(accepted()),
        _ => Ok(()),
    }
}

fn accepted() -> Error {
    conflict("この注釈は人が完了にしました。直すことは残っていません")
}

pub fn no_annotation(id: u64) -> Error {
    Error::new(ErrorCode::NotFound, format!("注釈 {id} はありません"))
}

pub fn no_proposal(number: usize) -> Error {
    Error::new(ErrorCode::NotFound, format!("案 {number} はありません"))
}

pub fn checked_words(text: &str) -> Result<String> {
    let text = text.trim();
    let length = text.chars().count();
    if text.is_empty() || length > MAX_COMMENT_CHARS {
        return Err(Error::new(
            ErrorCode::InvalidRequest,
            format!("文章は 1〜{MAX_COMMENT_CHARS} 文字で指定してください（{length} 文字）"),
        ));
    }
    Ok(text.to_owned())
}

impl Review {
    fn say(&mut self, by: Speaker, text: String) {
        let said = Said { by, text };
        if self.talk.last() == Some(&said) {
            return;
        }
        self.talk.push(said);
        let surplus = self.talk.len().saturating_sub(MAX_TALK);
        self.talk.drain(..surplus);
        self.earlier += surplus;
    }

    fn was_just_decided(&self, changed: u64, decision: Decision) -> bool {
        self.decision == Some(decision)
            && self.changed == changed + 1
            && matches!(self.progress, Progress::Handed | Progress::Accepted)
    }

    fn decide(&mut self, decision: Decision) {
        self.decision = Some(decision);
        self.progress = match decision {
            Decision::Fix => Progress::Handed,
            Decision::Keep => Progress::Accepted,
        };
    }

    fn may_take(&self, step: &Step) -> Result<()> {
        match step {
            Step::Start if self.progress == Progress::Accepted => Err(accepted()),
            Step::Start if self.is_raised_by_the_agent() && self.progress == Progress::Asked => {
                Err(conflict(
                    "エージェントが付けた注釈に、人がまだ答えていません。feedback wait で答えを待ってください",
                ))
            }
            Step::Start | Step::Rewrite(_) => Ok(()),
            Step::Offer(text, proposals) => {
                checked_words(text)?;
                proposal::check(proposals)?;
                is_the_agents_turn(self.progress)
            }
            Step::Choose {
                changed,
                choice,
                words,
            } => {
                if !words.trim().is_empty() {
                    checked_words(words)?;
                }
                let is_offered = !self.offered().is_empty() && *changed == self.changed;
                if !is_offered {
                    return Err(conflict(
                        "案が変わったか、もう答えています。今のやりとりを見てから、もう一度選んでください",
                    ));
                }
                let number = choice.option.unwrap_or(1);
                match (1..=self.proposals.len()).contains(&number) {
                    true => Ok(()),
                    false => Err(no_proposal(number)),
                }
            }
            Step::Ask(text) | Step::Report(text, _) => {
                checked_words(text)?;
                is_the_agents_turn(self.progress)
            }
            Step::Reply(text) => {
                checked_words(text)?;
                match self.progress {
                    Progress::Written => Err(conflict(
                        "この注釈はまだ渡していません。コメントを編集してください",
                    )),
                    _ => Ok(()),
                }
            }
            Step::Decide {
                changed,
                decision,
                words,
            } => {
                if !words.trim().is_empty() {
                    checked_words(words)?;
                }
                let is_open = self.awaits_a_decision() && *changed == self.changed;
                match is_open || self.was_just_decided(*changed, *decision) {
                    true => Ok(()),
                    false => Err(conflict(
                        "注釈の状態が変わりました。今のやりとりを見てから、もう一度選んでください",
                    )),
                }
            }
            Step::Accept { .. } if self.progress == Progress::Accepted => Ok(()),
            Step::Accept { changed }
                if self.progress == Progress::Reported && *changed == self.changed =>
            {
                Ok(())
            }
            Step::Accept { .. } => Err(conflict(
                "注釈の状態が変わりました。今の報告を見てから、もう一度選んでください",
            )),
        }
    }
}

pub fn check(feedback: &Feedback, id: u64, step: &Step) -> Result<()> {
    let annotation = feedback.annotations.iter().find(|a| a.id == id);
    annotation
        .ok_or_else(|| no_annotation(id))?
        .review
        .may_take(step)
}

pub fn take(feedback: &mut Feedback, id: u64, step: Step) -> Result<Annotation> {
    let found = feedback.annotations.iter_mut().find(|a| a.id == id);
    let annotation = found.ok_or_else(|| no_annotation(id))?;
    annotation.review.may_take(&step)?;
    let before = annotation.clone();
    let review = &mut annotation.review;
    match step {
        Step::Start => review.progress = Progress::Working,
        Step::Ask(text) => {
            review.say(Speaker::Agent, checked_words(&text)?);
            review.proposals.clear();
            review.progress = Progress::Asked;
        }
        Step::Offer(text, proposals) => {
            let listed = proposal::listed(&proposals);
            let text = checked_words(&text)?;
            review.say(Speaker::Agent, format!("{text}\n{listed}"));
            (review.proposals, review.choice) = (proposals, None);
            review.progress = Progress::Asked;
        }
        Step::Choose { choice, words, .. } => {
            let told = choice.told(&review.proposals);
            let words = words.trim();
            let told = match words.is_empty() {
                true => told,
                false => format!("{told}\n{words}"),
            };
            review.say(Speaker::Person, told);
            let keeps_the_page = choice.option.is_none();
            review.choice = Some(*choice);
            match review.is_raised_by_the_agent() {
                true if keeps_the_page => review.decide(Decision::Keep),
                true => review.decide(Decision::Fix),
                false => review.progress = Progress::Handed,
            }
        }
        Step::Report(text, after) => {
            review.say(Speaker::Agent, checked_words(&text)?);
            review.after = after.map(|after| *after);
            review.progress = Progress::Reported;
        }
        Step::Reply(text) => {
            review.say(Speaker::Person, checked_words(&text)?);
            review.decision = review.decision.filter(|made| *made == Decision::Fix);
            review.progress = Progress::Handed;
        }
        Step::Decide { changed, .. } if changed != review.changed => {}
        Step::Decide {
            decision, words, ..
        } => {
            let told = match words.trim() {
                "" => decision.told().to_owned(),
                words => format!("{}\n{words}", decision.told()),
            };
            review.say(Speaker::Person, told);
            review.decide(decision);
        }
        Step::Accept { .. } => review.progress = Progress::Accepted,
        Step::Rewrite(comment) => {
            if annotation.comment != comment {
                annotation.comment = comment;
                (review.proposals, review.choice) = (Vec::new(), None);
                (review.raised_by, review.decision) = (Speaker::Person, None);
                review.progress = Progress::Written;
            }
        }
    }
    if *annotation != before {
        annotation.review.changed += 1;
    }
    Ok(annotation.clone())
}

/// Takes back what an agent has annotated, as long as no word of the person would go with it.
pub fn withdraw(feedback: &mut Feedback, id: u64) -> Result<()> {
    let found = feedback.annotations.iter().position(|a| a.id == id);
    let place = found.ok_or_else(|| no_annotation(id))?;
    let review = &feedback.annotations[place].review;
    if !review.is_raised_by_the_agent() {
        return Err(conflict(
            "人の注釈は取り下げられません。取り下げられるのは、エージェントが付けた注釈だけです",
        ));
    }
    if review.was_answered() {
        return Err(conflict(
            "人がもう答えているので、取り下げられません。feedback list で答えを読んでください",
        ));
    }
    feedback.annotations.remove(place);
    Ok(())
}

pub fn hand(feedback: &mut Feedback, seen: &[Seen]) {
    for annotation in &mut feedback.annotations {
        if annotation.review.progress == Progress::Written && seen.contains(&annotation.seen()) {
            annotation.review.progress = Progress::Handed;
            annotation.review.changed += 1;
        }
    }
}

pub fn drop_the_accepted(feedback: &mut Feedback, seen: &[Seen]) {
    feedback.annotations.retain(|annotation| {
        annotation.review.progress != Progress::Accepted || !seen.contains(&annotation.seen())
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CssRect, Mark};

    fn annotation(id: u64, progress: Progress) -> Annotation {
        Annotation {
            id,
            frame: 1,
            mark: Mark::Region(CssRect {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            }),
            comment: "広げる".into(),
            review: Review {
                progress,
                ..Review::default()
            },
        }
    }

    fn feedback(progress: Progress) -> Feedback {
        Feedback {
            annotations: vec![annotation(1, progress)],
            ..Feedback::default()
        }
    }

    const ALL: [Progress; 6] = [
        Progress::Written,
        Progress::Handed,
        Progress::Working,
        Progress::Asked,
        Progress::Reported,
        Progress::Accepted,
    ];

    fn after_each(step: &Step) -> Vec<Option<Progress>> {
        let taken = |progress| {
            let mut feedback = feedback(progress);
            assert_eq!(
                check(&feedback, 1, step).is_ok(),
                take(&mut feedback, 1, step.clone()).is_ok()
            );
            (feedback != self::feedback(progress) || take(&mut feedback, 1, step.clone()).is_ok())
                .then(|| feedback.annotations[0].review.progress)
        };
        ALL.into_iter().map(taken).collect()
    }

    #[test]
    fn each_step_is_taken_only_from_where_it_makes_sense() {
        use Progress::{Accepted, Asked, Handed, Reported, Working, Written};
        let words = || "直しました".to_owned();
        for (step, expected) in [
            (
                Step::Start,
                [
                    Some(Working),
                    Some(Working),
                    Some(Working),
                    Some(Working),
                    Some(Working),
                    None,
                ],
            ),
            (
                Step::Ask(words()),
                [None, None, Some(Asked), Some(Asked), Some(Asked), None],
            ),
            (
                Step::Report(words(), None),
                [
                    None,
                    None,
                    Some(Reported),
                    Some(Reported),
                    Some(Reported),
                    None,
                ],
            ),
            (
                Step::Reply(words()),
                [
                    None,
                    Some(Handed),
                    Some(Handed),
                    Some(Handed),
                    Some(Handed),
                    Some(Handed),
                ],
            ),
            (
                Step::Accept { changed: 0 },
                [None, None, None, None, Some(Accepted), Some(Accepted)],
            ),
            (Step::Rewrite("狭める".into()), [Some(Written); 6]),
        ] {
            assert_eq!(after_each(&step), expected, "{step:?}");
        }
    }

    fn proposed(names: &[&str]) -> Vec<Proposal> {
        let proposal = |name: &&str| Proposal {
            name: (*name).into(),
            css: "b { color: red }".into(),
            adjust: Vec::new(),
        };
        names.iter().map(proposal).collect()
    }

    fn chosen(changed: u64, option: Option<usize>, words: &str) -> Step {
        let choice = Box::new(Choice {
            option,
            values: Vec::new(),
            css: String::new(),
            changes: Vec::new(),
            left_out: 0,
            frame: None,
        });
        Step::Choose {
            changed,
            choice,
            words: words.into(),
        }
    }

    #[test]
    fn a_choice_answers_only_the_proposals_that_were_seen() {
        let offer = |names: &[&str]| Step::Offer("どちら".into(), proposed(names));
        for progress in [Progress::Written, Progress::Handed, Progress::Accepted] {
            assert!(take(&mut feedback(progress), 1, offer(&["a"])).is_err());
        }
        let mut feedback = feedback(Progress::Working);
        let seen = take(&mut feedback, 1, offer(&["赤"])).unwrap().review;
        assert_eq!(seen.talk[0].text, "どちら\n案 1: 赤");
        let newer = take(&mut feedback, 1, offer(&["赤", "青"])).unwrap().review;
        assert_eq!(newer.offered().len(), 2);
        let late = take(&mut feedback, 1, chosen(seen.changed, Some(1), ""));
        assert_eq!(late.unwrap_err().code, ErrorCode::Conflict);
        let changed = newer.changed;
        for number in [0, 3] {
            let none = take(&mut feedback, 1, chosen(changed, Some(number), ""));
            assert_eq!(none.unwrap_err().code, ErrorCode::NotFound);
        }
        let step = chosen(changed, Some(2), " 濃く ");
        let review = take(&mut feedback, 1, step.clone()).unwrap().review;
        assert_eq!(review.progress, Progress::Handed);
        assert_eq!(review.talk[2].text, "案 2「青」にする\n濃く");
        assert!(review.offered().is_empty());
        assert!(take(&mut feedback, 1, step).is_err());
        let rewritten = take(&mut feedback, 1, Step::Rewrite("別の依頼".into()));
        assert_eq!(rewritten.unwrap().review.choice, None);
    }

    #[test]
    fn a_plain_question_or_an_answer_in_words_ends_the_proposals() {
        for next in [Step::Ask("何色".into()), Step::Reply("どれも違う".into())] {
            let mut feedback = feedback(Progress::Working);
            let offer = Step::Offer("どちら".into(), proposed(&["赤"]));
            take(&mut feedback, 1, offer).unwrap();
            let review = take(&mut feedback, 1, next).unwrap().review;
            assert!(review.offered().is_empty() && review.choice.is_none());
            let late = take(&mut feedback, 1, chosen(review.changed, None, ""));
            assert_eq!(late.unwrap_err().code, ErrorCode::Conflict);
        }
    }

    #[test]
    fn a_review_from_before_there_were_proposals_is_still_read() {
        let written = serde_json::to_value(Review::default()).unwrap();
        let mut old = written.clone();
        let fields = old.as_object_mut().unwrap();
        assert!(fields.remove("proposals").is_some() && fields.remove("choice").is_some());
        assert_eq!(
            serde_json::from_value::<Review>(old).unwrap(),
            Review::default()
        );
    }

    fn raised() -> Feedback {
        let mut feedback = feedback(Progress::Asked);
        feedback.annotations[0].review = Review::raised();
        feedback
    }

    fn decided(changed: u64, decision: Decision, words: &str) -> Step {
        Step::Decide {
            changed,
            decision,
            words: words.into(),
        }
    }

    fn agent_begins(feedback: &Feedback) -> Result<Annotation> {
        take(&mut feedback.clone(), 1, Step::Start)
    }

    #[test]
    fn what_an_agent_raises_is_no_work_before_the_person_answers() {
        assert_eq!(
            agent_begins(&raised()).unwrap_err().code,
            ErrorCode::Conflict
        );
        for (answer, progress, begins) in [
            (decided(0, Decision::Fix, ""), Progress::Handed, true),
            (decided(0, Decision::Keep, ""), Progress::Accepted, false),
            (Step::Reply("少しだけ".into()), Progress::Handed, true),
            (Step::Rewrite("別の依頼".into()), Progress::Written, true),
        ] {
            let mut feedback = raised();
            let review = take(&mut feedback, 1, answer.clone()).unwrap().review;
            assert_eq!(review.progress, progress, "{answer:?}");
            assert!(!review.awaits_a_decision());
            assert_eq!(agent_begins(&feedback).is_ok(), begins, "{answer:?}");
        }
    }

    #[test]
    fn a_decision_counts_only_for_what_was_seen_and_only_once() {
        let mut feedback = raised();
        take(&mut feedback, 1, Step::Ask("やはりどうしますか".into())).unwrap();
        let unseen = take(&mut feedback, 1, decided(0, Decision::Fix, ""));
        assert_eq!(unseen.unwrap_err().code, ErrorCode::Conflict);
        let fix = decided(1, Decision::Fix, " 濃く ");
        let once = take(&mut feedback, 1, fix.clone()).unwrap();
        assert_eq!(once.review.decision, Some(Decision::Fix));
        assert_eq!(once.review.talk[1].text, "直してください\n濃く");
        assert_eq!(take(&mut feedback, 1, fix).unwrap(), once);
        let other = take(&mut feedback, 1, decided(1, Decision::Keep, ""));
        assert_eq!(other.unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(feedback.annotations[0], once);
        for progress in ALL {
            let theirs = &mut super::tests::feedback(progress);
            assert!(take(theirs, 1, decided(0, Decision::Fix, "")).is_err());
        }
    }

    #[test]
    fn a_choice_among_ways_decides_on_what_an_agent_raised() {
        for (option, decision, progress) in [
            (Some(1), Decision::Fix, Progress::Handed),
            (None, Decision::Keep, Progress::Accepted),
        ] {
            let mut feedback = raised();
            let offer = Step::Offer("どちら".into(), proposed(&["赤"]));
            let offered = take(&mut feedback, 1, offer).unwrap().review;
            assert!(
                !offered.awaits_a_decision(),
                "its ways are what to decide on"
            );
            assert!(agent_begins(&feedback).is_err());
            let plain = take(&mut feedback, 1, decided(1, Decision::Fix, ""));
            assert!(plain.is_err(), "which of the ways?");
            let step = chosen(offered.changed, option, "");
            let review = take(&mut feedback, 1, step).unwrap().review;
            assert_eq!(
                (review.decision, review.progress),
                (Some(decision), progress)
            );
        }
    }

    #[test]
    fn words_after_a_decision_to_keep_it_open_the_work_again() {
        for (decision, left) in [(Decision::Keep, None), (Decision::Fix, Some(Decision::Fix))] {
            let mut feedback = raised();
            take(&mut feedback, 1, decided(0, decision, "")).unwrap();
            let review = take(&mut feedback, 1, Step::Reply("もう少し".into())).unwrap();
            assert_eq!(review.review.decision, left);
            assert_eq!(review.review.progress, Progress::Handed);
        }
    }

    #[test]
    fn an_agent_takes_back_only_what_it_raised_and_nobody_answered() {
        let mut feedback = raised();
        take(&mut feedback, 1, Step::Ask("どうしますか".into())).unwrap();
        withdraw(&mut feedback, 1).unwrap();
        assert!(feedback.annotations.is_empty());
        assert_eq!(
            withdraw(&mut feedback, 1).unwrap_err().code,
            ErrorCode::NotFound
        );
        let mut answered = raised();
        take(&mut answered, 1, decided(0, Decision::Keep, "")).unwrap();
        let mut told = raised();
        take(&mut told, 1, Step::Reply("なぜ".into())).unwrap();
        for mut kept in [super::tests::feedback(Progress::Asked), answered, told] {
            let refused = withdraw(&mut kept, 1).unwrap_err();
            assert_eq!(refused.code, ErrorCode::Conflict);
            assert_eq!(kept.annotations.len(), 1);
        }
    }

    #[test]
    fn a_review_from_before_agents_annotated_is_of_the_person() {
        let mut old = serde_json::to_value(Review::default()).unwrap();
        let fields = old.as_object_mut().unwrap();
        assert!(fields.remove("raised_by").is_some() && fields.remove("decision").is_some());
        let read: Review = serde_json::from_value(old).unwrap();
        assert_eq!(read, Review::default());
        assert!(!read.is_raised_by_the_agent());
    }

    #[test]
    fn a_report_that_was_replaced_meanwhile_is_not_accepted_unseen() {
        let mut feedback = feedback(Progress::Working);
        let first = take(&mut feedback, 1, Step::Report("一度目".into(), None)).unwrap();
        take(&mut feedback, 1, Step::Report("二度目".into(), None)).unwrap();
        let changed = first.review.changed;
        let refused = take(&mut feedback, 1, Step::Accept { changed }).unwrap_err();
        assert_eq!(refused.code, ErrorCode::Conflict);
        assert_eq!(
            feedback.annotations[0].review.progress,
            Progress::Reported,
            "{feedback:?}"
        );
        let changed = feedback.annotations[0].review.changed;
        take(&mut feedback, 1, Step::Accept { changed }).unwrap();
        let again = take(&mut feedback, 1, Step::Accept { changed }).unwrap();
        assert_eq!(again.review.progress, Progress::Accepted);
    }

    #[test]
    fn the_same_words_sent_twice_are_said_once() {
        let mut feedback = feedback(Progress::Working);
        let report = Step::Report(" 直しました\n".into(), None);
        let once = take(&mut feedback, 1, report.clone()).unwrap();
        assert_eq!(take(&mut feedback, 1, report).unwrap(), once);
        assert_eq!(
            once.review.talk,
            [Said {
                by: Speaker::Agent,
                text: "直しました".into(),
            }]
        );
        take(&mut feedback, 1, Step::Reply("まだです".into())).unwrap();
        let unread = take(&mut feedback, 1, Step::Report("直しました".into(), None));
        assert_eq!(unread.unwrap_err().code, ErrorCode::Conflict);
        take(&mut feedback, 1, Step::Start).unwrap();
        let again = take(&mut feedback, 1, Step::Report("直しました".into(), None)).unwrap();
        assert_eq!(again.review.talk.len(), 3);
    }

    #[test]
    fn a_long_talk_keeps_its_newest_words_and_counts_the_others() {
        let mut feedback = feedback(Progress::Working);
        for number in 0..MAX_TALK + 3 {
            take(&mut feedback, 1, Step::Ask(format!("質問 {number}"))).unwrap();
        }
        let review = &feedback.annotations[0].review;
        assert_eq!(review.earlier, 3);
        assert_eq!(review.talk.len(), MAX_TALK);
        assert_eq!(review.talk[0].text, "質問 3");
    }

    #[test]
    fn empty_and_overlong_words_change_nothing() {
        let mut feedback = feedback(Progress::Working);
        let before = feedback.clone();
        for text in ["", " \n", &"あ".repeat(MAX_COMMENT_CHARS + 1)] {
            for step in [
                Step::Ask(text.into()),
                Step::Report(text.into(), None),
                Step::Reply(text.into()),
            ] {
                let error = take(&mut feedback, 1, step).unwrap_err();
                assert_eq!(error.code, ErrorCode::InvalidRequest);
            }
        }
        assert_eq!(feedback, before);
    }

    #[test]
    fn a_comment_saved_unchanged_keeps_the_work_that_is_under_way() {
        let mut feedback = feedback(Progress::Working);
        let same = take(&mut feedback, 1, Step::Rewrite("広げる".into())).unwrap();
        assert_eq!(same, annotation(1, Progress::Working));
    }

    #[test]
    fn only_what_was_seen_is_handed_over_or_put_away() {
        let mut feedback = Feedback {
            annotations: vec![
                annotation(1, Progress::Written),
                annotation(2, Progress::Written),
                annotation(3, Progress::Accepted),
                annotation(4, Progress::Accepted),
            ],
            ..Feedback::default()
        };
        let seen: Vec<Seen> = feedback.annotations.iter().map(Annotation::seen).collect();
        take(&mut feedback, 2, Step::Rewrite("書き直し".into())).unwrap();
        take(&mut feedback, 4, Step::Reply("やはり違う".into())).unwrap();
        hand(&mut feedback, &seen);
        drop_the_accepted(&mut feedback, &seen);
        let left: Vec<_> = feedback
            .annotations
            .iter()
            .map(|a| (a.id, a.review.progress))
            .collect();
        assert_eq!(
            left,
            [
                (1, Progress::Handed),
                (2, Progress::Written),
                (4, Progress::Handed)
            ]
        );
    }

    #[test]
    fn an_annotation_of_an_older_version_is_not_handed_over_yet() {
        let mut json = serde_json::to_value(annotation(1, Progress::Reported)).unwrap();
        json.as_object_mut().unwrap().remove("review");
        let read: Annotation = serde_json::from_value(json).unwrap();
        assert_eq!(read, annotation(1, Progress::Written));
    }
}
