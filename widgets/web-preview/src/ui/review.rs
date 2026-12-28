use std::collections::HashMap;

use noa_gpui_core::style::{FlexDirection, Size, auto, percent};
use noa_gpui_core::widgets::{
    Button, Container, ControlSize, SegmentMode, SegmentedControl, SelectionChanged, TextArea,
    TextChanged, Tone,
};
use noa_gpui_core::{Message, Style, UiTree, WidgetId};
use noa_gpui_text::TextStore;
use web_preview::limits::MAX_COMMENT_CHARS;
use web_preview::model::Annotation;
use web_preview::review::{Progress, Review, Said, Seen, Speaker};
use web_preview::wire::Request;

use super::feedback::{actions, gap, group, pressed, set_label};
use super::panel::{Action, Mode, Side, UiState};
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::look::{Look, state_mark};
use crate::chrome::text::Text;

const PLACES: [&str; 3] = ["今のページ", "修正前", "修正後"];

pub(super) fn look_of(progress: Progress) -> Look {
    let (tone, label) = match progress {
        Progress::Written => (Tone::Neutral, "未送信"),
        Progress::Handed => (Tone::Neutral, "依頼済み"),
        Progress::Working => (Tone::Neutral, "対応中"),
        Progress::Asked => (Tone::Warning, "質問"),
        Progress::Reported => (Tone::Warning, "確認待ち"),
        Progress::Accepted => (Tone::Success, "完了"),
    };
    Look::new(tone, label)
}

pub(super) fn counted(state: &UiState) -> String {
    let annotations = &state.feedback.annotations;
    let states = [
        Progress::Reported,
        Progress::Asked,
        Progress::Working,
        Progress::Handed,
        Progress::Written,
        Progress::Accepted,
    ];
    let has_begun = annotations
        .iter()
        .any(|a| a.review.progress != Progress::Written);
    let counts = states.into_iter().filter_map(|state| {
        let of_it = annotations.iter().filter(|a| a.review.progress == state);
        let count = Some(of_it.count()).filter(|count| *count > 0)?;
        Some(format!("{} {count}", look_of(state).label))
    });
    match has_begun {
        true => format!("（{}）", counts.collect::<Vec<_>>().join("、")),
        false => String::new(),
    }
}

fn seen_in(state: &UiState, progress: Progress) -> Vec<Seen> {
    let annotations = state.feedback.annotations.iter();
    annotations
        .filter(|a| a.review.progress == progress)
        .map(Annotation::seen)
        .collect()
}

pub(super) fn not_handed_over(state: &UiState) -> Vec<Seen> {
    if state.takes_reviews() {
        seen_in(state, Progress::Written)
    } else {
        Vec::new()
    }
}

pub(super) struct Handing {
    section: WidgetId,
    note: WidgetId,
    hand: WidgetId,
    put_away: WidgetId,
}

impl Handing {
    #[cfg(test)]
    pub fn hand(&self) -> WidgetId {
        self.hand
    }

    pub fn build(tree: &mut UiTree, parent: WidgetId) -> Self {
        let section = tree.insert(Some(parent), group());
        let note = tree.insert(Some(section), Text::Body.label("").wrap(true));
        let row = tree.insert(Some(section), actions());
        let hand = tree.insert(Some(row), button("渡す", Emphasis::Primary));
        let put_away = tree.insert(
            Some(row),
            button("完了を一覧から消す", Emphasis::Normal).control_size(ControlSize::Small),
        );
        Self {
            section,
            note,
            hand,
            put_away,
        }
    }

    pub fn sync(&self, tree: &mut UiTree, state: &UiState, has_unsaved: bool) {
        let waits = state.has_a_waiting_agent();
        let written = not_handed_over(state).len();
        let annotations = &state.feedback.annotations;
        let is_under_way = annotations
            .iter()
            .any(|a| a.review.progress != Progress::Written);
        let done = seen_in(state, Progress::Accepted).len();
        let can_hand = written > 0 && (waits || is_under_way);
        let note = match (waits, can_hand) {
            (_, true) if has_unsaved => "保存していないコメントを保存すると渡せます",
            (true, true) => "エージェントが注釈を待っています",
            (false, true) => "渡した注釈は、エージェントが次に注釈を待つときに届きます",
            (true, false) if annotations.is_empty() => {
                "エージェントが注釈を待っています。注釈を付けて渡してください"
            }
            (true, false) => "エージェントがあなたの返事を待っています",
            (false, false) => "",
        };
        set_label(tree, self.note, note);
        tree.set_hidden(self.note, note.is_empty());
        tree.set_hidden(self.hand, !can_hand);
        tree.set_enabled(self.hand, !has_unsaved);
        tree.update::<Button, _>(self.hand, |button, cx| {
            button.set_label(cx, format!("{written} 件を渡す"));
        });
        let can_put_away = done > 0 && state.takes_reviews();
        tree.set_hidden(self.put_away, !can_put_away);
        tree.set_hidden(self.section, note.is_empty() && !can_put_away);
    }

