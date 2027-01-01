use std::collections::HashMap;

use noa_gpui_core::style::{FlexDirection, Rect as LayoutRect, Size, auto, length, percent};
use noa_gpui_core::widgets::{
    Button, Container, ControlSize, ScrollView, SegmentMode, SegmentStyle, SegmentedControl,
    SelectionChanged, TableView, TextArea, TextChanged, Tone,
};
use noa_gpui_core::{Message, Role, Style, UiTree, Widget, WidgetId};
use noa_gpui_scene::Rect;
use noa_gpui_text::TextStore;
use web_preview::limits::MAX_COMMENT_CHARS;
use web_preview::model::Annotation;
use web_preview::proposal::{Comparison, Difference};
use web_preview::redact;
use web_preview::review::{Decision, Progress, Review, Said, Seen, Speaker};
use web_preview::wire::Request;

use super::feedback::{actions, gap, group, number_of, pressed, select_segment, set_label};
use super::panel::{Action, Mode, Side, UiState};
use super::ways::Ways;
use crate::chrome::controls::control_size;
use crate::chrome::emphasis::{Emphasis, button};
use crate::chrome::look::{Look, state_mark};
use crate::chrome::text::Text;

const PLACES: [&[Option<Side>]; 4] = [
    &[None, Some(Side::Before)],
    &[None, Some(Side::Before), Some(Side::Chosen)],
    &[None, Some(Side::Before), Some(Side::After)],
    &[
        None,
        Some(Side::Before),
        Some(Side::Chosen),
        Some(Side::After),
    ],
];
/// How much of the panel the talk about a chosen annotation takes at least, if it is that long.
const BROUGHT_UP: f32 = 0.75;
const ANSWER_MARGIN: f32 = 12.0;
const TALLEST_WORDS: f32 = 104.0;
const SHORT_WORDS: f32 = 40.0;
/// Below this height the panel has no room for the whole answer and the talk.
const SHORT_PANEL: f32 = 300.0;
const LISTED_DIFFERENCES: usize = 3;
const MAX_DIFFERENCE_CHARS: usize = 160;

fn name_of(place: Option<Side>) -> &'static str {
    match place {
        None => "今のページ",
        Some(Side::Before) => "修正前",
        Some(Side::Chosen) => "選んだ案",
        Some(Side::After) => "修正後",
    }
}

