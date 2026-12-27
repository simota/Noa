use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode, Result};
use crate::limits::{MAX_COMMENT_CHARS, MAX_TALK};
use crate::model::{Annotation, Feedback, FrozenFrame};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    Person,
    Agent,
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
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub progress: Progress,
    pub talk: Vec<Said>,
    pub earlier: usize,
    pub after: Option<After>,
    pub changed: u64,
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
    Report(String, Option<Box<After>>),
    Reply(String),
    Accept { changed: u64 },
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

    fn may_take(&self, step: &Step) -> Result<()> {
        match step {
            Step::Start if self.progress == Progress::Accepted => Err(accepted()),
            Step::Start | Step::Rewrite(_) => Ok(()),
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
            review.progress = Progress::Asked;
        }
        Step::Report(text, after) => {
            review.say(Speaker::Agent, checked_words(&text)?);
            review.after = after.map(|after| *after);
            review.progress = Progress::Reported;
        }
        Step::Reply(text) => {
            review.say(Speaker::Person, checked_words(&text)?);
            review.progress = Progress::Handed;
        }
        Step::Accept { .. } => review.progress = Progress::Accepted,
        Step::Rewrite(comment) => {
            if annotation.comment != comment {
                annotation.comment = comment;
                review.progress = Progress::Written;
            }
        }
    }
    if *annotation != before {
        annotation.review.changed += 1;
    }
    Ok(annotation.clone())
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