    pub fn handle(&self, message: &Message, state: &UiState) -> Vec<Action> {
        if pressed(message, self.hand) {
            let seen = not_handed_over(state);
            let mut actions = vec![Action::Request(Request::FeedbackHand { seen })];
            if state.mode == Mode::Annotate {
                actions.push(Action::SetMode(Mode::Browse));
            }
            return actions;
        }
        if pressed(message, self.put_away) {
            let seen = seen_in(state, Progress::Accepted);
            return vec![Action::Request(Request::FeedbackPutAway { seen })];
        }
        Vec::new()
    }
}

pub(super) struct Conversation {
    section: WidgetId,
    mark: WidgetId,
    talk: WidgetId,
    shown: Option<(u64, Review)>,
    places: [WidgetId; 2],
    evidence: WidgetId,
    words: WidgetId,
    length: WidgetId,
    accept: WidgetId,
    send: WidgetId,
    drafts: HashMap<u64, String>,
}

fn places(tree: &mut UiTree, parent: WidgetId, labels: &[&str]) -> WidgetId {
    let control = SegmentedControl::new(labels.iter().copied(), SegmentMode::SelectOne)
        .control_size(control_size(ControlSize::Small))
        .with_selected(&[0]);
    let control = tree.insert(Some(parent), control);
    tree.set_accessible_label(control, "ページの表示に出す画面");
    control
}

fn evidence_of(annotation: &Annotation) -> String {
    let Some(after) = &annotation.review.after else {
        return String::new();
    };
    let count = |count: usize, what: &str| match count {
        0 => format!("{what}なし"),
        count => format!("{what} {count} 件"),
    };
    let viewport = after.frame.viewport;
    format!(
        "修正後: {}×{} で撮影。読み込みから撮影までのコンソールの{}、{}",
        viewport.width,
        viewport.height,
        count(after.errors, "エラー"),
        count(after.failed_requests, "失敗した通信"),
    )
}

impl Conversation {
    #[cfg(test)]
    pub fn widgets(&self) -> [WidgetId; 4] {
        [self.section, self.words, self.accept, self.send]
    }

    pub fn build(tree: &mut UiTree, parent: WidgetId) -> Self {
        let section = tree.insert(Some(parent), group());
        tree.insert(Some(section), Text::Heading.label("やりとり"));
        let mark = tree.insert(Some(section), actions());
        let both = [&PLACES[..2], &PLACES[..]];
        let places = both.map(|labels| places(tree, section, labels));
        let evidence = tree.insert(Some(section), Text::Note.label("").wrap(true));
        let talk = tree.insert(Some(section), group());
        let words = tree.insert(Some(section), TextArea::new("").min_lines(2));
        tree.set_accessible_label(words, "エージェントへの返事");
        let row = tree.insert(Some(section), actions());
        let accept = tree.insert(Some(row), button("これでよい", Emphasis::Primary));
        let send = tree.insert(Some(row), button("差し戻す", Emphasis::Normal));
        let length = tree.insert(Some(section), Text::Note.label("").wrap(true));
        Self {
            section,
            mark,
            talk,
            shown: None,
            places,
            evidence,
            words,
            length,
            accept,
            send,
            drafts: HashMap::new(),
        }
    }

    fn drop_what_was_said(&mut self, state: &UiState) {
        if state.feedback.revision == 0 {
            return;
        }
        self.drafts.retain(|id, draft| {
            let mut annotations = state.feedback.annotations.iter();
            annotations.find(|a| a.id == *id).is_some_and(|a| {
                let said = Said {
                    by: Speaker::Person,
                    text: draft.trim().to_owned(),
                };
                !draft.is_empty() && a.review.talk.last() != Some(&said)
            })
        });
    }