pub(super) fn look_of(review: &Review) -> Look {
    let (tone, label) = match review.progress {
        _ if review.awaits_a_decision() => (Tone::Warning, "指摘"),
        Progress::Accepted if review.decision == Some(Decision::Keep) => {
            (Tone::Neutral, "対応なし")
        }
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
        "確認待ち",
        "指摘",
        "質問",
        "対応中",
        "依頼済み",
        "未送信",
        "完了",
        "対応なし",
    ];
    let has_begun = annotations
        .iter()
        .any(|a| a.review.progress != Progress::Written);
    let counts = states.into_iter().filter_map(|state| {
        let of_it = annotations
            .iter()
            .filter(|a| look_of(&a.review).label == state);
        let count = Some(of_it.count()).filter(|count| *count > 0)?;
        Some(format!("{state} {count}"))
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
    title: WidgetId,
    mark: WidgetId,
    /// What answers the agent, kept in sight below everything that scrolls.
    answer: WidgetId,
    talk: WidgetId,
    shown: Option<(u64, Review)>,
    ways: Ways,
    places: [WidgetId; PLACES.len()],
    evidence: WidgetId,
    slot: WidgetId,
    words: WidgetId,
    length: WidgetId,
    /// What stands below the buttons, and whether a short panel may leave it out.
    note: (String, bool),
    is_short: bool,
    fix: WidgetId,
    keep: WidgetId,
    accept: WidgetId,
    send: WidgetId,
    drafts: HashMap<u64, String>,
    placeholder: &'static str,
    last_words: Option<WidgetId>,
    brought_up: Option<(u64, usize, usize)>,
    is_at_the_end: bool,
}

fn place_switch(tree: &mut UiTree, parent: WidgetId, places: &[Option<Side>]) -> WidgetId {
    let labels = places.iter().copied().map(name_of);
    let control = SegmentedControl::new(labels, SegmentMode::SelectOne)
        .style(SegmentStyle::Underline)
        .control_size(control_size(ControlSize::Small))
        .with_selected(&[0]);
    let control = tree.insert(Some(parent), control);
    tree.set_accessible_label(control, "ページの表示に出す画面");
    control
}

fn answer_bar() -> Container {
    let margin = length(crate::appearance::space(ANSWER_MARGIN));
    Container::new(Style {
        flex_direction: FlexDirection::Column,
        gap: gap(8.0),
        flex_shrink: 0.0,
        size: Size {
            width: percent(1.0),
            height: auto(),
        },
        padding: LayoutRect {
            left: margin,
            right: margin,
            top: length(crate::appearance::space(10.0)),
            bottom: length(crate::appearance::space(10.0)),
        },
        ..Style::default()
    })
    .background(Role::Surface)
    .border(1.0, Role::Separator)
}

/// Long words scroll in here, so the buttons below them stay in sight.
fn slot_style(is_short: bool) -> Style {
    let tallest = if is_short { SHORT_WORDS } else { TALLEST_WORDS };
    Style {
        flex_direction: FlexDirection::Column,
        flex_shrink: 0.0,
        size: Size {
            width: percent(1.0),
            height: auto(),
        },
        max_size: Size {
            width: auto(),
            height: length(crate::appearance::space(tallest)),
        },
        ..Style::default()
    }
}

fn words_view() -> ScrollView {
    ScrollView::new(Style {
        flex_direction: FlexDirection::Column,
        size: Size {
            width: percent(1.0),
            height: auto(),
        },
        ..Style::default()
    })
}

fn held_to_the_choice(Comparison { same, differing }: &Comparison) -> String {
    if differing.is_empty() {
        return format!("選んだ案のとおりです（{same} 項目が一致）");
    }
    let told = differing.iter().take(LISTED_DIFFERENCES).map(|difference| {
        let (told, cut) = redact::clip(&Difference::told(difference), MAX_DIFFERENCE_CHARS);
        format!("・{told}{}", if cut { "…" } else { "" })
    });
    let told: Vec<String> = told.collect();
    let more = match differing.len().saturating_sub(LISTED_DIFFERENCES) {
        0 => String::new(),
        more => format!("\n・ほか {more} 項目"),
    };
    format!(
        "選んだ案と {} 項目が違います（{same} 項目は一致）\n{}{more}",
        differing.len(),
        told.join("\n"),
    )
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
    let compared = after.comparison.as_ref().map(held_to_the_choice);
    let compared = compared.map_or_else(String::new, |told| format!("{told}\n"));
    format!(
        "{compared}修正後: {}×{} で撮影。読み込みから撮影までのコンソールの{}、{}",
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

    #[cfg(test)]
    pub fn decisions(&self) -> [WidgetId; 2] {
        [self.fix, self.keep]
    }

    #[cfg(test)]
    pub fn ways(&self) -> &Ways {
        &self.ways
    }

    #[cfg(test)]
    pub fn evidence(&self) -> WidgetId {
        self.evidence
    }

    pub fn build(tree: &mut UiTree, parent: WidgetId, below: WidgetId) -> Self {
        let section = tree.insert(Some(parent), group());
        let head = tree.insert(Some(section), actions());
        let title = tree.insert(Some(head), Text::Heading.label(""));
        let mark = tree.insert(Some(head), actions());
        let row = tree.insert(Some(section), Container::row());
        let places = PLACES.map(|places| place_switch(tree, row, places));
        let evidence = tree.insert(Some(section), Text::Note.label("").wrap(true));
        let talk = tree.insert(Some(section), group());
        let answer = tree.insert(Some(below), answer_bar());
        let slot = tree.insert(Some(answer), Container::new(slot_style(false)));
        let view = tree.insert(Some(slot), words_view());
        let words = tree.insert(Some(view), TextArea::new("").min_lines(2));
        tree.set_accessible_label(words, "エージェントへの返事");
        let row = tree.insert(Some(answer), actions());
        let ways = Ways::build(tree, section, row);
        let fix = tree.insert(Some(row), button("直してもらう", Emphasis::Primary));
        let keep = tree.insert(Some(row), button("このままでよい", Emphasis::Normal));
        let accept = tree.insert(Some(row), button("これでよい", Emphasis::Primary));
        let send = tree.insert(Some(row), button("差し戻す", Emphasis::Normal));
        let length = tree.insert(Some(answer), Text::Note.label("").wrap(true));
        Self {
            section,
            title,
            mark,
            answer,
            talk,
            shown: None,
            ways,
            places,
            evidence,
            slot,
            words,
            length,
            note: (String::new(), true),
            is_short: false,
            fix,
            keep,
            accept,
            send,
            drafts: HashMap::new(),
            placeholder: "",
            last_words: None,
            brought_up: None,
            is_at_the_end: true,
        }
    }

    /// In a short panel the answer takes less, so that what it answers can be read; true
    /// when the layout must be prepared again.
    pub fn fit(&mut self, tree: &mut UiTree, panel: WidgetId) -> bool {
        let Some(panel) = tree.layout(panel).map(|layout| layout.rect.height) else {
            return false;
        };
        let is_short = panel < crate::appearance::space(SHORT_PANEL);
        if tree.is_hidden(self.answer) || self.is_short == is_short {
            return false;
        }
        self.is_short = is_short;
        tree.update::<Container, _>(self.slot, |slot, cx| {
            slot.set_style(cx, slot_style(is_short))
        });
        self.show_the_note(tree);
        true
    }

    fn show_the_note(&self, tree: &mut UiTree) {
        let (note, may_go) = &self.note;
        tree.set_hidden(self.length, note.is_empty() || self.is_short && *may_go);
        set_label(tree, self.length, note.as_str());
    }

    /// Remembers whether the end of the talk was on screen, for `bring_up`.
    pub fn placed(&mut self, tree: &UiTree) {
        let end = self.last_words.unwrap_or(self.section);
        self.is_at_the_end = tree.visible_rect(end).is_some();
    }

    /// Scrolls to an annotation that was just chosen, and to what was said since if the
    /// person was at the end of the talk; true when it did. The view stays where the
    /// person works in it with the keyboard.
    pub fn bring_up(&mut self, tree: &mut UiTree, view: WidgetId, by_keyboard: bool) -> bool {
        let Some((id, review)) = self.shown.as_ref() else {
            return false;
        };
        let news = Some((
            *id,
            review.talk.len() + review.earlier,
            review.offered().len(),
        ));
        if tree.is_hidden(self.section) || self.brought_up == news {
            return false;
        }
        let Some(room) = tree.visible_rect(view).and(tree.layout(view)) else {
            return false;
        };
        let is_another = self.brought_up.map(|(id, ..)| id) != Some(*id);
        self.brought_up = news;
        let works_in_it = tree.focused().is_some_and(|focused| {
            let is_inside = tree.ancestors(focused).any(|ancestor| ancestor == view);
            is_inside && (by_keyboard || tree.get::<TableView>(focused).is_none())
        });
        if works_in_it || !is_another && !self.is_at_the_end {
            return false;
        }
        let most = room.rect.height * BROUGHT_UP;
        let parts = [
            Some(self.section),
            Some(self.ways.section()),
            self.last_words,
        ];
        for part in parts.into_iter().flatten() {
            if tree.is_hidden(part) {
                continue;
            }
            if let Some(size) = tree.layout(part).map(|layout| layout.rect) {
                let height = size.height.min(most);
                tree.reveal(part, Rect::new(0.0, 0.0, size.width, height));
            }
        }
        true
    }

    #[cfg(test)]
    pub fn last_words(&self) -> Option<WidgetId> {
        self.last_words
    }

    fn drop_what_was_said(&mut self, state: &UiState) {
        if state.feedback.revision == 0 {
            return;
        }
        self.drafts.retain(|id, draft| {
            let mut annotations = state.feedback.annotations.iter();
            annotations.find(|a| a.id == *id).is_some_and(|a| {
                let was_said = |said: &Said| {
                    let with_a_choice = format!("\n{}", draft.trim());
                    let has_chosen = a.review.choice.is_some() || a.review.decision.is_some();
                    said.by == Speaker::Person
                        && (said.text == draft.trim()
                            || has_chosen && said.text.ends_with(&with_a_choice))
                };
                !draft.is_empty() && !a.review.talk.last().is_some_and(was_said)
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
            tree.set_hidden(self.answer, true);
            self.brought_up = None;
            return;
        };
        let number = number_of(&state.feedback, annotation.id).unwrap_or_default();
        set_label(tree, self.title, format!("注釈 {number} のやりとり"));
        let review = &annotation.review;
        let shown = (annotation.id, review.clone());
        if self.shown.as_ref() != Some(&shown) {
            self.show_the_talk(tree, text, annotation);
            self.shown = Some(shown);
        }

        let has = |place: &Option<Side>| place.is_none_or(|side| state.frame_of(side).is_some());
        let there = |places: &[Option<Side>]| places.iter().filter(|place| has(place)).count();
        let shown = PLACES
            .iter()
            .rposition(|places| there(places) == places.len());
        let shown = shown.unwrap_or_default();
        let still = state.still.map(|(_, side)| side);
        let browses = state.mode == Mode::Browse;
        for (number, control) in self.places.into_iter().enumerate() {
            let is_shown = number == shown;
            tree.set_hidden(control, !is_shown);
            tree.set_enabled(control, browses && state.host_without_its_noa().is_none());
            if is_shown {
                let place = PLACES[number].iter().position(|place| *place == still);
                select_segment(tree, control, place.unwrap_or_default());
            }
        }
        let evidence = match (state.host_without_its_noa(), browses) {
            (Some(host), _) => {
                let told = format!("撮影した画面は {host} にあり、ここではまだ表示できません");
                [told, evidence_of(annotation)].join("\n").trim_end().into()
            }
            (None, true) => evidence_of(annotation),
            (None, false) => "注釈モードを終えると、修正前と修正後を見比べられます".into(),
        };
        tree.set_hidden(self.evidence, evidence.is_empty());
        set_label(tree, self.evidence, evidence);

        let decides = review.awaits_a_decision();
        let (label, placeholder) = match review.progress {
            Progress::Asked if decides => ("言葉で答える", "エージェントへの言葉"),
            Progress::Asked => ("回答する", "質問への回答"),
            Progress::Reported => ("差し戻す", "まだ違うところ"),
            Progress::Accepted => ("差し戻す", "やはり直してほしいところ"),
            Progress::Handed | Progress::Working => ("追加で伝える", "追加で伝えたいこと"),
            Progress::Written => ("", ""),
        };
        let may_reply = review.progress != Progress::Written;
        let draft = self.drafts.get(&annotation.id).cloned().unwrap_or_default();
        let length = draft.trim().chars().count();
        self.ways.sync(tree, text, state, annotation, length);
        tree.set_hidden(self.words, !may_reply);
        tree.set_hidden(self.send, !may_reply);
        tree.update::<Button, _>(self.send, |button, cx| {
            button.set_label(cx, label);
        });
        tree.set_hidden(self.answer, !may_reply);
        tree.set_accessible_label(self.words, placeholder);
        tree.update::<TextArea, _>(self.words, |area, cx| {
            area.set_text(cx, draft);
            // A placeholder shows in an empty field only, so words being written stay put.
            let is_empty = area.text().is_empty() && area.composition().is_empty();
            if is_empty && self.placeholder != placeholder {
                area.removed(text);
                *area = TextArea::new(placeholder).min_lines(2);
                self.placeholder = placeholder;
                cx.request_layout();
            }
        });
        tree.set_enabled(self.send, (1..=MAX_COMMENT_CHARS).contains(&length));
        tree.set_hidden(self.accept, review.progress != Progress::Reported);
        for button in [self.fix, self.keep] {
            tree.set_hidden(button, !decides);
            tree.set_enabled(button, length <= MAX_COMMENT_CHARS);
        }
        let note = if length > MAX_COMMENT_CHARS {
            format!("上限を {} 文字超えています", length - MAX_COMMENT_CHARS)
        } else if length == 0 && decides {
            "エージェントが付けた注釈です。選ぶまで、エージェントは直しません。言葉を添えることも、言葉だけで答えることもできます"
                .into()
        } else if length == 0 && !review.offered().is_empty() {
            "案に添える言葉も書けます。どの案でもないときは、言葉だけで「回答する」を押せます"
                .into()
        } else if length == 0 && may_reply {
            format!("{placeholder}を書くと「{label}」を押せます")
        } else {
            String::new()
        };
        self.note = (note, length <= MAX_COMMENT_CHARS);
        self.show_the_note(tree);
    }

    fn show_the_talk(&mut self, tree: &mut UiTree, text: &mut TextStore, annotation: &Annotation) {
        let review = &annotation.review;
        for parent in [self.mark, self.talk] {
            for child in tree.children(parent).to_vec() {
                tree.remove(child, text);
            }
        }
        self.last_words = None;
        state_mark(tree, self.mark, look_of(review));
        if !annotation.comment.trim().is_empty() {
            let by = match review.is_raised_by_the_agent() {
                true => Speaker::Agent,
                false => Speaker::Person,
            };
            self.show_words(tree, by, &annotation.comment);
        }
        if review.earlier > 0 {
            let left_out = format!("前の {} 件は省略しました", review.earlier);
            tree.insert(Some(self.talk), Text::Note.label(left_out));
        }
        for said in &review.talk {
            self.show_words(tree, said.by, &said.text);
        }
    }

    fn show_words(&mut self, tree: &mut UiTree, by: Speaker, words: &str) {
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
        let by = match by {
            Speaker::Person => "あなた",
            Speaker::Agent => "エージェント",
        };
        tree.insert(Some(entry), Text::Note.label(by));
        let words = Text::Body.label(words);
        tree.insert(Some(entry), words.wrap(true).selectable(true));
        self.last_words = Some(entry);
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
        } else if let Some(number) = self.places.iter().position(|place| *place == source)
            && let Some(SelectionChanged(chosen)) = message.downcast_ref::<SelectionChanged>()
        {
            let side = PLACES[number].get(*chosen).copied().flatten();
            return vec![Action::Show(side)];
        } else if pressed(message, self.send)
            && let Some(text) = self.drafts.get(&id).cloned()
        {
            return vec![Action::Request(Request::FeedbackReply { id, text })];
        } else if let Some((_, decision)) = [(self.fix, Decision::Fix), (self.keep, Decision::Keep)]
            .into_iter()
            .find(|(button, _)| pressed(message, *button))
        {
            let words = self.drafts.get(&id).cloned().unwrap_or_default();
            let decide = Request::FeedbackDecide {
                seen: annotation.seen(),
                decision,
                words,
            };
            return vec![Action::Request(decide), Action::Show(None)];
        } else if pressed(message, self.accept) {
            let seen = annotation.seen();
            return vec![Action::Request(Request::FeedbackAccept { seen })];
        }
        let words = self.drafts.get(&id).map_or("", String::as_str);
        self.ways.handle(message, state, annotation, words)
    }
}