    pub fn sync(&mut self, tree: &mut UiTree, text: &mut TextStore, state: &UiState) {
        self.drop_what_was_said(state);
        let annotation = state.chosen().filter(|annotation| {
            let review = &annotation.review;
            let has_begun = review.progress != Progress::Written || !review.talk.is_empty();
            state.takes_reviews() && has_begun
        });
        tree.set_hidden(self.section, annotation.is_none());
        let Some(annotation) = annotation else {
            return;
        };
        let review = &annotation.review;
        let shown = (annotation.id, review.clone());
        if self.shown.as_ref() != Some(&shown) {
            self.show_the_talk(tree, text, review);
            self.shown = Some(shown);
        }

        let has_after = review.after.is_some();
        let chosen = match state.still {
            None => 0,
            Some((_, Side::Before)) => 1,
            Some((_, Side::After)) => 2,
        };
        let browses = state.mode == Mode::Browse;
        for (control, is_shown) in self.places.into_iter().zip([!has_after, has_after]) {
            tree.set_hidden(control, !is_shown);
            tree.set_enabled(control, browses);
            if is_shown {
                tree.update::<SegmentedControl, _>(control, |control, cx| {
                    control.set_selected(cx, &[chosen]);
                });
            }
        }
        let evidence = match browses {
            true => evidence_of(annotation),
            false => "注釈モードを終えると、修正前と修正後を見比べられます".into(),
        };
        tree.set_hidden(self.evidence, evidence.is_empty());
        set_label(tree, self.evidence, evidence);

        let (label, placeholder) = match review.progress {
            Progress::Asked => ("回答する", "質問への回答"),
            Progress::Reported => ("差し戻す", "まだ違うところ"),
            Progress::Accepted => ("差し戻す", "やはり直してほしいところ"),
            Progress::Handed | Progress::Working => ("追加で伝える", "追加で伝えたいこと"),
            Progress::Written => ("", ""),
        };
        let may_reply = review.progress != Progress::Written;
        let draft = self.drafts.get(&annotation.id).cloned().unwrap_or_default();
        let length = draft.trim().chars().count();
        tree.set_hidden(self.words, !may_reply);
        tree.set_hidden(self.send, !may_reply);
        tree.update::<Button, _>(self.send, |button, cx| {
            button.set_label(cx, label);
        });
        tree.set_accessible_label(self.words, placeholder);
        tree.update::<TextArea, _>(self.words, |area, cx| area.set_text(cx, draft));
        tree.set_enabled(self.send, (1..=MAX_COMMENT_CHARS).contains(&length));
        tree.set_hidden(self.accept, review.progress != Progress::Reported);
        let note = if length > MAX_COMMENT_CHARS {
            format!("上限を {} 文字超えています", length - MAX_COMMENT_CHARS)
        } else if length == 0 && may_reply {
            format!("{placeholder}を書くと「{label}」を押せます")
        } else {
            String::new()
        };
        tree.set_hidden(self.length, note.is_empty());
        set_label(tree, self.length, note);
    }

    fn show_the_talk(&self, tree: &mut UiTree, text: &mut TextStore, review: &Review) {
        for parent in [self.mark, self.talk] {
            for child in tree.children(parent).to_vec() {
                tree.remove(child, text);
            }
        }
        state_mark(tree, self.mark, look_of(review.progress));
        if review.earlier > 0 {
            let left_out = format!("前の {} 件は省略しました", review.earlier);
            tree.insert(Some(self.talk), Text::Note.label(left_out));
        }
        for said in &review.talk {
            let entry = tree.insert(
                Some(self.talk),
                Container::new(Style {
                    flex_direction: FlexDirection::Column,
                    gap: gap(2.0),
                    flex_shrink: 0.0,
                    size: Size {
                        width: percent(1.0),
                        height: auto(),
                    },
                    ..Style::default()
                }),
            );
            let by = match said.by {
                Speaker::Person => "あなた",
                Speaker::Agent => "エージェント",
            };
            tree.insert(Some(entry), Text::Note.label(by));
            let words = Text::Body.label(said.text.as_str());
            tree.insert(Some(entry), words.wrap(true).selectable(true));
        }
    }

    pub fn handle(&mut self, message: &Message, state: &UiState) -> Vec<Action> {
        let Some(annotation) = state.chosen() else {
            return Vec::new();
        };
        let (id, source) = (annotation.id, message.source);
        if source == self.words
            && let Some(TextChanged(text)) = message.downcast_ref::<TextChanged>()
        {
            self.drafts.insert(id, text.clone());
        } else if self.places.contains(&source)
            && let Some(SelectionChanged(chosen)) = message.downcast_ref::<SelectionChanged>()
        {
            let side = match chosen {
                1 => Some(Side::Before),
                2 => Some(Side::After),
                _ => None,
            };
            return vec![Action::Show(side)];
        } else if pressed(message, self.send)
            && let Some(text) = self.drafts.get(&id).cloned()
        {
            return vec![Action::Request(Request::FeedbackReply { id, text })];
        } else if pressed(message, self.accept) {
            let seen = annotation.seen();
            return vec![Action::Request(Request::FeedbackAccept { seen })];
        }
        Vec::new()
    }
}
